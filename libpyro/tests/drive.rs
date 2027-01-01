//! Drive control, settings and messages as a program using the library sees
//! them.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use libpyro::burn::{burn, Options};
use libpyro::config::Config;
use libpyro::disc::Profile;
use libpyro::drive::{Drive, Reload};
use libpyro::erase::Spare;
use libpyro::scsi::{Data, ScsiError, Sense, Transport};
use libpyro::sim::SimDrive;
use libpyro::{erase, Error, SECTOR};

/// A configuration holding `settings` for the simulated drive's vendor, used
/// by `with` while its files exist.
fn configured<R>(settings: &str, with: impl FnOnce(&Config) -> R) -> R {
    let unique = format!("{}-{:?}", std::process::id(), std::thread::current().id());
    let root = std::env::temp_dir().join(format!("pyro-config-{unique}"));
    std::fs::create_dir_all(root.join("PYRO")).unwrap();
    std::fs::write(root.join("PYRO/default.toml"), settings).unwrap();
    let mut config = Config::default();
    config.add_dir(&root);
    let result = with(&config);
    std::fs::remove_dir_all(&root).unwrap();
    result
}

fn drive(sim: &SimDrive) -> Drive<SimDrive> {
    Drive::new(sim.clone(), &Config::default()).unwrap()
}

#[test]
fn profiles_have_names_and_codes() {
    for (code, name) in [
        (0x08, "CD-ROM"),
        (0x0a, "CD-RW"),
        (0x15, "DVD-R DL"),
        (0x16, "DVD-R DL"),
        (0x1a, "DVD+RW"),
        (0x43, "BD-RE"),
        (0x99, "profile 0x0099"),
    ] {
        assert_eq!(Profile::from_code(code).to_string(), name);
    }
}

#[test]
fn errors_say_what_happened() {
    let scsi = |sense| {
        Error::from(ScsiError {
            opcode: 0x2a,
            sense,
            detail: "no answer".into(),
        })
        .to_string()
    };
    assert_eq!(
        scsi(Some(Sense::new(3, 0x0c, 7))),
        "command 2Ah failed: write error (sense 3/0C/07)"
    );
    assert!(scsi(Some(Sense::new(2, 4, 8))).contains("long write in progress"));
    assert!(scsi(Some(Sense::new(5, 0x53, 2))).contains("removal prevented"));
    assert!(scsi(Some(Sense::new(5, 0x53, 1))).contains("illegal request"));
    assert!(scsi(Some(Sense::new(11, 0, 0))).contains("drive error"));
    assert_eq!(scsi(None), "command 2Ah failed: no answer");
    for (error, text) in [
        (Error::Media("full".into()), "disc: full"),
        (Error::Unsupported("x".into()), "not supported: x"),
        (Error::Input("bad".into()), "bad"),
        (Error::Cancelled, "cancelled"),
        (std::io::Error::other("broken").into(), "broken"),
    ] {
        assert_eq!(error.to_string(), text);
    }
}

#[test]
fn a_dead_writers_drive_is_freed() {
    let sim = SimDrive::new(0x0a, 1000);
    let mut d = drive(&sim);
    assert!(!d.recover_interrupted().unwrap());
    sim.state().pending_write = true;
    sim.state().locked = true;
    assert!(d.recover_interrupted().unwrap());
    assert!(!sim.state().locked);
    assert!(d.disc().is_ok());
}

#[test]
fn a_drive_frees_a_tray_the_system_locked_on_open() {
    // The system locks the door when the device is opened; pyro frees it so the
    // tray stays usable until a real write locks it.
    let sim = SimDrive::new(0x43, 1000);
    let mut d = drive(&sim);
    sim.state().locked = true;
    d.allow_removal();
    assert!(!sim.state().locked);
}

#[test]
fn a_tray_that_cannot_close_asks_for_the_user() {
    let sim = SimDrive::new(0x0a, 1000);
    let mut d = configured("tray_can_close = false\n", |config| {
        Drive::new(sim.clone(), config).unwrap()
    });
    assert_eq!(d.reload().unwrap(), Reload::NeedsUser);
    assert_eq!(drive(&sim).reload().unwrap(), Reload::Done);
}

#[test]
fn a_tray_is_watched_until_the_user_pushes_it_in() {
    let watched = |pushed_in_after, cancel| {
        let sim = SimDrive::new(0x0a, 1000);
        sim.state().pushed_in_after = pushed_in_after;
        let mut d = configured("tray_can_close = false\n", |config| {
            Drive::new(sim.clone(), config).unwrap()
        });
        assert_eq!(d.reload().unwrap(), Reload::NeedsUser);
        let mut looks = Vec::new();
        let pace = |look| {
            looks.push(look);
            Duration::ZERO
        };
        d.wait_for_user(pace, &AtomicBool::new(cancel))
            .map(|()| looks)
    };
    assert_eq!(watched(Some(2), false).unwrap(), [0, 1, 2]);
    assert!(matches!(watched(None, true), Err(Error::Cancelled)));
}

