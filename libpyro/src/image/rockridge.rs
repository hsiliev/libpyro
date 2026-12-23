//! System Use Sharing Protocol and Rock Ridge entries.

use super::tree::Meta;

/// Longest entry, header included.
const MAX_ENTRY: usize = 255;

pub(super) fn both16(v: u16) -> [u8; 4] {
    let b = both32(v.into());
    [b[0], b[1], b[6], b[7]]
}

pub(super) fn both32(v: u32) -> [u8; 8] {
    let (l, b) = (v.to_le_bytes(), v.to_be_bytes());
    [l[0], l[1], l[2], l[3], b[0], b[1], b[2], b[3]]
}

fn entry(signature: &[u8; 2], payload: &[u8]) -> Vec<u8> {
    let mut e = vec![signature[0], signature[1], payload.len() as u8 + 4, 1];
    e.extend_from_slice(payload);
    e
}

/// Marks, in the root's own record, that System Use entries follow SUSP.
pub(super) fn sp() -> Vec<u8> {
    entry(b"SP", &[0xbe, 0xef, 0])
}

/// Points to a continuation area.
pub(super) fn ce(sector: u32, offset: u32, len: u32) -> Vec<u8> {
    let payload = [both32(sector), both32(offset), both32(len)].concat();
    entry(b"CE", &payload)
}

/// Stands where a directory was, and points to where it went.
pub(super) fn cl(sector: u32) -> Vec<u8> {
    entry(b"CL", &both32(sector))
}

/// Points, from a moved directory's `..`, to where it was.
pub(super) fn pl(sector: u32) -> Vec<u8> {
    entry(b"PL", &both32(sector))
}

/// Marks the record of a directory that was moved here.
pub(super) fn re() -> Vec<u8> {
    entry(b"RE", &[])
}

/// Names the extension in use.
pub(super) fn er() -> Vec<u8> {
    let id = b"RRIP_1991A";
    let description = b"THE ROCK RIDGE INTERCHANGE PROTOCOL";
    let source = b"IEEE P1282";
    let mut p = vec![
        id.len() as u8,
        description.len() as u8,
        source.len() as u8,
        1,
    ];
    p.extend_from_slice(id);
    p.extend_from_slice(description);
    p.extend_from_slice(source);
    entry(b"ER", &p)
}

pub(super) fn px(meta: &Meta, links: u32, serial: u32) -> Vec<u8> {
    let payload = [meta.mode, links, meta.uid, meta.gid, serial]
        .map(both32)
        .concat();
    entry(b"PX", &payload)
}

/// Modification, access and attribute change times.
pub(super) fn tf(time: [u8; 7]) -> Vec<u8> {
    let mut p = vec![0x0e];
    for _ in 0..3 {
        p.extend_from_slice(&time);
    }
    entry(b"TF", &p)
}

/// The real name, split over several entries if long.
pub(super) fn nm(name: &[u8]) -> Vec<Vec<u8>> {
    let mut parts = name.chunks(MAX_ENTRY - 5).peekable();
    let mut out = Vec::new();
    while let Some(part) = parts.next() {
        let mut p = vec![u8::from(parts.peek().is_some())];
        p.extend_from_slice(part);
        out.push(entry(b"NM", &p));
    }
    out
}

/// Room for component records in one `SL` entry.
const SL_ROOM: usize = MAX_ENTRY - 5;

/// The flags and content of each component record of a link target.
fn components(target: &[u8]) -> Vec<(u8, &[u8])> {
    const CONTINUE: u8 = 1;
    const CURRENT: u8 = 2;
    const PARENT: u8 = 4;
    const ROOT: u8 = 8;
    let mut out: Vec<(u8, &[u8])> = Vec::new();
    if target.starts_with(b"/") {
        out.push((ROOT, b""));
    }
    for part in target.split(|&b| b == b'/').filter(|p| !p.is_empty()) {
        match part {
            b"." => out.push((CURRENT, b"")),
            b".." => out.push((PARENT, b"")),
            _ => {
                let mut pieces = part.chunks(SL_ROOM - 2).peekable();
                while let Some(piece) = pieces.next() {
                    let flag = if pieces.peek().is_some() { CONTINUE } else { 0 };
                    out.push((flag, piece));
                }
            }
        }
    }
    out
}

/// A symbolic link target, as component records split over entries.
pub(super) fn sl(target: &[u8]) -> Vec<Vec<u8>> {
    let mut areas = vec![Vec::new()];
    for (flags, content) in components(target) {
        if areas
            .last()
            .is_some_and(|a: &Vec<u8>| a.len() + 2 + content.len() > SL_ROOM)
        {
            areas.push(Vec::new());
        }
        if let Some(area) = areas.last_mut() {
            area.extend_from_slice(&[flags, content.len() as u8]);
            area.extend_from_slice(content);
        }
    }
    let count = areas.len();
    areas
        .into_iter()
        .enumerate()
        .map(|(i, area)| {
            // The entry flag says that the target goes on in the next one.
            let mut p = vec![u8::from(i + 1 < count)];
            p.extend(area);
            entry(b"SL", &p)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_bytes() {
        assert_eq!(both16(0x0102), [2, 1, 1, 2]);
        assert_eq!(both32(0x0102_0304), [4, 3, 2, 1, 1, 2, 3, 4]);
        assert_eq!(sp(), [b'S', b'P', 7, 1, 0xbe, 0xef, 0]);
        assert_eq!(tf([1; 7]).len(), 26);
        assert_eq!(er()[..8], [b'E', b'R', 63, 1, 10, 35, 10, 1]);
    }

    #[test]
    fn long_names_continue_in_the_next_entry() {
        let one = nm(&[b'a'; 250]);
        assert_eq!((one.len(), one[0].len(), one[0][4]), (1, 255, 0));
        let two = nm(&[b'a'; 251]);
        assert_eq!(
            (two.len(), two[0][4], two[1][4], two[1].len()),
            (2, 1, 0, 6)
        );
    }

    #[test]
    fn link_components_fill_entries() {
        assert_eq!(
            sl(b"/a/./..")[0],
            [b'S', b'L', 14, 1, 0, 8, 0, 0, 1, b'a', 2, 0, 4, 0]
        );
        // Two components that exactly fill one entry.
        let fits = [vec![b'a'; 200], vec![b'b'; 46]].join(&b'/');
        assert_eq!(sl(&fits).len(), 1);
        let over = [vec![b'a'; 200], vec![b'b'; 47]].join(&b'/');
        let entries = sl(&over);
        assert_eq!((entries.len(), entries[0][4], entries[1][4]), (2, 1, 0));
        // One component longer than an entry is marked as continued.
        let long = sl(&[b'c'; 300]);
        assert_eq!((long.len(), long[0][5], long[1][5]), (2, 1, 0));
    }
}
