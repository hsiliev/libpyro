//! Where each track goes on an audio disc, and the cue sheet that tells the
//! drive.

use super::AUDIO_SECTOR;
use crate::{Error, Result};

/// Shortest track the CD standard allows: 4 seconds.
const MIN_TRACK: u32 = 300;
/// The pause before the first track, which every disc has.
const FIRST_PAUSE: u32 = 150;

/// More than 99 minutes cannot be written in an address.
const MOST_SECTORS: u32 = 99 * 60 * 75;
/// Data forms of a cue sheet entry: CD-DA sent by the host, or made by the
/// drive.
const FROM_HOST: u8 = 0;
const FROM_DRIVE: u8 = 1;
const LEAD_OUT: u8 = 0xaa;
/// Added to a data form: the lead-in carries CD-TEXT.
const TEXT: u8 = 0x40;

fn track_sectors(length: u64) -> Result<u32> {
    let sectors = length.div_ceil(AUDIO_SECTOR as u64);
    match u32::try_from(sectors) {
        Ok(n) if n > 0 && n < MOST_SECTORS => Ok(n.max(MIN_TRACK)),
        Ok(0) => Err(Error::Input("a track is empty".into())),
        _ => Err(Error::Input("a track is too long for a CD".into())),
    }
}

/// One entry: control and address mode, track, index, data form, copy
/// information and the address as minutes, seconds and frames.
fn entry(track: u8, index: u8, form: u8, lba: Option<i64>) -> [u8; 8] {
    // The lead-in has no address. Frames count from two seconds before 0.
    let frames = lba.map_or(0, |a| a + i64::from(FIRST_PAUSE));
    let msf = [frames / 4500, frames / 75 % 60, frames % 75].map(|v| v as u8);
    [1, track, index, form, 0, msf[0], msf[1], msf[2]]
}

/// The pause between one track and the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gap {
    /// Two seconds, the usual.
    Standard,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Silent sectors before the track.
    pub pause: u32,
    /// Address where the track starts, after its pause.
    pub start: u32,
    pub sectors: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub tracks: Vec<Span>,
}

impl Layout {
    /// Places tracks of the given lengths in bytes.
    pub fn new(lengths: &[u64], gap: Gap) -> Result<Layout> {
        if !(1..=99).contains(&lengths.len()) {
            return Err(Error::Input("an audio CD holds 1 to 99 tracks".into()));
        }
        let mut tracks = Vec::with_capacity(lengths.len());
        for &length in lengths {
            let pause = match gap {
                _ if tracks.is_empty() => FIRST_PAUSE,
                Gap::Standard => FIRST_PAUSE,
                Gap::None => 0,
            };
            // The first track's pause lies before address 0.
            let start = tracks
                .last()
                .map_or(0, |t: &Span| t.start + t.sectors + pause);
            let sectors = track_sectors(length)?;
            if start + sectors >= MOST_SECTORS {
                return Err(Error::Input("the tracks do not fit on any CD".into()));
            }
            tracks.push(Span {
                pause,
                start,
                sectors,
            });
        }
        Ok(Layout { tracks })
    }

    /// Where the lead-out starts: the sectors of the program area.
    pub fn end(&self) -> u32 {
        self.tracks.last().map_or(0, |t| t.start + t.sectors)
    }

    /// The parameter list of SEND CUE SHEET: 8 bytes per entry.
    pub fn cue_sheet(&self) -> Vec<u8> {
        self.cue_sheet_with(false)
    }

    /// The same, saying whether the host sends CD-TEXT for the lead-in.
    pub(crate) fn cue_sheet_with(&self, text: bool) -> Vec<u8> {
        let form = if text { FROM_DRIVE | TEXT } else { FROM_DRIVE };
        let mut sheet = entry(0, 0, form, None).to_vec();
        for (number, track) in (1..).zip(&self.tracks) {
            if track.pause != 0 {
                let at = i64::from(track.start) - i64::from(track.pause);
                sheet.extend(entry(number, 0, FROM_HOST, Some(at)));
            }
            sheet.extend(entry(number, 1, FROM_HOST, Some(track.start.into())));
        }
        sheet.extend(entry(LEAD_OUT, 1, FROM_DRIVE, Some(self.end().into())));
        sheet
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 75 * 2352;

    #[test]
    fn tracks_follow_each_other_with_pauses() {
        let layout = Layout::new(&[5 * SECOND + 1, SECOND], Gap::Standard).unwrap();
        let span = |pause, start, sectors| Span {
            pause,
            start,
            sectors,
        };
        assert_eq!(layout.tracks, [span(150, 0, 376), span(150, 526, 300)]);
        assert_eq!(layout.end(), 826);
        let joined = Layout::new(&[5 * SECOND, 5 * SECOND], Gap::None).unwrap();
        assert_eq!(joined.tracks[1], span(0, 375, 375));
    }

    #[test]
    fn cue_sheet_entries() {
        let layout = Layout::new(&[60 * SECOND, 5 * SECOND], Gap::Standard).unwrap();
        let expected: [[u8; 8]; 6] = [
            // Lead-in.
            [1, 0, 0, 1, 0, 0, 0, 0],
            // Track 1: the pause from address -150, then the music.
            [1, 1, 0, 0, 0, 0, 0, 0],
            [1, 1, 1, 0, 0, 0, 2, 0],
            // Track 2.
            [1, 2, 0, 0, 0, 1, 2, 0],
            [1, 2, 1, 0, 0, 1, 4, 0],
            // Lead-out.
            [1, 0xaa, 1, 1, 0, 1, 9, 0],
        ];
        assert_eq!(layout.cue_sheet(), expected.concat());
        let joined = Layout::new(&[5 * SECOND, 5 * SECOND], Gap::None).unwrap();
        assert_eq!(joined.cue_sheet().len(), 5 * 8);
    }

    #[test]
    fn lengths_at_the_limits() {
        const SECTOR: u64 = 2352;
        let error = |lengths: &[u64]| Layout::new(lengths, Gap::None).unwrap_err().to_string();
        let most = u64::from(MOST_SECTORS);
        assert_eq!(Layout::new(&[1], Gap::None).unwrap().end(), MIN_TRACK);
        assert!(error(&[0]).contains("empty"));
        assert!(Layout::new(&[(most - 1) * SECTOR], Gap::None).is_ok());
        assert!(error(&[most * SECTOR]).contains("too long"));
        assert!(error(&[(most - 300) * SECTOR, SECTOR]).contains("do not fit"));
    }

    #[test]
    fn a_disc_holds_1_to_99_tracks() {
        assert!(Layout::new(&[], Gap::None).is_err());
        assert!(Layout::new(&[SECOND; 99], Gap::None).is_ok());
        assert!(Layout::new(&[SECOND; 100], Gap::None).is_err());
        assert!(Layout::new(&[0], Gap::None).is_err());
        assert!(Layout::new(&[u64::MAX], Gap::None).is_err());
    }
}
