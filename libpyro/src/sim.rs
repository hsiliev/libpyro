//! A simulated drive: an in-memory disc that answers the commands libpyro
//! sends and rejects what a real drive would. For tests and dry runs. It is a
//! model of the MMC rules, so passing against it proves nothing about hardware.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::audio::AUDIO_SECTOR;
use crate::disc::{Family, Profile, Status};
use crate::scsi::{Data, ScsiError, Sense, Transport};
use crate::SECTOR;

#[derive(Debug)]
pub struct State {
    pub profile: Profile,
    pub code: u16,
    pub capacity: u32,
    pub status: Status,
    pub formatted: bool,
    pub sectors: HashMap<u32, Vec<u8>>,
    /// Next writable address of a sequential disc.
    pub next: u32,
    /// Number of the track not yet written.
    pub track: u16,
    pub sessions: u16,
    pub track_open: bool,
    pub write_page: Vec<u8>,
    pub incremental: bool,
    pub locked: bool,
    /// An open tray, and after how many looks the user pushes it in.
    pub tray: Option<Option<u32>>,
    /// What `tray` becomes on an eject.
    pub pushed_in_after: Option<u32>,
    pub finalized: bool,
    /// Operation code and first parameter bytes of every command.
    pub log: Vec<[u8; 3]>,
    /// Writes to answer "long write in progress" before accepting.
    pub busy_writes: u32,
    /// A write covering this address fails.
    pub bad_write: Option<u32>,
    /// A writer died: disc commands answer "long write" until the cache is
    /// flushed.
    pub pending_write: bool,
    /// Whether the drive can write session-at-once.
    pub mastering: bool,
    /// The format type and sectors of the last FORMAT UNIT.
    pub formatted_as: Option<(u8, u32)>,
    pub format_subtype: u8,
    /// Sectors past the capacity that writes still succeed on.
    pub overburnable: u32,
    /// Where the second layer was told to begin.
    pub layer_break: Option<u32>,
    /// CD-TEXT written to the lead-in, as its 18-byte packs.
    pub text: Vec<u8>,
    /// The cue sheet of a session-at-once write.
    pub cue: Vec<u8>,
    /// Samples by which the drive reads audio late.
    pub read_offset: i32,
    /// Write speeds in kB/s the drive reports; none: it cannot say.
    pub speeds: Vec<u32>,
    /// Where the last complete session and the one being written start.
    pub sessions_at: (u32, u32),
}

/// A handle to a simulated drive; clones share the same disc.
#[derive(Clone)]
pub struct SimDrive(pub Arc<Mutex<State>>);

impl SimDrive {
    /// A drive with an empty, unformatted disc of `capacity` sectors.
    pub fn new(code: u16, capacity: u32) -> SimDrive {
        let mut write_page = vec![0; 0x34];
        write_page[0] = 0x05;
        write_page[1] = 0x32;
        SimDrive(Arc::new(Mutex::new(State {
            profile: Profile::from_code(code),
            code,
            capacity,
            status: Status::Blank,
            formatted: false,
            sectors: HashMap::new(),
            next: 0,
            track: 1,
            sessions: 0,
            track_open: false,
            write_page,
            incremental: true,
            locked: false,
            tray: None,
            pushed_in_after: Some(0),
            finalized: false,
            log: Vec::new(),
            busy_writes: 0,
            bad_write: None,
            pending_write: false,
            mastering: true,
            formatted_as: None,
            format_subtype: 0,
            layer_break: None,
            overburnable: 0,
            text: Vec::new(),
            cue: Vec::new(),
            read_offset: 0,
            speeds: Vec::new(),
            sessions_at: (0, 0),
        })))
    }

    pub fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().expect("simulator state")
    }
}

const INVALID_FIELD: Sense = Sense::new(5, 0x24, 0);
const BAD_ADDRESS: Sense = Sense::new(5, 0x21, 0);
const WRONG_MODE: Sense = Sense::new(5, 0x64, 0);
const UNSUPPORTED: Sense = Sense::new(5, 0x20, 0);
const LONG_WRITE: Sense = Sense::new(2, 4, 8);

fn put(out: &mut [u8], data: &[u8]) -> usize {
    let n = out.len().min(data.len());
    out[..n].copy_from_slice(&data[..n]);
    n
}

fn be(d: &[u8]) -> u32 {
    d.iter().fold(0, |v, &b| v << 8 | u32::from(b))
}

impl State {
    fn command(&mut self, cdb: &[u8], data: Data<'_>) -> Result<usize, Sense> {
        match data {
            Data::In(out) => self.data_in(cdb, out),
            Data::Out(list) => self.data_out(cdb, list),
            Data::None => self.no_data(cdb).map(|()| 0),
        }
    }

