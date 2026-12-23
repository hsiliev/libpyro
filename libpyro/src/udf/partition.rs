//! Where a partition's blocks are: in a row, moved by a sparing table,
//! wherever a virtual allocation table says, or in a metadata file.

use std::collections::HashMap;

use super::read::{damaged, u16_at, u32_at};
use super::{Extent, Sectors};
use crate::{Error, Result, SECTOR};

/// Sparing table entries from here up stand for no packet.
const NO_PACKET: u32 = 0xffff_fff0;
/// Longest sparing table read.
const LARGEST_TABLE: u32 = 64 << 10;

/// What the logical volume descriptor says about one partition it refers to.
#[derive(Debug, PartialEq)]
pub(super) struct Map {
    /// The number of the partition descriptor that says where it is.
    pub number: u16,
    pub kind: MapKind,
}

#[derive(Debug, PartialEq)]
pub(super) enum MapKind {
    Physical,
    Sparable {
        packet: u32,
        /// Bytes of each copy of the sparing table, and where they are.
        size: u32,
        tables: Vec<u32>,
    },
    Virtual,
    /// The blocks of a file of the partition: from UDF 2.50 the descriptors
    /// and directories are kept in one.
    Metadata {
        /// The blocks holding that file's entry and its mirror's.
        entries: [u32; 2],
    },
}

#[derive(Debug)]
pub(super) enum Partition {
    Physical {
        start: u32,
    },
    Sparable {
        start: u32,
        packet: u32,
        /// Where each packet that was moved now is, by its first block.
        moved: HashMap<u32, u32>,
    },
    Virtual {
        start: u32,
        /// The block of the partition that holds each virtual block.
        table: Vec<u32>,
    },
    Metadata {
        /// The metadata file's content, in whole blocks.
        extents: Vec<Extent>,
    },
}

impl Partition {
    /// The sector holding `block`, if there is one.
    pub fn sector(&self, block: u32) -> Option<u32> {
        match self {
            Partition::Physical { start } => start.checked_add(block),
            Partition::Sparable {
                start,
                packet,
                moved,
            } => {
                let within = block % packet;
                match moved.get(&(block - within)) {
                    Some(&to) => to.checked_add(within),
                    None => start.checked_add(block),
                }
            }
            // An unused entry, all ones, is past any sector.
            Partition::Virtual { start, table } => {
                start.checked_add(*table.get(usize::try_from(block).ok()?)?)
            }
            Partition::Metadata { extents } => in_file(extents, block),
        }
    }
}

/// The sector holding block `block` of a file with these extents.
fn in_file(extents: &[Extent], mut block: u32) -> Option<u32> {
    for extent in extents {
        let blocks = extent.bytes / SECTOR as u32;
        if block < blocks {
            return extent.sector?.checked_add(block);
        }
        block -= blocks;
    }
    None
}

fn unreadable_layout() -> Error {
    Error::Unsupported("this kind of UDF partition cannot be read".into())
}

fn sparable(map: &[u8]) -> Result<MapKind> {
    let packet = u32::from(u16_at(map, 40));
    let size = u32_at(map, 44);
    let count = usize::from(map.get(42).copied().unwrap_or(0));
    if packet == 0 || size > LARGEST_TABLE || !(1..=4).contains(&count) {
        return Err(damaged("a sparable partition map"));
    }
    let tables = (0..count).map(|n| u32_at(map, 48 + 4 * n)).collect();
    Ok(MapKind::Sparable {
        packet,
        size,
        tables,
    })
}

/// The kind of a map of type 2, which names itself.
fn named_kind(map: &[u8]) -> Result<MapKind> {
    match map.get(5..28) {
        Some(b"*UDF Virtual Partition\0") => Ok(MapKind::Virtual),
        Some(b"*UDF Sparable Partition") => sparable(map),
        Some(b"*UDF Metadata Partition") => Ok(MapKind::Metadata {
            entries: [u32_at(map, 40), u32_at(map, 44)],
        }),
        _ => Err(unreadable_layout()),
    }
}

/// The first map of the list, and its length.
fn map(data: &[u8]) -> Result<(Map, usize)> {
    let length = usize::from(data.get(1).copied().unwrap_or(0));
    let data = data
        .get(..length)
        .ok_or_else(|| damaged("a partition map"))?;
    match (data.first(), length) {
        (Some(1), 6) => {
            let number = u16_at(data, 4);
            let kind = MapKind::Physical;
            Ok((Map { number, kind }, length))
        }
        (Some(2), 64) => {
            let number = u16_at(data, 38);
            let kind = named_kind(data)?;
            Ok((Map { number, kind }, length))
        }
        _ => Err(damaged("a partition map")),
    }
}

/// The partition maps of a logical volume descriptor, in the order addresses
/// refer to them.
pub(super) fn maps(logical: &[u8]) -> Result<Vec<Map>> {
    let count = u32_at(logical, 268);
    if !(1..=4).contains(&count) {
        return Err(damaged("the number of partition maps"));
    }
    let mut rest = logical.get(440..).unwrap_or(&[]);
    (0..count)
        .map(|_| {
            let (found, length) = map(rest)?;
            rest = &rest[length..];
            Ok(found)
        })
        .collect()
}

/// The moved packets of one copy of a sparing table, if it is intact.
fn moves(table: &[u8]) -> Option<HashMap<u32, u32>> {
    let ours = table.get(17..35) == Some(b"*UDF Sparing Table".as_slice());
    super::tag::intact(table).filter(|_| ours)?;
    let entries = table.get(56..)?.as_chunks::<8>().0;
    let count = usize::from(u16_at(table, 48));
    Some(
        entries
            .iter()
            .take(count)
            .map(|e| (u32_at(e, 0), u32_at(e, 4)))
            .filter(|e| e.0 < NO_PACKET)
            .collect(),
    )
}

