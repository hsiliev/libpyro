//! What is in the drive: disc type, state and free space.

use std::fmt;

use crate::mmc::{be16, be32, Mmc};
use crate::scsi::Transport;
use crate::{Error, Result};

/// The current MMC profile, which names the kind of disc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    CdRom,
    CdR,
    CdRw,
    DvdRom,
    DvdR,
    DvdRam,
    DvdRwOverwrite,
    DvdRwSequential,
    DvdRDl,
    DvdPlusRw,
    DvdPlusR,
    DvdPlusRwDl,
    DvdPlusRDl,
    BdRom,
    BdRSequential,
    BdRRandom,
    BdRe,
    Other(u16),
}

/// How a disc is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// CD-R and CD-RW: sessions of tracks.
    Cd,
    /// DVD-R and sequential DVD-RW: write strategy set in mode page 05h.
    DvdMinus,
    /// DVD+R and BD-R: tracks appended without mode page 05h.
    AppendOnly,
    /// Rewritten in place, like a disk.
    Overwritable,
    ReadOnly,
}

/// Code and name of every profile libpyro knows.
const PROFILES: [(u16, Profile, &str); 18] = {
    use Profile::*;
    [
        (0x08, CdRom, "CD-ROM"),
        (0x09, CdR, "CD-R"),
        (0x0a, CdRw, "CD-RW"),
        (0x10, DvdRom, "DVD-ROM"),
        (0x11, DvdR, "DVD-R"),
        (0x12, DvdRam, "DVD-RAM"),
        (0x13, DvdRwOverwrite, "DVD-RW (restricted overwrite)"),
        (0x14, DvdRwSequential, "DVD-RW (sequential)"),
        (0x15, DvdRDl, "DVD-R DL"),
        (0x16, DvdRDl, "DVD-R DL"),
        (0x1a, DvdPlusRw, "DVD+RW"),
        (0x1b, DvdPlusR, "DVD+R"),
        (0x2a, DvdPlusRwDl, "DVD+RW DL"),
        (0x2b, DvdPlusRDl, "DVD+R DL"),
        (0x40, BdRom, "BD-ROM"),
        (0x41, BdRSequential, "BD-R"),
        (0x42, BdRRandom, "BD-R (random recording)"),
        (0x43, BdRe, "BD-RE"),
    ]
};

impl Profile {
    pub fn from_code(code: u16) -> Profile {
        PROFILES
            .iter()
            .find(|p| p.0 == code)
            .map_or(Profile::Other(code), |p| p.1)
    }

    pub fn family(self) -> Family {
        use Profile::*;
        match self {
            CdR | CdRw => Family::Cd,
            DvdR | DvdRDl | DvdRwSequential => Family::DvdMinus,
            DvdPlusR | DvdPlusRDl | BdRSequential => Family::AppendOnly,
            DvdRam | DvdRwOverwrite | DvdPlusRw | DvdPlusRwDl | BdRe => Family::Overwritable,
            // BD-R in random recording mode is not handled.
            CdRom | DvdRom | BdRom | BdRRandom | Other(_) => Family::ReadOnly,
        }
    }

    pub fn is_bd(self) -> bool {
        use Profile::*;
        matches!(self, BdRom | BdRSequential | BdRRandom | BdRe)
    }