    fn data_in(&mut self, cdb: &[u8], out: &mut [u8]) -> Result<usize, Sense> {
        match cdb[0] {
            0x28 => return self.read(be(&cdb[2..6]), out),
            0xbe => return self.read_audio(be(&cdb[2..6]), out),
            0x52 => self.check_track_number(be(&cdb[2..6]))?,
            _ => {}
        }
        let reply = self.answer(cdb)?;
        Ok(put(out, &reply))
    }

    /// The reply to a command that reads no sectors.
    fn answer(&mut self, cdb: &[u8]) -> Result<Vec<u8>, Sense> {
        Ok(match (cdb[0], cdb[2] & 0x0f) {
            (0x43, 4) => atip(),
            (0x43, 5) => {
                let length = (self.text.len() as u16 + 2).to_be_bytes();
                [&length[..], &[0, 0], &self.text].concat()
            }
            // Each layer holds half.
            (0xad, _) if cdb[7] == 0x20 => {
                let layer = (self.capacity / 2).to_be_bytes();
                [&[0, 10, 0, 0, 0, 0, 0, 0][..], &layer].concat()
            }
            (0xac, _) if cdb[10] == 3 => self.write_speeds()?,
            (opcode, _) => self.reply(opcode)?,
        })
    }

    /// GET PERFORMANCE: a header and a 16 byte descriptor for each speed.
    fn write_speeds(&self) -> Result<Vec<u8>, Sense> {
        if self.speeds.is_empty() {
            return Err(UNSUPPORTED);
        }
        let mut d = vec![0; 8];
        for speed in &self.speeds {
            d.extend_from_slice(&[0; 12]);
            d.extend_from_slice(&speed.to_be_bytes());
        }
        let len = d.len() as u32 - 4;
        d[..4].copy_from_slice(&len.to_be_bytes());
        Ok(d)
    }

    /// The parameter data of a command that asks about the drive or disc.
    fn session_information(&self) -> Vec<u8> {
        let start = self.sessions_at.0.to_be_bytes();
        [&[0, 10, 1, 1, 0, 0x14, 1, 0][..], &start].concat()
    }

    fn about_the_disc(&self, opcode: u8) -> Result<Vec<u8>, Sense> {
        Ok(match opcode {
            0x51 => self.disc_information()?,
            0x52 => self.track_information(),
            0x23 => self.format_capacities(),
            0x25 => self.written_capacity(),
            0x43 => self.session_information(),
            _ => return Err(UNSUPPORTED),
        })
    }

    /// READ CAPACITY: the last sector with data, and the sector size.
    fn written_capacity(&self) -> Vec<u8> {
        let last = self.sectors.keys().max().copied().unwrap_or(0);
        [last.to_be_bytes(), (SECTOR as u32).to_be_bytes()].concat()
    }

    fn reply(&self, opcode: u8) -> Result<Vec<u8>, Sense> {
        Ok(match opcode {
            0x12 => inquiry(),
            0x46 => self.configuration(),
            0x5a => [vec![0; 8], self.write_page.clone()].concat(),
            _ => return self.about_the_disc(opcode),
        })
    }

    fn data_out(&mut self, cdb: &[u8], list: &[u8]) -> Result<usize, Sense> {
        match cdb[0] {
            0x04 | 0xbf => self.lay_out_disc(cdb, list)?,
            0x55 => self.write_page = list.get(8..).ok_or(INVALID_FIELD)?.to_vec(),
            0x2a if self.session_at_once() => return self.write_on_cue(be(&cdb[2..6]), list),
            0x2a => return self.write(be(&cdb[2..6]), list),
            0x5d if self.session_at_once() => {
                self.text.clear();
                self.cue = list.to_vec();
                self.next = -150i32 as u32;
            }
            _ => return Err(UNSUPPORTED),
        }
        Ok(list.len())
    }

    fn no_data(&mut self, cdb: &[u8]) -> Result<(), Sense> {
        match cdb[0] {
            0x00 => return self.test_unit_ready(),
            0x53 | 0x54 | 0xbb => {}
            0x35 => self.flush(),
            0x5b => return self.close(cdb),
            0xa1 if self.profile.can_blank() => self.blank(cdb[1] & 7 != 0),
            0x1e => self.locked = cdb[4] & 1 != 0,
            0x1b => return self.start_stop(cdb[4]),
            _ => return Err(UNSUPPORTED),
        }
        Ok(())
    }

