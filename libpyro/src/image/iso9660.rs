//! ISO 9660 level 3 (files over 4 GiB use several extents) with Joliet and
//! Rock Ridge. With Rock Ridge, directories past the eight levels or the 255
//! character paths of ISO 9660 are relocated in the primary tree.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use super::boot::{self, Boot};
use super::dvdvideo;
use super::names;
use super::relocate::{self, Moved};
use super::rockridge::{self, both16, both32};
use super::tree::{Content, Meta, Node, Source};
use crate::udf;
use crate::{Error, Result, SECTOR};

/// Largest extent: the biggest sector multiple a 32-bit length holds.
const MAX_EXTENT: u64 = 0xffff_f800;
const DIRECTORY: u8 = 0x02;
const MULTI_EXTENT: u8 = 0x80;
const JOLIET: usize = 1;

/// A kind of video disc, whose files players expect to find in a certain way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Video {
    /// The files of VIDEO_TS are placed where a DVD-Video player looks for
    /// them. Needs UDF 1.02.
    Dvd,
    /// A BDMV folder, with UDF 2.50. Players go by names, not places.
    BluRay,
}

/// What a Blu-ray video player starts from.
const BLU_RAY_FILES: [&str; 2] = ["BDMV/index.bdmv", "BDMV/MovieObject.bdmv"];

#[derive(Debug, Clone)]
pub struct Options {
    pub volume_id: String,
    pub joliet: bool,
    pub rock_ridge: bool,
    /// Creation time of the volume, in seconds since 1970 (UTC).
    pub created: i64,
    /// Address the image will be written to, for a later session.
    pub start: u32,
    /// Also describe the files with UDF of this revision, sharing their data.
    pub udf: Option<udf::Revision>,
    /// Make a video disc of the files.
    pub video: Option<Video>,
    /// The files the disc boots from, if any.
    pub boot: Boot,
}

impl Default for Options {
    fn default() -> Self {
        let created = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        Options {
            volume_id: "PYRO".into(),
            joliet: true,
            rock_ridge: true,
            created,
            start: 0,
            udf: None,
            video: None,
            boot: Boot::default(),
        }
    }
}

/// A node of the flattened tree, breadth first: parents come before children.
pub(super) struct Item {
    pub(super) meta: Meta,
    pub(super) name: Vec<u8>,
    pub(super) parent: usize,
    pub(super) children: Vec<usize>,
    pub(super) directory: bool,
    /// Set if the primary tree has this directory somewhere else.
    pub(super) moved: Option<Moved>,
    link: Option<Vec<u8>>,
    file: Option<(Source, u64)>,
    /// Identifier in the ISO and Joliet trees.
    pub(super) ids: [Vec<u8>; 2],
    /// Directory extent in each tree, or the file's data: (sector, bytes).
    extents: [(u32, u32); 2],
    data: u32,
}

impl Item {
    pub(super) fn new(node: &Node, name: Vec<u8>, parent: usize) -> Item {
        Item {
            meta: node.meta,
            name,
            parent,
            children: Vec::new(),
            directory: matches!(node.content, Content::Directory(_)),
            moved: None,
            link: match &node.content {
                Content::Symlink(t) => Some(t.clone()),
                _ => None,
            },
            file: match &node.content {
                Content::File { source, size } => Some((source.clone(), *size)),
                _ => None,
            },
            ids: [Vec::new(), Vec::new()],
            extents: [(0, 0); 2],
            data: 0,
        }
    }
}

fn flatten(root: &Node) -> Vec<Item> {
    let mut items = vec![Item::new(root, Vec::new(), 0)];
    let mut pending: Vec<(usize, &Node)> = vec![(0, root)];
    let mut next = 0;
    while next < pending.len() {
        let (index, node) = pending[next];
        next += 1;
        let Content::Directory(children) = &node.content else {
            continue;
        };
        for (name, child) in children {
            let at = items.len();
            items.push(Item::new(child, name.clone(), index));
            items[index].children.push(at);
            if items[at].directory {
                pending.push((at, child));
            }
        }
    }
    items
}

fn name_items(items: &mut [Item]) {
    for dir in 0..items.len() {
        let children = items[dir].children.clone();
        let (mut iso, mut joliet) = (HashSet::new(), HashSet::new());
        for c in children {
            let item = &mut items[c];
            let mut id = names::iso(&mut iso, &item.name, item.directory);
            let mut long = names::joliet(&mut joliet, &item.name);
            if !item.directory {
                id.push_str(";1");
                long.push_str(";1");
            }
            item.ids = [
                id.into_bytes(),
                long.encode_utf16().flat_map(u16::to_be_bytes).collect(),
            ];
        }
    }
}

/// Names the items and, for Rock Ridge, relocates the directories ISO 9660
/// cannot have where they are. Returns the directory added for them.
fn name_and_relocate(items: &mut Vec<Item>, rock_ridge: bool) -> Option<usize> {
    name_items(items);
    let added = rock_ridge.then(|| relocate::relocate(items)).flatten();
    if added.is_some() {
        // Again, so that the new directory has a name too.
        name_items(items);
    }
    relocate::name_moved(items);
    added
}

/// Civil date and time of a Unix time, UTC.
pub(crate) fn civil(t: i64) -> (i64, u8, u8, u8, u8, u8) {
    let (days, secs) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        year,
        month,
        day,
        (secs / 3600) as u8,
        (secs / 60 % 60) as u8,
        (secs % 60) as u8,
    )
}

