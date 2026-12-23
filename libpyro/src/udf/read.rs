//! Reading a volume: the files and where their sectors are.

use std::io::{self, Read, Seek, SeekFrom, Write};

use super::partition::{self, MapKind, Partition};
use crate::{Error, Result, SECTOR};

/// Something read by the 2048-byte sector: an image file or a disc.
pub trait Sectors {
    fn read(&mut self, sector: u32, buf: &mut [u8]) -> Result<()>;
    /// Sectors in all.
    fn count(&mut self) -> Result<u32>;
}

impl<R: Read + Seek> Sectors for R {
    fn read(&mut self, sector: u32, buf: &mut [u8]) -> Result<()> {
        self.seek(SeekFrom::Start(u64::from(sector) * SECTOR as u64))?;
        self.read_exact(buf)?;
        Ok(())
    }

    fn count(&mut self) -> Result<u32> {
        let bytes = self.seek(SeekFrom::End(0))?;
        Ok(u32::try_from(bytes / SECTOR as u64).unwrap_or(u32::MAX))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Directory,
    File,
    Link,
}

/// Descriptor tags.
const ANCHOR: u16 = 2;
const PARTITION: u16 = 5;
const LOGICAL_VOLUME: u16 = 6;
const TERMINATOR: u16 = 8;
const FILE_SET: u16 = 256;
const IDENTIFIER: u16 = 257;
const EXTENT_LIST: u16 = 258;
const FILE_ENTRY: u16 = 261;
const EXTENDED_FILE_ENTRY: u16 = 266;

/// The sector, from the start of the session, where the anchor is.
const ANCHOR_AT: u32 = 256;
/// The file types of a metadata file and its mirror.
const METADATA_FILES: [u8; 2] = [250, 251];
/// The file type of a virtual allocation table, from UDF 2.00.
const VIRTUAL_TABLE: u8 = 248;
/// Sectors at the end of the disc searched for it.
const TABLE_SEARCH: usize = 512;
/// Longest directory or symbolic link read into memory.
const MOST_METADATA: u64 = 64 << 20;

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    /// Marked as not to be shown; Linux leaves such entries out.
    pub hidden: bool,
    /// Unix permission bits.
    pub mode: u32,
    /// Modification time, in seconds since 1970.
    pub modified: i64,
    /// Its file entry.
    at: Address,
}

/// A block of one of the volume's partitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Address {
    pub partition: u16,
    pub block: u32,
}

/// A run of a file's content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    /// First sector, or none where nothing is recorded and zeros are read.
    pub sector: Option<u32>,
    pub bytes: u32,
}

/// What a file entry says about a file's content.
struct File {
    kind: Kind,
    size: u64,
    mode: u32,
    modified: i64,
    content: Content,
}

enum Content {
    /// Kept in the file entry itself.
    Embedded(Vec<u8>),
    Extents(Vec<Extent>),
}

pub(super) fn u16_at(d: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(std::array::from_fn(|i| *d.get(at + i).unwrap_or(&0)))
}

pub(super) fn u32_at(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(std::array::from_fn(|i| *d.get(at + i).unwrap_or(&0)))
}

fn u64_at(d: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(std::array::from_fn(|i| *d.get(at + i).unwrap_or(&0)))
}

pub(super) fn damaged(what: &str) -> Error {
    Error::Input(format!("the UDF volume is damaged: {what}"))
}

/// An OSTA compressed Unicode string: one byte per character, or UTF-16.
fn text(d: &[u8]) -> String {
    match d.split_first() {
        Some((8, chars)) => chars.iter().map(|&b| char::from(b)).collect(),
        Some((16, chars)) => {
            let units = chars.as_chunks().0.iter().map(|&c| u16::from_be_bytes(c));
            char::decode_utf16(units)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        }
        _ => String::new(),
    }
}

/// A fixed field whose last byte says how much of it is used.
fn dstring(field: &[u8]) -> String {
    let used = field.last().map_or(0, |&n| usize::from(n));
    text(field.get(..used).unwrap_or(&[]))
}

/// Joins the path components a symbolic link is stored as.
fn link_target(mut d: &[u8]) -> String {
    let mut parts = Vec::new();
    let mut root = "";
    while d.len() >= 4 {
        let (kind, length) = (d[0], usize::from(d[1]));
        match kind {
            1 | 2 => root = "/",
            3 => parts.push("..".to_string()),
            4 => parts.push(".".to_string()),
            _ => parts.push(text(d.get(4..4 + length).unwrap_or(&[]))),
        }
        d = d.get(4 + length..).unwrap_or(&[]);
    }
    format!("{root}{}", parts.join("/"))
}

/// What the volume descriptors say.
#[derive(Default)]
struct Descriptors {
    /// First sector of each partition, by its number.
    partitions: Vec<(u16, u32)>,
    /// The logical volume descriptor.
    logical: Option<Vec<u8>>,
}

