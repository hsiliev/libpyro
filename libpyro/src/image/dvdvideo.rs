//! Where the files of VIDEO_TS go. A player takes the sectors of a title from
//! its .IFO files, so the files have to be placed where those say: for the
//! video manager and then each title set, the IFO, the menu VOB, the title
//! VOBs and the BUP, which is a copy of the IFO.

use crate::{Error, Result, SECTOR};

/// Offsets in an IFO of its big-endian 32-bit sector numbers.
const SET_END: usize = 0x0c;
const MENU_VOBS: usize = 0xc0;
/// In a title set, where the titles start; in the video manager, where the
/// table of titles is.
const TITLE_VOBS: usize = 0xc4;
/// Bytes of one entry of the table of titles, after 8 bytes of header.
const TITLE: usize = 12;
const MANAGER: &str = "VIDEO_TS";

/// A file of VIDEO_TS.
pub(super) struct File {
    pub name: String,
    pub size: u64,
}

/// Where a file goes, as sectors from the start of VIDEO_TS.IFO.
#[derive(Debug, PartialEq)]
pub(super) struct Place {
    /// The index into the files given.
    pub file: usize,
    pub at: u64,
}

/// The files of one title set, or of the video manager.
struct Set<'a> {
    files: &'a [File],
    ifo: Vec<u8>,
    /// Sectors from the start of VIDEO_TS.IFO.
    start: u64,
    placed: Vec<Place>,
    /// The first sector after the files placed so far.
    next: u64,
}

fn sectors(bytes: u64) -> u64 {
    bytes.div_ceil(SECTOR as u64)
}

fn wrong(what: impl std::fmt::Display) -> Error {
    Error::Input(format!("DVD-Video: {what}"))
}

fn number(ifo: &[u8], at: usize) -> Result<u64> {
    let bytes = ifo
        .get(at..at + 4)
        .ok_or_else(|| wrong("an IFO file is cut short"))?;
    Ok(u64::from(u32::from_be_bytes(std::array::from_fn(|i| {
        bytes[i]
    }))))
}

fn find(files: &[File], name: &str) -> Option<usize> {
    files.iter().position(|f| f.name == name)
}

impl Set<'_> {
    /// Puts a file `offset` sectors into the set.
    fn put(&mut self, file: usize, offset: u64) -> Result<()> {
        let at = self.start + offset;
        if at < self.next {
            let name = &self.files[file].name;
            return Err(wrong(format!("{name} does not fit where its IFO puts it")));
        }
        self.next = at + sectors(self.files[file].size);
        self.placed.push(Place { file, at });
        Ok(())
    }

    fn menu(&mut self, name: &str) -> Result<()> {
        let Some(vob) = find(self.files, name) else {
            return Ok(());
        };
        let offset = number(&self.ifo, MENU_VOBS)?;
        self.put(vob, offset)
    }

    /// The VOB files of a title set's titles follow each other.
    fn titles(&mut self, set: &str) -> Result<()> {
        let mut offset = number(&self.ifo, TITLE_VOBS)?;
        for part in 1..=9 {
            let Some(vob) = find(self.files, &format!("{set}_{part}.VOB")) else {
                break;
            };
            self.put(vob, offset)?;
            offset += sectors(self.files[vob].size);
        }
        Ok(())
    }

    /// The BUP ends the set.
    fn backup(&mut self, name: &str) -> Result<()> {
        let bup = find(self.files, name).ok_or_else(|| wrong(format!("{name} is missing")))?;
        let end = number(&self.ifo, SET_END)? + 1;
        let offset = end
            .checked_sub(sectors(self.files[bup].size))
            .ok_or_else(|| wrong(format!("{name} is larger than its title set")))?;
        self.put(bup, offset)?;
        if self.next > self.start + end {
            return Err(wrong(format!("{name} runs past the end its IFO gives")));
        }
        Ok(())
    }
}