/// Seven-byte time of directory records.
fn short_time(t: i64) -> [u8; 7] {
    let (y, mo, d, h, mi, s) = civil(t);
    [(y - 1900).clamp(0, 255) as u8, mo, d, h, mi, s, 0]
}

/// Seventeen-byte time of volume descriptors.
fn long_time(t: i64) -> [u8; 17] {
    let (y, mo, d, h, mi, s) = civil(t);
    let text = format!("{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}00");
    let mut out = [0; 17];
    for (o, b) in out.iter_mut().zip(text.bytes()) {
        *o = b;
    }
    out
}

fn record(id: &[u8], extent: (u32, u32), flags: u8, time: i64, system_use: &[u8]) -> Vec<u8> {
    let mut r = vec![0, 0];
    r.extend(both32(extent.0));
    r.extend(both32(extent.1));
    r.extend(short_time(time));
    r.extend([flags, 0, 0]);
    r.extend(both16(1));
    r.push(id.len() as u8);
    r.extend_from_slice(id);
    if id.len().is_multiple_of(2) {
        r.push(0);
    }
    r.extend_from_slice(system_use);
    if r.len() % 2 != 0 {
        r.push(0);
    }
    r[0] = r.len() as u8;
    r
}

/// Appends to a region of whole sectors without letting `bytes` cross one.
fn pack(region: &mut Vec<u8>, bytes: &[u8]) -> usize {
    if region.len() % SECTOR + bytes.len() > SECTOR {
        region.resize(region.len().next_multiple_of(SECTOR), 0);
    }
    let at = region.len();
    region.extend_from_slice(bytes);
    at
}

/// The extents of a file as (sector, bytes, whether another follows).
fn file_extents(first: u32, size: u64) -> impl Iterator<Item = (u32, u32, bool)> {
    let count = size.div_ceil(MAX_EXTENT).max(1);
    (0..count).map(move |i| {
        let len = (size - i * MAX_EXTENT).min(MAX_EXTENT);
        let sector = first + (i * (MAX_EXTENT / SECTOR as u64)) as u32;
        (sector, len as u32, i + 1 < count)
    })
}

/// The continuation area for System Use entries that do not fit in records.
struct Area {
    bytes: Vec<u8>,
    sector: u32,
}

impl Area {
    fn new(sector: u32) -> Area {
        Area {
            bytes: Vec::new(),
            sector,
        }
    }

    /// Puts the entries in the record, or all of them here if they do not fit.
    fn system_use(&mut self, entries: Vec<Vec<u8>>, id_len: usize) -> Vec<u8> {
        let record = 33 + id_len + usize::from(id_len.is_multiple_of(2));
        let total: usize = entries.iter().map(Vec::len).sum();
        if record + total <= 254 {
            return entries.concat();
        }
        self.chain(sector_runs(entries))
    }

    /// Stores the runs, each ending in a CE to the next, and returns the CE
    /// to the first.
    fn chain(&mut self, runs: Vec<Vec<u8>>) -> Vec<u8> {
        let mut link = Vec::new();
        for mut run in runs.into_iter().rev() {
            run.append(&mut link);
            let at = pack(&mut self.bytes, &run);
            link = rockridge::ce(
                self.sector + (at / SECTOR) as u32,
                (at % SECTOR) as u32,
                run.len() as u32,
            );
        }
        link
    }
}

/// Groups entries so that each group and its CE fit in one sector.
fn sector_runs(entries: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    const CE: usize = 28;
    let mut runs: Vec<Vec<u8>> = vec![Vec::new()];
    for e in entries {
        if runs.last().is_some_and(|r| r.len() + e.len() + CE > SECTOR) {
            runs.push(Vec::new());
        }
        if let Some(run) = runs.last_mut() {
            run.extend(e);
        }
    }
    runs
}

struct Builder {
    /// Filled as the files are given their places.
    placed: Vec<Placed>,
    items: Vec<Item>,
    options: Options,
    /// The directory the primary tree alone has, for those moved.
    added: Option<usize>,
}

/// What a child is in the directory that lists it.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    Plain,
    /// Stands for a directory moved elsewhere.
    Placeholder,
    /// A directory moved here.
    Arrived,
}

impl Builder {
    /// Where `tree` moved directory `i`, if it did.
    fn moved(&self, i: usize, tree: usize) -> Option<&Moved> {
        let relocates = self.uses_rock_ridge(tree);
        self.items[i].moved.as_ref().filter(|_| relocates)
    }

    /// What `tree` lists in directory `dir`.
    fn listed(&self, dir: usize, tree: usize) -> Vec<(usize, Role)> {
        let relocates = self.uses_rock_ridge(tree);
        let here = self.items[dir].children.iter().copied();
        let mut out: Vec<(usize, Role)> = here
            .filter(|&c| relocates || Some(c) != self.added)
            .map(|c| match self.moved(c, tree) {
                Some(_) => (c, Role::Placeholder),
                None => (c, Role::Plain),
            })
            .collect();
        let arrived =
            (0..self.items.len()).filter(|&c| self.moved(c, tree).is_some_and(|m| m.to == dir));
        out.extend(arrived.map(|c| (c, Role::Arrived)));
        out
    }

    fn id(&self, i: usize, role: Role, tree: usize) -> &[u8] {
        match (role, &self.items[i].moved) {
            (Role::Arrived, Some(moved)) => &moved.id,
            _ => &self.items[i].ids[tree],
        }
    }

