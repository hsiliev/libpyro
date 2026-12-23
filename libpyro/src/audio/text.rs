//! CD-TEXT: titles and performers in the lead-in, as 18-byte packs.

use crate::udf::tag::crc16;
use crate::{Error, Result};

pub type Pack = [u8; 18];

const TITLE: u8 = 0x80;
const PERFORMER: u8 = 0x81;
const SIZES: u8 = 0x8f;
/// Text bytes of a pack.
const ROOM: usize = 12;
/// Packs of one language block, which is all that is written.
const MOST_PACKS: usize = 256;
const ENGLISH: u8 = 0x09;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackText {
    pub title: String,
    pub performer: String,
}

/// The texts of an audio CD, in ISO 8859-1.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CdText {
    pub title: String,
    pub performer: String,
    /// One for each track.
    pub tracks: Vec<TrackText>,
}

fn latin1(text: &str) -> Result<Vec<u8>> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).ok().filter(|_| !c.is_control()))
        .collect::<Option<_>>()
        .ok_or_else(|| Error::Input(format!("CD-TEXT takes ISO 8859-1 text, not {text:?}")))
}

/// A pack without its checksum: type, track, number, position and text.
fn pack(kind: u8, track: u8, number: usize, position: u8, text: &[u8]) -> Pack {
    let mut p = [0; 18];
    p[..4].copy_from_slice(&[kind, track, number as u8, position]);
    p[4..4 + text.len()].copy_from_slice(text);
    let crc = !crc16(&p[..16]);
    p[16..].copy_from_slice(&crc.to_be_bytes());
    p
}

/// Appends the packs of one type: the disc's string, then each track's.
fn add_texts(packs: &mut Vec<Pack>, kind: u8, texts: &[&str]) -> Result<()> {
    if texts.iter().all(|t| t.is_empty()) {
        return Ok(());
    }
    // Every byte, with its track and its place in that track's string.
    let mut bytes = Vec::new();
    for (track, text) in texts.iter().enumerate() {
        let text = latin1(text)?;
        bytes.extend(
            text.into_iter()
                .chain([0])
                .enumerate()
                .map(|(at, b)| (b, track as u8, at)),
        );
    }
    for chunk in bytes.chunks(ROOM) {
        let (_, track, at) = chunk[0];
        let text: Vec<u8> = chunk.iter().map(|b| b.0).collect();
        packs.push(pack(kind, track, packs.len(), at.min(15) as u8, &text));
    }
    Ok(())
}

/// Appends the three packs that sum up the others.
fn add_sizes(packs: &mut Vec<Pack>, tracks: u8) {
    // Character set, first and last track, copyright; packs of each type;
    // last number and language of each block.
    let mut sizes = [0; 3 * ROOM];
    (sizes[1], sizes[2]) = (1, tracks);
    for p in packs.iter() {
        sizes[4 + usize::from(p[0] - TITLE)] += 1;
    }
    sizes[4 + usize::from(SIZES - TITLE)] = 3;
    sizes[20] = (packs.len() + 2) as u8;
    sizes[28] = ENGLISH;
    for (part, text) in sizes.chunks(ROOM).enumerate() {
        packs.push(pack(SIZES, part as u8, packs.len(), 0, text));
    }
}

impl CdText {
    pub(super) fn packs(&self) -> Result<Vec<Pack>> {
        let titles: Vec<&str> = [&self.title]
            .into_iter()
            .chain(self.tracks.iter().map(|t| &t.title))
            .map(String::as_str)
            .collect();
        let performers: Vec<&str> = [&self.performer]
            .into_iter()
            .chain(self.tracks.iter().map(|t| &t.performer))
            .map(String::as_str)
            .collect();
        let mut packs = Vec::new();
        add_texts(&mut packs, TITLE, &titles)?;
        add_texts(&mut packs, PERFORMER, &performers)?;
        if packs.len() + 3 > MOST_PACKS {
            return Err(Error::Input("the CD-TEXT is too long".into()));
        }
        add_sizes(&mut packs, self.tracks.len() as u8);
        Ok(packs)
    }
}