/// Reads the sparing table: the first of its copies that is intact.
pub(super) fn sparing_table(
    source: &mut impl Sectors,
    size: u32,
    tables: &[u32],
) -> Result<HashMap<u32, u32>> {
    let mut data = vec![0; (size as usize).next_multiple_of(SECTOR)];
    for &first in tables {
        let read = data
            .chunks_mut(SECTOR)
            .zip(first..)
            .try_for_each(|(chunk, sector)| source.read(sector, chunk));
        if let Some(moved) = read.ok().and_then(|()| moves(&data)) {
            return Ok(moved);
        }
    }
    Err(damaged("no sparing table can be read"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_go_where_the_maps_say() {
        let moved = Partition::Sparable {
            start: 100,
            packet: 16,
            moved: HashMap::from([(16, 900)]),
        };
        assert_eq!(moved.sector(15), Some(115));
        assert_eq!(moved.sector(17), Some(901));
        assert_eq!(moved.sector(32), Some(132));
        let table = Partition::Virtual {
            start: 100,
            table: vec![5, u32::MAX],
        };
        assert_eq!(table.sector(0), Some(105));
        assert_eq!((table.sector(1), table.sector(2)), (None, None));
    }

    #[test]
    fn a_block_of_a_metadata_file_is_found_in_its_extent() {
        let run = |sector, blocks: u32| Extent {
            sector,
            bytes: blocks * SECTOR as u32,
        };
        let file = Partition::Metadata {
            extents: vec![run(Some(100), 2), run(None, 1), run(Some(500), 3)],
        };
        let found: Vec<_> = (0..7).map(|block| file.sector(block)).collect();
        let at = Some;
        assert_eq!(
            found,
            [at(100), at(101), None, at(500), at(501), at(502), None]
        );
    }

    /// A logical volume descriptor with these partition maps.
    fn logical(count: u32, maps: &[Vec<u8>]) -> Vec<u8> {
        let mut d = vec![0; 440];
        d[268..272].copy_from_slice(&count.to_le_bytes());
        d.extend(maps.concat());
        d.resize(SECTOR, 0);
        d
    }

    fn sparable_map(packet: u16, size: u32, tables: u8) -> Vec<u8> {
        let mut m = vec![0; 64];
        (m[0], m[1], m[38], m[42]) = (2, 64, 3, tables);
        m[5..28].copy_from_slice(b"*UDF Sparable Partition");
        m[40..42].copy_from_slice(&packet.to_le_bytes());
        m[44..48].copy_from_slice(&size.to_le_bytes());
        for n in 0..4 {
            m[48 + 4 * n] = 10 + n as u8;
        }
        m
    }

    #[test]
    fn partition_maps_are_checked() {
        let plain = vec![1, 6, 1, 0, 2, 0];
        let found = maps(&logical(
            2,
            &[plain.clone(), sparable_map(32, LARGEST_TABLE, 4)],
        ));
        let expected = [
            Map {
                number: 2,
                kind: MapKind::Physical,
            },
            Map {
                number: 3,
                kind: MapKind::Sparable {
                    packet: 32,
                    size: LARGEST_TABLE,
                    tables: vec![10, 11, 12, 13],
                },
            },
        ];
        assert_eq!(found.unwrap(), expected);
        assert!(maps(&logical(1, &[sparable_map(16, 2048, 1)])).is_ok());
        assert_eq!(maps(&logical(4, &vec![plain.clone(); 4])).unwrap().len(), 4);
        for bad in [
            logical(0, &[]),
            logical(5, &vec![plain; 5]),
            logical(1, &[sparable_map(0, 2048, 1)]),
            logical(1, &[sparable_map(16, LARGEST_TABLE + 1, 1)]),
            logical(1, &[sparable_map(16, 2048, 0)]),
            logical(1, &[sparable_map(16, 2048, 5)]),
            logical(1, &[vec![1, 7, 1, 0, 0, 0, 0]]),
        ] {
            assert!(maps(&bad).is_err());
        }
    }

    /// A sealed sparing table of two sectors, saying it has `count` entries.
    fn table(count: u16, entries: &[(u32, u32)]) -> Vec<u8> {
        let mut t = vec![0; 2 * SECTOR];
        t[17..35].copy_from_slice(b"*UDF Sparing Table");
        t[48..50].copy_from_slice(&count.to_le_bytes());
        for (n, (from, to)) in entries.iter().enumerate() {
            t[56 + 8 * n..60 + 8 * n].copy_from_slice(&from.to_le_bytes());
            t[60 + 8 * n..64 + 8 * n].copy_from_slice(&to.to_le_bytes());
        }
        crate::udf::tag::seal(&mut t[..56 + 8 * entries.len()], 0, 0);
        t
    }

    #[test]
    fn the_first_intact_sparing_table_is_used() {
        let entries = [(16, 900), (NO_PACKET, 1), (NO_PACKET - 1, 2), (32, 901)];
        let mut other = table(1, &[(48, 5)]);
        other[17] = b'?';
        crate::udf::tag::seal(&mut other[..64], 0, 0);
        // Sector 0 is something else; the good table is in sectors 2 and 3.
        let disc = [other, table(3, &entries)].concat();
        let mut source = std::io::Cursor::new(disc);
        let moved = sparing_table(&mut source, SECTOR as u32 + 1, &[9, 0, 2]).unwrap();
        // Three entries count, and one of them stands for no packet.
        assert_eq!(moved, HashMap::from([(16, 900), (NO_PACKET - 1, 2)]));
        assert!(sparing_table(&mut source, 2048, &[0, 9]).is_err());
    }
}