    fn configuration(&self) -> Vec<u8> {
        let mut d = vec![0; 8];
        d[6..8].copy_from_slice(&self.code.to_be_bytes());
        d.extend_from_slice(&[0, 0x21, u8::from(self.incremental), 0]);
        if self.profile.family() == Family::Cd {
            d.extend_from_slice(&[0, 0x2e, u8::from(self.mastering), 0]);
        }
        let len = d.len() as u32 - 4;
        d[..4].copy_from_slice(&len.to_be_bytes());
        d
    }

    fn disc_information(&self) -> Result<Vec<u8>, Sense> {
        if self.pending_write {
            return Err(LONG_WRITE);
        }
        let mut d = vec![0; 34];
        d[2] = match self.status {
            Status::Blank => 0,
            Status::Appendable => 1,
            _ => 2,
        } | u8::from(self.profile.can_blank()) << 4
            | u8::from(self.track_open) << 2;
        d[4] = self.sessions as u8 + 1;
        d[6] = self.invisible_track() as u8;
        Ok(d)
    }

    /// The number of the track not yet written: it follows an open one.
    fn invisible_track(&self) -> u16 {
        self.track + u16::from(self.track_open)
    }

    /// Only a CD takes FFh for the track not yet written. A DVD-R refused it;
    /// that DVD+R and BD-R do too is inferred from MMC.
    fn check_track_number(&self, number: u32) -> Result<(), Sense> {
        let sequential = matches!(self.profile.family(), Family::DvdMinus | Family::AppendOnly);
        if sequential && number != u32::from(self.invisible_track()) {
            return Err(INVALID_FIELD);
        }
        Ok(())
    }

    fn track_information(&self) -> Vec<u8> {
        let mut d = vec![0; 36];
        d[7] = 1; // next writable address is valid
        d[12..16].copy_from_slice(&self.next.to_be_bytes());
        d[16..20].copy_from_slice(&(self.capacity - self.next).to_be_bytes());
        d
    }

    fn format_capacities(&self) -> Vec<u8> {
        let kind = match self.profile {
            Profile::DvdPlusRw | Profile::DvdPlusRwDl => 0x26,
            Profile::DvdRwOverwrite => 0x15,
            Profile::BdRe => 0x30,
            _ => 0,
        };
        let mut offered = vec![(kind, self.capacity)];
        if self.profile == Profile::BdRe {
            // Larger spare areas, and none.
            offered.extend([(0x30, self.capacity * 9 / 10), (0x31, self.capacity)]);
        }
        if self.profile == Profile::BdRSequential {
            // Two sizes of spare area that can be asked for.
            offered.extend([
                (0x32, self.capacity * 19 / 20),
                (0x32, self.capacity * 9 / 10),
            ]);
        }
        let length = 8 + 8 * offered.len() as u8;
        let mut d = vec![0, 0, 0, length];
        d.extend_from_slice(&self.capacity.to_be_bytes());
        d.extend_from_slice(&[if self.formatted { 2 } else { 1 }, 0, 8, 0]);
        for (kind, sectors) in offered {
            d.extend_from_slice(&sectors.to_be_bytes());
            d.extend_from_slice(&[kind << 2, 0, 0, 0]);
        }
        d
    }

    fn read(&self, lba: u32, out: &mut [u8]) -> Result<usize, Sense> {
        for (i, sector) in out.chunks_mut(SECTOR).enumerate() {
            let stored = self.sectors.get(&(lba + i as u32));
            sector.copy_from_slice(stored.ok_or(Sense::new(3, 0x11, 5))?);
        }
        Ok(out.len())
    }

    fn session_at_once(&self) -> bool {
        self.profile.family() == Family::Cd && self.write_page[2] & 0x0f == 2
    }

    /// The address of the lead-out, from the last cue sheet entry.
    fn cue_end(&self) -> u32 {
        let msf = self.cue.rchunks(8).next().unwrap_or(&[0; 8]);
        (u32::from(msf[5]) * 60 + u32::from(msf[6])) * 75 + u32::from(msf[7]) - 150
    }

    fn write_audio(&mut self, lba: u32, data: &[u8]) -> Result<usize, Sense> {
        if self.cue.is_empty() || lba != self.next {
            return Err(BAD_ADDRESS);
        }
        self.next = lba.wrapping_add((data.len() / AUDIO_SECTOR) as u32);
        if self.write_page[2] & 0x10 == 0 {
            self.track_open = true;
            for (i, sector) in data.chunks(AUDIO_SECTOR).enumerate() {
                self.sectors
                    .insert(lba.wrapping_add(i as u32), sector.to_vec());
            }
        }
        Ok(data.len())
    }

