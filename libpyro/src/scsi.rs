//! The boundary between libpyro and a drive: one SCSI command at a time.

use std::fmt;
use std::time::Duration;

/// Data phase of a command.
pub enum Data<'a> {
    None,
    In(&'a mut [u8]),
    Out(&'a [u8]),
}

/// Sense key, additional sense code and qualifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sense {
    pub key: u8,
    pub asc: u8,
    pub ascq: u8,
}

impl Sense {
    pub const fn new(key: u8, asc: u8, ascq: u8) -> Self {
        Sense { key, asc, ascq }
    }

    /// Reads fixed (0x70/0x71) or descriptor (0x72/0x73) sense data.
    pub fn parse(buf: &[u8]) -> Option<Sense> {
        match buf.first()? & 0x7f {
            0x70 | 0x71 if buf.len() >= 14 => Some(Sense::new(buf[2] & 0x0f, buf[12], buf[13])),
            0x72 | 0x73 if buf.len() >= 4 => Some(Sense::new(buf[1] & 0x0f, buf[2], buf[3])),
            _ => None,
        }
    }

    /// The drive is busy and the same command should be sent again later.
    pub fn is_busy(self) -> bool {
        // NOT READY: becoming ready, format, operation or long write in progress.
        self.key == 2 && self.asc == 0x04 && matches!(self.ascq, 0x01 | 0x04 | 0x07 | 0x08)
    }

    pub fn is_no_medium(self) -> bool {
        self.key == 2 && self.asc == 0x3a
    }

    fn describe(self) -> &'static str {
        TEXTS
            .iter()
            .find(|(key, asc, ascq, _)| {
                *key == self.key
                    && asc.is_none_or(|a| a == self.asc)
                    && ascq.is_none_or(|q| q == self.ascq)
            })
            .map_or("drive error", |t| t.3)
    }
}

/// Sense key, ASC, ASCQ and text; `None` matches any value. First match wins.
const TEXTS: [(u8, Option<u8>, Option<u8>, &str); 18] = [
    (2, Some(0x3a), None, "no disc in the drive"),
    (2, Some(0x04), Some(0x08), "long write in progress"),
    (2, Some(0x04), None, "drive not ready"),
    (3, Some(0x0c), None, "write error"),
    (3, Some(0x11), None, "unreadable sector"),
    (3, Some(0x73), None, "power calibration failed"),
    (3, None, None, "medium error"),
    (4, None, None, "drive hardware error"),
    (5, Some(0x20), None, "command not supported"),
    (5, Some(0x21), None, "address out of range"),
    (5, Some(0x24), None, "invalid field in command"),
    (5, Some(0x26), None, "invalid parameter"),
    (5, Some(0x30), None, "incompatible disc"),
    (5, Some(0x53), Some(0x02), "medium removal prevented"),
    (5, Some(0x64), None, "illegal mode for this track"),
    (5, None, None, "illegal request"),
    (6, None, None, "disc or drive changed"),
    (7, None, None, "write protected"),
];

#[derive(Debug)]
pub struct ScsiError {
    /// Operation code of the failed command.
    pub opcode: u8,
    /// Absent when the transport failed before the drive could answer.
    pub sense: Option<Sense>,
    pub detail: String,
}

impl fmt::Display for ScsiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "command {:02X}h failed: ", self.opcode)?;
        match self.sense {
            Some(s) => write!(
                f,
                "{} (sense {:X}/{:02X}/{:02X})",
                s.describe(),
                s.key,
                s.asc,
                s.ascq
            ),
            None => f.write_str(&self.detail),
        }
    }
}

impl std::error::Error for ScsiError {}

/// Something that executes SCSI commands: a real drive or the simulated one.
pub trait Transport: Send {
    /// Executes `cdb` and returns the number of bytes transferred.
    fn execute(
        &mut self,
        cdb: &[u8],
        data: Data<'_>,
        timeout: Duration,
    ) -> Result<usize, ScsiError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fixed_and_descriptor_sense() {
        let mut fixed = [0u8; 18];
        fixed[0] = 0x70;
        fixed[2] = 0x02;
        fixed[12] = 0x04;
        fixed[13] = 0x08;
        let s = Sense::parse(&fixed).unwrap();
        assert_eq!(s, Sense::new(2, 4, 8));
        assert!(s.is_busy());
        assert_eq!(
            Sense::parse(&[0x72, 5, 0x24, 0]),
            Some(Sense::new(5, 0x24, 0))
        );
        assert_eq!(Sense::parse(&[0; 18]), None);
    }

    #[test]
    fn short_sense_and_other_states() {
        let mut fixed = [0u8; 14];
        fixed[0] = 0xf1;
        fixed[2] = 0x25;
        assert_eq!(Sense::parse(&fixed), Some(Sense::new(5, 0, 0)));
        assert_eq!(Sense::parse(&fixed[..13]), None);
        assert!(!Sense::new(3, 4, 8).is_busy());
        assert!(!Sense::new(2, 5, 8).is_busy());
        assert!(!Sense::new(2, 4, 2).is_busy());
    }
}
