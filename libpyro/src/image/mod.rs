//! Building disc images in process. An [`IsoImage`] is a stream of known
//! length, so it can be burned without writing an image file first.

mod boot;
mod compare;
mod contents;
mod dvdvideo;
mod import;
mod iso9660;
mod names;
mod relocate;
mod rockridge;
mod tree;

pub use boot::{Boot, Mbr, MbrStyle};
pub use compare::{Comparison, Difference, Step};
pub(crate) use contents::{copy_run, Borrowed};
pub use contents::{Contents, Item, Kind, Progress};
pub(crate) use iso9660::civil;
pub use iso9660::{IsoImage, Options, Placed, Video};
pub use tree::IsoBuilder;
