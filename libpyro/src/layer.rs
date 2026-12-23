//! Where a dual layer DVD+R changes to its second layer.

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
    if disc.profile != Profile::DvdPlusRDl || disc.status != Status::Blank {
        return Err(Error::Unsupported(
            "a layer break can only be set on a blank DVD+R DL".into(),
        ));
    }
    let largest = drive.mmc.read_layer_capacity()?;
    fits(at, sectors, largest)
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