#[test]
fn drive_settings_shape_the_burn() {
    let sim = SimDrive::new(0x09, 1000);
    let settings = "send_opc=true\nmax_write_speed_kb=706\n\
                    buffer_mib=1\ntransfer_sectors=8\n";
    let mut d = configured(settings, |config| Drive::new(sim.clone(), config).unwrap());
    let image = vec![7; 400 * SECTOR];
    let mut levels = Vec::new();
    burn(
        &mut d,
        &mut image.as_slice(),
        400,
        &Options::default(),
        &AtomicBool::new(false),
        &mut |p| levels.push(format!("{p:?}")),
    )
    .unwrap();
    let log = sim.state().log.clone();
    let sent = |opcode| log.iter().filter(|c| c[0] == opcode).count();
    assert_eq!((sent(0x54), sent(0xbb), sent(0x2a)), (1, 1, 50));
    assert_eq!(levels.last().unwrap(), "Closing");
}

#[test]
fn blank_and_format_refuse_the_wrong_disc() {
    let mut dvd_r = drive(&SimDrive::new(0x11, 1000));
    assert!(matches!(
        erase::blank(&mut dvd_r, true),
        Err(Error::Media(_))
    ));
    assert!(matches!(
        erase::format(&mut dvd_r, Spare::Default),
        Err(Error::Media(_))
    ));
    for code in [0x12, 0x13, 0x1a, 0x43] {
        let sim = SimDrive::new(code, 1000);
        erase::format(&mut drive(&sim), Spare::Default).unwrap();
        assert!(sim.state().formatted);
    }
}

/// Answers INQUIRY as something else than an optical drive.
struct Disk;

impl Transport for Disk {
    fn execute(
        &mut self,
        _: &[u8],
        data: Data<'_>,
        _: std::time::Duration,
    ) -> Result<usize, ScsiError> {
        if let Data::In(d) = data {
            d.fill(0);
        }
        Ok(36)
    }
}

#[test]
fn only_optical_drives_are_accepted() {
    let disk = Drive::new(Disk, &Config::default());
    assert!(matches!(disk, Err(Error::Unsupported(_))));
}

#[test]
fn devices_that_are_no_drive_fail_cleanly() {
    let config = Config::default();
    assert!(Drive::open(Path::new("/nonexistent"), &config).is_err());
    assert!(Drive::open_exclusive(Path::new("/nonexistent"), &config).is_err());
    // /dev/null opens but does not understand SG_IO.
    let error = Drive::open(Path::new("/dev/null"), &config).map(|_| ());
    assert!(matches!(error, Err(Error::Scsi(e)) if e.sense.is_none()));
}

#[test]
fn listing_drives_works_without_any() {
    for drive in libpyro::drive::list().unwrap() {
        assert!(drive.path.starts_with("/dev"));
    }
}

#[test]
fn a_mistake_in_a_settings_file_stops_the_drive_from_opening() {
    let sim = SimDrive::new(0x0a, 1000);
    let error = configured("buffer_mib = 'much'\n", |config| {
        Drive::new(sim.clone(), config).map(|_| ()).unwrap_err()
    });
    assert!(error.to_string().contains("default.toml"), "{error}");
}

/// A simulated drive that answers TEST UNIT READY with the given senses first.
struct Loading(SimDrive, Vec<Sense>);

impl Transport for Loading {
    fn execute(
        &mut self,
        cdb: &[u8],
        data: Data<'_>,
        timeout: std::time::Duration,
    ) -> Result<usize, ScsiError> {
        if cdb[0] == 0 && !self.1.is_empty() {
            return Err(ScsiError {
                opcode: 0,
                sense: Some(self.1.remove(0)),
                detail: String::new(),
            });
        }
        self.0.execute(cdb, data, timeout)
    }
}

#[test]
fn reload_waits_for_the_disc() {
    let reload = |senses: &[Sense]| {
        let transport = Loading(SimDrive::new(0x0a, 100), senses.to_vec());
        Drive::new(transport, &Config::default()).unwrap().reload()
    };
    let changed = Sense::new(6, 0x28, 0);
    let becoming_ready = Sense::new(2, 4, 1);
    assert_eq!(reload(&[changed, becoming_ready]).unwrap(), Reload::Done);
    let empty = Sense::new(2, 0x3a, 0);
    assert_eq!(reload(&[changed, empty]).unwrap(), Reload::NeedsUser);
    assert!(reload(&[Sense::new(4, 0, 0)]).is_err());
}

#[test]
fn a_bd_re_is_formatted_with_the_spare_areas_asked_for() {
    for (spare, kind, sectors) in [
        (Spare::Default, 0x30, 1000),
        (Spare::Least, 0x30, 1000),
        (Spare::Most, 0x30, 900),
        (Spare::None, 0x31, 1000),
    ] {
        let sim = SimDrive::new(0x43, 1000);
        erase::format(&mut drive(&sim), spare).unwrap();
        let state = sim.state();
        assert_eq!(state.formatted_as, Some((kind, sectors)), "{spare:?}");
    }
    let error = erase::format(&mut drive(&SimDrive::new(0x1a, 1000)), Spare::None).unwrap_err();
    assert!(error.to_string().contains("BD-RE"), "{error}");
}