/// Reads the IFO of the set called `name` and places it at `start`.
fn open<'a>(
    files: &'a [File],
    name: &str,
    start: u64,
    read: &mut impl FnMut(usize) -> Result<Vec<u8>>,
) -> Result<Set<'a>> {
    let name = format!("{name}.IFO");
    let ifo = find(files, &name).ok_or_else(|| wrong(format!("{name} is missing")))?;
    let mut set = Set {
        files,
        ifo: read(ifo)?,
        start,
        placed: Vec::new(),
        next: start,
    };
    set.put(ifo, 0)?;
    Ok(set)
}

/// Where the video manager says title set `set` starts, if it has titles.
fn title_set_start(manager: &[u8], set: u8) -> Result<Option<u64>> {
    let table = number(manager, TITLE_VOBS)? as usize * SECTOR;
    let entries = manager.get(table..).filter(|t| t.len() >= 8);
    let entries = entries.ok_or_else(|| wrong("VIDEO_TS.IFO has no table of titles"))?;
    let count = usize::from(u16::from_be_bytes([entries[0], entries[1]]));
    for entry in entries[8..].as_chunks::<TITLE>().0.iter().take(count) {
        if entry[6] == set {
            return number(entry, 8).map(Some);
        }
    }
    Ok(None)
}

/// Places every file of the video manager and the title sets, in the order of
/// their sectors. `read` gives the content of an IFO file.
pub(super) fn arrange(
    files: &[File],
    read: &mut impl FnMut(usize) -> Result<Vec<u8>>,
) -> Result<Vec<Place>> {
    let mut manager = open(files, MANAGER, 0, read)?;
    manager.menu("VIDEO_TS.VOB")?;
    manager.backup("VIDEO_TS.BUP")?;
    let mut end = manager.next;
    let mut placed = std::mem::take(&mut manager.placed);
    for number in 1..=99 {
        if find(files, &format!("VTS_{number:02}_0.IFO")).is_none() {
            break;
        }
        let mut set = title_set(files, &manager.ifo, number, end, read)?;
        end = set.next;
        placed.append(&mut set.placed);
    }
    Ok(placed)
}