    /// The listing of `dir`, ordered as records and path tables are.
    fn sorted(&self, dir: usize, tree: usize) -> Vec<(usize, Role)> {
        let mut out = self.listed(dir, tree);
        out.sort_by(|a, b| self.id(a.0, a.1, tree).cmp(self.id(b.0, b.1, tree)));
        out
    }

    /// The directory above `dir` in `tree`.
    fn above(&self, dir: usize, tree: usize) -> usize {
        self.moved(dir, tree)
            .map_or(self.items[dir].parent, |m| m.to)
    }

    fn rock_entries(&self, index: usize, name: Option<&[u8]>) -> Vec<Vec<u8>> {
        let item = &self.items[index];
        let links = if item.directory {
            // As the tree really is, but for the directory moved into.
            let listed = match Some(index) == self.added {
                true => self.listed(index, 0),
                false => item.children.iter().map(|&c| (c, Role::Plain)).collect(),
            };
            2 + listed.iter().filter(|c| self.items[c.0].directory).count() as u32
        } else {
            1
        };
        let mut meta = item.meta;
        if item.link.is_some() {
            meta.mode = 0o120_777;
        }
        let mut out = vec![
            rockridge::px(&meta, links, index as u32 + 1),
            rockridge::tf(short_time(meta.mtime)),
        ];
        if let Some(name) = name {
            out.extend(rockridge::nm(name));
            if let Some(target) = &item.link {
                out.extend(rockridge::sl(target));
            }
        }
        out
    }

    /// The records of one directory in one tree, padded to whole sectors.
    fn directory(&self, dir: usize, tree: usize, area: &mut Area) -> Vec<u8> {
        let mut out = Vec::new();
        self.own_records(dir, tree, area, &mut out);
        for (c, role) in self.sorted(dir, tree) {
            self.child_records(c, role, tree, area, &mut out);
        }
        out.resize(out.len().next_multiple_of(SECTOR), 0);
        out
    }

    fn uses_rock_ridge(&self, tree: usize) -> bool {
        tree != JOLIET && self.options.rock_ridge
    }

    /// The `.` and `..` records.
    fn own_records(&self, dir: usize, tree: usize, area: &mut Area, out: &mut Vec<u8>) {
        for (id, target) in [(0u8, dir), (1, self.above(dir, tree))] {
            let mut entries = if self.uses_rock_ridge(tree) {
                self.own_entries(target, dir == 0 && id == 0)
            } else {
                Vec::new()
            };
            if id == 1 && self.moved(dir, tree).is_some() {
                let was = self.items[self.items[dir].parent].extents[tree].0;
                entries.push(rockridge::relocation(b"PL", was));
            }
            let su = area.system_use(entries, 1);
            let t = &self.items[target];
            let r = record(&[id], t.extents[tree], DIRECTORY, t.meta.mtime, &su);
            pack(out, &r);
        }
    }

    fn own_entries(&self, target: usize, root_itself: bool) -> Vec<Vec<u8>> {
        let mut entries = self.rock_entries(target, None);
        if root_itself {
            entries.insert(0, rockridge::sp());
            entries.push(rockridge::er());
        }
        entries
    }

    /// The record of a child: several for a file of more than one extent.
    fn child_records(&self, c: usize, role: Role, tree: usize, area: &mut Area, out: &mut Vec<u8>) {
        let child = &self.items[c];
        let id = self.id(c, role, tree);
        let su = if self.uses_rock_ridge(tree) {
            let mut entries = self.rock_entries(c, Some(&child.name));
            match role {
                Role::Plain => {}
                Role::Placeholder => {
                    entries.push(rockridge::relocation(b"CL", child.extents[tree].0))
                }
                Role::Arrived => entries.push(rockridge::re()),
            }
            area.system_use(entries, id.len())
        } else {
            Vec::new()
        };
        if role == Role::Placeholder {
            // A file as far as ISO 9660 goes, with nothing in it.
            pack(out, &record(id, (0, 0), 0, child.meta.mtime, &su));
            return;
        }
        if child.directory {
            let r = record(id, child.extents[tree], DIRECTORY, child.meta.mtime, &su);
            pack(out, &r);
            return;
        }
        let size = child.file.as_ref().map_or(0, |f| f.1);
        for (sector, len, more) in file_extents(child.data, size) {
            let flags = if more { MULTI_EXTENT } else { 0 };
            pack(
                out,
                &record(id, (sector, len), flags, child.meta.mtime, &su),
            );
        }
    }

    fn path_table(&self, tree: usize, big: bool) -> Vec<u8> {
        let mut out = Vec::new();
        // Path tables list directories by level, parent number and name.
        let mut order = vec![(0, Role::Plain)];
        let mut at = 0;
        while at < order.len() {
            let below = self.sorted(order[at].0, tree).into_iter();
            order.extend(
                below.filter(|&(c, role)| self.items[c].directory && role != Role::Placeholder),
            );
            at += 1;
        }
        let mut number = vec![0u16; self.items.len()];
        for (n, &(dir, role)) in order.iter().enumerate() {
            number[dir] = n as u16 + 1;
            let id: &[u8] = if dir == 0 {
                &[0]
            } else {
                self.id(dir, role, tree)
            };
            let sector = self.items[dir].extents[tree].0;
            let parent = number[self.above(dir, tree)];
            out.extend([id.len() as u8, 0]);
            if big {
                out.extend(sector.to_be_bytes());
                out.extend(parent.to_be_bytes());
            } else {
                out.extend(sector.to_le_bytes());
                out.extend(parent.to_le_bytes());
            }
            out.extend_from_slice(id);
            if !id.len().is_multiple_of(2) {
                out.push(0);
            }
        }
        out
    }

