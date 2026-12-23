//! Writing an audio CD session-at-once.

use std::sync::atomic::AtomicBool;

use super::text::{self, LEAD_IN_SECTOR};
use super::{AudioDisc, Pack, AUDIO_SECTOR};
use crate::burn::{with_tray_locked, write_page, Options, Progress};
use crate::disc::{Profile, Status};
use crate::drive::Drive;
use crate::pipeline::{self, Shape};
use crate::scsi::Transport;
use crate::{Error, Result};

const FEATURE_CD_MASTERING: u16 = 0x002e;
/// Sectors per write command.
const CHUNK: u32 = 16;
/// Lead-in sectors per write command.
const TEXT_CHUNK: usize = 32;
/// Where writing starts: the pause before the first track.
const FIRST_ADDRESS: i32 = -150;

/// Refuses a disc or drive that cannot take this audio CD.
pub fn check<T: Transport>(
    drive: &mut Drive<T>,
    audio: &AudioDisc,
    options: &Options,
) -> Result<()> {
    let disc = drive.disc()?;
    if !matches!(disc.profile, Profile::CdR | Profile::CdRw) {
        return Err(Error::Media(format!(
            "only CD-R and CD-RW can hold an audio CD, not a {}",
            disc.profile
        )));
    }
    if disc.status != Status::Blank {
        return Err(Error::Media(
            "an audio CD needs a blank disc; blank it first".into(),
        ));
    }
    let needed = audio.layout().end();
    if needed > disc.free_sectors && !options.overburn {
        return Err(Error::Media(format!(
            "the tracks need {needed} sectors and the disc has {} free",
            disc.free_sectors
        )));
    }
    if !drive.has_current_feature(FEATURE_CD_MASTERING)? {
        return Err(Error::Unsupported(
            "the drive cannot write session-at-once".into(),
        ));
    }
    Ok(())
}

/// Writes the audio CD to a blank disc. A test write is not closed by the
/// disc, so reload it afterwards.
pub fn burn<T: Transport>(
    drive: &mut Drive<T>,
    audio: &AudioDisc,
    options: &Options,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    drive.recover_interrupted()?;
    check(drive, audio, options)?;
    with_tray_locked(drive, |drive| {
        prepare(drive, audio, options)?;
        if !audio.text().is_empty() {
            send_text(drive, audio.text())?;
        }
        send(drive, audio, cancel, progress)?;
        progress(Progress::Closing);
        drive.mmc.synchronize_cache()?;
        drive.mmc.wait_ready()
    })
}

fn prepare<T: Transport>(drive: &mut Drive<T>, audio: &AudioDisc, options: &Options) -> Result<()> {
    if let Some(speed) = options.speed.or(drive.settings.max_write_speed_kb) {
        drive.mmc.set_cd_speed(u16::MAX, speed)?;
    }
    let mut page = write_page(drive)?;
    // Buffer underrun protection, test write, session-at-once.
    page[2] = 0x40 | (u8::from(options.simulate) << 4) | 2;
    // Further sessions or not; the tracks' modes are in the cue sheet.
    page[3] = if options.keep_open { 0xc0 } else { 0 };
    page[4] = 0;
    page[5] = 0;
    page[8] = 0;
    drive.mmc.mode_select(&page)?;
    if drive.settings.send_opc == Some(true) {
        drive.mmc.send_opc()?;
    }
    let text = !audio.text().is_empty();
    drive
        .mmc
        .send_cue_sheet(&audio.layout().cue_sheet_with(text))
}

/// Writes the CD-TEXT to the lead-in, which starts where the disc says.
fn send_text<T: Transport>(drive: &mut Drive<T>, packs: &[Pack]) -> Result<()> {
    let mut lba = drive.mmc.lead_in_start()?;
    // The lead-in is at minute 90 or later, which is before the pause.
    let count = (FIRST_ADDRESS - lba).unsigned_abs() as usize;
    let data = text::lead_in(packs, count);
    for chunk in data.chunks(TEXT_CHUNK * LEAD_IN_SECTOR) {
        drive.mmc.write_text(lba, chunk)?;
        lba += (chunk.len() / LEAD_IN_SECTOR) as i32;
    }
    Ok(())
}

fn send<T: Transport>(
    drive: &mut Drive<T>,
    audio: &AudioDisc,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    let sectors = audio.layout().end() + FIRST_ADDRESS.unsigned_abs();
    let shape = Shape {
        sectors,
        length: u64::from(sectors) * AUDIO_SECTOR as u64,
        sector_size: AUDIO_SECTOR,
        chunk: CHUNK,
        buffer_mib: drive.settings.buffer_mib,
    };
    let mut lba = FIRST_ADDRESS;
    pipeline::stream(&mut audio.stream(), &shape, cancel, progress, &mut |data| {
        drive.mmc.write_audio(lba, &data)?;
        lba += (data.len() / AUDIO_SECTOR) as i32;
        Ok(())
    })
}
