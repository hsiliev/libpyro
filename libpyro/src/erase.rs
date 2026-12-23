//! Blanking and formatting. Both destroy what is on the disc.

use crate::disc::{formattable, Disc, Family, Format, Profile, Status};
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

/// How much of a BD-RE or BD-R is set aside to stand in for defective sectors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Spare {
    /// The drive's first choice.
    #[default]
    Default,
    /// No defect management: all of the disc, and no checking of writes. On a
    /// BD-R that is not formatting it at all.
    None,
    /// The smallest and the largest spare areas the drive offers.
    Least,
    Most,
}

const BD_RE_SPARES: u8 = 0x30;
const BD_RE_NO_SPARES: u8 = 0x31;

const BD_R_DEFAULT: u8 = 0x00;
const BD_R_SPARES: u8 = 0x32;
/// Sequential recording without pseudo-overwrite, a BD-R's format subtype.
const BD_R_PLAIN: u8 = 1;

/// The format types for the disc's default, and the one whose size says how
/// large the spare areas are.
fn kinds(profile: Profile, spare: Spare) -> Result<(&'static [u8], u8)> {
    Ok(match profile {
        Profile::BdRe => (wanted_formats(profile), BD_RE_SPARES),
        Profile::BdRSequential => (&[BD_R_DEFAULT], BD_R_SPARES),
        _ if spare != Spare::Default => {
            return Err(Error::Unsupported(format!(
                "spare areas can be chosen on a BD-RE or BD-R, not a {profile}"
            )));
        }
        _ => (wanted_formats(profile), 0),
    })
}

/// The format to use among those the drive offers.
fn choose(caps: &[u8], profile: Profile, spare: Spare) -> Result<Format> {
    let (default, sized) = kinds(profile, spare)?;
    let of = |kind| formattable(caps).filter(move |f| f.kind == kind);
    match spare {
        Spare::Default => default.iter().find_map(|&k| of(k).next()),
        Spare::None if profile == Profile::BdRSequential => {
            return Err(Error::Unsupported(
                "a BD-R has no spare areas without formatting: just write to it".into(),
            ));
        }
        Spare::None => of(BD_RE_NO_SPARES).next(),
        // More spare sectors leave fewer for data.
        Spare::Least => of(sized).max_by_key(|f| f.sectors),
        Spare::Most => of(sized).min_by_key(|f| f.sectors),
    }
    .ok_or_else(|| Error::Unsupported(format!("the drive offers no such format for {profile}")))
}

/// Refuses a disc that formatting cannot be done to.
fn check_formattable(disc: &Disc, caps: &[u8]) -> Result<()> {
    if disc.profile.family() == Family::Overwritable {
        return Ok(());
    }
    let refuse = |why: &str| Err(Error::Media(format!("the {} {why}", disc.profile)));
    if disc.profile != Profile::BdRSequential {
        return refuse("is not formatted");
    }
    if disc.status != Status::Blank {
        return refuse("can only be formatted while blank");
    }
    // The current capacity descriptor says whether it is formatted.
    if caps.get(8).is_some_and(|b| b & 3 == 2) {
        return refuse("is formatted already, which can be done once");
    }
    Ok(())
}

/// Formats an overwritable disc, or a blank BD-R to give it spare areas, which
/// cannot be undone. A DVD+RW format continues in the background and is
/// completed or stopped when the disc is written.
pub fn format<T: Transport>(drive: &mut Drive<T>, spare: Spare) -> Result<()> {
    let disc = drive.disc()?;
    let caps = drive.mmc.read_format_capacities()?;
    check_formattable(&disc, &caps)?;
    let chosen = choose(&caps, disc.profile, spare)?;
    let (sectors, parameter) = if chosen.kind == 0x26 {
        (u32::MAX, 0)
    } else {
        (chosen.sectors, chosen.parameter)
    };
    let subtype = u8::from(disc.profile == Profile::BdRSequential) * BD_R_PLAIN;
    drive.mmc.format(sectors, chosen.kind, subtype, parameter)?;
    // A background format reports ready long before it is complete.
    drive.mmc.wait_ready()
}
