//! The host buffer: one thread reads the image while the other writes, so that
//! a slow source does not starve the laser.

use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use crate::burn::Progress;
use crate::{Error, Result};

/// What goes from the source to the drive.
pub(crate) struct Shape {
    /// Sectors to write, padding included.
    pub sectors: u32,
    /// Bytes the source holds; the rest of the sectors are zero.
    pub length: u64,
    pub sector_size: usize,
    /// Sectors per write command.
    pub chunk: u32,
    pub buffer_mib: Option<u16>,
}

struct Fifo {
    depth: usize,
    filled: AtomicUsize,
}

/// Reads the source in chunks, padded to the planned length.
fn feed(
    source: &mut (dyn Read + Send),
    shape: &Shape,
    fifo: &Fifo,
    send: mpsc::SyncSender<std::io::Result<Vec<u8>>>,
) {
    let mut left = shape.length;
    let mut sectors_left = shape.sectors;
    while sectors_left > 0 {
        let sectors = shape.chunk.min(sectors_left);
        sectors_left -= sectors;
        let mut buf = vec![0; sectors as usize * shape.sector_size];
        // Only the padding after the source may stay zero.
        let take = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let item = source.read_exact(&mut buf[..take]).map(|()| buf);
        left -= take as u64;
        let stop = item.is_err();
        fifo.filled.fetch_add(1, Ordering::Relaxed);
        if send.send(item).is_err() || stop {
            return;
        }
    }
}

/// Hands every chunk of the source to `write`, in order.
pub(crate) fn stream(
    source: &mut (dyn Read + Send),
    shape: &Shape,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
    write: &mut dyn FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    let count = shape.sectors.div_ceil(shape.chunk) as usize;
    let buffer_bytes = usize::from(shape.buffer_mib.unwrap_or(80)) << 20;
    let fifo = Fifo {
        depth: (buffer_bytes / (shape.chunk as usize * shape.sector_size)).clamp(1, count),
        filled: AtomicUsize::new(0),
    };
    std::thread::scope(|scope| {
        let (send, receive) = mpsc::sync_channel(fifo.depth);
        let fifo = &fifo;
        let reader = scope.spawn(move || feed(source, shape, fifo, send));
        // Fill the buffer before the laser starts.
        while fifo.filled.load(Ordering::Relaxed) < fifo.depth
            && !reader.is_finished()
            && !cancel.load(Ordering::Relaxed)
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let mut done = 0;
        for data in receive.iter() {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let data = data.map_err(|e| Error::Input(format!("reading the image failed: {e}")))?;
            let level = fifo
                .filled
                .fetch_sub(1, Ordering::Relaxed)
                .saturating_sub(1);
            let sectors = (data.len() / shape.sector_size) as u32;
            write(data)?;
            done += sectors;
            progress(Progress::Writing {
                done,
                total: shape.sectors,
                buffer: (level * 100 / fifo.depth).min(100) as u8,
            });
        }
        // A reader that failed or panicked leaves the image incomplete.
        if done != shape.sectors {
            return Err(Error::Input("reading the image stopped early".into()));
        }
        Ok(())
    })
}
