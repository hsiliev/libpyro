//! Reading back what was written.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::burn::Written;
use crate::crc::crc32;
use crate::drive::Drive;
use crate::scsi::Transport;
use crate::{Error, Result, SECTOR};

/// Sector ranges `(first, count)` that did not survive.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub unreadable: Vec<(u32, u32)>,
    pub different: Vec<(u32, u32)>,
}

impl Report {
    pub fn passed(&self) -> bool {
        self.unreadable.is_empty() && self.different.is_empty()
    }
}

/// Compares the disc with what [`crate::burn::burn`] sent. Reload the disc
/// first ([`Drive::reload`]), or the drive may answer from a stale view.
pub fn verify<T: Transport>(
    drive: &mut Drive<T>,
    written: &Written,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<Report> {
    let mut report = Report::default();
    let mut buf = vec![0; written.chunk as usize * SECTOR];
    let mut done = 0;
    for &expected in &written.checksums {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let count = written.chunk.min(written.sectors - done);
        let data = &mut buf[..count as usize * SECTOR];
        let lba = written.start + done;
        match drive.mmc.read(lba, data) {
            Ok(()) if crc32(data) == expected => {}
            Ok(()) => report.different.push((lba, count)),
            Err(Error::Scsi(e)) if e.sense.is_some_and(|s| !s.is_no_medium()) => {
                report.unreadable.push((lba, count))
            }
            Err(e) => return Err(e),
        }
        done += count;
        progress(done, written.sectors);
    }
    Ok(report)
}
