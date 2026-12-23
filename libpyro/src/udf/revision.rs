//! The revisions of UDF that pyro writes.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revision {
    /// What DVD-Video and every system read.
    V102,
    /// Blu-ray video's: descriptors and directories in a metadata partition.
    V250,
    V260,
}

impl Revision {
    /// As the volume states it, in binary coded decimal.
    pub(super) fn number(self) -> u16 {
        match self {
            Revision::V102 => 0x0102,
            Revision::V250 => 0x0250,
            Revision::V260 => 0x0260,
        }
    }

    pub(crate) fn has_metadata(self) -> bool {
        self != Revision::V102
    }

    /// The edition of ECMA-167: the recognised name and the tags' version.
    pub(super) fn edition(self) -> (&'static [u8; 5], u16) {
        if self.has_metadata() {
            (b"NSR03", 3)
        } else {
            (b"NSR02", 2)
        }
    }
}
