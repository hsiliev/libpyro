//! The MMC commands libpyro uses, as thin typed wrappers over a [`Transport`].

use std::time::{Duration, Instant};

use crate::audio::AUDIO_SECTOR;
use crate::scsi::{Data, ScsiError, Transport};
use crate::{Result, SECTOR};

const SHORT: Duration = Duration::from_secs(30);
const WRITE: Duration = Duration::from_secs(200);
/// Closing, blanking and formatting can take very long on slow media.
const LONG: Duration = Duration::from_secs(2 * 60 * 60);

/// Functions of CLOSE TRACK/SESSION.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Close {
    /// Stops the background format of a DVD+RW.
    BackgroundFormat = 0,
    Track = 1,
    Session = 2,
    /// Finalizes a DVD+R or BD-R.
    Finalize = 6,
}

pub struct Mmc<T: Transport> {
    transport: T,
    /// How long to wait between retries while the drive is busy.
    pub(crate) poll: Duration,
}

impl<T: Transport> Mmc<T> {
    pub fn new(transport: T) -> Self {
        Mmc {
            transport,
            poll: Duration::from_millis(100),
        }
    }

    pub fn transport(&mut self) -> &mut T {
        &mut self.transport
    }

    fn none(&mut self, cdb: &[u8], timeout: Duration) -> Result<()> {
        self.transport.execute(cdb, Data::None, timeout)?;
        Ok(())
    }

    fn out(&mut self, cdb: &[u8], data: &[u8], timeout: Duration) -> Result<()> {
        self.transport.execute(cdb, Data::Out(data), timeout)?;
        Ok(())
    }