pub struct Volume<S: Sectors> {
    source: S,
    /// In the order addresses refer to them.
    partitions: Vec<Partition>,
    name: String,
    /// The root directory's file entry.
    root: Address,
}

impl<S: Sectors> Volume<S> {
    /// Finds the volume of the session starting at sector `start`.
    pub fn open(mut source: S, start: u32) -> Result<Volume<S>> {
        let found = descriptors(&mut source, start)?;
        let Some(logical) = found.logical else {
            return Err(damaged("a volume descriptor is missing"));
        };
        if u32_at(&logical, 212) != SECTOR as u32 {
            return Err(Error::Unsupported("blocks that are not 2048 bytes".into()));
        }
        let mut volume = Volume {
            source,
            partitions: Vec::new(),
            name: dstring(logical.get(84..212).unwrap_or(&[])),
            root: Address::default(),
        };
        volume.map_partitions(&partition::maps(&logical)?, &found.partitions)?;
        // The logical volume points at the file set, which points at the root.
        let set = volume.descriptor(address(&logical, 252), &[FILE_SET])?;
        volume.root = address(&set, 404);
        Ok(volume)
    }

    fn map_partitions(&mut self, maps: &[partition::Map], starts: &[(u16, u32)]) -> Result<()> {
        for map in maps {
            let found = starts.iter().find(|s| s.0 == map.number);
            let start = found
                .ok_or_else(|| damaged("a partition descriptor is missing"))?
                .1;
            let partition = self.partition(&map.kind, start)?;
            self.partitions.push(partition);
        }
        self.load_from_partitions(maps)
    }

    fn load_from_partitions(&mut self, maps: &[partition::Map]) -> Result<()> {
        // Virtual tables and metadata files are files of the partition they
        // lie in, so the others come first.
        for (n, map) in maps.iter().enumerate() {
            match map.kind {
                MapKind::Virtual => self.load_table(n, maps)?,
                MapKind::Metadata { entries } => self.load_metadata(n, maps, entries)?,
                MapKind::Physical | MapKind::Sparable { .. } => {}
            }
        }
        Ok(())
    }

    fn partition(&mut self, kind: &MapKind, start: u32) -> Result<Partition> {
        Ok(match kind {
            MapKind::Physical => Partition::Physical { start },
            MapKind::Virtual => Partition::Virtual {
                start,
                table: Vec::new(),
            },
            MapKind::Sparable {
                packet,
                size,
                tables,
            } => Partition::Sparable {
                start,
                packet: *packet,
                moved: partition::sparing_table(&mut self.source, *size, tables)?,
            },
            MapKind::Metadata { .. } => Partition::Metadata {
                extents: Vec::new(),
            },
        })
    }

    /// Finds the virtual allocation table of map `n`: the last file entry that
    /// was recorded.
    fn load_table(&mut self, n: usize, maps: &[partition::Map]) -> Result<()> {
        let physical = maps
            .iter()
            .position(|m| m.kind == MapKind::Physical && m.number == maps[n].number)
            .ok_or_else(|| damaged("a virtual partition without its physical one"))?;
        let Partition::Physical { start } = self.partitions[physical] else {
            return Err(damaged("a partition map"));
        };
        let found = self.find_table(physical as u16, start)?;
        if let Partition::Virtual { table, .. } = &mut self.partitions[n] {
            *table = found;
        }
        Ok(())
    }

    /// Reads where the metadata partition of map `n` is, from the file's
    /// entry or, if that cannot be read, from its mirror's.
    fn load_metadata(&mut self, n: usize, maps: &[partition::Map], at: [u32; 2]) -> Result<()> {
        let under = maps
            .iter()
            .position(|m| {
                matches!(m.kind, MapKind::Physical | MapKind::Sparable { .. })
                    && m.number == maps[n].number
            })
            .ok_or_else(|| damaged("a metadata partition without its physical one"))?;
        let found = at
            .into_iter()
            .find_map(|block| {
                let entry = Address {
                    partition: under as u16,
                    block,
                };
                self.metadata_file(entry).ok()
            })
            .ok_or_else(|| damaged("the metadata file cannot be read"))?;
        if let Partition::Metadata { extents } = &mut self.partitions[n] {
            *extents = found;
        }
        Ok(())
    }

    fn metadata_file(&mut self, at: Address) -> Result<Vec<Extent>> {
        let entry = self.descriptor(at, &[FILE_ENTRY, EXTENDED_FILE_ENTRY])?;
        match self.file(at)?.content {
            Content::Extents(extents) if METADATA_FILES.contains(&entry[27]) => Ok(extents),
            _ => Err(damaged("not a metadata file")),
        }
    }

