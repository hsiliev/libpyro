//! Reading the ISO 9660 tree of a session already on a disc, so that the next
//! session can keep its files. Rock Ridge names are used where present, else
//! Joliet, else the plain ISO names.

use std::collections::{BTreeMap, HashSet};

use super::tree::{Content, Meta, Node, Source};
use crate::udf::{unix_time, Sectors};
use crate::{Error, Result, SECTOR};

/// Limits that no sound disc reaches.
const MOST_DEPTH: usize = 64;
const MOST_ENTRIES: usize = 1_000_000;
const LARGEST_DIRECTORY: u32 = 16 << 20;

const DIRECTORY: u8 = 0x02;
const MULTI_EXTENT: u8 = 0x80;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Names {
    RockRidge,
    Joliet,
    Iso,
}

/// One directory record.
struct Record<'a> {
    sector: u32,
    size: u32,
    flags: u8,
    time: i64,
    id: &'a [u8],
    system_use: &'a [u8],
}

fn le32(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(std::array::from_fn(|i| *d.get(at + i).unwrap_or(&0)))
}

fn damaged() -> Error {
    Error::Input("the file system of the earlier session is damaged".into())
}

/// Seconds since 1970 of the 7-byte time of a directory record.
fn time(t: &[u8]) -> i64 {
    let field = |i: usize| i64::from(*t.get(i).unwrap_or(&0));
    let zone = i64::from(*t.get(6).unwrap_or(&0) as i8) * 900;
    let date = (1900 + field(0), field(1), field(2));
    unix_time(date, (field(3), field(4), field(5))) - zone
}

fn record(r: &[u8]) -> Result<Record<'_>> {
    let id_length = usize::from(*r.get(32).ok_or_else(damaged)?);
    let id = r.get(33..33 + id_length).ok_or_else(damaged)?;
    let system_use = r
        .get(33 + id_length + usize::from(id_length % 2 == 0)..)
        .unwrap_or(&[]);
    Ok(Record {
        sector: le32(r, 2),
        size: le32(r, 10),
        flags: r[25],
        time: time(&r[18..25]),
        id,
        system_use,
    })
}

/// The records of a directory, which never cross a sector.
fn records(data: &[u8]) -> Result<Vec<Record<'_>>> {
    let mut out = Vec::new();
    for sector in data.chunks(SECTOR) {
        let mut at = 0;
        while at < sector.len() && sector[at] != 0 {
            let length = usize::from(sector[at]);
            out.push(record(sector.get(at..at + length).ok_or_else(damaged)?)?);
            at += length;
        }
    }
    Ok(out)
}

/// The files of a directory: each record with the size of all its extents,
/// which have to follow each other.
fn files(data: &[u8]) -> Result<Vec<(Record<'_>, u64)>> {
    let mut out = Vec::new();
    // A file of several extents: its first sector and size so far.
    let mut earlier: Option<(u32, u64)> = None;
    for mut r in records(data)? {
        // The directory itself and its parent.
        if r.id == [0] || r.id == [1] {
            continue;
        }
        let mut total = u64::from(r.size);
        if let Some((first, before)) = earlier.take() {
            if u64::from(r.sector) != u64::from(first) + before / SECTOR as u64 {
                return Err(Error::Unsupported("a file in several places".into()));
            }
            (r.sector, total) = (first, before + total);
        }
        if r.flags & MULTI_EXTENT != 0 {
            earlier = Some((r.sector, total));
        } else {
            out.push((r, total));
        }
    }
    Ok(out)
}

/// What Rock Ridge says about one record.
#[derive(Default)]
struct RockRidge {
    name: Vec<u8>,
    link: Option<Vec<u8>>,
    /// Mode and owner.
    attributes: Option<(u32, u32, u32)>,
    time: Option<i64>,
    /// Whether the last component of the link goes on.
    joined: bool,
    /// Where the directory this record stands for was moved to.
    child: Option<u32>,
    /// A moved directory, listed where it was put.
    hidden: bool,
}

