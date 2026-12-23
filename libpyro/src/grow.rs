//! Adding to a rewritable DVD or Blu-ray, which has no sessions: the new data
//! and tree go after what the disc holds, and then the volume descriptors at
//! its start are replaced to point at them. Until that last write the old
//! files are what the disc shows. With UDF the anchor at sector 256 is
//! replaced too, which needs one to have been there.

use crate::drive::Drive;
use crate::scsi::Transport;
use crate::udf::{self, tag};
use crate::{Error, Result, SECTOR};

/// Where the volume descriptors are.
const DESCRIPTORS: usize = 16;
/// Sectors rewritten at the start: a whole recording block of any medium.
pub(crate) const START: u32 = 32;
const TERMINATOR: u8 = 255;
/// Sectors from the start of an image that a switch takes from it.
pub(crate) const HEAD: u32 = udf::ANCHOR + 1;

/// The sectors of the volume on the disc, rounded up to where an image can be
/// added, or None if it holds no ISO 9660 volume.
pub(crate) fn end_of_volume<T: Transport>(drive: &mut Drive<T>) -> Result<Option<u32>> {
    if !drive.disc()?.formatted {
        return Ok(None);
    }
    let mut d = [0; SECTOR];
    drive.mmc.read(DESCRIPTORS as u32, &mut d)?;
    if d[0] != 1 || &d[1..6] != b"CD001" {
        return Ok(None);
    }
    let size = u32::from_le_bytes(std::array::from_fn(|i| d[80 + i]));
    Ok(size.checked_next_multiple_of(START))
}

fn recognition(sector: &[u8]) -> bool {
    udf::RECOGNITION
        .iter()
        .any(|id| sector.get(1..6) == Some(*id))
}

/// Whether the image starting with `head` has a UDF volume.
fn has_udf(head: &[u8]) -> bool {
    let descriptors = head.chunks(SECTOR).take(START as usize).skip(DESCRIPTORS);
    descriptors.into_iter().any(recognition)
}

/// The new start of the disc: `old` with the descriptors of `new`, both the
/// first [`START`] sectors. What is left of an old UDF recognition sequence is
/// removed, as it would bring back a volume that describes the old files.
fn merged(old: &[u8], new: &[u8]) -> Vec<u8> {
    let mut out = old.to_vec();
    let mut at = DESCRIPTORS * SECTOR;
    let mut terminated = false;
    let sectors = out.chunks_mut(SECTOR).zip(new.chunks(SECTOR));
    for (to, from) in sectors.skip(DESCRIPTORS) {
        if terminated && !recognition(from) {
            break;
        }
        to.copy_from_slice(from);
        at += SECTOR;
        terminated |= from[0] == TERMINATOR;
    }
    for sector in out[at..].chunks_mut(SECTOR) {
        if recognition(sector) {
            sector.fill(0);
        }
    }
    out
}

/// Refuses, before anything is written, an image with UDF for a disc whose
/// sector 256 is not an anchor: it may be part of a file.
pub(crate) fn admits<T: Transport>(drive: &mut Drive<T>, head: &[u8]) -> Result<()> {
    if !has_udf(head) {
        return Ok(());
    }
    let mut d = [0; SECTOR];
    drive.mmc.read(udf::ANCHOR, &mut d)?;
    if tag::check(&d) != Some(udf::ANCHOR_TAG) {
        return Err(Error::Media(
            "UDF can only be added to a disc that already has it".into(),
        ));
    }
    Ok(())
}

/// Writes `data` over the sectors from `lba` on and checks that it arrived.
fn replace<T: Transport>(drive: &mut Drive<T>, lba: u32, data: &[u8]) -> Result<()> {
    drive.mmc.write(lba, data)?;
    drive.mmc.synchronize_cache()?;
    let mut back = vec![0; data.len()];
    drive.mmc.read(lba, &mut back)?;
    if back != data {
        return Err(Error::Media(
            "the volume descriptors did not read back; the disc may show neither tree".into(),
        ));
    }
    Ok(())
}

/// The sectors the medium records at once. A volume with an anchor was
/// written at least to the end of the one the anchor starts, but maybe no
/// further.
fn recording_block<T: Transport>(drive: &mut Drive<T>) -> Result<u32> {
    Ok(if drive.disc()?.profile.is_bd() {
        32
    } else {
        16
    })
}

/// Replaces the anchor at sector 256 by the one `new` has there, which was
/// made for the image's own place on the disc.
fn move_anchor<T: Transport>(drive: &mut Drive<T>, new: &[u8]) -> Result<()> {
    let mut block = vec![0; recording_block(drive)? as usize * SECTOR];
    drive.mmc.read(udf::ANCHOR, &mut block)?;
    let from = udf::ANCHOR as usize * SECTOR;
    let anchor = new
        .get(from..from + SECTOR)
        .ok_or_else(|| Error::Input("the image ends before its anchor".into()))?;
    block[..SECTOR].copy_from_slice(anchor);
    tag::relocate(&mut block, udf::ANCHOR);
    replace(drive, udf::ANCHOR, &block)
}

/// Points the start of the disc at the image whose first [`HEAD`] sectors, or
/// all of them, are `new`.
pub(crate) fn switch<T: Transport>(drive: &mut Drive<T>, new: &[u8]) -> Result<()> {
    let mut old = vec![0; START as usize * SECTOR];
    drive.mmc.read(0, &mut old)?;
    if has_udf(new) {
        move_anchor(drive, new)?;
    }
    replace(drive, 0, &merged(&old, new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_descriptors_change_and_udf_goes() {
        let sector = |kind: u8, id: &[u8]| {
            let mut s = vec![0; SECTOR];
            s[0] = kind;
            s[1..1 + id.len()].copy_from_slice(id);
            s
        };
        let disc = |head: &[u8], rest: &[Vec<u8>]| [head, &rest.concat()].concat();
        // A system area that looks like a UDF descriptor is left alone.
        let system = sector(0, b"NSR02").repeat(DESCRIPTORS);
        let old = disc(
            &system,
            &[
                sector(1, b"CD001"),
                sector(255, b"CD001"),
                sector(0, b"BEA01"),
                sector(0, b"NSR02"),
                sector(9, b"files"),
            ],
        );
        let new = disc(
            &vec![0; DESCRIPTORS * SECTOR],
            &[
                sector(1, b"new"),
                sector(2, b"new"),
                sector(255, b"new"),
                sector(8, b"table"),
            ],
        );
        let expected = disc(
            &system,
            &[
                sector(1, b"new"),
                sector(2, b"new"),
                sector(255, b"new"),
                vec![0; SECTOR],
                sector(9, b"files"),
            ],
        );
        assert!(merged(&old, &new) == expected);
        // A new image with UDF brings its own recognition sequence.
        let new = disc(
            &vec![0; DESCRIPTORS * SECTOR],
            &[
                sector(255, b"CD001"),
                sector(0, b"BEA01"),
                sector(5, b"path"),
            ],
        );
        let merged = merged(&old, &new);
        assert!(
            merged[..(DESCRIPTORS + 2) * SECTOR]
                == [&system, &new[DESCRIPTORS * SECTOR..]].concat()[..(DESCRIPTORS + 2) * SECTOR]
        );
        assert!(!has_udf(&old[..DESCRIPTORS * SECTOR]));
        assert!(has_udf(&new));
    }
}
