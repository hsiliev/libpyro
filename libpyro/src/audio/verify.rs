//! Reading an audio CD back.
//!
//! A drive does not return audio exactly where it was written: writing and
//! reading are each shifted by a few samples that depend on the drive. The
//! comparison first finds that shift.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{AudioDisc, AUDIO_SECTOR};
use crate::drive::Drive;
use crate::scsi::Transport;
use crate::{Error, Result};

/// Bytes of one stereo sample.
const SAMPLE: usize = 4;
/// The largest shift looked for, in samples: more than three sectors.
const MOST_SHIFT: i64 = 2000;
/// Samples that have to match to accept a shift.
const PROBE: usize = 2048;
/// Sectors read per command.
const CHUNK: u32 = 16;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AudioReport {
    /// Samples by which the audio comes back early (positive) or late; none
    /// if it matches at no shift.
    pub offset: Option<i32>,
    /// Sector ranges `(first, count)`.
    pub unreadable: Vec<(u32, u32)>,
    pub different: Vec<(u32, u32)>,
    /// The disc's CD-TEXT is not the one asked for.
    pub text_differs: bool,
}

impl AudioReport {
    pub fn passed(&self) -> bool {
        self.offset.is_some()
            && self.unreadable.is_empty()
            && self.different.is_empty()
            && !self.text_differs
    }
}

/// Records how one chunk came back; `same` is whether it held the right data.
fn note(report: &mut AudioReport, chunk: (u32, u32), read: Result<()>, same: bool) -> Result<()> {
    match read {
        Ok(()) if same => {}
        Ok(()) => report.different.push(chunk),
        Err(Error::Scsi(e)) if e.sense.is_some_and(|s| !s.is_no_medium()) => {
            report.unreadable.push(chunk)
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

/// Compares the disc with the tracks. Reload the disc first.
pub fn verify<T: Transport>(
    drive: &mut Drive<T>,
    audio: &AudioDisc,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<AudioReport> {
    let end = audio.layout().end();
    let offset = find_offset(drive, audio)?;
    let mut report = AudioReport {
        offset,
        text_differs: !audio.text().is_empty() && drive.cd_text()? != audio.text(),
        ..AudioReport::default()
    };
    let shift = i64::from(offset.unwrap_or(0)) * SAMPLE as i64;
    let mut expected = shifted(audio, shift)?;
    let mut buf = vec![0; CHUNK as usize * AUDIO_SECTOR];
    let mut want = buf.clone();
    let mut lba = 0;
    while lba < end {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let count = CHUNK.min(end - lba);
        let bytes = count as usize * AUDIO_SECTOR;
        fill(&mut expected, &mut want[..bytes])?;
        let read = drive.mmc.read_audio(lba, &mut buf[..bytes]);
        note(
            &mut report,
            (lba, count),
            read,
            buf[..bytes] == want[..bytes],
        )?;
        lba += count;
        progress(lba, end);
    }
    Ok(report)
}

/// The audio from address 0, moved `shift` bytes earlier.
fn shifted(audio: &AudioDisc, shift: i64) -> Result<impl Read> {
    let pause = 150 * AUDIO_SECTOR as i64;
    let mut stream = audio.stream();
    // The pause before address 0 is at least as long as any shift.
    std::io::copy(
        &mut (&mut stream).take((pause + shift) as u64),
        &mut std::io::sink(),
    )?;
    Ok(stream)
}

/// Fills `buf` from the stream; past its end the disc is silent.
fn fill(from: &mut impl Read, buf: &mut [u8]) -> Result<()> {
    let mut at = 0;
    while at < buf.len() {
        match from.read(&mut buf[at..])? {
            0 => break,
            n => at += n,
        }
    }
    buf[at..].fill(0);
    Ok(())
}

/// The first sample that is not silent, counted from address 0, with the
/// samples that follow it. The first [`MOST_SHIFT`] samples are passed over: a
/// drive that reads late cannot return them.
fn probe(audio: &AudioDisc) -> Result<Option<(u64, Vec<u8>)>> {
    let mut stream = shifted(audio, MOST_SHIFT * SAMPLE as i64)?;
    let mut block = vec![0; AUDIO_SECTOR];
    let total = u64::from(audio.layout().end());
    for sector in 0..total {
        fill(&mut stream, &mut block)?;
        if let Some(byte) = block.iter().position(|&b| b != 0) {
            let sample = byte / SAMPLE;
            let mut found = block.split_off(sample * SAMPLE);
            let had = found.len();
            found.resize(PROBE * SAMPLE, 0);
            fill(&mut stream, &mut found[had..])?;
            let at = MOST_SHIFT as u64 + sector * (AUDIO_SECTOR / SAMPLE) as u64 + sample as u64;
            return Ok(Some((at, found)));
        }
    }
    Ok(None)
}

/// How far the disc's audio is shifted: the smallest shift at which the
/// probe matches.
fn find_offset<T: Transport>(drive: &mut Drive<T>, audio: &AudioDisc) -> Result<Option<i32>> {
    let Some((at, wanted)) = probe(audio)? else {
        return Ok(Some(0));
    };
    let per_sector = (AUDIO_SECTOR / SAMPLE) as i64;
    let first = ((at as i64 - MOST_SHIFT).max(0) / per_sector) as u32;
    let last = ((at as i64 + PROBE as i64 + MOST_SHIFT) / per_sector) as u32;
    let count = last.min(audio.layout().end() - 1) - first + 1;
    let bytes = count as usize * AUDIO_SECTOR;
    // As in `fill`, what lies past the end of the disc counts as silent.
    let mut read = vec![0; bytes + PROBE * SAMPLE];
    // The window is some 11 sectors: one command.
    match drive.mmc.read_audio(first, &mut read[..bytes]) {
        Ok(()) => {}
        // Damage here shows in the comparison.
        Err(Error::Scsi(e)) if e.sense.is_some_and(|s| !s.is_no_medium()) => {}
        Err(e) => return Err(e),
    }
    let base = i64::from(first) * per_sector;
    let matches = |offset: i64| {
        usize::try_from(at as i64 - offset - base)
            .ok()
            .and_then(|start| read.get(start * SAMPLE..start * SAMPLE + wanted.len()))
            == Some(&wanted[..])
    };
    Ok((0..=MOST_SHIFT)
        .flat_map(|n| [n, -n])
        .find(|&o| matches(o))
        .map(|o| o as i32))
}