impl RockRidge {
    /// Reads the entries of one area; returns where they go on.
    fn area(&mut self, area: &[u8]) -> Result<Option<(u32, u32, u32)>> {
        let mut next = None;
        let mut at = 0;
        while at + 4 <= area.len() && area[at + 2] >= 4 {
            let end = at + usize::from(area[at + 2]);
            let body = area.get(at + 4..end).ok_or_else(damaged)?;
            if &area[at..at + 2] == b"CE" {
                next = Some((le32(body, 0), le32(body, 8), le32(body, 16)));
            } else {
                self.entry(&area[at..at + 2], body)?;
            }
            at = end;
        }
        Ok(next)
    }

    fn entry(&mut self, signature: &[u8], body: &[u8]) -> Result<()> {
        match signature {
            b"NM" => self.name.extend(body.get(1..).unwrap_or(&[])),
            b"PX" => {
                self.attributes = Some((le32(body, 0), le32(body, 16), le32(body, 24)));
            }
            b"TF" => self.times(body),
            b"SL" => self.components(body.get(1..).unwrap_or(&[])),
            b"CL" => self.child = Some(le32(body, 0)),
            b"RE" => self.hidden = true,
            _ => {}
        }
        Ok(())
    }

    /// The modification time, if recorded in the short form.
    fn times(&mut self, body: &[u8]) {
        let Some(&flags) = body.first() else { return };
        if flags & 0x80 == 0 && flags & 0x02 != 0 {
            let at = 1 + 7 * usize::from(flags & 0x01);
            self.time = body.get(at..at + 7).map(time);
        }
    }

    fn components(&mut self, mut d: &[u8]) {
        while d.len() >= 2 {
            let (flags, length) = (d[0], usize::from(d[1]));
            let text = d.get(2..2 + length).unwrap_or(&[]);
            let target = self.link.get_or_insert_with(Vec::new);
            if !self.joined && !target.is_empty() && !target.ends_with(b"/") {
                target.push(b'/');
            }
            match flags & 0x0e {
                2 => target.push(b'.'),
                4 => target.extend(b".."),
                8 => target.push(b'/'),
                _ => target.extend(text),
            }
            self.joined = flags & 1 != 0;
            d = d.get(2 + length..).unwrap_or(&[]);
        }
    }
}

fn name(names: Names, id: &[u8], rock_ridge: Vec<u8>) -> Vec<u8> {
    match names {
        Names::RockRidge if !rock_ridge.is_empty() => rock_ridge,
        Names::Joliet => joliet_name(id),
        _ => iso_name(id),
    }
}

fn meta(rock: &RockRidge, directory: bool, recorded: i64) -> Meta {
    let plain = if directory {
        Meta::DIRECTORY.mode
    } else {
        0o100_644
    };
    let (mode, uid, gid) = rock.attributes.unwrap_or((plain, 0, 0));
    Meta {
        mode,
        uid,
        gid,
        mtime: rock.time.unwrap_or(recorded),
    }
}

struct Import<'a, S: Sectors> {
    source: &'a mut S,
    names: Names,
    seen: HashSet<u32>,
    /// Directories holding nothing but directories that were moved into them.
    vacated: HashSet<u32>,
    entries: usize,
}