/// A BD-R takes writes unformatted, with no spare areas. Formatting it, once
/// and before the first write, sets some aside.
#[test]
fn a_blank_bd_r_is_formatted_to_have_spare_areas() {
    for (spare, kind, sectors) in [
        (Spare::Default, 0x00, 1000),
        (Spare::Least, 0x32, 950),
        (Spare::Most, 0x32, 900),
    ] {
        let sim = SimDrive::new(0x41, 1000);
        erase::format(&mut drive(&sim), spare).unwrap();
        let state = sim.state();
        assert_eq!(state.formatted_as, Some((kind, sectors)), "{spare:?}");
        // Sequential recording without pseudo-overwrite, which is how pyro
        // writes sessions.
        assert_eq!(state.format_subtype, 1, "{spare:?}");
    }
}

#[test]
fn a_bd_r_is_formatted_only_once_and_only_when_blank() {
    let refused = |sim: &SimDrive, spare, why: &str| {
        let error = erase::format(&mut drive(sim), spare).unwrap_err();
        assert!(error.to_string().contains(why), "{error}");
    };
    let sim = SimDrive::new(0x41, 1000);
    refused(&sim, Spare::None, "without formatting");
    erase::format(&mut drive(&sim), Spare::Default).unwrap();
    refused(&sim, Spare::Least, "already");
    let sim = SimDrive::new(0x41, 1000);
    let keep_open = Options {
        keep_open: true,
        ..Options::default()
    };
    write(&mut drive(&sim), 32, &keep_open).unwrap();
    refused(&sim, Spare::Default, "blank");
}

fn write(d: &mut Drive<SimDrive>, sectors: u32, options: &Options) -> libpyro::Result<()> {
    let image = vec![7; sectors as usize * SECTOR];
    let cancel = AtomicBool::new(false);
    let source = &mut image.as_slice();
    burn(d, source, sectors, options, &cancel, &mut |_| {}).map(drop)
}

#[test]
fn a_cd_can_be_written_past_its_capacity_when_asked() {
    let over = Options {
        overburn: true,
        ..Options::default()
    };
    let sim = SimDrive::new(0x09, 400);
    let error = write(&mut drive(&sim), 500, &Options::default()).unwrap_err();
    assert!(error.to_string().contains("free"), "{error}");
    // Whether it works is up to the drive.
    let refused = write(&mut drive(&sim), 500, &over).unwrap_err();
    assert!(matches!(refused, Error::Scsi(_)), "{refused}");
    let sim = SimDrive::new(0x09, 400);
    sim.state().overburnable = 100;
    write(&mut drive(&sim), 500, &over).unwrap();
    assert!(sim.state().sectors.contains_key(&499));
    let dvd = SimDrive::new(0x1b, 400);
    let error = write(&mut drive(&dvd), 500, &over).unwrap_err();
    assert!(error.to_string().contains("only a CD"), "{error}");
}

#[test]
fn the_layer_break_of_a_dual_layer_disc_can_be_chosen() {
    let at = |layer_break| Options {
        layer_break: Some(layer_break),
        ..Options::default()
    };
    let sim = SimDrive::new(0x2b, 2000);
    write(&mut drive(&sim), 800, &at(416)).unwrap();
    assert_eq!(sim.state().layer_break, Some(416));
    // A full first layer, and two layers of the same length.
    for (sectors, layer_break) in [(1200, 1024), (800, 400)] {
        let sim = SimDrive::new(0x2b, 2048);
        write(&mut drive(&sim), sectors, &at(layer_break)).unwrap();
        assert_eq!(sim.state().layer_break, Some(layer_break));
    }
    // Each layer of the simulated disc holds half: 1000 sectors.
    for (layer_break, part) in [
        (408, "multiple of 16"),
        (1008, "1000 sectors"),
        (384, "second layer"),
        (800, "one layer"),
    ] {
        let sim = SimDrive::new(0x2b, 2000);
        let error = write(&mut drive(&sim), 800, &at(layer_break)).unwrap_err();
        assert!(error.to_string().contains(part), "{layer_break}: {error}");
        assert_eq!(sim.state().layer_break, None);
    }
    let error = write(&mut drive(&SimDrive::new(0x1b, 2000)), 800, &at(416)).unwrap_err();
    assert!(error.to_string().contains("DVD+R DL"), "{error}");
}

#[test]
fn the_layer_break_of_a_dvd_r_dl_can_be_chosen() {
    let at = |layer_break| Options {
        layer_break: Some(layer_break),
        ..Options::default()
    };
    let sim = SimDrive::new(0x15, 2000);
    write(&mut drive(&sim), 800, &at(416)).unwrap();
    assert_eq!(sim.state().layer_break, Some(416));
    let sim = SimDrive::new(0x15, 2000);
    let error = write(&mut drive(&sim), 800, &at(384)).unwrap_err();
    assert!(error.to_string().contains("second layer"), "{error}");
    assert_eq!(sim.state().layer_break, None);
}