    fn descriptor(&self, tree: usize, total: u32, table_len: u32, tables: [u32; 2]) -> Vec<u8> {
        let joliet = tree == JOLIET;
        let mut d = vec![0u8; SECTOR];
        d[0] = if joliet { 2 } else { 1 };
        d[1..6].copy_from_slice(b"CD001");
        d[6] = 1;
        let text = |d: &mut [u8], value: &str| {
            if joliet {
                for (o, u) in d
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(value.encode_utf16().chain(std::iter::repeat(0x20)))
                {
                    o.copy_from_slice(&u.to_be_bytes());
                }
            } else {
                d.fill(b' ');
                let n = value.len().min(d.len());
                d[..n].copy_from_slice(&value.as_bytes()[..n]);
            }
        };
        text(&mut d[8..40], "LINUX");
        text(&mut d[40..72], &self.options.volume_id);
        d[80..88].copy_from_slice(&both32(total));
        if joliet {
            d[88..91].copy_from_slice(b"%/E"); // UCS-2 level 3
        }
        d[120..124].copy_from_slice(&both16(1));
        d[124..128].copy_from_slice(&both16(1));
        d[128..132].copy_from_slice(&both16(SECTOR as u16));
        d[132..140].copy_from_slice(&both32(table_len));
        d[140..144].copy_from_slice(&tables[0].to_le_bytes());
        d[148..152].copy_from_slice(&tables[1].to_be_bytes());
        let root = &self.items[0];
        d[156..190].copy_from_slice(&record(
            &[0],
            root.extents[tree],
            DIRECTORY,
            root.meta.mtime,
            &[],
        ));
        for (from, to) in [(190, 318), (318, 446), (446, 574), (574, 702)] {
            text(&mut d[from..to], "");
        }
        text(&mut d[574..702], "PYRO");
        for (from, to) in [(702, 739), (739, 776), (776, 813)] {
            text(&mut d[from..to], "");
        }
        d[813..830].copy_from_slice(&long_time(self.options.created));
        d[830..847].copy_from_slice(&long_time(self.options.created));
        d[847..863].fill(b'0');
        d[864..881].copy_from_slice(&long_time(self.options.created));
        d[881] = 1;
        d
    }
}

fn sectors_of(bytes: u64) -> u64 {
    bytes.div_ceil(SECTOR as u64)
}

fn check_volume_id(options: &Options) -> Result<()> {
    let id = &options.volume_id;
    let joliet_fits = !options.joliet || id.encode_utf16().count() <= 16;
    if (1..=32).contains(&id.len()) && joliet_fits {
        return Ok(());
    }
    Err(Error::Input(
        "the volume name must have 1 to 32 characters, at most 16 with Joliet".into(),
    ))
}

/// Where everything goes, in sectors from the start of the image.
struct Layout {
    /// First sector of the little and big endian path table of each tree.
    tables: Vec<[u64; 2]>,
    table_len: Vec<u32>,
    area: u64,
    area_sectors: u64,
    /// The boot catalog's sector, if the image is bootable.
    catalog: Option<u64>,
    total: u64,
    start: u32,
}

impl Layout {
    /// The address on the disc of a sector of the image.
    fn address(&self, at: u64) -> Result<u32> {
        address(self.start, at)
    }
}

fn address(start: u32, at: u64) -> Result<u32> {
    u32::try_from(u64::from(start) + at).map_err(|_| Error::Input("the image is too large".into()))
}

/// Bytes that replace file data, at an offset of the image.
type Patch = (u64, Vec<u8>);

const LARGEST_LOADER: u64 = 64 << 20;

/// A run of sectors a file's data lies in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    /// Counted from the start of the image.
    pub sector: u32,
    pub sectors: u32,
    /// Of the file in the image, relative to its root.
    pub path: PathBuf,
}

/// The files to stream after the metadata: (first sector, path, size).
type Files = Vec<(u64, PathBuf, u64)>;

