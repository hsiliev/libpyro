//! Finding drives and controlling them.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::audio::Pack;
use crate::config::{Config, Settings};
use crate::disc::{self, Disc};
use crate::mmc::{be16, sense_of, Mmc};
use crate::scsi::Transport;
use crate::sgio::SgDevice;
use crate::udf::Sectors;
use crate::{Error, Result};

/// A drive the kernel knows about, from sysfs; nothing is sent to it.
#[derive(Debug, Clone)]
pub struct DriveEntry {
    pub path: PathBuf,
    pub vendor: String,
    pub model: String,
    pub firmware: String,
}

/// Lists the optical drives of the system.
pub fn list() -> Result<Vec<DriveEntry>> {
    list_in(Path::new("/sys/block"))
}

fn list_in(block: &Path) -> Result<Vec<DriveEntry>> {
    let mut drives = Vec::new();
    for entry in fs::read_dir(block)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if !name.starts_with("sr") {
            continue;
        }
        let attr = |a: &str| {
            fs::read_to_string(block.join(&name).join("device").join(a))
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        drives.push(DriveEntry {
            path: Path::new("/dev").join(&name),
            vendor: attr("vendor"),
            model: attr("model"),
            firmware: attr("rev"),
        });
    }
    drives.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(drives)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub vendor: String,
    pub product: String,
    pub firmware: String,
}

/// Result of [`Drive::reload`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reload {
    Done,
    /// The tray is open and cannot close itself; the user must push it in.
    NeedsUser,
}

pub struct Drive<T: Transport> {
    pub mmc: Mmc<T>,
    pub identity: Identity,
    pub settings: Settings,
}

impl Drive<SgDevice> {
    /// Opens a drive for reading its state.
    pub fn open(path: &Path, config: &Config) -> Result<Self> {
        let mut drive = Drive::new(SgDevice::open(path, false)?, config)?;
        drive.allow_removal();
        Ok(drive)
    }

    /// Opens a drive for writing. Fails while the disc is mounted or another
    /// program holds the drive.
    pub fn open_exclusive(path: &Path, config: &Config) -> Result<Self> {
        let device = SgDevice::open(path, true).map_err(|e| busy_error(path, e))?;
        let mut drive = Drive::new(device, config)?;
        drive.allow_removal();
        Ok(drive)
    }
}

fn busy_error(path: &Path, e: std::io::Error) -> Error {
    if e.raw_os_error() != Some(libc::EBUSY) {
        return e.into();
    }
    Error::Media(format!(
        "{} is mounted or in use; unmount it first",
        path.display()
    ))
}

impl<T: Transport> Drive<T> {
    pub fn new(transport: T, config: &Config) -> Result<Self> {
        let mut mmc = Mmc::new(transport);
        let data = mmc.inquiry()?;
        if data.first().map(|b| b & 0x1f) != Some(5) {
            return Err(Error::Unsupported("not an optical drive".into()));
        }
        let text = |from: usize, to: usize| {
            String::from_utf8_lossy(data.get(from..to).unwrap_or_default())
                .trim_matches(|c: char| c.is_whitespace() || c == '\0')
                .to_string()
        };
        let identity = Identity {
            vendor: text(8, 16),
            product: text(16, 32),
            firmware: text(32, 36),
        };
        let settings = config.settings_for(&identity)?;
        Ok(Drive {
            mmc,
            identity,
            settings,
        })
    }

    /// Reads the disc's type and state.
    pub fn disc(&mut self) -> Result<Disc> {
        disc::read(&mut self.mmc)
    }

    /// The write speeds in kB/s for the loaded disc in this drive, slowest
    /// first; none if the drive cannot say.
    pub fn write_speeds(&mut self) -> Vec<u32> {
        self.mmc.write_speeds().unwrap_or_default()
    }

    /// The CD-TEXT packs of the disc; none if it has no text.
    pub fn cd_text(&mut self) -> Result<Vec<Pack>> {
        let data = self.mmc.read_cd_text()?;
        Ok(data.as_chunks().0.to_vec())
    }

    /// The sector where the last complete session of the disc starts; 0 on a
    /// disc without sessions.
    pub fn session_start(&mut self) -> u32 {
        // A drive that cannot say has one session, at the start.
        self.mmc.last_session_start().unwrap_or(0)
    }

    /// Whether the drive reports a feature as current for the loaded disc.
    pub(crate) fn has_current_feature(&mut self, code: u16) -> Result<bool> {
        let config = self.mmc.get_configuration()?;
        let mut at = 8;
        while at + 4 <= config.len() {
            if be16(&config, at) == code {
                return Ok(config[at + 2] & 1 != 0);
            }
            at += 4 + usize::from(config[at + 3]);
        }
        Ok(false)
    }

