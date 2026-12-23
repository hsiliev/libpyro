//! Per-drive settings from TOML files that people edit by hand, in directories
//! laid out by the names a drive reports:
//!
//! ```text
//! <vendor>/default.toml      every drive of the vendor
//! <vendor>/<product>.toml    one drive, over the vendor's default
//! ```
//!
//! A `/` in a name is written as `_`. A file holds the settings themselves,
//! and may limit itself to one firmware:
//!
//! ```toml
//! firmware = "1.07"          # absent: any firmware
//! tray_can_close = false
//! ```
//!
//! Directories added later override earlier ones.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::drive::Identity;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Settings {
    /// Host buffer size; 80 MiB if absent.
    pub buffer_mib: Option<u16>,
    /// Sectors per write command.
    pub transfer_sectors: Option<u8>,
    pub max_write_speed_kb: Option<u16>,
    /// Calibrate laser power before writing a CD.
    pub send_opc: Option<bool>,
    pub tray_can_close: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DriveFile {
    firmware: Option<String>,
    buffer_mib: Option<u16>,
    transfer_sectors: Option<u8>,
    max_write_speed_kb: Option<u16>,
    send_opc: Option<bool>,
    tray_can_close: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct Config {
    directories: Vec<PathBuf>,
}

impl Config {
    /// Adds a directory that overrides the earlier ones. It need not exist.
    pub fn add_dir(&mut self, root: &Path) {
        self.directories.push(root.into());
    }

    /// The settings for a drive. Its files are read here, so this is where a
    /// mistake in one of them shows.
    pub fn settings_for(&self, id: &Identity) -> Result<Settings> {
        let mut out = Settings::default();
        let Some(vendor) = file_name(&id.vendor) else {
            return Ok(out);
        };
        let names = [Some("default".to_string()), file_name(&id.product)];
        for root in &self.directories {
            for name in names.iter().flatten() {
                out.overlay(&root.join(&vendor).join(format!("{name}.toml")), id)?;
            }
        }
        Ok(out)
    }
}

impl Settings {
    /// Lays what the file says about this drive over these; there may be no
    /// file.
    fn overlay(&mut self, path: &Path, id: &Identity) -> Result<()> {
        let wrong = |e: String| Error::Input(format!("{}: {e}", path.display()));
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(wrong(e.to_string())),
        };
        let file: DriveFile = toml::from_str(&text).map_err(|e| wrong(e.to_string()))?;
        if file.firmware.is_some_and(|f| f != id.firmware) {
            return Ok(());
        }
        self.buffer_mib = file.buffer_mib.or(self.buffer_mib);
        self.transfer_sectors = file.transfer_sectors.or(self.transfer_sectors);
        self.max_write_speed_kb = file.max_write_speed_kb.or(self.max_write_speed_kb);
        self.send_opc = file.send_opc.or(self.send_opc);
        self.tray_can_close = file.tray_can_close.or(self.tray_can_close);
        Ok(())
    }
}

/// A name the drive reports as a file name, unless it cannot be one.
fn file_name(name: &str) -> Option<String> {
    let name = name.replace(['/', '\0'], "_");
    (!matches!(&*name, "" | "." | "..")).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of `vendor/product.toml` files, removed when dropped.
    struct Tree(std::path::PathBuf);

    impl Tree {
        fn new(name: &str, files: &[(&str, &str)]) -> Tree {
            let root = std::env::temp_dir().join(format!("pyro-{name}-{}", std::process::id()));
            for (file, text) in files {
                let path = root.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            Tree(root)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn drive(vendor: &str, product: &str) -> Identity {
        Identity {
            vendor: vendor.into(),
            product: product.into(),
            firmware: "1".into(),
        }
    }

    #[test]
    fn a_product_file_overrides_the_vendor_default() {
        let tree = Tree::new(
            "layers",
            &[
                ("V/default.toml", "buffer_mib = 8\ntray_can_close = false\n"),
                ("V/BD-RE X.toml", "buffer_mib = 16\n"),
                ("V/DVD_RW.toml", "buffer_mib = 32\n"),
                ("V/Old.toml", "firmware = '2'\nbuffer_mib = 64\n"),
            ],
        );
        let mut c = Config::default();
        c.add_dir(&tree.0);
        let settings = |product| {
            let s = c.settings_for(&drive("V", product)).unwrap();
            (s.buffer_mib, s.tray_can_close)
        };
        assert_eq!(settings("BD-RE X"), (Some(16), Some(false)));
        assert_eq!(settings("Other"), (Some(8), Some(false)));
        // A slash in the name cannot be part of a file name.
        assert_eq!(settings("DVD/RW"), (Some(32), Some(false)));
        assert_eq!(settings("Old"), (Some(8), Some(false)), "other firmware");
        // A later layer wins, even where it says less about the drive.
        let later = Tree::new("later", &[("V/default.toml", "buffer_mib = 2\n")]);
        c.add_dir(&later.0);
        let s = c.settings_for(&drive("V", "BD-RE X")).unwrap();
        assert_eq!(s.buffer_mib, Some(2));
    }

    #[test]
    fn a_drive_cannot_name_a_file_outside_its_directory() {
        let tree = Tree::new(
            "outside",
            &[("default.toml", "buffer_mib = 1\n"), ("root/V/x", "")],
        );
        let mut c = Config::default();
        c.add_dir(&tree.0.join("root"));
        for (vendor, product) in [("..", "default"), ("V", ".."), ("", "default")] {
            let s = c.settings_for(&drive(vendor, product)).unwrap();
            assert_eq!(s, Settings::default(), "{vendor:?} {product:?}");
        }
    }

    #[test]
    fn a_wrong_file_in_the_tree_is_named() {
        for text in ["bufer_mib = 1\n", "vendor = 'V'\n", "buffer_mib =\n"] {
            let tree = Tree::new("wrong", &[("V/P.toml", text)]);
            let mut c = Config::default();
            c.add_dir(&tree.0);
            let error = c.settings_for(&drive("V", "P")).unwrap_err().to_string();
            assert!(error.contains("P.toml"), "{text}: {error}");
        }
    }

    #[test]
    fn a_directory_need_not_exist_but_its_files_must_be_readable() {
        let mut c = Config::default();
        c.add_dir(Path::new("/nonexistent/pyro"));
        assert_eq!(
            c.settings_for(&drive("V", "P")).unwrap(),
            Settings::default()
        );
        let tree = Tree::new("unreadable", &[("V/P.toml/x", "")]);
        c.add_dir(&tree.0);
        assert!(c.settings_for(&drive("V", "P")).is_err());
    }
}