    /// Reads up to `len` bytes; the result is cut to what the drive sent.
    fn input(&mut self, cdb: &[u8], len: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0; len];
        let n = self.transport.execute(cdb, Data::In(&mut buf), SHORT)?;
        buf.truncate(n);
        Ok(buf)
    }

    pub fn inquiry(&mut self) -> Result<Vec<u8>> {
        self.input(&[0x12, 0, 0, 0, 96, 0], 96)
    }

    pub fn test_unit_ready(&mut self) -> Result<()> {
        self.none(&[0; 6], SHORT)
    }

    /// The whole GET CONFIGURATION response: header and all features.
    pub fn get_configuration(&mut self) -> Result<Vec<u8>> {
        let mut cdb = [0x46, 0, 0, 0, 0, 0, 0, 0, 8, 0];
        let head = self.input(&cdb, 8)?;
        let len = (be32(&head, 0) as usize).saturating_add(4).min(0xfffe);
        cdb[7..9].copy_from_slice(&(len as u16).to_be_bytes());
        self.input(&cdb, len)
    }

    pub fn read_disc_information(&mut self) -> Result<Vec<u8>> {
        self.input(&[0x51, 0, 0, 0, 0, 0, 0, 0, 34, 0], 34)
    }

    /// Information about a track; on a CD 0xFF is the track not yet written.
    pub fn read_track_information(&mut self, track: u32) -> Result<Vec<u8>> {
        let mut cdb = [0x52, 1, 0, 0, 0, 0, 0, 0, 36, 0];
        cdb[2..6].copy_from_slice(&track.to_be_bytes());
        self.input(&cdb, 36)
    }

    pub fn read_format_capacities(&mut self) -> Result<Vec<u8>> {
        self.input(&[0x23, 0, 0, 0, 0, 0, 0, 0, 252, 0], 252)
    }

    /// The sectors the first layer of a dual layer DVD holds (READ DISC
    /// STRUCTURE, format 20h).
    pub fn read_layer_capacity(&mut self) -> Result<u32> {
        let d = self.input(&[0xad, 0, 0, 0, 0, 0, 0, 0x20, 0, 12, 0, 0], 12)?;
        d.get(8..12)
            .map(|c| be32(c, 0))
            .ok_or_else(|| crate::Error::Media("the disc does not say what a layer holds".into()))
    }

    /// Sets where the second layer begins (SEND DISC STRUCTURE): format 20h on
    /// a DVD+R DL, 21h on a DVD-R DL.
    pub fn send_layer_break(&mut self, format: u8, sectors: u32) -> Result<()> {
        let mut list = [0; 12];
        list[1] = 10; // bytes that follow
        list[8..].copy_from_slice(&sectors.to_be_bytes());
        self.out(&[0xbf, 0, 0, 0, 0, 0, 0, format, 0, 12, 0, 0], &list, SHORT)
    }

    /// Where the first track of the last complete session starts (READ TOC,
    /// session information).
    pub fn last_session_start(&mut self) -> Result<u32> {
        let d = self.input(&[0x43, 0, 1, 0, 0, 0, 0, 0, 12, 0], 12)?;
        if d.len() < 12 {
            return Err(ScsiError {
                opcode: 0x43,
                sense: None,
                detail: "no session information".into(),
            }
            .into());
        }
        Ok(be32(&d, 8))
    }

    /// Returns the last readable address.
    pub fn read_capacity(&mut self) -> Result<u32> {
        let d = self.input(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], 8)?;
        Ok(be32(&d, 0))
    }

    /// Reads whole data sectors into `buf`.
    pub fn read(&mut self, lba: u32, buf: &mut [u8]) -> Result<()> {
        let cdb = rw_cdb(0x28, lba, buf.len() / SECTOR);
        self.read_exactly(&cdb, lba, buf)
    }

    fn read_exactly(&mut self, cdb: &[u8], lba: u32, buf: &mut [u8]) -> Result<()> {
        let want = buf.len();
        let got = self.transport.execute(cdb, Data::In(buf), WRITE)?;
        if got != want {
            return Err(ScsiError {
                opcode: cdb[0],
                sense: None,
                detail: format!("short read at sector {lba}: {got} of {want} bytes"),
            }
            .into());
        }
        Ok(())
    }

    /// Writes whole data sectors, waiting while the drive's buffer is full.
    pub fn write(&mut self, lba: u32, data: &[u8]) -> Result<()> {
        self.write_blocks(lba, data.len() / SECTOR, data)
    }

    /// Writes 2352-byte audio sectors. The pause before the first track is
    /// at negative addresses.
    pub fn write_audio(&mut self, lba: i32, data: &[u8]) -> Result<()> {
        self.write_blocks(lba as u32, data.len() / AUDIO_SECTOR, data)
    }

    fn write_blocks(&mut self, lba: u32, blocks: usize, data: &[u8]) -> Result<()> {
        let cdb = rw_cdb(0x2a, lba, blocks);
        self.retry(WRITE, |m| m.out(&cdb, data, WRITE))
    }

    /// READ CD of whole audio sectors.
    pub fn read_audio(&mut self, lba: u32, buf: &mut [u8]) -> Result<()> {
        let mut cdb = [0xbe, 0x04, 0, 0, 0, 0, 0, 0, 0, 0x10, 0, 0];
        cdb[2..6].copy_from_slice(&lba.to_be_bytes());
        cdb[6..9].copy_from_slice(&((buf.len() / AUDIO_SECTOR) as u32).to_be_bytes()[1..]);
        self.read_exactly(&cdb, lba, buf)
    }

    /// Tells the drive the layout of a session-at-once write.
    /// Where the lead-in of a recordable CD starts, a negative address
    /// (READ TOC, ATIP).
    pub fn lead_in_start(&mut self) -> Result<i32> {
        let d = self.input(&[0x43, 2, 4, 0, 0, 0, 0, 0, 28, 0], 28)?;
        let msf = d.get(8..11).filter(|m| m[0] >= 90).ok_or_else(|| {
            crate::Error::Media("the disc does not say where its lead-in is".into())
        })?;
        let frames = (i32::from(msf[0]) * 60 + i32::from(msf[1])) * 75 + i32::from(msf[2]);
        Ok(frames - 450_150)
    }

    /// Writes CD-TEXT into the lead-in: 96 bytes to a sector.
    pub fn write_text(&mut self, lba: i32, data: &[u8]) -> Result<()> {
        self.write_blocks(lba as u32, data.len() / 96, data)
    }

    /// The CD-TEXT packs of the disc, without the header (READ TOC, format 5).
    pub fn read_cd_text(&mut self) -> Result<Vec<u8>> {
        let command = |length: u16| {
            let [high, low] = length.to_be_bytes();
            [0x43, 0, 5, 0, 0, 0, 0, high, low, 0]
        };
        let head = self.input(&command(4), 4)?;
        let length = head
            .get(..2)
            .map_or(0, |l| u16::from_be_bytes([l[0], l[1]]));
        // The length counts from after itself.
        let length = length.saturating_add(2);
        let data = self.input(&command(length), length.into())?;
        Ok(data.get(4..).unwrap_or(&[]).to_vec())
    }

    pub fn send_cue_sheet(&mut self, sheet: &[u8]) -> Result<()> {
        let mut cdb = [0x5d, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        cdb[6..9].copy_from_slice(&(sheet.len() as u32).to_be_bytes()[1..]);
        self.out(&cdb, sheet, LONG)
    }

    /// Repeats a command while the drive answers that it is busy.
    fn retry(&mut self, limit: Duration, mut f: impl FnMut(&mut Self) -> Result<()>) -> Result<()> {
        let start = Instant::now();
        loop {
            match f(self) {
                Err(crate::Error::Scsi(e))
                    if e.sense.is_some_and(|s| s.is_busy()) && start.elapsed() < limit =>
                {
                    std::thread::sleep(self.poll);
                }
                other => return other,
            }
        }
    }

    /// Waits until the drive has finished a long operation.
    pub fn wait_ready(&mut self) -> Result<()> {
        self.retry(LONG, |m| m.test_unit_ready())
    }

    pub fn synchronize_cache(&mut self) -> Result<()> {
        self.retry(LONG, |m| m.none(&[0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0], LONG))
    }

    pub fn close(&mut self, function: Close, track: u16) -> Result<()> {
        let [hi, lo] = track.to_be_bytes();
        // Immediate, then poll: a long close would otherwise block the bus.
        let cdb = [0x5b, 1, function as u8, 0, hi, lo, 0, 0, 0, 0];
        self.retry(LONG, |m| m.none(&cdb, LONG))?;
        self.wait_ready()
    }

    pub fn reserve_track(&mut self, sectors: u32) -> Result<()> {
        let mut cdb = [0x53, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        cdb[5..9].copy_from_slice(&sectors.to_be_bytes());
        self.none(&cdb, LONG)
    }

    /// Optimum power calibration.
    pub fn send_opc(&mut self) -> Result<()> {
        self.none(&[0x54, 1, 0, 0, 0, 0, 0, 0, 0, 0], LONG)
    }

    /// The write speeds in kB/s that the drive offers for the loaded disc,
    /// slowest first (GET PERFORMANCE, write speed descriptors).
    pub fn write_speeds(&mut self) -> Result<Vec<u32>> {
        const MOST: u8 = 32;
        let cdb = [0xac, 0, 0, 0, 0, 0, 0, 0, 0, MOST, 3, 0];
        let reply = self.input(&cdb, 8 + 16 * usize::from(MOST))?;
        let descriptors = reply.get(8..).unwrap_or_default().as_chunks::<16>().0;
        let mut speeds: Vec<u32> = descriptors.iter().map(|d| be32(d, 12)).collect();
        speeds.retain(|&speed| speed > 0);
        speeds.sort_unstable();
        speeds.dedup();
        Ok(speeds)
    }

    /// Sets read and write speed in kB/s; 0xFFFF means the maximum.
    pub fn set_cd_speed(&mut self, read: u16, write: u16) -> Result<()> {
        let [r0, r1] = read.to_be_bytes();
        let [w0, w1] = write.to_be_bytes();
        self.none(&[0xbb, 0, r0, r1, w0, w1, 0, 0, 0, 0, 0, 0], SHORT)
    }

    /// Returns a mode page without the parameter header and block descriptors.
    pub fn mode_sense(&mut self, page: u8) -> Result<Vec<u8>> {
        let d = self.input(&[0x5a, 0, page, 0, 0, 0, 0, 0, 252, 0], 252)?;
        let start = 8 + usize::from(be16(&d, 6));
        let len = usize::from(*d.get(start + 1).unwrap_or(&0)) + 2;
        d.get(start..start + len)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| {
                ScsiError {
                    opcode: 0x5a,
                    sense: None,
                    detail: format!("truncated mode page {page:02X}h"),
                }
                .into()
            })
    }

    pub fn mode_select(&mut self, page: &[u8]) -> Result<()> {
        let mut list = vec![0; 8];
        list.extend_from_slice(page);
        list[8] &= 0x3f; // the PS bit is reserved on output
        let mut cdb = [0x55, 0x10, 0, 0, 0, 0, 0, 0, 0, 0];
        cdb[7..9].copy_from_slice(&(list.len() as u16).to_be_bytes());
        self.out(&cdb, &list, SHORT)
    }

    /// Erases a CD-RW or sequential DVD-RW. `minimal` erases only the start.
    pub fn blank(&mut self, minimal: bool) -> Result<()> {
        let kind = 0x10 | u8::from(minimal);
        self.none(&[0xa1, kind, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], LONG)?;
        self.wait_ready()
    }

    /// FORMAT UNIT with a single format descriptor, returning at once.
    pub fn format(
        &mut self,
        sectors: u32,
        format_type: u8,
        subtype: u8,
        parameter: u32,
    ) -> Result<()> {
        let mut list = [0u8; 12];
        list[1] = 0x82; // format options valid, immediate
        list[3] = 8;
        list[4..8].copy_from_slice(&sectors.to_be_bytes());
        list[8] = format_type << 2 | subtype;
        list[9..12].copy_from_slice(&parameter.to_be_bytes()[1..]);
        self.out(&[0x04, 0x11, 0, 0, 0, 0], &list, LONG)
    }

    pub fn prevent_removal(&mut self, prevent: bool) -> Result<()> {
        self.none(&[0x1e, 0, 0, 0, u8::from(prevent), 0], SHORT)
    }

    pub fn eject(&mut self) -> Result<()> {
        self.none(&[0x1b, 0, 0, 0, 2, 0], LONG)
    }

    pub fn load(&mut self) -> Result<()> {
        self.none(&[0x1b, 0, 0, 0, 3, 0], LONG)
    }
}