impl Builder {
    fn trees(&self) -> &'static [usize] {
        if self.options.joliet {
            &[0, JOLIET]
        } else {
            &[0]
        }
    }

    /// The directories `tree` has.
    fn directories(&self, tree: usize) -> Vec<usize> {
        let relocates = self.uses_rock_ridge(tree);
        (0..self.items.len())
            .filter(|&i| self.items[i].directory && (relocates || Some(i) != self.added))
            .collect()
    }

    /// The size of every directory and of the continuation area. Addresses do
    /// not change how long anything is.
    fn measure(&self) -> (Vec<[u32; 2]>, u64) {
        let mut sizes = vec![[0u32; 2]; self.items.len()];
        let mut area = Area::new(0);
        for &tree in self.trees() {
            for d in self.directories(tree) {
                sizes[d][tree] = self.directory(d, tree, &mut area).len() as u32;
            }
        }
        (sizes, sectors_of(area.bytes.len() as u64))
    }

    /// Lays out system area, descriptors, path tables, directories,
    /// continuation area and file data.
    fn layout(&mut self) -> Result<(Layout, Files)> {
        let (sizes, area_sectors) = self.measure();
        let start = self.options.start;
        let table_len: Vec<u32> = self
            .trees()
            .iter()
            .map(|&t| self.path_table(t, false).len() as u32)
            .collect();
        let boot = u64::from(self.options.boot.wanted());
        let mut at = 16 + self.trees().len() as u64 + boot + 1;
        if let Some(revision) = self.options.udf {
            // The UDF volume descriptors and tree come before the ISO tables.
            let tree = self.udf_tree(start, revision);
            at = u64::from(udf::PARTITION) + u64::from(tree.blocks());
        }
        let mut tables = Vec::new();
        for &len in &table_len {
            let size = sectors_of(u64::from(len));
            tables.push([at, at + size]);
            at += 2 * size;
        }
        for &tree in self.trees() {
            for d in self.directories(tree) {
                self.items[d].extents[tree] = (address(start, at)?, sizes[d][tree]);
                at += sectors_of(u64::from(sizes[d][tree]));
            }
        }
        let area = at;
        let catalog = self.options.boot.wanted().then_some(area + area_sectors);
        let (files, end) = self.place_files(area + area_sectors + boot)?;
        // UDF needs one more sector for its second anchor.
        let anchor = u64::from(self.options.udf.is_some());
        let layout = Layout {
            tables,
            table_len,
            area,
            area_sectors,
            catalog,
            total: (end + anchor).next_multiple_of(16),
            start,
        };
        Ok((layout, files))
    }

    /// Gives each new file its place from sector `at` of the image on, and
    /// returns where the last one ends.
    fn place_files(&mut self, at: u64) -> Result<(Files, u64)> {
        let mut files = Vec::new();
        let (mut at, placed) = self.place_video(at, &mut files)?;
        for n in 0..self.items.len() {
            if placed.contains(&n) {
                continue;
            }
            let size = self.place_file(n, at, &mut files)?;
            at += size;
        }
        Ok((files, at))
    }

    /// Places file `n`, if it is one, at sector `at` and returns the sectors
    /// it takes there.
    fn place_file(&mut self, n: usize, at: u64, files: &mut Files) -> Result<u64> {
        let item = &mut self.items[n];
        let Some((source, size)) = &item.file else {
            return Ok(0);
        };
        let path = match source {
            Source::Disc(sector) => {
                item.data = *sector;
                return Ok(0);
            }
            Source::Path(path) => path,
        };
        item.data = address(self.options.start, at)?;
        let sectors = sectors_of(*size);
        if *size > 0 {
            files.push((at, path.clone(), *size));
            let placed = Placed {
                sector: address(0, at)?,
                sectors: address(0, sectors)?,
                path: self.disc_path(n),
            };
            self.placed.push(placed);
        }
        Ok(sectors)
    }

    /// Where item `n` is in the tree, from the root.
    fn disc_path(&self, n: usize) -> PathBuf {
        let mut names = Vec::new();
        let mut at = n;
        while at != 0 {
            names.push(OsStr::from_bytes(&self.items[at].name));
            at = self.items[at].parent;
        }
        names.iter().rev().collect()
    }

    /// The files of the VIDEO_TS directory at the top of the disc.
    fn video_items(&self) -> Vec<usize> {
        let top = self.items[0].children.iter();
        let directory = top.map(|&c| &self.items[c]).find(|i| i.name == b"VIDEO_TS");
        let children = directory.map_or(&[][..], |d| &d.children);
        let is_file = |c: &usize| self.items[*c].file.is_some();
        children.iter().copied().filter(is_file).collect()
    }

    fn read_item(&self, n: usize) -> Result<Vec<u8>> {
        match &self.items[n].file {
            Some((Source::Path(path), _)) => {
                std::fs::read(path).map_err(|e| Error::Input(format!("{}: {e}", path.display())))
            }
            _ => Err(Error::Unsupported(
                "DVD-Video files of an earlier session cannot be arranged".into(),
            )),
        }
    }

    /// For a DVD-Video, places the files of VIDEO_TS from sector `at` on.
    /// Returns where they end and which they were.
    fn place_video(&mut self, at: u64, files: &mut Files) -> Result<(u64, Vec<usize>)> {
        if self.options.video != Some(Video::Dvd) {
            return Ok((at, Vec::new()));
        }
        let items = self.video_items();
        let video: Vec<dvdvideo::File> = items
            .iter()
            .map(|&n| dvdvideo::File {
                name: String::from_utf8_lossy(&self.items[n].name).into_owned(),
                size: self.items[n].file.as_ref().map_or(0, |f| f.1),
            })
            .collect();
        let places = dvdvideo::arrange(&video, &mut |v| self.read_item(items[v]))?;
        let mut end = at;
        let mut placed = Vec::new();
        for place in places {
            let n = items[place.file];
            let taken = self.place_file(n, at + place.at, files)?;
            end = at + place.at + taken;
            placed.push(n);
        }
        Ok((end, placed))
    }

    fn path_tables(&self, out: &mut Vec<u8>) {
        for &tree in self.trees() {
            for big in [false, true] {
                out.extend(self.path_table(tree, big));
                out.resize(out.len().next_multiple_of(SECTOR), 0);
            }
        }
    }

    /// Where the UDF partition of the session at `start` begins: at the file
    /// set, or at the first file kept from an earlier session if that is
    /// before it.
    fn udf_partition(&self, start: u32) -> u32 {
        let kept = self.items.iter().filter_map(|item| match item.file {
            Some((Source::Disc(sector), size)) if size > 0 => Some(sector),
            _ => None,
        });
        kept.fold(start.saturating_add(udf::PARTITION), u32::min)
    }

    fn udf_tree(&self, start: u32, revision: udf::Revision) -> udf::Tree {
        // The directory added for moved ones, at the end, is ISO 9660's alone.
        let items = &self.items[..self.added.unwrap_or(self.items.len())];
        let nodes = items.iter().map(|item| udf::Node {
            name: String::from_utf8_lossy(&item.name).into_owned(),
            parent: item.parent,
            children: item
                .children
                .iter()
                .copied()
                .filter(|&c| Some(c) != self.added)
                .collect(),
            kind: match (&item.link, item.directory) {
                (Some(target), _) => udf::NodeKind::Link(target.clone()),
                (None, true) => udf::NodeKind::Directory,
                (None, false) => udf::NodeKind::File {
                    size: item.file.as_ref().map_or(0, |f| f.1),
                    sector: item.data,
                },
            },
            mode: item.meta.mode,
            owner: (item.meta.uid, item.meta.gid),
            time: item.meta.mtime,
        });
        let address = start.saturating_add(udf::PARTITION);
        let first = address - self.udf_partition(start);
        udf::Tree::new(nodes.collect(), first, address, revision)
    }

    fn udf_info(&self, layout: &Layout, revision: udf::Revision) -> Result<udf::Info> {
        Ok(udf::Info {
            revision,
            volume_id: self.options.volume_id.clone(),
            created: self.options.created,
            start: layout.start,
            partition: self.udf_partition(layout.start),
            sectors: u32::try_from(layout.total)
                .map_err(|_| Error::Input("the image is too large".into()))?,
        })
    }

    /// What ends the image after the last file: with UDF, its second anchor.
    fn tail(&self, layout: &Layout) -> Result<Vec<u8>> {
        Ok(match self.options.udf {
            Some(revision) => self.udf_info(layout, revision)?.last_anchor(),
            None => Vec::new(),
        })
    }

    /// Everything before the first file.
    /// The system area and the ISO 9660 volume descriptors.
    fn volume_descriptors(&self, layout: &Layout) -> Result<Vec<u8>> {
        let mut head = vec![0u8; 16 * SECTOR];
        let volume_end = layout.address(layout.total)?;
        for (n, &tree) in self.trees().iter().enumerate() {
            let [l, m] = layout.tables[n];
            let tables = [layout.address(l)?, layout.address(m)?];
            head.extend(self.descriptor(tree, volume_end, layout.table_len[n], tables));
            if let (0, Some(at)) = (n, layout.catalog) {
                // The boot record follows the primary descriptor.
                head.extend(boot::record(layout.address(at)?));
            }
        }
        let mut terminator = vec![0u8; SECTOR];
        terminator[..7].copy_from_slice(b"\xffCD001\x01");
        head.extend(terminator);
        self.make_hybrid(layout, &mut head)?;
        Ok(head)
    }

    /// The file at `path` of the image.
    fn file(&self, path: &str) -> Result<(u64, &Source, u32)> {
        let at = find(&self.items, path);
        match at.map(|i| (&self.items[i].file, self.items[i].data)) {
            Some((Some((source, size)), data)) if *size > 0 => Ok((*size, source, data)),
            _ => Err(Error::Input(format!(
                "the boot file {path} is missing, empty or not a file"
            ))),
        }
    }

    fn boot_entries(&self) -> Result<Vec<boot::Entry>> {
        let boot = &self.options.boot;
        let mut entries = Vec::new();
        if let Some(path) = &boot.bios {
            let (size, _, sector) = self.file(path)?;
            let entry = boot::Entry::bios(size, boot.info_table, sector).ok_or_else(|| {
                Error::Input(format!("the boot file {path} is too large to be loaded"))
            })?;
            entries.push(entry);
        }
        if let Some(path) = &boot.efi {
            let (size, _, sector) = self.file(path)?;
            entries.push(boot::Entry::efi(size, sector));
        }
        Ok(entries)
    }

    /// Puts the partition table of a hybrid image in the system area.
    fn make_hybrid(&self, layout: &Layout, head: &mut [u8]) -> Result<()> {
        let boot = &self.options.boot;
        let Some(mbr) = &boot.mbr else {
            return Ok(());
        };
        let Some(bios) = &boot.bios else {
            return Err(Error::Input("a hybrid image needs a BIOS boot file".into()));
        };
        if self.options.start != 0 {
            return Err(Error::Input(
                "a hybrid image has to be at the start of the disc".into(),
            ));
        }
        let code = std::fs::read(&mbr.code)
            .map_err(|e| Error::Input(format!("{}: {e}", mbr.code.display())))?;
        let code = code.first_chunk().ok_or_else(|| {
            Error::Input(format!(
                "{}: boot code is at least {} bytes",
                mbr.code.display(),
                boot::MBR_CODE
            ))
        })?;
        let efi = match &boot.efi {
            Some(path) => self.file(path).map(|(size, _, at)| Some((at, size)))?,
            None => None,
        };
        let length = u32::try_from(layout.total * (SECTOR as u64 / 512))
            .map_err(|_| Error::Input("too large for a partition table".into()))?;
        // The disk's identifier only has to differ between images.
        let id = self.options.created as u32;
        let table = boot::mbr(code, mbr.style, id, length, self.file(bios)?.2, efi);
        head[..table.len()].copy_from_slice(&table);
        Ok(())
    }

    /// What to write over the file data: the boot info table, if asked for.
    fn patches(&self) -> Result<Vec<Patch>> {
        let (Some(path), true) = (&self.options.boot.bios, self.options.boot.info_table) else {
            return Ok(Vec::new());
        };
        let (size, source, sector) = self.file(path)?;
        let Source::Path(source) = source else {
            return Err(Error::Unsupported(format!(
                "the boot file {path} of an earlier session cannot be changed"
            )));
        };
        if !(64..=LARGEST_LOADER).contains(&size) {
            return Err(Error::Input(format!(
                "the boot file {path} cannot hold a boot info table"
            )));
        }
        let loader = std::fs::read(source)?;
        let primary = address(self.options.start, 16)?;
        let at = u64::from(sector - self.options.start) * SECTOR as u64 + 8;
        Ok(vec![(at, boot::info_table(&loader, primary, sector))])
    }

    fn metadata(&self, layout: &Layout) -> Result<Vec<u8>> {
        let mut head = self.volume_descriptors(layout)?;
        if let Some(revision) = self.options.udf {
            let tree = self.udf_tree(layout.start, revision);
            tree.write(&self.udf_info(layout, revision)?, &mut head);
        }
        self.path_tables(&mut head);
        let mut area = Area::new(layout.address(layout.area)?);
        for &tree in self.trees() {
            for d in self.directories(tree) {
                head.extend(self.directory(d, tree, &mut area));
            }
        }
        area.bytes.resize(layout.area_sectors as usize * SECTOR, 0);
        head.extend(area.bytes);
        if layout.catalog.is_some() {
            head.extend(boot::catalog(&self.boot_entries()?));
        }
        Ok(head)
    }
}