impl<S: Sectors> Import<'_, S> {
    fn bytes(&mut self, sector: u32, size: u32) -> Result<Vec<u8>> {
        if size > LARGEST_DIRECTORY {
            return Err(damaged());
        }
        let mut data = vec![0; (size as usize).next_multiple_of(SECTOR)];
        for (n, chunk) in data.chunks_mut(SECTOR).enumerate() {
            let at = sector.checked_add(n as u32).ok_or_else(damaged)?;
            self.source.read(at, chunk)?;
        }
        data.truncate(size as usize);
        Ok(data)
    }

    /// The Rock Ridge entries of a record, following continuation areas.
    fn rock_ridge(&mut self, system_use: &[u8]) -> Result<RockRidge> {
        let mut found = RockRidge::default();
        let mut area = system_use.to_vec();
        // Bounded, so that a loop of continuations ends.
        for _ in 0..64 {
            let next = found.area(&area)?;
            let Some((sector, offset, length)) = next else {
                return Ok(found);
            };
            let data = self.bytes(sector, SECTOR as u32)?;
            let from = offset as usize;
            area = data
                .get(from..from.saturating_add(length as usize))
                .ok_or_else(damaged)?
                .to_vec();
        }
        Err(damaged())
    }

    /// What a record holds; `link` is its target if it is a symbolic link.
    fn content(
        &mut self,
        r: &Record,
        size: u64,
        link: Option<Vec<u8>>,
        depth: usize,
    ) -> Result<Content> {
        Ok(match link {
            Some(target) => Content::Symlink(target),
            None if r.flags & DIRECTORY != 0 => {
                Content::Directory(self.directory(r.sector, r.size, depth + 1)?)
            }
            None => Content::File {
                source: Source::Disc(r.sector),
                size,
            },
        })
    }

    /// The directory moved to `sector`, for the record left in its place.
    fn moved(&mut self, sector: u32, depth: usize) -> Result<Node> {
        // What the directory is, its own first record says.
        let first = self.bytes(sector, SECTOR as u32)?;
        let own = records(&first)?;
        let own = own.first().ok_or_else(damaged)?;
        let rock = self.rock_ridge(own.system_use)?;
        Ok(Node {
            meta: meta(&rock, true, own.time),
            content: Content::Directory(self.directory(sector, own.size, depth + 1)?),
        })
    }

    /// The name and node of one record; `size` covers all its extents. None
    /// for the record of a moved directory, which is reached from where it was.
    fn node(&mut self, r: &Record, size: u64, depth: usize) -> Result<Option<(Vec<u8>, Node)>> {
        let rock = match self.names {
            Names::RockRidge => self.rock_ridge(r.system_use)?,
            _ => RockRidge::default(),
        };
        if rock.hidden {
            return Ok(None);
        }
        if let Some(sector) = rock.child {
            let name = name(self.names, r.id, rock.name);
            return Ok(Some((name, self.moved(sector, depth)?)));
        }
        let meta = meta(&rock, r.flags & DIRECTORY != 0, r.time);
        let name = name(self.names, r.id, rock.name);
        let content = self.content(r, size, rock.link, depth)?;
        Ok(Some((name, Node { meta, content })))
    }

    fn directory(
        &mut self,
        sector: u32,
        size: u32,
        depth: usize,
    ) -> Result<BTreeMap<Vec<u8>, Node>> {
        if depth > MOST_DEPTH || !self.seen.insert(sector) {
            return Err(damaged());
        }
        let data = self.bytes(sector, size)?;
        let (children, moved_in) = self.listing(&data, depth)?;
        if moved_in && children.is_empty() {
            self.vacated.insert(sector);
        }
        Ok(children)
    }

    /// What the records of one directory list, and whether directories were
    /// moved into it.
    fn listing(&mut self, data: &[u8], depth: usize) -> Result<(BTreeMap<Vec<u8>, Node>, bool)> {
        let mut children = BTreeMap::new();
        let mut moved_in = false;
        for (r, total) in files(data)? {
            self.count_entry()?;
            match self.node(&r, total, depth)? {
                Some(_) if self.left_by_relocation(&r, depth) => {}
                Some((name, node)) => {
                    children.insert(name, node);
                }
                None => moved_in = true,
            }
        }
        Ok((children, moved_in))
    }

    /// What relocation made at the top is not part of the files.
    fn left_by_relocation(&self, r: &Record, depth: usize) -> bool {
        depth == 0 && self.vacated.contains(&r.sector)
    }

    /// Bounds what a damaged or hostile disc can make the reader keep.
    fn count_entry(&mut self) -> Result<()> {
        self.entries += 1;
        if self.entries > MOST_ENTRIES {
            return Err(damaged());
        }
        Ok(())
    }
}