fn rw_cdb(opcode: u8, lba: u32, sectors: usize) -> [u8; 10] {
    let mut cdb = [opcode, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    cdb[2..6].copy_from_slice(&lba.to_be_bytes());
    cdb[7..9].copy_from_slice(&(sectors as u16).to_be_bytes());
    cdb
}

/// Big-endian field; bytes the drive did not send read as zero.
pub(crate) fn be16(d: &[u8], at: usize) -> u16 {
    u16::from_be_bytes(std::array::from_fn(|i| *d.get(at + i).unwrap_or(&0)))
}

pub(crate) fn be32(d: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(std::array::from_fn(|i| *d.get(at + i).unwrap_or(&0)))
}

/// Makes a [`ScsiError`] available to callers matching on sense data.
pub fn sense_of(error: &crate::Error) -> Option<crate::scsi::Sense> {
    match error {
        crate::Error::Scsi(ScsiError { sense, .. }) => *sense,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scsi::Sense;
    use std::collections::VecDeque;

    /// Keeps every command and the data sent with it, and answers reads from
    /// `replies`, or with all the bytes asked for, zeroed.
    #[derive(Default)]
    struct Wire {
        sent: Vec<(Vec<u8>, Vec<u8>)>,
        replies: VecDeque<Vec<u8>>,
    }

    impl Transport for Wire {
        fn execute(
            &mut self,
            cdb: &[u8],
            data: Data<'_>,
            _: Duration,
        ) -> std::result::Result<usize, ScsiError> {
            let mut out = Vec::new();
            let moved = match data {
                Data::None => 0,
                Data::Out(d) => {
                    out = d.to_vec();
                    d.len()
                }
                Data::In(buf) => match self.replies.pop_front() {
                    Some(reply) => {
                        buf[..reply.len()].copy_from_slice(&reply);
                        reply.len()
                    }
                    None => buf.len(),
                },
            };
            self.sent.push((cdb.to_vec(), out));
            Ok(moved)
        }
    }

    /// The commands `what` sends to a drive giving `replies`.
    fn commands(replies: &[&[u8]], what: impl FnOnce(&mut Mmc<Wire>)) -> Vec<Vec<u8>> {
        let mut mmc = Mmc::new(Wire::default());
        mmc.transport.replies = replies.iter().map(|r| r.to_vec()).collect();
        what(&mut mmc);
        mmc.transport.sent.into_iter().map(|s| s.0).collect()
    }

    /// The bytes a real drive is sent; the simulated one ignores most of them.
    #[test]
    fn commands_are_sent_byte_for_byte() {
        let toc = [0, 10, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        let sent = commands(&[&[], &[0; 12], &toc], |m| {
            m.read_track_information(0x0102_0304).unwrap();
            assert!(m.read_layer_capacity().is_ok());
            m.last_session_start().unwrap();
            m.send_cue_sheet(&[0; 0x0102]).unwrap();
            m.close(Close::Session, 0x0203).unwrap();
            m.reserve_track(0x0102_0304).unwrap();
            m.mode_select(&[0x85, 2, 0, 0]).unwrap();
            m.read(0x0102_0304, &mut [0; 2 * SECTOR]).unwrap();
            m.read_audio(0x0102_0304, &mut [0; 3 * AUDIO_SECTOR])
                .unwrap();
        });
        let expected: &[&[u8]] = &[
            &[0x52, 1, 1, 2, 3, 4, 0, 0, 36, 0],
            &[0xad, 0, 0, 0, 0, 0, 0, 0x20, 0, 12, 0, 0],
            &[0x43, 0, 1, 0, 0, 0, 0, 0, 12, 0],
            &[0x5d, 0, 0, 0, 0, 0, 0, 1, 2, 0],
            &[0x5b, 1, 2, 0, 2, 3, 0, 0, 0, 0],
            &[0; 6],
            &[0x53, 0, 0, 0, 0, 1, 2, 3, 4, 0],
            &[0x55, 0x10, 0, 0, 0, 0, 0, 0, 12, 0],
            &[0x28, 0, 1, 2, 3, 4, 0, 0, 2, 0],
            &[0xbe, 0x04, 1, 2, 3, 4, 0, 0, 3, 0x10, 0, 0],
        ];
        assert_eq!(sent, expected);
    }

    #[test]
    fn write_speeds_come_from_get_performance() {
        // Two descriptors out of order, one of them twice, after the header.
        let descriptor = |speed: u32| {
            let mut d = [0; 16];
            d[12..].copy_from_slice(&speed.to_be_bytes());
            d
        };
        let mut reply = vec![0, 0, 0, 52, 0, 0, 0, 0];
        for speed in [5540, 1385, 5540] {
            reply.extend(descriptor(speed));
        }
        let sent = commands(&[&reply], |m| {
            assert_eq!(m.write_speeds().unwrap(), [1385, 5540]);
        });
        assert_eq!(sent, [[0xac, 0, 0, 0, 0, 0, 0, 0, 0, 32, 3, 0]]);
    }

    #[test]
    fn what_is_written_is_counted_in_its_own_sectors() {
        let mut mmc = Mmc::new(Wire::default());
        mmc.write(16, &[1; 2 * SECTOR]).unwrap();
        mmc.write_audio(-150, &[2; 3 * AUDIO_SECTOR]).unwrap();
        mmc.write_text(-150, &[3; 4 * 96]).unwrap();
        mmc.send_layer_break(0x20, 0x0102_0304).unwrap();
        let cdbs: Vec<_> = mmc.transport.sent.iter().map(|s| s.0.clone()).collect();
        let before = [0xff, 0xff, 0xff, 0x6a]; // -150
        assert_eq!(cdbs[0], [0x2a, 0, 0, 0, 0, 16, 0, 0, 2, 0]);
        assert_eq!(cdbs[1][2..9], [&before[..], &[0, 0, 3]].concat());
        assert_eq!(cdbs[2][2..9], [&before[..], &[0, 0, 4]].concat());
        assert_eq!(cdbs[3], [0xbf, 0, 0, 0, 0, 0, 0, 0x20, 0, 12, 0, 0]);
        assert_eq!(
            mmc.transport.sent[3].1,
            [0, 10, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4]
        );
    }

    #[test]
    fn the_cd_text_is_asked_for_by_its_length() {
        let data = [0, 6, 0, 0, 9, 8, 7, 6];
        let sent = commands(&[&data[..4], &data], |m| {
            assert_eq!(m.read_cd_text().unwrap(), [9, 8, 7, 6]);
        });
        assert_eq!(sent[0], [0x43, 0, 5, 0, 0, 0, 0, 0, 4, 0]);
        assert_eq!(sent[1], [0x43, 0, 5, 0, 0, 0, 0, 0, 8, 0]);
    }

    #[test]
    fn the_lead_in_is_before_the_disc_begins() {
        let start = |minute, second, frame| {
            let mut atip = [0; 28];
            atip[8..11].copy_from_slice(&[minute, second, frame]);
            let mut mmc = Mmc::new(Wire::default());
            mmc.transport.replies.push_back(atip.to_vec());
            let start = mmc.lead_in_start();
            assert_eq!(mmc.transport.sent[0].0, [0x43, 2, 4, 0, 0, 0, 0, 0, 28, 0]);
            start.ok()
        };
        // 97:24:01 is 438 301 frames, counted back from 100:01:00.
        assert_eq!(start(97, 24, 1), Some(-11_849));
        assert_eq!(start(90, 0, 0), Some(-45_150));
        assert_eq!(start(89, 59, 74), None);
    }

    #[test]
    fn a_busy_drive_is_asked_again() {
        struct Busy(u32);
        impl Transport for Busy {
            fn execute(
                &mut self,
                cdb: &[u8],
                _: Data<'_>,
                _: Duration,
            ) -> std::result::Result<usize, ScsiError> {
                if self.0 == 0 {
                    return Ok(0);
                }
                self.0 -= 1;
                Err(ScsiError {
                    opcode: cdb[0],
                    sense: Some(Sense::new(2, 4, 8)),
                    detail: String::new(),
                })
            }
        }
        let mut mmc = Mmc::new(Busy(2));
        mmc.poll = Duration::ZERO;
        mmc.wait_ready().unwrap();
        assert_eq!(mmc.transport.0, 0);
    }

    #[test]
    fn bytes_not_sent_read_as_zero() {
        assert_eq!(be16(&[1], 0), 0x0100);
        assert_eq!(be32(&[], 0), 0);
    }
}
