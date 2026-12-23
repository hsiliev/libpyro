//! libpyro writes optical discs on Linux with its own code: MMC commands go to
//! the drive through `SG_IO`, and disc images are generated in process. It runs
//! no external burning program and links no burning or filesystem library.
//!
//! The entry points are [`drive::list`] and [`drive::Drive`] for drives,
//! [`image::IsoBuilder`] for images, and [`burn::burn`] to write one.
//!
//! Writing, blanking and formatting destroy data. The library does them only
//! when the caller asks for them by name.

pub mod audio;
pub mod burn;
pub mod config;
mod crc;
pub mod disc;
pub mod drive;
pub mod erase;
mod error;
mod grow;
pub mod image;
pub mod interrupt;
mod layer;
pub mod mmc;
mod pipeline;
pub mod scsi;
pub mod sgio;
pub mod sim;
pub mod udf;
pub mod verify;

pub use error::{Error, Result};

/// Size of a data sector in bytes.
pub const SECTOR: usize = 2048;