fn joliet_name(id: &[u8]) -> Vec<u8> {
    let units = id.as_chunks().0.iter().map(|&c| u16::from_be_bytes(c));
    let name: String = char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    without_version(name.as_bytes())
}

fn iso_name(id: &[u8]) -> Vec<u8> {
    let name = without_version(id);
    name.strip_suffix(b".").map_or(name.clone(), <[u8]>::to_vec)
}

/// Drops the `;1` that follows a file's identifier.
fn without_version(id: &[u8]) -> Vec<u8> {
    let end = id.iter().rposition(|&b| b == b';').unwrap_or(id.len());
    id[..end].to_vec()
}

/// The sector and size of the root a volume descriptor names.
fn root_of(descriptor: &[u8]) -> (u32, u32) {
    (le32(descriptor, 158), le32(descriptor, 166))
}

/// Reads the primary volume descriptor into `d` and returns its sector.
fn primary_descriptor(source: &mut impl Sectors, start: u32, d: &mut [u8]) -> Result<u32> {
    let none = || Error::Input("there is no ISO 9660 file system to keep".into());
    let first = start.checked_add(16).ok_or_else(none)?;
    source.read(first, d)?;
    if d[0] != 1 || &d[1..6] != b"CD001" {
        return Err(none());
    }
    Ok(first)
}

/// Which names to read, and the root they are under.
fn choose(source: &mut impl Sectors, start: u32) -> Result<(Names, (u32, u32))> {
    let mut d = [0; SECTOR];
    let first = primary_descriptor(source, start, &mut d)?;
    let primary = root_of(&d);
    if has_rock_ridge(source, primary.0)? {
        return Ok((Names::RockRidge, primary));
    }
    Ok(match joliet_root(source, first)? {
        Some(root) => (Names::Joliet, root),
        None => (Names::Iso, primary),
    })
}

/// Whether the root, at `sector`, announces System Use entries in its record.
fn has_rock_ridge(source: &mut impl Sectors, sector: u32) -> Result<bool> {
    let mut root = [0; SECTOR];
    source.read(sector, &mut root)?;
    let own = records(&root)?;
    Ok(own.first().is_some_and(|r| r.system_use.starts_with(b"SP")))
}

/// The root of the Joliet tree, among the descriptors after sector `first`.
fn joliet_root(source: &mut impl Sectors, first: u32) -> Result<Option<(u32, u32)>> {
    let mut d = [0; SECTOR];
    for n in 1..32 {
        source.read(first + n, &mut d)?;
        match d[0] {
            255 => break,
            // A supplementary descriptor in UCS-2.
            2 if d[88..90] == *b"%/" => return Ok(Some(root_of(&d))),
            _ => {}
        }
    }
    Ok(None)
}