fn check_items(items: &[Item], options: &Options) -> Result<()> {
    if let Some(video) = options.video {
        check_video(items, options, video)?;
    }
    if items.iter().filter(|i| i.directory).count() > usize::from(u16::MAX) {
        return Err(Error::Input("too many directories".into()));
    }
    Ok(())
}

fn check_video(items: &[Item], options: &Options, video: Video) -> Result<()> {
    let (name, revision, wanted) = match video {
        Video::Dvd => ("DVD-Video", udf::Revision::V102, "UDF 1.02"),
        Video::BluRay => ("Blu-ray video", udf::Revision::V250, "UDF 2.50"),
    };
    if options.udf != Some(revision) {
        return Err(Error::Input(format!("a {name} needs {wanted}")));
    }
    let needed: &[&str] = match video {
        Video::Dvd => &[],
        Video::BluRay => &BLU_RAY_FILES,
    };
    match needed.iter().find(|path| find(items, path).is_none()) {
        Some(path) => Err(Error::Input(format!("a {name} needs {path}"))),
        None => Ok(()),
    }
}

/// The item at `path` of the image.
fn find(items: &[Item], path: &str) -> Option<usize> {
    let mut names = path.split('/').filter(|p| !p.is_empty());
    names.try_fold(0, |at: usize, name| {
        let mut children = items[at].children.iter().copied();
        children.find(|&c| items[c].name == name.as_bytes())
    })
}