/// Six bits of the packs to a byte, as the sub-channel takes them.
fn six_bits(bytes: &[u8]) -> Vec<u8> {
    // Packs are 18 bytes: they come out whole.
    let (groups, _) = bytes.as_chunks::<3>();
    groups
        .iter()
        .flat_map(|&[a, b, c]| {
            let all = u32::from_be_bytes([0, a, b, c]);
            [18, 12, 6, 0].map(|shift| (all >> shift & 0x3f) as u8)
        })
        .collect()
}

/// Bytes of lead-in text in one sector: four packs.
pub(super) const LEAD_IN_SECTOR: usize = 96;

/// The content of `sectors` of lead-in: the packs over and over.
pub(super) fn lead_in(packs: &[Pack], sectors: usize) -> Vec<u8> {
    let repeated: Vec<u8> = packs
        .iter()
        .cycle()
        .take(sectors * 4)
        .flatten()
        .copied()
        .collect();
    six_bits(&repeated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_bit_bytes_match_the_published_example() {
        let pack = [
            0x8f, 0x00, 0x2a, 0x00, 0x01, 0x01, 0x03, 0x00, 0x06, 0x05, 0x04, 0x05, 0x07, 0x06,
            0x01, 0x02, 0x48, 0x65,
        ];
        let expected = [
            0x23, 0x30, 0x00, 0x2a, 0x00, 0x00, 0x04, 0x01, 0x00, 0x30, 0x00, 0x06, 0x01, 0x10,
            0x10, 0x05, 0x01, 0x30, 0x18, 0x01, 0x00, 0x24, 0x21, 0x25,
        ];
        assert_eq!(six_bits(&pack), expected);
        assert_eq!(lead_in(&[pack], 2).len(), 2 * LEAD_IN_SECTOR);
    }

    #[test]
    fn a_block_holds_256_packs_and_counts_each_type() {
        let text = |title: usize, performer: &str| CdText {
            title: "x".repeat(title),
            performer: performer.into(),
            tracks: vec![TrackText::default()],
        };
        // 253 packs of title and 3 of sizes.
        assert_eq!(text(3034, "").packs().unwrap().len(), 256);
        assert!(text(3035, "").packs().is_err());
        let packs = text(30, "y").packs().unwrap();
        let sizes = &packs[packs.len() - 3..];
        assert_eq!(sizes[0][4 + 4..4 + 6], [3, 1]);
    }

    #[test]
    fn packs_carry_text_across_and_count_themselves() {
        let text = CdText {
            title: "A title of twenty ch".into(),
            performer: String::new(),
            tracks: vec![TrackText {
                title: "Song".into(),
                performer: String::new(),
            }],
        };
        let packs = text.packs().unwrap();
        assert_eq!(packs.len(), 6);
        assert_eq!(packs[0][..16], *b"\x80\x00\x00\x00A title of t");
        // Eight characters of the title, its end, and the track's title.
        assert_eq!(packs[1][..4], [0x80, 0, 1, 12]);
        assert_eq!(packs[1][4..16], *b"wenty ch\0Son");
        assert_eq!(packs[2][..5], [0x80, 1, 2, 3, b'g']);
        // Sizes: tracks 1 to 1, three title packs, three size packs, last
        // number 5, English.
        assert_eq!(packs[3][..8], [0x8f, 0, 3, 0, 0, 1, 1, 0]);
        assert_eq!(packs[3][8], 3);
        assert_eq!(packs[4][4 + 7], 3);
        assert_eq!(packs[5][4 + 4], ENGLISH);
        assert_eq!(packs[4][4 + 8], 5);
        for p in packs {
            assert_eq!(u16::from_be_bytes([p[16], p[17]]), !crc16(&p[..16]));
        }
    }
}
