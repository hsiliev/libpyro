//! UDF (ECMA-167 as profiled by OSTA UDF): reading volumes.

mod partition;
mod read;
mod revision;
pub(crate) mod tag;
mod write;

/// The sector a volume's first anchor is in.
pub(crate) const ANCHOR: u32 = 256;
/// The identifier in the tag of an anchor.
pub(crate) const ANCHOR_TAG: u16 = 2;
/// The identifiers that make a volume be recognised as UDF.
pub(crate) const RECOGNITION: [&[u8]; 4] = [b"BEA01", b"NSR02", b"NSR03", b"TEA01"];

pub(crate) use read::unix_time;
pub use read::{Entry, Extent, Kind, Sectors, Volume};
pub use revision::Revision;
pub(crate) use write::{Info, Node, NodeKind, Tree, PARTITION};