pub(super) fn build(root: Node, options: &Options) -> Result<IsoImage> {
    check_volume_id(options)?;
    let mut items = flatten(&root);
    check_items(&items, options)?;
    let added = name_and_relocate(&mut items, options.rock_ridge);
    let mut builder = Builder {
        items,
        options: options.clone(),
        added,
        placed: Vec::new(),
    };
    let (layout, files) = builder.layout()?;
    layout.address(layout.total)?;
    let tail = builder.tail(&layout)?;
    Ok(IsoImage {
        head: builder.metadata(&layout)?,
        patches: builder.patches()?,
        tail,
        files,
        placed: builder.placed,
        length: layout.total * SECTOR as u64,
        position: 0,
        next: 0,
        open: None,
    })
}

/// The image as a stream. A file that changed size since it was added makes
/// reading fail.
pub struct IsoImage {
    /// Everything before the first file.
    head: Vec<u8>,
    patches: Vec<Patch>,
    /// What ends the image after the last file.
    tail: Vec<u8>,
    /// (first sector within the image, path, size), in order.
    files: Vec<(u64, PathBuf, u64)>,
    placed: Vec<Placed>,
    length: u64,
    position: u64,
    next: usize,
    open: Option<File>,
}

impl IsoImage {
    /// Where the data of each file written with this image lies. Empty files
    /// and those kept from an earlier session have none here.
    pub fn placed(&self) -> &[Placed] {
        &self.placed
    }

    /// Back to the start, to read the same image again.
    pub fn rewind(&mut self) {
        self.position = 0;
        self.next = 0;
        self.open = None;
    }

    pub fn sectors(&self) -> u32 {
        // build() checked that the image fits in 32-bit sector addresses.
        (self.length / SECTOR as u64) as u32
    }
}

/// Writes over `buf`, which holds the image from byte `from`, what the
/// patches say belongs there.
fn apply(patches: &[Patch], from: u64, buf: &mut [u8]) {
    for (at, bytes) in patches {
        let start = from.max(*at);
        let end = (from + buf.len() as u64).min(at + bytes.len() as u64);
        if start < end {
            let length = (end - start) as usize;
            let into = &mut buf[(start - from) as usize..][..length];
            into.copy_from_slice(&bytes[(start - at) as usize..][..length]);
        }
    }
}