    pub fn can_blank(self) -> bool {
        matches!(
            self,
            Profile::CdRw | Profile::DvdRwSequential | Profile::DvdRwOverwrite
        )
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Profile::Other(c) => write!(f, "profile {c:#06x}"),
            known => f.write_str(PROFILES.iter().find(|p| p.1 == *known).map_or("", |p| p.2)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Blank,
    Appendable,
    Complete,
    Other,
}

#[derive(Debug, Clone, Copy)]
pub struct Disc {
    pub profile: Profile,
    pub status: Status,
    pub erasable: bool,
    /// The last session holds tracks and was never closed, as after a
    /// cancelled or crashed burn.
    pub interrupted: bool,
    pub sessions: u16,
    pub last_track: u16,
    /// Sectors a new write can use: the free space of an appendable disc, or
    /// the whole capacity of an overwritable one.
    pub free_sectors: u32,
    /// Where the next write starts.
    pub next_address: u32,
    /// False for an overwritable disc that has never been formatted.
    pub formatted: bool,
}

/// Reads the current profile and disc state. Changes nothing.
pub fn read<T: Transport>(mmc: &mut Mmc<T>) -> Result<Disc> {
    let config = mmc.get_configuration()?;
    let code = be16(&config, 6);
    if code == 0 {
        return Err(Error::Media(
            "no disc, or one the drive cannot identify".into(),
        ));
    }
    let info = mmc.read_disc_information()?;
    let mut disc = parse_information(Profile::from_code(code), &info);
    match disc.profile.family() {
        Family::Overwritable => overwritable_space(mmc, &mut disc)?,
        Family::ReadOnly => {}
        _ => sequential_space(mmc, &mut disc)?,
    }
    Ok(disc)
}

/// What READ DISC INFORMATION says; the free space is filled in later.
fn parse_information(profile: Profile, info: &[u8]) -> Disc {
    let byte = |at: usize| *info.get(at).unwrap_or(&0);
    let flags = byte(2);
    Disc {
        profile,
        status: [
            Status::Blank,
            Status::Appendable,
            Status::Complete,
            Status::Other,
        ][usize::from(flags & 3)],
        erasable: flags & 0x10 != 0,
        interrupted: (flags >> 2) & 3 == 1,
        sessions: u16::from_be_bytes([byte(9), byte(4)]),
        last_track: u16::from_be_bytes([byte(11), byte(6)]),
        free_sectors: 0,
        next_address: 0,
        formatted: true,
    }
}

fn overwritable_space<T: Transport>(mmc: &mut Mmc<T>, disc: &mut Disc) -> Result<()> {
    let caps = mmc.read_format_capacities()?;
    // Current/maximum capacity descriptor follows the 4-byte header.
    disc.formatted = caps.get(8).is_some_and(|b| b & 3 == 2);
    let current = be32(&caps, 4);
    // A partly formatted DVD+RW reports only the part formatted so far as
    // current, so it needs the largest formattable size.
    disc.free_sectors = if disc.formatted && disc.profile != Profile::DvdPlusRw {
        current
    } else {
        formattable(&caps)
            .map(|f| f.sectors)
            .fold(current, u32::max)
    };
    Ok(())
}

fn sequential_space<T: Transport>(mmc: &mut Mmc<T>, disc: &mut Disc) -> Result<()> {
    if matches!(disc.status, Status::Blank | Status::Appendable) {
        // FFh stands for the track not yet written on a CD only; elsewhere
        // it goes by its number, the last one.
        let number = if disc.profile.family() == Family::Cd {
            0xff
        } else {
            u32::from(disc.last_track)
        };
        let track = mmc.read_track_information(number)?;
        if track.get(7).is_some_and(|b| b & 1 != 0) {
            disc.next_address = be32(&track, 12);
        }
        disc.free_sectors = be32(&track, 16);
    }
    Ok(())
}

/// A format the drive offers for the disc.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Format {
    pub sectors: u32,
    pub kind: u8,
    pub parameter: u32,
}

pub(crate) fn formattable(caps: &[u8]) -> impl Iterator<Item = Format> + '_ {
    let len = usize::from(*caps.get(3).unwrap_or(&0));
    caps.get(12..(4 + len).min(caps.len()))
        .unwrap_or(&[])
        .as_chunks::<8>()
        .0
        .iter()
        .map(|d| Format {
            sectors: be32(d, 0),
            kind: d[4] >> 2,
            parameter: be32(d, 4) & 0x00ff_ffff,
        })
}
