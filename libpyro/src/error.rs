use std::fmt;

use crate::scsi::ScsiError;

pub type Result<T> = std::result::Result<T, Error>;

/// Everything that can go wrong in libpyro.
#[derive(Debug)]
pub enum Error {
    /// A command sent to the drive failed.
    Scsi(ScsiError),
    Io(std::io::Error),
    /// The disc in the drive cannot take this job.
    Media(String),
    /// libpyro does not do this (yet) for this drive or disc.
    Unsupported(String),
    /// The caller's input is wrong.
    Input(String),
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Scsi(e) => e.fmt(f),
            Error::Io(e) => e.fmt(f),
            Error::Media(m) => write!(f, "disc: {m}"),
            Error::Unsupported(m) => write!(f, "not supported: {m}"),
            Error::Input(m) => f.write_str(m),
            Error::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<ScsiError> for Error {
    fn from(e: ScsiError) -> Self {
        Error::Scsi(e)
    }
}
