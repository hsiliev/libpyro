//! Where a dual layer recordable DVD changes to its second layer.

use crate::disc::{Disc, Profile, Status};
use crate::drive::Drive;
use crate::scsi::Transport;
use crate::{Error, Result};

/// The break has to fall between two ECC blocks.
const BLOCK: u32 = 16;

/// Refuses a layer break at `at` for an image of `sectors` sectors.
pub(crate) fn check<T: Transport>(
    drive: &mut Drive<T>,
    disc: &Disc,
    sectors: u32,
    at: u32,
) -> Result<()> {
    if format(disc.profile).is_none() || disc.status != Status::Blank {
        return Err(Error::Unsupported(
            "a layer break can only be set on a blank DVD+R DL or DVD-R DL".into(),
        ));
    }
    let largest = drive.mmc.read_layer_capacity()?;
    fits(at, sectors, largest)
}

/// The SEND DISC STRUCTURE format that sets the break: the layer boundary of a
/// DVD+R DL, the shifted middle area of a DVD-R DL (MMC-6 6.36.3.2).
fn format(profile: Profile) -> Option<u8> {
    match profile {
        Profile::DvdPlusRDl => Some(0x20),
        Profile::DvdRDl => Some(0x21),
        _ => None,
    }
}

/// Tells the drive where the second layer of a disc [`check`] took begins.
pub(crate) fn send<T: Transport>(drive: &mut Drive<T>, profile: Profile, at: u32) -> Result<()> {
    match format(profile) {
        Some(format) => drive.mmc.send_layer_break(format, at),
        None => Ok(()),
    }
}

/// `largest` is what the first layer holds.
fn fits(at: u32, sectors: u32, largest: u32) -> Result<()> {
    let refuse = |why: String| Err(Error::Input(why));
    if at == 0 || !at.is_multiple_of(BLOCK) {
        return refuse(format!("the layer break must be a multiple of {BLOCK}"));
    }
    if at > largest {
        return refuse(format!("the first layer holds {largest} sectors"));
    }
    if sectors <= at {
        return refuse(format!("{sectors} sectors fit in one layer"));
    }
    if sectors - at > at {
        return refuse("the second layer cannot hold more than the first".into());
    }
    Ok(())
}