    /// Frees a drive still waiting for data from a writer that died: it answers
    /// "long write in progress" until its cache is flushed.
    pub fn recover_interrupted(&mut self) -> Result<bool> {
        match self.mmc.read_disc_information() {
            Err(e) if sense_of(&e).is_some_and(|s| (s.key, s.asc, s.ascq) == (2, 4, 8)) => {
                self.mmc.synchronize_cache()?;
                self.mmc.prevent_removal(false)?;
                Ok(true)
            }
            Err(e) => Err(e),
            Ok(_) => Ok(false),
        }
    }

    /// Lets the disc be removed again, undoing the door lock the system applies
    /// when the device is opened so it can hear the eject button. pyro locks the
    /// tray itself only while it writes (see `with_tray_locked`), so opening a
    /// drive for reading or planning frees it first: the tray stays usable until
    /// the real write starts. Best-effort: a drive that will not allow it is left
    /// as it is. (The system lock on open is inferred from drives seen, not all.)
    pub fn allow_removal(&mut self) {
        let _ = self.mmc.prevent_removal(false);
    }

    /// Unlocks the tray and opens it. The system locks it to hear the eject
    /// button, so a drive can be locked that pyro never touched.
    pub fn eject(&mut self) -> Result<()> {
        self.mmc.prevent_removal(false)?;
        self.mmc.eject()
    }

    /// Ejects and loads the disc so the drive reads it afresh. A drive's view
    /// of a disc just written can be stale until then.
    pub fn reload(&mut self) -> Result<Reload> {
        self.eject()?;
        if self.settings.tray_can_close == Some(false) || self.mmc.load().is_err() {
            return Ok(Reload::NeedsUser);
        }
        self.wait_loaded()
    }

    /// Watches for the user to push in a tray [`Drive::reload`] could not
    /// close, for as long as it takes. `pace` says how long to wait before
    /// each look, counted from 0.
    pub fn wait_for_user(
        &mut self,
        mut pace: impl FnMut(u32) -> Duration,
        cancel: &AtomicBool,
    ) -> Result<()> {
        for look in 0.. {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            std::thread::sleep(pace(look));
            if self.wait_loaded()? == Reload::Done {
                break;
            }
        }
        Ok(())
    }

    /// Waits for a disc just loaded to become readable.
    pub fn wait_loaded(&mut self) -> Result<Reload> {
        // A "medium may have changed" answer is expected once after loading.
        for _ in 0..600 {
            match self.mmc.test_unit_ready() {
                Ok(()) => return Ok(Reload::Done),
                Err(e) => match sense_of(&e) {
                    Some(s) if s.is_no_medium() => return Ok(Reload::NeedsUser),
                    Some(s) if s.is_busy() || s.key == 6 => std::thread::sleep(self.mmc.poll),
                    _ => return Err(e),
                },
            }
        }
        Err(Error::Media("the drive did not become ready".into()))
    }
}

impl<T: Transport> Sectors for Drive<T> {
    fn read(&mut self, sector: u32, buf: &mut [u8]) -> Result<()> {
        self.mmc.read(sector, buf)
    }

    fn count(&mut self) -> Result<u32> {
        Ok(self.mmc.read_capacity()?.saturating_add(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_write_speeds_are_those_the_drive_reports() {
        let sim = crate::sim::SimDrive::new(0x1a, 10_000);
        let mut drive = Drive::new(sim.clone(), &Config::default()).unwrap();
        assert_eq!(drive.write_speeds(), [0; 0]);
        sim.state().speeds = vec![5540, 1385, 0];
        assert_eq!(drive.write_speeds(), [1385, 5540]);
    }

    #[test]
    fn drives_are_listed_from_sysfs() {
        let root = std::env::temp_dir().join(format!("libpyro-sys-{}", std::process::id()));
        for name in ["sr1", "sr0", "sda"] {
            fs::create_dir_all(root.join(name).join("device")).unwrap();
            fs::write(root.join(name).join("device/vendor"), "ACME    \n").unwrap();
        }
        let drives = list_in(&root).unwrap();
        fs::remove_dir_all(root).unwrap();
        let paths: Vec<_> = drives.iter().map(|d| d.path.to_str().unwrap()).collect();
        assert_eq!(paths, ["/dev/sr0", "/dev/sr1"]);
        assert_eq!(
            (drives[0].vendor.as_str(), drives[0].model.as_str()),
            ("ACME", "")
        );
    }

    #[test]
    fn a_busy_device_is_reported_as_in_use() {
        let busy = std::io::Error::from_raw_os_error(libc::EBUSY);
        let message = busy_error(Path::new("/dev/sr0"), busy).to_string();
        assert!(message.contains("unmount"), "{message}");
        let other = std::io::Error::from_raw_os_error(libc::ENOENT);
        assert!(matches!(
            busy_error(Path::new("/dev/sr0"), other),
            Error::Io(_)
        ));
    }
}