/// Fills `buf` from `part`, starting `from` bytes into it.
fn copy_from(part: &[u8], from: usize, buf: &mut [u8]) -> usize {
    let n = buf.len().min(part.len() - from);
    buf[..n].copy_from_slice(&part[from..from + n]);
    n
}

impl IsoImage {
    fn read_head(&self, buf: &mut [u8]) -> usize {
        copy_from(&self.head, self.position as usize, buf)
    }

    /// Reads from the current file, `offset` bytes into it.
    fn read_file(&mut self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let (_, path, size) = &self.files[self.next];
        let changed = || io::Error::other(format!("{}: changed while being read", path.display()));
        let file = match &mut self.open {
            Some(f) => f,
            closed => closed.insert(
                File::open(path)
                    .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?,
            ),
        };
        let room = buf
            .len()
            .min(usize::try_from(size - offset).unwrap_or(usize::MAX));
        let n = file.read(&mut buf[..room])?;
        if n == 0 {
            return Err(changed());
        }
        if offset + n as u64 == *size {
            if file.read(&mut [0])? != 0 {
                return Err(changed());
            }
            self.open = None;
            self.next += 1;
        }
        Ok(n)
    }

    fn tail_start(&self) -> u64 {
        self.length - self.tail.len() as u64
    }

    fn read_tail(&self, buf: &mut [u8]) -> usize {
        let from = (self.position - self.tail_start()) as usize;
        copy_from(&self.tail, from, buf)
    }

    /// Zeros up to the next file or the end of the image.
    fn read_padding(&self, buf: &mut [u8]) -> usize {
        let end = self
            .files
            .get(self.next)
            .map_or(self.tail_start(), |f| f.0 * SECTOR as u64);
        let n = buf.len().min((end - self.position) as usize);
        buf[..n].fill(0);
        n
    }
}

impl Read for IsoImage {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let from = self.position;
        let left = self.length - self.position;
        let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        if want == 0 {
            return Ok(0);
        }
        let buf = &mut buf[..want];
        let file_start = self.files.get(self.next).map(|f| f.0 * SECTOR as u64);
        let n = match file_start {
            _ if self.position < self.head.len() as u64 => self.read_head(buf),
            Some(start) if self.position >= start => self.read_file(buf, self.position - start)?,
            None if self.position >= self.tail_start() => self.read_tail(buf),
            _ => self.read_padding(buf),
        };
        apply(&self.patches, from, &mut buf[..n]);
        self.position += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(951_827_696), (2000, 2, 29, 12, 34, 56));
    }

    #[test]
    fn dates_across_months_and_years() {
        assert_eq!(civil(31_535_999), (1970, 12, 31, 23, 59, 59));
        assert_eq!(civil(68_169_600), (1972, 2, 29, 0, 0, 0));
        assert_eq!(civil(1_709_251_200), (2024, 3, 1, 0, 0, 0));
        assert_eq!(civil(4_107_542_399), (2100, 2, 28, 23, 59, 59));
        assert_eq!(civil(-1), (1969, 12, 31, 23, 59, 59));
        assert_eq!(short_time(-2_300_000_000)[0], 0);
    }

    #[test]
    fn extents_of_large_files_follow_each_other() {
        let sectors = (MAX_EXTENT / SECTOR as u64) as u32;
        let got: Vec<_> = file_extents(10, 2 * MAX_EXTENT + 1).collect();
        let full = MAX_EXTENT as u32;
        assert_eq!(
            got,
            [
                (10, full, true),
                (10 + sectors, full, true),
                (10 + 2 * sectors, 1, false)
            ]
        );
        assert_eq!(file_extents(3, 0).collect::<Vec<_>>(), [(3, 0, false)]);
    }

    #[test]
    fn records_and_continuations_stay_inside_sectors() {
        let mut region = vec![0; SECTOR - 4];
        assert_eq!(pack(&mut region, &[1; 4]), SECTOR - 4);
        region.pop();
        assert_eq!(pack(&mut region, &[1; 4]), SECTOR);
        // 33 + 1 + 220 bytes is the largest record kept whole.
        let mut area = Area::new(7);
        assert_eq!(area.system_use(vec![vec![5; 220]], 1).len(), 220);
        let link = area.system_use(vec![vec![5; 221]], 1);
        assert_eq!(link, rockridge::ce(7, 0, 221));
        // Two entries that with their CE just fill a sector stay together.
        let runs = sector_runs(vec![vec![0; 1000], vec![0; 1020], vec![0; 1]]);
        assert_eq!(runs.iter().map(Vec::len).collect::<Vec<_>>(), [2020, 1]);
    }

    #[test]
    fn every_day_follows_the_one_before() {
        let mut last = civil(0);
        for day in 1..50_000 {
            let now = civil(day * 86_400);
            let next_day = (last.0, last.1, last.2 + 1) == (now.0, now.1, now.2);
            let next_month = (last.0, last.1 + 1, 1) == (now.0, now.1, now.2);
            let next_year = (last.0 + 1, 1, 1) == (now.0, now.1, now.2);
            assert!(next_day || next_month || next_year, "{last:?} then {now:?}");
            last = now;
        }
    }

    #[test]
    fn an_even_identifier_leaves_one_byte_less_room() {
        let mut area = Area::new(0);
        assert_eq!(area.system_use(vec![vec![5; 218]], 2).len(), 218);
        assert_eq!(area.system_use(vec![vec![5; 219]], 2).len(), 28);
    }
}