    /// FORMAT UNIT, or SEND DISC STRUCTURE with a layer boundary.
    fn take_format(&mut self, list: &[u8]) -> Result<(), Sense> {
        let entry = list.get(4..9).ok_or(INVALID_FIELD)?;
        self.formatted = true;
        self.formatted_as = Some((entry[4] >> 2, be(&entry[..4])));
        self.format_subtype = entry[4] & 3;
        Ok(())
    }

    fn lay_out_disc(&mut self, cdb: &[u8], list: &[u8]) -> Result<(), Sense> {
        match cdb[0] {
            0x04 if self.profile.family() == Family::Overwritable => {
                self.sectors.clear();
                self.take_format(list)?;
            }
            0x04 if self.profile == Profile::BdRSequential => self.take_format(list)?,
            // Each kind of dual layer disc takes its own format.
            0xbf if cdb[7] == 0x20 + u8::from(self.profile == Profile::DvdRDl) => {
                self.layer_break = Some(be(list.get(8..12).ok_or(INVALID_FIELD)?));
            }
            _ => return Err(UNSUPPORTED),
        }
        Ok(())
    }

    /// A session-at-once write: the lead-in before -150, else the programme.
    fn write_on_cue(&mut self, lba: u32, data: &[u8]) -> Result<usize, Sense> {
        match lba as i32 {
            ..-150 => self.write_text(data),
            _ => self.write_audio(lba, data),
        }
    }

    /// Keeps the packs of the first repetition of the lead-in.
    fn write_text(&mut self, data: &[u8]) -> Result<usize, Sense> {
        if self.cue.get(3) != Some(&0x41) {
            return Err(INVALID_FIELD);
        }
        if self.text.is_empty() {
            let bytes: Vec<u8> = data
                .chunks(4)
                .flat_map(|c| {
                    let all = c.iter().fold(0u32, |a, &b| a << 6 | u32::from(b));
                    [(all >> 16) as u8, (all >> 8) as u8, all as u8]
                })
                .collect();
            let packs = bytes.as_chunks::<18>().0;
            let again = packs.iter().skip(1).position(|p| p == &packs[0]);
            let count = again.map_or(packs.len(), |at| at + 1);
            self.text = packs[..count].concat();
        }
        Ok(data.len())
    }

    /// SYNCHRONIZE CACHE: a session-at-once write that reached the lead-out is
    /// complete.
    fn flush(&mut self) {
        self.pending_write = false;
        if self.session_at_once() && self.track_open && self.next == self.cue_end() {
            self.track_open = false;
            self.sessions = 1;
            self.status = if self.write_page[3] & 0xc0 == 0xc0 {
                Status::Appendable
            } else {
                Status::Complete
            };
        }
    }

    fn read_audio(&self, lba: u32, out: &mut [u8]) -> Result<usize, Sense> {
        let size = AUDIO_SECTOR as i64;
        if (0..out.len() / AUDIO_SECTOR).any(|i| !self.sectors.contains_key(&(lba + i as u32))) {
            return Err(Sense::new(3, 0x11, 5));
        }
        let first = i64::from(lba) * size + i64::from(self.read_offset) * 4;
        for (at, byte) in (first..).zip(out.iter_mut()) {
            let sector = self.sectors.get(&(at.div_euclid(size) as u32));
            *byte = sector.map_or(0, |s| s[at.rem_euclid(size) as usize]);
        }
        Ok(out.len())
    }

    fn close(&mut self, cdb: &[u8]) -> Result<(), Sense> {
        match cdb[2] {
            0 => Ok(()),
            1 => self.close_track(u16::from_be_bytes([cdb[4], cdb[5]])),
            2 => self.close_session(),
            6 => {
                self.status = Status::Complete;
                self.finalized = true;
                Ok(())
            }
            _ => Err(INVALID_FIELD),
        }
    }

    fn close_track(&mut self, track: u16) -> Result<(), Sense> {
        if track != self.track {
            return Err(INVALID_FIELD);
        }
        if self.track_open {
            self.track_open = false;
            self.track += 1;
        }
        Ok(())
    }

    fn close_session(&mut self) -> Result<(), Sense> {
        let family = self.profile.family();
        if family == Family::Overwritable {
            return Ok(());
        }
        if self.track_open {
            return Err(Sense::new(5, 0x72, 3));
        }
        self.sessions += 1;
        let open = family == Family::AppendOnly || self.write_page[3] & 0xc0 == 0xc0;
        self.status = if open {
            Status::Appendable
        } else {
            Status::Complete
        };
        // Lead-out and lead-in of the sessions.
        self.next += 64;
        self.sessions_at = (self.sessions_at.1, self.next);
        Ok(())
    }

