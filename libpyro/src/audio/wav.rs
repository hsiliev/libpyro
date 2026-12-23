//! Finding the samples in a WAV file.

use std::io::{Read, Seek, SeekFrom};

use crate::{Error, Result};

/// Where the samples of a CD-quality WAV file are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wav {
    pub offset: u64,
    /// A whole number of stereo samples, in bytes.
    pub length: u64,
}

fn check_header(file: &mut impl Read) -> Result<()> {
    let mut head = [0; 12];
    if file.read_exact(&mut head).is_err() || &head[..4] != b"RIFF" || &head[8..] != b"WAVE" {
        return Err(Error::Input("not a WAV file".into()));
    }
    Ok(())
}

/// Walks the chunks of a file of `end` bytes up to its audio data.
fn find_data(file: &mut (impl Read + Seek), end: u64) -> Result<Wav> {
    let mut cd_quality = false;
    loop {
        let Some((id, size)) = chunk_header(file)? else {
            return Err(Error::Input("the WAV file has no audio data".into()));
        };
        let offset = file.stream_position()?;
        match &id {
            b"fmt " => cd_quality = is_cd_quality(file, size)?,
            b"data" => return data(cd_quality, offset, size, end),
            _ => {}
        }
        // Chunks are padded to an even size.
        file.seek(SeekFrom::Start(offset + size + size % 2))?;
    }
}

impl Wav {
    /// Reads the headers. Only 44.1 kHz 16-bit stereo PCM is accepted: pyro
    /// does not convert audio.
    pub fn parse<R: Read + Seek>(file: &mut R) -> Result<Wav> {
        let end = file.seek(SeekFrom::End(0))?;
        file.rewind()?;
        check_header(file)?;
        find_data(file, end)
    }
}

/// The id and size of the next chunk, or none at the end of the file.
fn chunk_header<R: Read>(file: &mut R) -> Result<Option<([u8; 4], u64)>> {
    let mut head = [0; 8];
    if file.read_exact(&mut head).is_err() {
        return Ok(None);
    }
    let [a, b, c, d, size @ ..] = head;
    Ok(Some(([a, b, c, d], u32::from_le_bytes(size).into())))
}

fn is_cd_quality<R: Read>(file: &mut R, size: u64) -> Result<bool> {
    let mut body = Vec::new();
    file.take(size.min(40)).read_to_end(&mut body)?;
    let field =
        |at: usize| u16::from_le_bytes(std::array::from_fn(|i| *body.get(at + i).unwrap_or(&0)));
    // Plain PCM, or the extensible header with PCM in it.
    let pcm = field(0) == 1 || (field(0) == 0xfffe && field(24) == 1);
    // Channels, the two halves of 44100 and bits per sample.
    Ok(pcm && [field(2), field(4), field(6), field(14)] == [2, 44100, 0, 16])
}

fn data(cd_quality: bool, offset: u64, size: u64, end: u64) -> Result<Wav> {
    if !cd_quality {
        return Err(Error::Input(
            "only 44.1 kHz 16-bit stereo PCM WAV files can be burned as audio".into(),
        ));
    }
    if offset + size > end {
        return Err(Error::Input("the WAV file is cut short".into()));
    }
    Ok(Wav {
        offset,
        length: size - size % 4,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    pub(crate) fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut c = [id.as_slice(), &(body.len() as u32).to_le_bytes(), body].concat();
        c.resize(c.len() + body.len() % 2, 0);
        c
    }

    pub(crate) fn fmt(format: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
        let align = channels * bits / 8;
        let mut body = [format.to_le_bytes(), channels.to_le_bytes()].concat();
        body.extend(rate.to_le_bytes());
        body.extend((rate * u32::from(align)).to_le_bytes());
        body.extend([align.to_le_bytes(), bits.to_le_bytes()].concat());
        if format == 0xfffe {
            body.extend([22, 0, 16, 0, 3, 0, 0, 0, 1, 0]);
            body.resize(40, 0);
        }
        chunk(b"fmt ", &body)
    }

    pub(crate) fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body = [b"WAVE".to_vec(), chunks.concat()].concat();
        chunk(b"RIFF", &body)
    }

    fn parse(bytes: Vec<u8>) -> Result<Wav> {
        Wav::parse(&mut Cursor::new(bytes))
    }

    #[test]
    fn finds_the_data_after_other_chunks() {
        let data = chunk(b"data", &[1; 10]);
        for format in [1, 0xfffe] {
            let file = riff(&[
                chunk(b"LIST", b"odd"),
                fmt(format, 2, 44100, 16),
                data.clone(),
            ]);
            let wav = parse(file.clone()).unwrap();
            assert_eq!(file[wav.offset as usize], 1);
            assert_eq!(wav.length, 8, "a cut sample is dropped");
        }
    }

    #[test]
    fn other_audio_and_broken_files_are_refused() {
        let data = chunk(b"data", &[0; 8]);
        let cd = fmt(1, 2, 44100, 16);
        let mut short = riff(&[cd.clone(), data.clone()]);
        short.truncate(short.len() - 1);
        let mut other_form = riff(&[cd.clone(), data.clone()]);
        other_form[8..12].copy_from_slice(b"AVI ");
        let mut other_container = riff(&[cd.clone(), data.clone()]);
        other_container[..4].copy_from_slice(b"FORM");
        let mut extensible = fmt(0xfffe, 2, 44100, 16);
        // The format inside the extensible header: 3 is floating point.
        extensible[8 + 24] = 3;
        for (file, part) in [
            (b"not a wave file".to_vec(), "not a WAV"),
            (riff(&[fmt(1, 1, 44100, 16), data.clone()]), "44.1 kHz"),
            (riff(&[fmt(1, 2, 48000, 16), data.clone()]), "44.1 kHz"),
            (riff(&[fmt(1, 2, 44100, 24), data.clone()]), "44.1 kHz"),
            (riff(&[fmt(3, 2, 44100, 16), data.clone()]), "44.1 kHz"),
            (riff(&[data]), "44.1 kHz"),
            (riff(&[cd]), "no audio"),
            (other_form, "not a WAV"),
            (other_container, "not a WAV"),
            (riff(&[extensible, chunk(b"data", &[0; 8])]), "44.1 kHz"),
            (short, "cut short"),
        ] {
            let error = parse(file).unwrap_err().to_string();
            assert!(error.contains(part), "{part}: {error}");
        }
    }
}
