//! The contents of an audio CD: its tracks' files and where they go.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::{CdText, Pack};
use super::{Gap, Layout, Wav, AUDIO_SECTOR};
use crate::{Error, Result};

/// The tracks of an audio CD, not yet on a disc.
pub struct AudioDisc {
    tracks: Vec<(PathBuf, Wav)>,
    layout: Layout,
    /// CD-TEXT packs; none written if empty.
    text: Vec<Pack>,
}

impl AudioDisc {
    /// Reads the headers of the WAV files, in track order.
    pub fn open(files: &[impl AsRef<Path>], gap: Gap) -> Result<AudioDisc> {
        let tracks = files
            .iter()
            .map(|f| open_track(f.as_ref()))
            .collect::<Result<Vec<_>>>()?;
        let lengths: Vec<u64> = tracks.iter().map(|t| t.1.length).collect();
        let layout = Layout::new(&lengths, gap)?;
        Ok(AudioDisc {
            tracks,
            layout,
            text: Vec::new(),
        })
    }

    /// Adds CD-TEXT, one entry for each track.
    pub fn with_text(mut self, text: &CdText) -> Result<AudioDisc> {
        if text.tracks.len() != self.tracks.len() {
            return Err(Error::Input(format!(
                "CD-TEXT for {} tracks, and there are {}",
                text.tracks.len(),
                self.tracks.len()
            )));
        }
        self.text = text.packs()?;
        Ok(self)
    }

    pub(crate) fn text(&self) -> &[Pack] {
        &self.text
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Everything the session holds, from the first pause at address -150 to
    /// the lead-out.
    pub(crate) fn stream(&self) -> Program {
        let mut parts = VecDeque::new();
        for ((path, wav), span) in self.tracks.iter().zip(&self.layout.tracks) {
            let sectors = |n: u32| u64::from(n) * AUDIO_SECTOR as u64;
            parts.push_back(Part::Silence(sectors(span.pause)));
            parts.push_back(Part::File(path.clone(), *wav));
            parts.push_back(Part::Silence(sectors(span.sectors) - wav.length));
        }
        Program { parts, file: None }
    }
}

fn open_track(path: &Path) -> Result<(PathBuf, Wav)> {
    let named = |e: Error| Error::Input(format!("{}: {e}", path.display()));
    let mut file = File::open(path).map_err(|e| named(e.into()))?;
    let wav = Wav::parse(&mut file).map_err(named)?;
    Ok((path.to_path_buf(), wav))
}

enum Part {
    Silence(u64),
    File(PathBuf, Wav),
}

/// The audio of a session as one stream; files are opened as they are reached.
pub(crate) struct Program {
    parts: VecDeque<Part>,
    /// The file being read and the bytes left of it.
    file: Option<(File, u64)>,
}

impl Program {
    /// Starts on the next part. Silence comes back as its length.
    fn next_part(&mut self) -> std::io::Result<Option<u64>> {
        match self.parts.pop_front() {
            Some(Part::File(path, wav)) => {
                let mut file = File::open(path)?;
                file.seek(SeekFrom::Start(wav.offset))?;
                self.file = Some((file, wav.length));
                Ok(Some(0))
            }
            Some(Part::Silence(length)) => Ok(Some(length)),
            None => Ok(None),
        }
    }

    fn read_file(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some((file, left)) = &mut self.file else {
            return Ok(0);
        };
        let take = buf.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
        let got = file.read(&mut buf[..take])?;
        if got == 0 && !buf.is_empty() {
            return Err(std::io::Error::other("a track's file became shorter"));
        }
        *left -= got as u64;
        if *left == 0 {
            self.file = None;
        }
        Ok(got)
    }
}

impl Read for Program {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.file.is_some() {
                return self.read_file(buf);
            }
            let Some(silence) = self.next_part()? else {
                return Ok(0);
            };
            if silence != 0 {
                let take = buf
                    .len()
                    .min(usize::try_from(silence).unwrap_or(usize::MAX));
                buf[..take].fill(0);
                // None left is skipped like any empty silence.
                self.parts.push_front(Part::Silence(silence - take as u64));
                return Ok(take);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::wav::tests::{chunk, fmt, riff};

    #[test]
    fn the_program_reads_the_same_in_any_pieces() {
        let name = format!("pyro-program-{}.wav", std::process::id());
        let path = std::env::temp_dir().join(name);
        let data = vec![7; 2 * AUDIO_SECTOR];
        let file = riff(&[fmt(1, 2, 44100, 16), chunk(b"data", &data)]);
        std::fs::write(&path, &file).unwrap();
        let disc = AudioDisc::open(&[&path], Gap::Standard).unwrap();
        let mut whole = Vec::new();
        disc.stream().read_to_end(&mut whole).unwrap();
        assert_eq!(whole.len(), (150 + 300) * AUDIO_SECTOR);

        let mut program = disc.stream();
        let (mut pieces, mut buf) = (Vec::<u8>::new(), [0; 1000]);
        loop {
            // Asking for nothing changes nothing.
            assert_eq!(program.read(&mut []).unwrap(), 0);
            match program.read(&mut buf).unwrap() {
                0 => break,
                n => pieces.extend(&buf[..n]),
            }
        }
        assert_eq!(pieces, whole);

        // A file that lost its end since it was opened.
        std::fs::write(&path, &file[..file.len() - AUDIO_SECTOR]).unwrap();
        let error = disc.stream().read_to_end(&mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains("shorter"), "{error}");
        std::fs::remove_file(path).unwrap();
    }
}