    fn blank(&mut self, minimal: bool) {
        self.sectors.clear();
        self.status = Status::Blank;
        (self.next, self.track, self.sessions) = (0, 1, 0);
        self.sessions_at = (0, 0);
        self.incremental = !minimal;
    }

    fn test_unit_ready(&mut self) -> Result<(), Sense> {
        self.tray = match self.tray {
            None | Some(Some(0)) => None,
            Some(left) => {
                self.tray = Some(left.map(|looks| looks - 1));
                return Err(Sense::new(2, 0x3a, 2));
            }
        };
        Ok(())
    }

    fn start_stop(&mut self, action: u8) -> Result<(), Sense> {
        if self.locked && action == 2 {
            return Err(Sense::new(5, 0x53, 2));
        }
        match action {
            2 => self.tray = Some(self.pushed_in_after),
            3 => self.tray = None,
            _ => {}
        }
        Ok(())
    }

    fn write(&mut self, lba: u32, data: &[u8]) -> Result<usize, Sense> {
        let count = (data.len() / SECTOR) as u32;
        self.check_write(lba, count)?;
        if !matches!(self.profile.family(), Family::Overwritable) {
            self.next += count;
            if self.write_page[2] & 0x10 != 0 {
                return Ok(data.len()); // test write: the laser stays off
            }
            self.status = Status::Appendable;
            self.track_open = true;
        }
        for (i, sector) in data.chunks(SECTOR).enumerate() {
            self.sectors.insert(lba + i as u32, sector.to_vec());
        }
        Ok(data.len())
    }

    /// Rejects a write a real drive would reject.
    fn check_write(&mut self, lba: u32, count: u32) -> Result<(), Sense> {
        if self.busy_writes > 0 {
            self.busy_writes -= 1;
            return Err(LONG_WRITE);
        }
        if self
            .bad_write
            .is_some_and(|b| (lba..lba + count).contains(&b))
        {
            return Err(Sense::new(3, 0x0c, 0));
        }
        let room = u64::from(self.capacity) + u64::from(self.overburnable);
        if u64::from(lba) + u64::from(count) > room {
            return Err(BAD_ADDRESS);
        }
        self.check_mode(lba)?;
        self.check_alignment(lba, count)
    }

    fn check_mode(&self, lba: u32) -> Result<(), Sense> {
        match self.profile.family() {
            Family::Overwritable if self.formatted => return Ok(()),
            Family::Overwritable | Family::ReadOnly => return Err(WRONG_MODE),
            _ if self.status == Status::Complete => return Err(WRONG_MODE),
            _ if lba != self.next => return Err(BAD_ADDRESS),
            _ => {}
        }
        self.check_write_type()
    }

    /// The write type in mode page 05h must suit the disc.
    fn check_write_type(&self) -> Result<(), Sense> {
        let write_type = self.write_page[2] & 0x0f;
        match self.profile.family() {
            Family::Cd if write_type != 1 => Err(WRONG_MODE),
            Family::DvdMinus if !matches!(write_type, 0 | 2) => Err(WRONG_MODE),
            _ => Ok(()),
        }
    }

    fn check_alignment(&self, lba: u32, count: u32) -> Result<(), Sense> {
        let family = self.profile.family();
        let block = match (family, self.profile.is_bd()) {
            (Family::Cd, _) => 1,
            (_, true) => 32,
            _ => 16,
        };
        let start_ok = family == Family::AppendOnly || lba.is_multiple_of(block);
        if start_ok && count.is_multiple_of(block) {
            Ok(())
        } else {
            Err(INVALID_FIELD)
        }
    }
}

/// ATIP of a CD-R: the lead-in starts at 97:27:00.
fn atip() -> Vec<u8> {
    let mut d = vec![0; 28];
    d[8..11].copy_from_slice(&[97, 27, 0]);
    d
}

fn inquiry() -> Vec<u8> {
    let mut d = vec![b' '; 36];
    d[0] = 5;
    d[8..16].copy_from_slice(b"PYRO    ");
    d[16..32].copy_from_slice(b"SIMULATOR       ");
    d[32..36].copy_from_slice(b"1.0 ");
    d
}

impl Transport for SimDrive {
    fn execute(
        &mut self,
        cdb: &[u8],
        data: Data<'_>,
        _timeout: Duration,
    ) -> Result<usize, ScsiError> {
        let mut state = self.state();
        let entry = std::array::from_fn(|i| *cdb.get(i).unwrap_or(&0));
        state.log.push(entry);
        state.command(cdb, data).map_err(|sense| ScsiError {
            opcode: cdb[0],
            sense: Some(sense),
            detail: String::new(),
        })
    }
}