    /// The table among the last file entries of the physical partition that
    /// starts at sector `start`.
    fn find_table(&mut self, partition: u16, start: u32) -> Result<Vec<u32>> {
        let end = self.source.count()?;
        let mut sector = [0; SECTOR];
        for at in (start..end).rev().take(TABLE_SEARCH) {
            // What follows the last written sector may not be readable.
            let entry = self.source.read(at, &mut sector).is_ok()
                && matches!(
                    crate::udf::tag::check(&sector),
                    Some(FILE_ENTRY | EXTENDED_FILE_ENTRY)
                );
            if !entry {
                continue;
            }
            let here = Address {
                partition,
                block: at - start,
            };
            if let Some(found) = self.virtual_table(here, sector[27])? {
                return Ok(found);
            }
        }
        Err(damaged("the virtual allocation table was not found"))
    }

    /// The table in the file at `at`, if that file is one.
    fn virtual_table(&mut self, at: Address, file_type: u8) -> Result<Option<Vec<u32>>> {
        if !matches!(file_type, 0 | VIRTUAL_TABLE) {
            return Ok(None);
        }
        let mut data = Vec::new();
        self.copy_content(at, &mut data)?;
        Ok(table_entries(file_type, &data))
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn root(&mut self) -> Result<Entry> {
        self.entry(String::new(), self.root)
    }

    pub fn list(&mut self, directory: &Entry) -> Result<Vec<Entry>> {
        if directory.kind != Kind::Directory {
            return Err(Error::Input(format!("{}: not a directory", directory.name)));
        }
        let data = self.read_metadata(directory)?;
        let mut entries = Vec::new();
        let mut at = 0;
        while at + 38 <= data.len() {
            let record = &data[at..];
            if crate::udf::tag::check(record) != Some(IDENTIFIER) {
                return Err(damaged("a directory entry"));
            }
            let characteristics = record[18];
            let name_at = 38 + usize::from(u16_at(record, 36));
            let name_len = usize::from(record[19]);
            let name = record
                .get(name_at..name_at + name_len)
                .ok_or_else(|| damaged("a name"))?;
            // Deleted entries and the link to the parent are not files.
            if characteristics & 0x0c == 0 {
                let mut entry = self.entry(text(name), address(record, 24))?;
                entry.hidden = characteristics & 0x01 != 0;
                entries.push(entry);
            }
            at += (name_at + name_len).next_multiple_of(4);
        }
        Ok(entries)
    }

    pub fn extents(&mut self, entry: &Entry) -> Result<Vec<Extent>> {
        match self.file(entry.at)?.content {
            Content::Extents(extents) => Ok(extents),
            Content::Embedded(_) => Ok(Vec::new()),
        }
    }

    /// Writes the content of a file or directory to `out`; for a symbolic
    /// link, its target.
    pub fn copy(&mut self, entry: &Entry, out: &mut dyn Write) -> Result<()> {
        if entry.kind != Kind::Link {
            return self.copy_content(entry.at, out);
        }
        let target = self.link(entry.at)?;
        Ok(out.write_all(target.as_bytes())?)
    }

    fn link(&mut self, at: Address) -> Result<String> {
        let mut components = Vec::new();
        self.copy_content(at, &mut components)?;
        Ok(link_target(&components))
    }

    fn copy_content(&mut self, at: Address, out: &mut dyn Write) -> Result<()> {
        let file = self.file(at)?;
        let extents = match file.content {
            Content::Embedded(data) => return Ok(out.write_all(&data)?),
            Content::Extents(extents) => extents,
        };
        let mut left = file.size;
        for extent in extents {
            let bytes = u64::from(extent.bytes).min(left);
            self.copy_extent(extent.sector, bytes, out)?;
            left -= bytes;
        }
        if left > 0 {
            return Err(damaged("a file is longer than its extents"));
        }
        Ok(())
    }

    fn copy_extent(&mut self, sector: Option<u32>, bytes: u64, out: &mut dyn Write) -> Result<()> {
        let Some(first) = sector else {
            io::copy(&mut io::repeat(0).take(bytes), out)?;
            return Ok(());
        };
        crate::image::copy_run(&mut self.source, first, bytes, out)
    }

    fn read_metadata(&mut self, entry: &Entry) -> Result<Vec<u8>> {
        if entry.size > MOST_METADATA {
            return Err(damaged("a directory is too large"));
        }
        let mut data = Vec::new();
        self.copy(entry, &mut data)?;
        Ok(data)
    }

    fn sector(&self, at: Address) -> Result<u32> {
        self.partitions
            .get(usize::from(at.partition))
            .and_then(|p| p.sector(at.block))
            .ok_or_else(|| damaged("a block number"))
    }

    /// The intact descriptor in a block of a partition.
    fn descriptor(&mut self, at: Address, wanted: &[u16]) -> Result<[u8; SECTOR]> {
        let mut data = [0; SECTOR];
        let sector = self.sector(at)?;
        self.source.read(sector, &mut data)?;
        match crate::udf::tag::check(&data) {
            Some(id) if wanted.contains(&id) => Ok(data),
            _ => Err(damaged(&format!("sector {sector}"))),
        }
    }

    fn entry(&mut self, name: String, at: Address) -> Result<Entry> {
        let file = self.file(at)?;
        let size = match file.kind {
            Kind::Link => self.link(at)?.len() as u64,
            _ => file.size,
        };
        Ok(Entry {
            name,
            kind: file.kind,
            size,
            hidden: false,
            mode: file.mode,
            modified: file.modified,
            at,
        })
    }

    /// Reads a file entry and the list of its extents.
    fn file(&mut self, at: Address) -> Result<File> {
        let d = self.descriptor(at, &[FILE_ENTRY, EXTENDED_FILE_ENTRY])?;
        // Where the lengths of the two variable parts are, and where they start.
        let (lengths, header, modified) = if u16_at(&d, 0) == FILE_ENTRY {
            (168, 176, 84)
        } else {
            (208, 216, 92)
        };
        let from = header + u32_at(&d, lengths) as usize;
        let descriptors = d
            .get(from..from + u32_at(&d, lengths + 4) as usize)
            .ok_or_else(|| damaged("a file entry"))?;
        let form = u16_at(&d, 34) & 7;
        let content = if form == 3 {
            Content::Embedded(descriptors.to_vec())
        } else {
            Content::Extents(self.extent_list(descriptors, form, at.partition)?)
        };
        Ok(File {
            kind: kind_of(d[27]),
            size: u64_at(&d, 56),
            mode: unix_mode(u32_at(&d, 44)),
            modified: timestamp(&d[modified..modified + 12]),
            content,
        })
    }

    /// Follows the allocation descriptors, into further blocks where one says
    /// so. Short ones are about `partition`, the file entry's own.
    fn extent_list(&mut self, first: &[u8], form: u16, partition: u16) -> Result<Vec<Extent>> {
        let width = descriptor_length(form)?;
        let mut extents = Vec::new();
        let mut list = first.to_vec();
        let mut partition = partition;
        // Bounded, so that a loop on a damaged disc ends.
        for _ in 0..10_000 {
            let (found, next) = allocations(&list, width);
            for a in found {
                let at = Address {
                    partition: a.partition.unwrap_or(partition),
                    block: a.block,
                };
                if a.recorded {
                    self.recorded_runs(at, a.bytes, &mut extents)?;
                } else {
                    extents.push(Extent {
                        sector: None,
                        bytes: a.bytes,
                    });
                }
            }
            let Some(next) = next else {
                return Ok(extents);
            };
            let at = Address {
                partition: next.partition.unwrap_or(partition),
                block: next.block,
            };
            partition = at.partition;
            let d = self.descriptor(at, &[EXTENT_LIST])?;
            let length = u32_at(&d, 20) as usize;
            list = d
                .get(24..24 + length)
                .ok_or_else(|| damaged("an extent list"))?
                .to_vec();
        }
        Err(damaged("an endless extent list"))
    }

    /// The runs of sectors that hold `bytes` from block `at` on.
    fn recorded_runs(&self, at: Address, bytes: u32, extents: &mut Vec<Extent>) -> Result<()> {
        let from = extents.len();
        for n in 0..bytes.div_ceil(SECTOR as u32) {
            let block = at.block.checked_add(n);
            let block = block.ok_or_else(|| damaged("a block number"))?;
            let sector = self.sector(Address { block, ..at })?;
            let size = (bytes - n * SECTOR as u32).min(SECTOR as u32);
            match extents[from..].last_mut() {
                Some(last) if follows(last, sector) => last.bytes += size,
                _ => extents.push(Extent {
                    sector: Some(sector),
                    bytes: size,
                }),
            }
        }
        Ok(())
    }
}

/// Whether `sector` is the one after a run of whole sectors.
fn follows(run: &Extent, sector: u32) -> bool {
    run.sector
        .and_then(|first| first.checked_add(run.bytes / SECTOR as u32))
        == Some(sector)
}

/// One allocation descriptor.
#[derive(Debug, PartialEq)]
struct Allocation {
    /// Partition block.
    block: u32,
    /// The partition, which only the long form names.
    partition: Option<u16>,
    bytes: u32,
    /// Whether the data was written; if not it reads as zeros.
    recorded: bool,
}

/// The kind of file the type byte of an ICB tag stands for.
fn kind_of(file_type: u8) -> Kind {
    match file_type {
        4 => Kind::Directory,
        12 => Kind::Link,
        _ => Kind::File,
    }
}

/// Seconds since 1970 of a date and time of day, UTC.
pub(crate) fn unix_time(date: (i64, i64, i64), of_day: (i64, i64, i64)) -> i64 {
    let (mut year, month, day) = (date.0, date.1.max(1), date.2);
    // Count years from March, so that the leap day comes last.
    if month <= 2 {
        year -= 1;
    }
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    days * 86_400 + of_day.0 * 3600 + of_day.1 * 60 + of_day.2
}

/// A UDF time stamp, which may say its offset from UTC in minutes.
fn timestamp(t: &[u8]) -> i64 {
    let kind = u16_at(t, 0);
    // Twelve bits, signed; -2047 says the zone is not known.
    let zone = i64::from(((kind << 4) as i16) >> 4);
    let offset = if kind >> 12 == 1 && zone != -2047 {
        zone * 60
    } else {
        0
    };
    let field = |i: usize| i64::from(*t.get(i).unwrap_or(&0));
    let date = (i64::from(u16_at(t, 2)), field(4), field(5));
    unix_time(date, (field(6), field(7), field(8))) - offset
}

/// The long form of an address: the block, then the partition.
fn address(d: &[u8], at: usize) -> Address {
    Address {
        partition: u16_at(d, at + 4),
        block: u32_at(d, at),
    }
}

/// The entries of a virtual allocation table: after a header from UDF 2.00,
/// before a trailer in UDF 1.50.
fn table_entries(file_type: u8, data: &[u8]) -> Option<Vec<u32>> {
    let entries = if file_type == VIRTUAL_TABLE {
        data.get(usize::from(u16_at(data, 0))..)?
    } else {
        let end = data.len().checked_sub(36)?;
        let trailer = data.get(end + 1..end + 23)?;
        data.get(..end)
            .filter(|_| trailer == b"*UDF Virtual Alloc Tbl")?
    };
    Some(
        entries
            .as_chunks()
            .0
            .iter()
            .map(|&e| u32::from_le_bytes(e))
            .collect(),
    )
}

/// Unix permission bits of the UDF ones, which give each of others, group and
/// owner five bits.
fn unix_mode(permissions: u32) -> u32 {
    let of = |shift: u32| (permissions >> shift) & 7;
    of(10) << 6 | of(5) << 3 | of(0)
}

/// The bytes of one allocation descriptor, short or long.
fn descriptor_length(form: u16) -> Result<usize> {
    match form {
        0 => Ok(8),
        1 => Ok(16),
        _ => Err(damaged("an unknown allocation form")),
    }
}

/// The descriptors of one list, and where the list goes on.
fn allocations(list: &[u8], width: usize) -> (Vec<Allocation>, Option<Allocation>) {
    let mut found = Vec::new();
    for ad in list.chunks_exact(width) {
        let length = u32_at(ad, 0);
        let bytes = length & 0x3fff_ffff;
        if bytes == 0 {
            break;
        }
        let kind = length >> 30;
        let allocation = Allocation {
            block: u32_at(ad, 4),
            partition: (width == 16).then(|| u16_at(ad, 8)),
            bytes,
            recorded: kind == 0,
        };
        if kind == 3 {
            return (found, Some(allocation));
        }
        found.push(allocation);
    }
    (found, None)
}

fn no_volume() -> Error {
    Error::Input("no UDF volume was found".into())
}

/// The length and first sector of the volume descriptor sequence.
fn anchor(source: &mut impl Sectors, start: u32) -> Result<(u32, u32)> {
    let mut d = [0; SECTOR];
    let at = start.checked_add(ANCHOR_AT).ok_or_else(no_volume)?;
    if at >= source.count()? {
        return Err(no_volume());
    }
    source.read(at, &mut d)?;
    if crate::udf::tag::check(&d) != Some(ANCHOR) {
        return Err(no_volume());
    }
    Ok((u32_at(&d, 16), u32_at(&d, 20)))
}

/// Reads the anchor and the volume descriptor sequence it points at.
fn descriptors(source: &mut impl Sectors, start: u32) -> Result<Descriptors> {
    let (length, first) = anchor(source, start)?;
    let mut d = [0; SECTOR];
    let mut found = Descriptors::default();
    for n in 0..(length / SECTOR as u32).min(64) {
        source.read(first.checked_add(n).ok_or_else(no_volume)?, &mut d)?;
        match crate::udf::tag::check(&d) {
            Some(PARTITION) => found.partitions.push((u16_at(&d, 22), u32_at(&d, 188))),
            Some(LOGICAL_VOLUME) => found.logical = Some(d.to_vec()),
            Some(TERMINATOR) => break,
            _ => {}
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{IsoBuilder, Options};
    use std::io::{Cursor, Read};

    #[test]
    fn an_extent_list_ends_at_an_empty_entry_or_goes_on_elsewhere() {
        let ad = |length: u32, block: u32| [length.to_le_bytes(), block.to_le_bytes()].concat();
        let written = |block, bytes, recorded| Allocation {
            partition: None,
            block,
            bytes,
            recorded,
        };
        let ends = [ad(10, 1), ad(1 << 30 | 20, 2), ad(0, 0), ad(30, 3)].concat();
        let both = vec![written(1, 10, true), written(2, 20, false)];
        assert_eq!(allocations(&ends, 8), (both, None));
        let goes_on = [ad(10, 1), ad(3 << 30 | 2048, 9), ad(30, 3)].concat();
        let (found, next) = allocations(&goes_on, 8);
        assert_eq!(found, vec![written(1, 10, true)]);
        assert_eq!(next.map(|n| n.block), Some(9));
    }

    #[test]
    fn a_long_extent_list_is_followed_into_its_next_block() {
        let ad = |length: u32, block: u32| [length.to_le_bytes(), block.to_le_bytes()].concat();
        let mut more = vec![0; SECTOR];
        more[20..24].copy_from_slice(&16u32.to_le_bytes());
        more[24..32].copy_from_slice(&ad(7, 4));
        // Allocated but never written.
        more[32..40].copy_from_slice(&ad(1 << 30 | 9, 5));
        crate::udf::tag::seal(&mut more[..40], EXTENT_LIST, 1);
        let mut disc = vec![0; SECTOR];
        disc.extend(more);
        let mut source = Cursor::new(disc);
        let mut volume = Volume {
            source: &mut source,
            partitions: vec![Partition::Physical { start: 0 }],
            name: String::new(),
            root: Address::default(),
        };
        let first = [ad(2048, 3), ad(3 << 30 | 2048, 1)].concat();
        let extents = volume.extent_list(&first, 0, 0).unwrap();
        let found: Vec<(Option<u32>, u32)> = extents.iter().map(|e| (e.sector, e.bytes)).collect();
        assert_eq!(found, [(Some(3), 2048), (Some(4), 7), (None, 9)]);
        assert!(volume.extent_list(&first, 2, 0).is_err());
        let endless = ad(3 << 30 | 2048, 0);
        assert!(volume.extent_list(&endless, 0, 0).is_err());
    }

    #[test]
    fn times_and_permissions_of_udf_are_read() {
        let mut t = [0u8; 12];
        t[..2].copy_from_slice(&(1u16 << 12 | 120).to_le_bytes());
        t[2..4].copy_from_slice(&1970u16.to_le_bytes());
        (t[4], t[5], t[6]) = (1, 1, 2);
        assert_eq!(timestamp(&t), 0);
        // West of Greenwich, and a zone that is not known.
        t[..2].copy_from_slice(&(1u16 << 12 | (-60i16 as u16 & 0xfff)).to_le_bytes());
        assert_eq!(timestamp(&t), 3 * 3600);
        t[..2].copy_from_slice(&(1u16 << 12 | (-2047i16 as u16 & 0xfff)).to_le_bytes());
        assert_eq!(timestamp(&t), 2 * 3600);
        assert_eq!(unix_mode(0b00111_00101_00001), 0o751);
    }

    #[test]
    fn hidden_entries_are_marked() {
        let dir = std::env::temp_dir().join(format!("pyro-udf-hidden-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["plain", "secret"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let mut builder = IsoBuilder::new();
        builder.add(&dir, "/").unwrap();
        let options = Options {
            udf: Some(crate::udf::Revision::V102),
            joliet: false,
            rock_ridge: false,
            ..Options::default()
        };
        let mut image = Vec::new();
        builder
            .build(&options)
            .unwrap()
            .read_to_end(&mut image)
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        // Set the hidden bit of one directory entry and seal it again.
        let at = image.windows(7).position(|w| w == b"\x08secret").unwrap() - 38;
        let block = u32::from_le_bytes(image[at + 12..at + 16].try_into().unwrap());
        image[at + 18] |= 1;
        let length = (38 + 7usize).next_multiple_of(4);
        crate::udf::tag::seal(&mut image[at..at + length], IDENTIFIER, block);

        let mut volume = Volume::open(Cursor::new(image), 0).unwrap();
        let root = volume.root().unwrap();
        let entries = volume.list(&root).unwrap();
        let hidden: Vec<(&str, bool)> = entries.iter().map(|e| (&*e.name, e.hidden)).collect();
        assert_eq!(hidden, [("plain", false), ("secret", true)]);
        let extents = volume.extents(&entries[0]).unwrap();
        assert_eq!(extents.len(), 1);
        assert_eq!(extents[0].bytes, 5);
        assert!(extents[0].sector.is_some());
    }

    /// A UDF image of one small file, built by pyro.
    fn small_image() -> Vec<u8> {
        let name = format!(
            "pyro-udf-maps-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        );
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("file"), "content").unwrap();
        let mut builder = IsoBuilder::new();
        builder.add(&dir, "/").unwrap();
        let options = Options {
            udf: Some(crate::udf::Revision::V102),
            joliet: false,
            rock_ridge: false,
            ..Options::default()
        };
        let mut image = Vec::new();
        let mut built = builder.build(&options).unwrap();
        built.read_to_end(&mut image).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        image
    }

    fn sector_of(image: &[u8], n: usize) -> &[u8] {
        &image[n * SECTOR..][..SECTOR]
    }

    /// Gives the logical volume descriptor of a pyro image a second partition
    /// map, or replaces the first, with one of type 2.
    fn set_map(image: &mut [u8], identifier: &str, fill: impl Fn(&mut [u8]), first: bool) {
        let at = (32..48)
            .find(|&n| crate::udf::tag::check(sector_of(image, n)) == Some(LOGICAL_VOLUME))
            .unwrap();
        let d = &mut image[at * SECTOR..][..SECTOR];
        let mut map = [0; 64];
        (map[0], map[1], map[36]) = (2, 64, 1);
        map[5..5 + identifier.len()].copy_from_slice(identifier.as_bytes());
        fill(&mut map);
        let from = if first { 440 } else { 446 };
        d[from..from + 64].copy_from_slice(&map);
        let (table, maps) = (from as u32 - 440 + 64, if first { 1u32 } else { 2 });
        if !first {
            // The file set is reached through the second map.
            d[256] = 1;
        }
        d[264..268].copy_from_slice(&table.to_le_bytes());
        d[268..272].copy_from_slice(&maps.to_le_bytes());
        crate::udf::tag::seal(&mut d[..440 + table as usize], LOGICAL_VOLUME, at as u32);
    }

    fn read_file(image: Vec<u8>) -> String {
        let mut volume = Volume::open(Cursor::new(image), 0).unwrap();
        let root = volume.root().unwrap();
        let entries = volume.list(&root).unwrap();
        let mut content = Vec::new();
        volume.copy(&entries[0], &mut content).unwrap();
        String::from_utf8(content).unwrap()
    }

    #[test]
    fn a_sparable_partition_is_read_through_its_table() {
        let mut image = small_image();
        const PACKET: usize = 16;
        const START: usize = 257;
        // Move the packet holding the root and the file's entries to the end.
        image.resize(image.len().max((START + PACKET) * SECTOR), 0);
        let table_at = image.len() / SECTOR;
        let moved_to = table_at + 1;
        let packet = START * SECTOR..(START + PACKET) * SECTOR;
        let copy = image[packet.clone()].to_vec();
        image[packet].fill(0);
        let mut table = vec![0; SECTOR];
        table[17..36].copy_from_slice(b"*UDF Sparing Table\0");
        table[48..50].copy_from_slice(&2u16.to_le_bytes());
        // An unused entry, then the packet at block 0.
        table[56..60].copy_from_slice(&u32::MAX.to_le_bytes());
        table[64..68].copy_from_slice(&0u32.to_le_bytes());
        table[68..72].copy_from_slice(&(moved_to as u32).to_le_bytes());
        crate::udf::tag::seal(&mut table[..72], 0, table_at as u32);
        image.extend(table);
        image.extend(copy);
        set_map(
            &mut image,
            "*UDF Sparable Partition",
            |map| {
                map[40..42].copy_from_slice(&(PACKET as u16).to_le_bytes());
                map[42] = 1;
                map[44..48].copy_from_slice(&72u32.to_le_bytes());
                map[48..52].copy_from_slice(&(table_at as u32).to_le_bytes());
            },
            true,
        );
        assert_eq!(read_file(image), "content");
    }

    #[test]
    fn a_virtual_partition_is_read_through_its_table() {
        let mut image = small_image();
        const START: usize = 257;
        // The file set and the root are now reached through the virtual
        // partition, which is the second map.
        let set = START * SECTOR;
        let root_block = u32_at(&image[set..], 404);
        image[set + 408] = 1;
        crate::udf::tag::seal(&mut image[set..set + 512], FILE_SET, 0);
        set_map(&mut image, "*UDF Virtual Partition", |_| {}, false);
        // Move the root's file entry, and say so in the table.
        let blocks = image.len() / SECTOR - START;
        let root = (START + root_block as usize) * SECTOR;
        let copy = image[root..root + SECTOR].to_vec();
        image[root..root + SECTOR].fill(0);
        image.extend(copy);
        let mut table: Vec<u32> = (0..blocks as u32).collect();
        table[root_block as usize] = blocks as u32;
        let table: Vec<u8> = table.iter().flat_map(|b| b.to_le_bytes()).collect();
        // Its header: its own length and that of the implementation's part.
        let mut vat = vec![0; 152];
        vat[..2].copy_from_slice(&152u16.to_le_bytes());
        vat.extend(table);
        let mut entry = vec![0; SECTOR];
        entry[27] = 248;
        entry[34] = 3; // kept in the entry
        entry[56..64].copy_from_slice(&(vat.len() as u64).to_le_bytes());
        entry[172..176].copy_from_slice(&(vat.len() as u32).to_le_bytes());
        entry[176..176 + vat.len()].copy_from_slice(&vat);
        crate::udf::tag::seal(&mut entry[..176 + vat.len()], FILE_ENTRY, 0);
        image.extend(entry);
        // A drive may report sectors after the last written one.
        image.extend([0; 3 * SECTOR]);
        assert_eq!(read_file(image), "content");
    }

    /// Puts the tree of a pyro image behind a metadata partition: a copy of
    /// the partition at the end of the image, reached through the metadata
    /// file (and its mirror), whose entries follow it.
    fn behind_metadata() -> (Vec<u8>, [usize; 2]) {
        let mut image = small_image();
        const START: usize = 257;
        let blocks = image.len() / SECTOR - START;
        let set = START * SECTOR;
        // The root is named in the metadata partition, the second map.
        image[set + 408] = 1;
        crate::udf::tag::seal(&mut image[set..set + 512], FILE_SET, 0);
        set_map(
            &mut image,
            "*UDF Metadata Partition",
            |map| {
                map[40..44].copy_from_slice(&(2 * blocks as u32).to_le_bytes());
                map[44..48].copy_from_slice(&(2 * blocks as u32 + 1).to_le_bytes());
            },
            false,
        );
        let copy = image[set..].to_vec();
        // The originals of the file set and the root go; what the root's
        // entries name is still looked for in the physical partition.
        image[set..set + 4 * SECTOR].fill(0);
        image.extend(&copy);
        let entries = [250, 251].map(|file_type| {
            let mut entry = vec![0; SECTOR];
            entry[27] = file_type;
            entry[56..64].copy_from_slice(&(copy.len() as u64).to_le_bytes());
            entry[172..176].copy_from_slice(&8u32.to_le_bytes());
            entry[176..180].copy_from_slice(&(copy.len() as u32).to_le_bytes());
            entry[180..184].copy_from_slice(&(blocks as u32).to_le_bytes());
            crate::udf::tag::seal(&mut entry[..184], FILE_ENTRY, 0);
            image.extend(entry);
            image.len() - SECTOR
        });
        (image, entries)
    }

    #[test]
    fn a_metadata_partition_is_read_through_its_file_or_the_mirror() {
        let (mut image, [main, mirror]) = behind_metadata();
        assert_eq!(read_file(image.clone()), "content");
        image[main + 40] ^= 1;
        assert_eq!(read_file(image.clone()), "content");
        image[mirror + 40] ^= 1;
        assert!(Volume::open(Cursor::new(image), 0).is_err());
    }

    #[test]
    fn a_file_that_is_not_metadata_is_not_taken_for_it() {
        let (mut image, entries) = behind_metadata();
        for at in entries {
            image[at + 27] = 5;
            crate::udf::tag::seal(&mut image[at..at + 184], FILE_ENTRY, 0);
        }
        let error = Volume::open(Cursor::new(image), 0)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("metadata"), "{error}");
    }

    #[test]
    fn link_targets_are_read() {
        // A name is preceded by how it is compressed: 8 bits a character.
        let part = |kind: u8, name: &str| {
            let text = [&[8][..], name.as_bytes()].concat();
            let text = if name.is_empty() { Vec::new() } else { text };
            [&[kind, text.len() as u8, 0, 0][..], &text].concat()
        };
        assert_eq!(link_target(&[part(1, ""), part(5, "a")].concat()), "/a");
        assert_eq!(link_target(&[part(5, "a"), part(3, "")].concat()), "a/..");
    }

    #[test]
    fn the_table_of_udf_1_50_ends_with_its_name() {
        let entries = [7u32.to_le_bytes(), 9u32.to_le_bytes()].concat();
        // The entry identifier, then the previous table's address.
        let trailer = [&[0][..], b"*UDF Virtual Alloc Tbl", &[0; 13]].concat();
        let table = [entries.clone(), trailer].concat();
        assert_eq!(table_entries(0, &table), Some(vec![7, 9]));
        assert_eq!(table_entries(0, &[entries, vec![0; 36]].concat()), None);
    }

    #[test]
    fn a_run_of_blocks_ends_where_its_bytes_do() {
        let mut source = Cursor::new(Vec::new());
        let volume = Volume {
            source: &mut source,
            partitions: vec![Partition::Physical { start: 5 }],
            name: String::new(),
            root: Address::default(),
        };
        let mut extents = Vec::new();
        let at = Address {
            partition: 0,
            block: 1,
        };
        volume.recorded_runs(at, 5000, &mut extents).unwrap();
        let found: Vec<_> = extents.iter().map(|e| (e.sector, e.bytes)).collect();
        assert_eq!(found, [(Some(6), 5000)]);
    }

    #[test]
    fn a_month_of_zero_counts_as_january() {
        assert_eq!(unix_time((1970, 0, 1), (0, 0, 0)), 0);
    }

    #[test]
    fn a_source_that_ends_before_the_anchor_holds_no_volume() {
        let mut source = Cursor::new(vec![0; ANCHOR_AT as usize * SECTOR]);
        let error = anchor(&mut source, 0).unwrap_err().to_string();
        assert_eq!(error, no_volume().to_string());
    }
}