/// The files of the session that starts at sector `start`.
pub(super) fn read_session(source: &mut impl Sectors, start: u32) -> Result<Node> {
    let (names, (sector, size)) = choose(source, start)?;
    let mut import = Import {
        source,
        names,
        seen: HashSet::new(),
        vacated: HashSet::new(),
        entries: 0,
    };
    let children = import.directory(sector, size, 0)?;
    Ok(Node {
        meta: Meta::DIRECTORY,
        content: Content::Directory(children),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory record with System Use entries.
    fn entry(id: &[u8], sector: u32, flags: u8, system_use: &[u8]) -> Vec<u8> {
        let mut r = vec![0; 33 + id.len() + usize::from(id.len().is_multiple_of(2))];
        r[2..6].copy_from_slice(&sector.to_le_bytes());
        r[10..14].copy_from_slice(&(SECTOR as u32).to_le_bytes());
        (r[25], r[32]) = (flags, id.len() as u8);
        r[33..33 + id.len()].copy_from_slice(id);
        r.extend(system_use);
        r[0] = r.len() as u8;
        r
    }

    fn su(signature: &[u8; 2], body: &[u8]) -> Vec<u8> {
        let length = body.len() as u8 + 4;
        [signature.as_slice(), &[length, 1], body].concat()
    }

    fn name_of(name: &str) -> Vec<u8> {
        su(b"NM", &[&[0], name.as_bytes()].concat())
    }

    #[test]
    fn a_relocated_directory_is_back_where_it_was() {
        let both = |v: u32| [v.to_le_bytes(), v.to_be_bytes()].concat();
        let mode = su(
            b"PX",
            &[both(0o040_700), both(2), both(5), both(6)].concat(),
        );
        let mut disc = vec![0; 4 * SECTOR];
        // Sector 1: the root. "deep" only points at where it was moved.
        let root = [
            entry(
                b"DEEP",
                9,
                0,
                &[name_of("deep"), su(b"CL", &both(3))].concat(),
            ),
            entry(b"RR_MOVED", 2, DIRECTORY, &name_of("rr_moved")),
        ];
        // Sector 2: where it was moved to, hidden.
        let moved = entry(b"DEEP", 3, DIRECTORY, &su(b"RE", &[]));
        // Sector 3: the directory itself.
        let inside = [
            entry(&[0], 3, DIRECTORY, &mode),
            entry(&[1], 2, DIRECTORY, &[]),
            entry(b"A.;1", 7, 0, &name_of("a")),
        ];
        for (sector, records) in [(1, root.concat()), (2, moved), (3, inside.concat())] {
            disc[sector * SECTOR..][..records.len()].copy_from_slice(&records);
        }
        let mut import = Import {
            source: &mut std::io::Cursor::new(disc),
            names: Names::RockRidge,
            seen: HashSet::new(),
            vacated: HashSet::new(),
            entries: 0,
        };
        let root = import.directory(1, SECTOR as u32, 0).unwrap();
        let children = |node: &Node| match &node.content {
            Content::Directory(c) => c.keys().cloned().collect::<Vec<_>>(),
            _ => panic!("not a directory"),
        };
        let deep = &root[b"deep".as_slice()];
        assert_eq!(children(deep), [b"a"]);
        assert_eq!((deep.meta.mode, deep.meta.uid), (0o040_700, 5));
        assert!(!root.contains_key(b"rr_moved".as_slice()));
    }

    #[test]
    fn the_extents_of_a_file_are_joined() {
        let record = |sector: u32, size: u32, flags: u8| {
            let mut r = vec![0; 34];
            r[0] = 34;
            r[2..6].copy_from_slice(&sector.to_le_bytes());
            r[10..14].copy_from_slice(&size.to_le_bytes());
            (r[25], r[32], r[33]) = (flags, 1, b'a');
            r
        };
        let next_to = [record(5, 4096, MULTI_EXTENT), record(7, 9, 0)].concat();
        let joined = files(&next_to).unwrap();
        assert_eq!(
            (joined[0].0.sector, joined[0].1, joined.len()),
            (5, 4105, 1)
        );
        let apart = [record(5, 4096, MULTI_EXTENT), record(20, 9, 0)].concat();
        assert!(files(&apart).is_err());
    }

    #[test]
    fn times_read_back() {
        for seconds in [0, 951_782_400, 1_735_689_599, 1_766_448_000] {
            let (year, month, day, hour, minute, second) = crate::image::civil(seconds);
            let t = [(year - 1900) as u8, month, day, hour, minute, second, 0];
            assert_eq!(time(&t), seconds);
        }
        // One hour east of Greenwich.
        assert_eq!(time(&[70, 1, 1, 1, 0, 0, 4]), 0);
    }

    fn import(disc: Vec<u8>, names: Names) -> Import<'static, std::io::Cursor<Vec<u8>>> {
        Import {
            source: Box::leak(Box::new(std::io::Cursor::new(disc))),
            names,
            seen: HashSet::new(),
            vacated: HashSet::new(),
            entries: 0,
        }
    }

    /// A disc with one directory per sector, from sector 1 on.
    fn disc(directories: &[Vec<u8>]) -> Vec<u8> {
        let mut disc = vec![0; (directories.len() + 1) * SECTOR];
        for (n, records) in directories.iter().enumerate() {
            disc[(n + 1) * SECTOR..][..records.len()].copy_from_slice(records);
        }
        disc
    }

    #[test]
    fn only_the_short_modification_time_is_read() {
        let stamp = |day| [70, 1, day, 0, 0, 0, 0];
        // Creation, then modification: the second stamp is the one wanted.
        for (flags, expected) in [(0x02, Some(0)), (0x03, Some(86_400))] {
            let mut rock = RockRidge::default();
            rock.times(&[&[flags][..], &stamp(1), &stamp(2)].concat());
            assert_eq!(rock.time, expected, "{flags:#x}");
        }
        for flags in [0x01, 0x82] {
            let mut rock = RockRidge::default();
            rock.times(&[&[flags][..], &stamp(1), &stamp(2)].concat());
            assert_eq!(rock.time, None, "{flags:#x}");
        }
    }

    #[test]
    fn link_components_are_joined_as_stored() {
        let target = |components: &[u8]| {
            let mut rock = RockRidge::default();
            rock.components(components);
            rock.link.unwrap()
        };
        // A component split in two, then the parent, which has no text.
        let split = [1, 1, b'a', 0, 1, b'b', 4, 0];
        assert_eq!(target(&split), b"ab/..");
    }

    #[test]
    fn without_rock_ridge_the_modes_are_the_plain_ones() {
        let records = [entry(b"D", 2, DIRECTORY, &[]), entry(b"F.TXT;1", 7, 0, &[])];
        let empty = entry(&[0], 2, DIRECTORY, &[]);
        let mut import = import(disc(&[records.concat(), empty]), Names::Iso);
        let root = import.directory(1, SECTOR as u32, 0).unwrap();
        // An empty directory stays, and the version number goes.
        let modes: Vec<_> = root
            .iter()
            .map(|(name, n)| (name.as_slice(), n.meta.mode, n.meta.uid, n.meta.gid))
            .collect();
        assert_eq!(
            modes,
            [
                (&b"D"[..], Meta::DIRECTORY.mode, 0, 0),
                (&b"F.TXT"[..], 0o100_644, 0, 0),
            ]
        );
    }

    #[test]
    fn a_moved_directory_without_attributes_is_a_directory() {
        let inside = entry(&[0], 1, DIRECTORY, &[]);
        let mut import = import(disc(&[inside]), Names::RockRidge);
        assert_eq!(import.moved(1, 0).unwrap().meta.mode, Meta::DIRECTORY.mode);
    }

    #[test]
    fn a_tree_that_loops_or_goes_too_deep_is_refused() {
        let looped = entry(b"D", 1, DIRECTORY, &[]);
        let mut import_loop = import(disc(&[looped]), Names::Iso);
        assert!(import_loop.directory(1, SECTOR as u32, 0).is_err());

        // Sector n holds a directory in sector n + 1; the last holds nothing.
        let chain = |length: u32| {
            let mut all: Vec<_> = (1..length)
                .map(|n| entry(b"D", n + 1, DIRECTORY, &[]))
                .collect();
            all.push(Vec::new());
            import(disc(&all), Names::Iso).directory(1, SECTOR as u32, 0)
        };
        assert!(chain(MOST_DEPTH as u32 + 1).is_ok());
        assert!(chain(MOST_DEPTH as u32 + 2).is_err());
    }

    #[test]
    fn a_tree_with_too_many_entries_is_refused() {
        let mut import = import(Vec::new(), Names::Iso);
        for _ in 0..MOST_ENTRIES {
            import.count_entry().unwrap();
        }
        assert!(import.count_entry().is_err());
    }
}
