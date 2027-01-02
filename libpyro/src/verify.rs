//! Reading back what was written: one thread reads the disc while another
//! reads the image again and compares the two, so the drive is not kept
//! waiting.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use crate::burn::Written;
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

    fn differs(
        &mut self,
        (lba, count): (u32, u32),
        done: u32,
        total: u32,
        progress: &mut dyn FnMut(u32, u32, Option<Bad>),
    ) {
        self.different.push((lba, count));
        progress(done, total, Some((lba, count, true)));
    }
}

/// A range that did not survive: its first sector, its sectors, and whether it
/// was read but differs from what was sent.
pub type Bad = (u32, u32, bool);

/// Chunks read from the disc that may wait to be compared.
const QUEUE: usize = 256;

/// A chunk as read: its first sector and, if it could be read, its data.
type Chunk = (u32, Option<Vec<u8>>);

/// Compares the disc with what [`crate::burn::burn`] sent. `image` is the
/// same image again, from its start. Reload the disc first
/// ([`Drive::reload`]), or the drive may answer from a stale view.
///
/// `progress` gets the sectors read so far, the sectors to read, and a range
/// found not to have survived. A range that differs may be told a little after
/// it was read.
pub fn verify<T: Transport>(
    drive: &mut Drive<T>,
    written: &Written,
    image: &mut (dyn Read + Send),
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u32, u32, Option<Bad>),
) -> Result<Report> {
    std::thread::scope(|scope| {
        let (send, chunks) = mpsc::sync_channel(QUEUE);
        let (found, differing) = mpsc::channel();
        let comparer = scope.spawn(move || compare(image, written, chunks, found));
        let mut report = Report::default();
        let mut done = 0;
        while done < written.sectors {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let count = written.chunk.min(written.sectors - done);
            let lba = written.start + done;
            let mut data = vec![0; count as usize * SECTOR];
            let data = match drive.mmc.read(lba, &mut data) {
                Ok(()) => Some(data),
                Err(Error::Scsi(e)) if e.sense.is_some_and(|s| !s.is_no_medium()) => None,
                Err(e) => return Err(e),
            };
            let unreadable = data.is_none().then_some((lba, count, false));
            // The comparer stops early only if the image fails it.
            if send.send((lba, data)).is_err() {
                break;
            }
            done += count;
            report
                .unreadable
                .extend(unreadable.map(|bad| (bad.0, bad.1)));
            progress(done, written.sectors, unreadable);
            for bad in differing.try_iter() {
                report.differs(bad, done, written.sectors, progress);
            }
        }
        drop(send);
        for bad in differing.iter() {
            report.differs(bad, done, written.sectors, progress);
        }
        match comparer.join() {
            Ok(result) => result.map(|()| report),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// Reads the image alongside the chunks of the disc and tells which differ.
fn compare(
    image: &mut (dyn Read + Send),
    written: &Written,
    chunks: Receiver<Chunk>,
    found: Sender<(u32, u32)>,
) -> Result<()> {
    let mut left = u64::from(written.image_sectors) * SECTOR as u64;
    let mut expected = Vec::new();
    for (lba, data) in chunks {
        let count = written.chunk.min(written.start + written.sectors - lba);
        expected.clear();
        expected.resize(count as usize * SECTOR, 0);
        // What was written past the image is zeros.
        let take = expected
            .len()
            .min(usize::try_from(left).unwrap_or(usize::MAX));
        image
            .read_exact(&mut expected[..take])
            .map_err(|e| Error::Input(format!("reading the image failed: {e}")))?;
        left -= take as u64;
        if data.is_some_and(|data| data != expected) && found.send((lba, count)).is_err() {
            break;
        }
    }
    Ok(())
}
