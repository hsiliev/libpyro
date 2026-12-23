//! Blanking and formatting. Both destroy what is on the disc.

use crate::disc::{formattable, Family, Format, Profile};
use crate::drive::Drive;
use crate::scsi::Transport;
use crate::{Error, Result};

/// Blanks a CD-RW or DVD-RW. `quick` erases only the table of contents; a
/// quickly blanked DVD-RW accepts a single disc-at-once write only.
pub fn blank<T: Transport>(drive: &mut Drive<T>, quick: bool) -> Result<()> {
    let disc = drive.disc()?;
    if !disc.profile.can_blank() {
        return Err(Error::Media(format!("{} cannot be blanked", disc.profile)));
    }
    drive.mmc.prevent_removal(true)?;
    let result = drive.mmc.blank(quick);
    let unlock = drive.mmc.prevent_removal(false);
    result.and(unlock)
}

/// Format types in order of preference for each kind of disc.
fn wanted_formats(profile: Profile) -> &'static [u8] {
    match profile {
        Profile::DvdPlusRw | Profile::DvdPlusRwDl => &[0x26],
        Profile::DvdRwOverwrite => &[0x15, 0x00],
        Profile::BdRe => &[0x30, 0x31],
        _ => &[0x00],
    }
}

/// How much of a BD-RE is set aside to stand in for defective sectors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Spare {
    /// The drive's first choice.
    #[default]
    Default,
    /// No defect management: all of the disc, and no checking of writes.
    None,
    /// The smallest and the largest spare areas the drive offers.
    Least,
    Most,
}

const BD_RE_SPARES: u8 = 0x30;
const BD_RE_NO_SPARES: u8 = 0x31;

/// The format to use among those the drive offers.
fn choose(caps: &[u8], profile: Profile, spare: Spare) -> Result<Format> {
    if spare != Spare::Default && profile != Profile::BdRe {
        return Err(Error::Unsupported(format!(
            "spare areas can be chosen on a BD-RE, not a {profile}"
        )));
    }
    let of = |kind| formattable(caps).filter(move |f| f.kind == kind);
    match spare {
        Spare::Default => wanted_formats(profile).iter().find_map(|&k| of(k).next()),
        Spare::None => of(BD_RE_NO_SPARES).next(),
        // More spare sectors leave fewer for data.
        Spare::Least => of(BD_RE_SPARES).max_by_key(|f| f.sectors),
        Spare::Most => of(BD_RE_SPARES).min_by_key(|f| f.sectors),
    }
    .ok_or_else(|| Error::Unsupported(format!("the drive offers no such format for {profile}")))
}

/// Formats an overwritable disc. A DVD+RW format continues in the background
/// and is completed or stopped when the disc is written.
pub fn format<T: Transport>(drive: &mut Drive<T>, spare: Spare) -> Result<()> {
    let disc = drive.disc()?;
    if disc.profile.family() != Family::Overwritable {
        return Err(Error::Media(format!("{} is not formatted", disc.profile)));
    }
    let caps = drive.mmc.read_format_capacities()?;
    let chosen = choose(&caps, disc.profile, spare)?;
    let (sectors, parameter) = if chosen.kind == 0x26 {
        (u32::MAX, 0)
    } else {
        (chosen.sectors, chosen.parameter)
    };
    drive.mmc.format(sectors, chosen.kind, parameter)?;
    // A background format reports ready long before it is complete.
    drive.mmc.wait_ready()
}