/// Places title set `number`, which starts at `end` or later.
fn title_set<'a>(
    files: &'a [File],
    manager: &[u8],
    number: u8,
    end: u64,
    read: &mut impl FnMut(usize) -> Result<Vec<u8>>,
) -> Result<Set<'a>> {
    let name = format!("VTS_{number:02}");
    let start = title_set_start(manager, number)?.unwrap_or(end);
    if start < end {
        return Err(wrong(format!("{name} starts inside the set before it")));
    }
    let mut set = open(files, &format!("{name}_0"), start, read)?;
    set.menu(&format!("{name}_0.VOB"))?;
    set.titles(&name)?;
    set.backup(&format!("{name}_0.BUP"))?;
    Ok(set)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An IFO of `length` sectors in a set of `set` sectors, with its menu at
    /// `menu` and its titles, or table of titles, at `titles`.
    fn ifo(length: usize, set: u32, menu: u32, titles: u32) -> Vec<u8> {
        let mut d = vec![0; length * SECTOR];
        for (at, value) in [(SET_END, set - 1), (MENU_VOBS, menu), (TITLE_VOBS, titles)] {
            d[at..at + 4].copy_from_slice(&value.to_be_bytes());
        }
        d
    }

    /// A video manager of 3 sectors in 20, whose title table puts set 1 at 25.
    fn manager() -> Vec<u8> {
        let mut d = ifo(3, 20, 4, 1);
        let table = &mut d[SECTOR..];
        table[1] = 1;
        table[8 + 6] = 1;
        table[8 + 8..8 + 12].copy_from_slice(&25u32.to_be_bytes());
        d
    }

    fn disc() -> Vec<(&'static str, Vec<u8>)> {
        let empty = |n: usize| vec![0; n * SECTOR];
        vec![
            ("VIDEO_TS.BUP", manager()),
            ("VIDEO_TS.IFO", manager()),
            ("VIDEO_TS.VOB", empty(5)),
            ("VTS_01_0.BUP", empty(2)),
            ("VTS_01_0.IFO", ifo(2, 40, 0, 6)),
            ("VTS_01_1.VOB", empty(10)),
            ("VTS_01_2.VOB", empty(7)),
            ("VTS_02_0.BUP", empty(1)),
            ("VTS_02_0.IFO", ifo(1, 12, 1, 3)),
            ("VTS_02_0.VOB", empty(2)),
        ]
    }

    fn arranged(disc: &[(&str, Vec<u8>)]) -> Result<Vec<(String, u64)>> {
        let files: Vec<File> = disc
            .iter()
            .map(|(name, data)| File {
                name: (*name).into(),
                size: data.len() as u64,
            })
            .collect();
        let placed = arrange(&files, &mut |n| Ok(disc[n].1.clone()))?;
        Ok(placed
            .iter()
            .map(|p| (files[p.file].name.clone(), p.at))
            .collect())
    }

    #[test]
    fn files_go_where_the_ifos_say() {
        let expected = [
            ("VIDEO_TS.IFO", 0),
            ("VIDEO_TS.VOB", 4),
            ("VIDEO_TS.BUP", 17),
            ("VTS_01_0.IFO", 25),
            ("VTS_01_1.VOB", 31),
            ("VTS_01_2.VOB", 41),
            ("VTS_01_0.BUP", 63),
            // No title refers to set 2, so it follows set 1.
            ("VTS_02_0.IFO", 65),
            ("VTS_02_0.VOB", 66),
            ("VTS_02_0.BUP", 76),
        ];
        let placed = arranged(&disc()).unwrap();
        assert_eq!(placed, expected.map(|(n, at)| (n.to_string(), at)));
    }

    #[test]
    fn files_that_do_not_match_their_ifos_are_refused() {
        let without = |name: &str| {
            let mut d = disc();
            d.retain(|f| f.0 != name);
            d
        };
        let with = |name: &str, data: Vec<u8>| {
            let mut d = disc();
            d.iter_mut().find(|f| f.0 == name).unwrap().1 = data;
            d
        };
        for (disc, part) in [
            (without("VIDEO_TS.IFO"), "VIDEO_TS.IFO is missing"),
            (without("VIDEO_TS.BUP"), "VIDEO_TS.BUP is missing"),
            (without("VTS_01_0.BUP"), "VTS_01_0.BUP is missing"),
            (with("VTS_01_0.IFO", vec![0; 100]), "cut short"),
            (
                with("VTS_01_0.IFO", ifo(2, 40, 0, 1)),
                "VTS_01_1.VOB does not fit",
            ),
            (
                with("VTS_01_0.IFO", ifo(2, 20, 0, 6)),
                "VTS_01_0.BUP does not fit",
            ),
            (with("VTS_01_0.BUP", vec![0; 50 * SECTOR]), "larger than"),
            (with("VTS_01_0.IFO", ifo(2, 2, 0, 0)), "does not fit"),
            (with("VIDEO_TS.IFO", ifo(3, 20, 4, 9)), "table of titles"),
        ] {
            let error = arranged(&disc).unwrap_err().to_string();
            assert!(error.contains(part), "{part}: {error}");
        }
        let mut early = disc();
        early[1].1 = manager();
        early[1].1[SECTOR + 19] = 5;
        let error = arranged(&early).unwrap_err().to_string();
        assert!(error.contains("VTS_01 starts inside"), "{error}");
    }

    #[test]
    fn only_the_titles_the_table_counts_are_looked_up() {
        let mut d = manager();
        // An entry for set 2 after the one title the table counts.
        d[SECTOR + 8 + TITLE + 6] = 2;
        assert_eq!(title_set_start(&d, 1).unwrap(), Some(25));
        assert_eq!(title_set_start(&d, 2).unwrap(), None);
        // A table of no titles, with nothing after its header.
        d[SECTOR + 1] = 0;
        d.truncate(SECTOR + 8);
        assert_eq!(title_set_start(&d, 1).unwrap(), None);
    }
}
