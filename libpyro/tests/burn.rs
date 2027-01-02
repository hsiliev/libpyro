use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use libpyro::burn::{
    append_address, burn, close_interrupted, keep_previous, plan, Method, Options, Written,
};
use libpyro::config::Config;
use libpyro::disc::Status;
use libpyro::drive::{Drive, Reload};
use libpyro::image::IsoBuilder;
use libpyro::sim::SimDrive;
use libpyro::udf::Revision;
use libpyro::verify::{verify, Bad, Report};
use libpyro::{Error, Result, SECTOR};

fn drive(sim: &SimDrive) -> Drive<SimDrive> {
    Drive::new(sim.clone(), &Config::default()).unwrap()
}

fn data(sectors: u32) -> Vec<u8> {
    (0..sectors as usize * SECTOR)
        .map(|i| (i % 251) as u8)
        .collect()
}

fn run(drive: &mut Drive<SimDrive>, sectors: u32, options: &Options) -> Result<Written> {
    let image = data(sectors);
    burn(
        drive,
        &mut image.as_slice(),
        sectors,
        options,
        &AtomicBool::new(false),
        &mut |_| {},
    )
}

fn read_back(sim: &SimDrive, start: u32, sectors: u32) -> Vec<u8> {
    let state = sim.state();
    (start..start + sectors)
        .flat_map(|i| state.sectors[&i].clone())
        .collect()
}

fn verified(
    drive: &mut Drive<SimDrive>,
    written: &Written,
    progress: &mut dyn FnMut(u32, u32, Option<Bad>),
) -> Result<Report> {
    let image = data(written.sectors);
    verify(
        drive,
        written,
        &mut image.as_slice(),
        &AtomicBool::new(false),
        progress,
    )
}

fn check(drive: &mut Drive<SimDrive>, written: &Written) {
    assert_eq!(drive.reload().unwrap(), Reload::Done);
    let report = verified(drive, written, &mut |_, _, _| {}).unwrap();
    assert!(report.passed(), "{report:?}");
}

#[test]
fn burns_every_writable_profile() {
    for (code, method) in [
        (0x09, Method::CdTrackAtOnce),
        (0x0a, Method::CdTrackAtOnce),
        (0x11, Method::DvdIncremental),
        (0x14, Method::DvdIncremental),
        (0x15, Method::DvdIncremental),
        (0x1b, Method::Append),
        (0x2b, Method::Append),
        (0x41, Method::Append),
        (0x12, Method::Overwrite),
        (0x13, Method::Overwrite),
        (0x1a, Method::Overwrite),
        (0x2a, Method::Overwrite),
        (0x43, Method::Overwrite),
    ] {
        let sim = SimDrive::new(code, 100_000);
        let mut d = drive(&sim);
        sim.state().busy_writes = 2;
        assert_eq!(
            plan(&mut d, 1000, &Options::default()).unwrap().method,
            method
        );
        let written = run(&mut d, 1000, &Options::default())
            .unwrap_or_else(|e| panic!("profile {code:#x}: {e}"));
        assert_eq!(read_back(&sim, 0, 1000), data(1000), "profile {code:#x}");
        check(&mut d, &written);
        assert!(!sim.state().locked);
    }
}

#[test]
fn keep_open_appends_a_second_session() {
    for code in [0x0a, 0x11, 0x1b, 0x41] {
        let sim = SimDrive::new(code, 100_000);
        let mut d = drive(&sim);
        let open = Options {
            keep_open: true,
            ..Options::default()
        };
        run(&mut d, 400, &open).unwrap();
        assert_eq!(d.disc().unwrap().status, Status::Appendable);
        let start = plan(&mut d, 400, &open).unwrap().start;
        assert!(start >= 400);
        let second = run(&mut d, 400, &Options::default()).unwrap();
        assert_eq!(second.start, start);
        check(&mut d, &second);
        assert_eq!(
            d.disc().unwrap().status,
            Status::Complete,
            "profile {code:#x}"
        );
        assert!(matches!(
            run(&mut d, 1, &Options::default()),
            Err(Error::Media(_))
        ));
    }
}

#[test]
fn short_cd_tracks_are_padded() {
    let sim = SimDrive::new(0x09, 1000);
    let written = run(&mut drive(&sim), 10, &Options::default()).unwrap();
    assert_eq!(written.sectors, 300);
    assert_eq!(read_back(&sim, 10, 1), vec![0; SECTOR]);
}

#[test]
fn start_of_an_overwritable_disc_is_written_last() {
    let sim = SimDrive::new(0x1a, 100_000);
    sim.state().bad_write = Some(500);
    let mut d = drive(&sim);
    assert!(matches!(
        run(&mut d, 1000, &Options::default()),
        Err(Error::Scsi(_))
    ));
    assert_eq!(read_back(&sim, 0, 32), vec![0; 32 * SECTOR]);
    assert!(!sim.state().locked);
}

#[test]
fn refuses_before_writing() {
    let sim = SimDrive::new(0x1b, 100);
    let mut d = drive(&sim);
    assert!(matches!(
        run(&mut d, 101, &Options::default()),
        Err(Error::Media(_))
    ));
    let simulate = Options {
        simulate: true,
        ..Options::default()
    };
    assert!(matches!(
        run(&mut d, 16, &simulate),
        Err(Error::Unsupported(_))
    ));
    let mut rom = drive(&SimDrive::new(0x10, 100));
    assert!(matches!(
        run(&mut rom, 16, &Options::default()),
        Err(Error::Media(_))
    ));
    assert!(sim.state().log.iter().all(|c| c[0] != 0x2a));
}

#[test]
fn simulation_leaves_the_disc_blank() {
    let sim = SimDrive::new(0x0a, 1000);
    let simulate = Options {
        simulate: true,
        ..Options::default()
    };
    run(&mut drive(&sim), 400, &simulate).unwrap();
    assert!(sim.state().sectors.is_empty());
    assert_eq!(sim.state().status, Status::Blank);
}

#[test]
fn quick_blanked_dvd_rw_is_written_disc_at_once() {
    let sim = SimDrive::new(0x14, 10_000);
    let mut d = drive(&sim);
    run(&mut d, 16, &Options::default()).unwrap();
    libpyro::erase::blank(&mut d, true).unwrap();
    sim.state().incremental = false;
    let p = plan(&mut d, 100, &Options::default()).unwrap();
    assert_eq!(p.method, Method::DvdDiscAtOnce);
    let written = run(&mut d, 100, &Options::default()).unwrap();
    check(&mut d, &written);
}

#[test]
fn cancel_and_short_source_fail() {
    let sim = SimDrive::new(0x1a, 10_000);
    let mut d = drive(&sim);
    let image = data(100);
    let cancelled = burn(
        &mut d,
        &mut image.as_slice(),
        100,
        &Options::default(),
        &AtomicBool::new(true),
        &mut |_| {},
    );
    assert!(matches!(cancelled, Err(Error::Cancelled)));
    let mut short = image.as_slice().take(50 * SECTOR as u64);
    let result = burn(
        &mut d,
        &mut short,
        100,
        &Options::default(),
        &AtomicBool::new(false),
        &mut |_| {},
    );
    assert!(matches!(result, Err(Error::Input(_))), "{result:?}");
    assert!(!sim.state().locked);
}

#[test]
fn verify_reports_damage() {
    let sim = SimDrive::new(0x43, 10_000);
    let mut d = drive(&sim);
    let written = run(&mut d, 128, &Options::default()).unwrap();
    sim.state().sectors.remove(&40);
    sim.state().sectors.get_mut(&100).unwrap()[0] ^= 1;
    let mut bad = Vec::new();
    let mut read = Vec::new();
    let report = verified(&mut d, &written, &mut |done, _, b| {
        bad.extend(b);
        read.push(done);
    })
    .unwrap();
    assert_eq!(bad, [(32, 32, false), (96, 32, true)]);
    assert!(read.windows(2).all(|pair| pair[0] <= pair[1]), "{read:?}");
    assert_eq!(read.last(), Some(&128));
    assert_eq!(report.unreadable, [(32, 32)]);
    assert_eq!(report.different, [(96, 32)]);
}

#[test]
fn verify_says_when_the_image_cannot_be_read_again() {
    let sim = SimDrive::new(0x43, 100_000);
    let mut d = drive(&sim);
    // More chunks than may wait to be compared.
    let written = run(&mut d, 20_000, &Options::default()).unwrap();
    let image = data(100);
    let result = verify(
        &mut d,
        &written,
        &mut image.as_slice(),
        &AtomicBool::new(false),
        &mut |_, _, _| {},
    );
    assert!(matches!(result, Err(Error::Input(_))), "{result:?}");
    let cancelled = verify(
        &mut d,
        &written,
        &mut data(20_000).as_slice(),
        &AtomicBool::new(true),
        &mut |_, _, _| {},
    );
    assert!(matches!(cancelled, Err(Error::Cancelled)));
}

#[test]
fn a_report_fails_on_either_kind_of_damage() {
    let damaged = Report {
        unreadable: vec![(0, 1)],
        different: Vec::new(),
    };
    let changed = Report {
        unreadable: Vec::new(),
        different: vec![(0, 1)],
    };
    assert!(Report::default().passed() && !damaged.passed() && !changed.passed());
}

/// Found on a real CD-RW: appending into the session a cancelled burn left
/// open gave a disc that showed the cancelled file system.
#[test]
fn an_interrupted_session_is_not_appended_to() {
    for code in [0x0a, 0x11, 0x1b] {
        let sim = SimDrive::new(code, 100_000);
        let mut d = drive(&sim);
        let open = Options {
            keep_open: true,
            ..Options::default()
        };
        run(&mut d, 400, &open).unwrap();
        let cancel = AtomicBool::new(false);
        let image = data(4000);
        let result = burn(
            &mut d,
            &mut image.as_slice(),
            4000,
            &open,
            &cancel,
            &mut |_| cancel.store(true, std::sync::atomic::Ordering::Relaxed),
        );
        assert!(matches!(result, Err(Error::Cancelled)));
        let refused = run(&mut d, 400, &open).map(|_| ()).unwrap_err().to_string();
        assert!(refused.contains("interrupted"), "{refused}");

        assert!(close_interrupted(&mut d).unwrap());
        assert!(!close_interrupted(&mut d).unwrap());
        assert!(!d.disc().unwrap().interrupted);
        let written = run(&mut d, 400, &open).unwrap();
        check(&mut d, &written);
    }
}

#[test]
fn a_closed_disc_has_nothing_to_append_to() {
    for code in [0x09, 0x1b] {
        let sim = SimDrive::new(code, 100_000);
        let mut d = drive(&sim);
        let open = Options {
            keep_open: true,
            ..Options::default()
        };
        run(&mut d, 400, &open).unwrap();
        run(&mut d, 400, &Options::default()).unwrap();
        assert_eq!(d.disc().unwrap().status, Status::Complete, "{code:#x}");
        assert!(!keep_previous(&mut d, &mut IsoBuilder::new()).unwrap());
    }
}

#[test]
fn an_appended_session_can_keep_the_earlier_files() {
    let dir = std::env::temp_dir().join(format!("libpyro-append-{}", std::process::id()));
    let file = |name: &str| {
        std::fs::create_dir_all(dir.join(name)).unwrap();
        std::fs::write(dir.join(name).join(name), name).unwrap();
        dir.join(name)
    };
    let (one, two, three) = (file("one"), file("two"), file("three"));
    for code in [0x0a, 0x1b] {
        let sim = SimDrive::new(code, 100_000);
        let mut d = drive(&sim);
        let open = Options {
            keep_open: true,
            ..Options::default()
        };
        for (n, source) in [&one, &two, &three].into_iter().enumerate() {
            let mut builder = IsoBuilder::new();
            builder.add(source, "/").unwrap();
            assert_eq!(keep_previous(&mut d, &mut builder).unwrap(), n > 0);
            let start = d.disc().unwrap().next_address;
            let options = libpyro::image::Options {
                start,
                ..Default::default()
            };
            let mut image = builder.build(&options).unwrap();
            let sectors = image.sectors();
            burn(
                &mut d,
                &mut image,
                sectors,
                &open,
                &AtomicBool::new(false),
                &mut |_| {},
            )
            .unwrap();
        }
        let mut builder = IsoBuilder::new();
        assert!(keep_previous(&mut d, &mut builder).unwrap());
        let mut image = builder.build(&Default::default()).unwrap();
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut image, &mut bytes).unwrap();
        for name in ["ONE.;1", "TWO.;1", "THREE.;1"] {
            assert!(
                bytes.windows(name.len()).any(|w| w == name.as_bytes()),
                "{code:#x}: {name}"
            );
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

fn whole(builder: IsoBuilder, options: &libpyro::image::Options) -> (Vec<u8>, u32) {
    let mut image = builder.build(options).unwrap();
    let sectors = image.sectors();
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut image, &mut bytes).unwrap();
    (bytes, sectors)
}

/// Burns `source` to the disc, keeping what it holds from the second time on.
fn add(
    d: &mut Drive<SimDrive>,
    source: &Path,
    udf: Option<Revision>,
    first: bool,
) -> libpyro::Result<()> {
    let mut builder = IsoBuilder::new();
    builder.add(source, "/").unwrap();
    let mut options = libpyro::image::Options {
        udf,
        ..Default::default()
    };
    if !first {
        assert!(keep_previous(d, &mut builder)?);
        options.start = append_address(d)?;
    }
    let (bytes, sectors) = whole(builder, &options);
    let burning = Options {
        grow: !first,
        ..Options::default()
    };
    let cancel = AtomicBool::new(false);
    burn(
        d,
        &mut bytes.as_slice(),
        sectors,
        &burning,
        &cancel,
        &mut |_| {},
    )
    .map(|_| ())
}

fn disc_bytes(sim: &SimDrive) -> Vec<u8> {
    let state = sim.state();
    let end = state.sectors.keys().max().map_or(0, |last| last + 1);
    let zero = vec![0; SECTOR];
    (0..end)
        .flat_map(|n| state.sectors.get(&n).unwrap_or(&zero).clone())
        .collect()
}

/// A volume so small that it ends soon after its anchor: what was never
/// written past it must not be read.
#[test]
fn a_small_udf_volume_grows() {
    let dir = std::env::temp_dir().join(format!("libpyro-grow-small-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("one")).unwrap();
    std::fs::write(dir.join("one/a"), "a").unwrap();
    for code in [0x1a, 0x12, 0x43] {
        let sim = SimDrive::new(code, 100_000);
        let mut d = drive(&sim);
        add(&mut d, &dir.join("one"), Some(Revision::V102), true).unwrap();
        std::fs::write(dir.join("one/b"), "b").unwrap();
        add(&mut d, &dir.join("one"), Some(Revision::V102), false).unwrap();
        let disc = disc_bytes(&sim);
        assert!(libpyro::udf::Volume::open(std::io::Cursor::new(&disc), 0).is_ok());
        std::fs::remove_file(dir.join("one/b")).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_rewritable_disc_with_udf_grows_and_keeps_udf() {
    let dir = std::env::temp_dir().join(format!("libpyro-grow-udf-{}", std::process::id()));
    let file = |name: &str| {
        std::fs::create_dir_all(dir.join(name)).unwrap();
        std::fs::write(dir.join(name).join(name), name.repeat(20_000)).unwrap();
        dir.join(name)
    };
    let (one, two, three) = (file("one"), file("two"), file("three"));
    for code in [0x1a, 0x43] {
        let sim = SimDrive::new(code, 100_000);
        let mut d = drive(&sim);
        for (n, source) in [&one, &two, &three].into_iter().enumerate() {
            add(&mut d, source, Some(Revision::V250), n == 0).unwrap();
        }
        let disc = disc_bytes(&sim);
        assert!(libpyro::udf::Volume::open(std::io::Cursor::new(&disc), 0).is_ok());
        let mut contents = libpyro::image::Contents::open(std::io::Cursor::new(disc), 0).unwrap();
        let names: Vec<_> = contents
            .entries()
            .iter()
            .map(|e| (e.path.display().to_string(), e.size))
            .collect();
        let expected = [("one", 60_000), ("three", 100_000), ("two", 60_000)];
        assert_eq!(names, expected.map(|(n, s)| (n.to_string(), s)));
        let unread = contents.check(&Default::default(), &mut |_, _| {}).unwrap();
        assert!(unread.is_empty());
    }
    // Without UDF from the start, sector 256 holds a file, which stays.
    std::fs::write(dir.join("one").join("big"), vec![5; 600 * SECTOR]).unwrap();
    let sim = SimDrive::new(0x1a, 100_000);
    let mut d = drive(&sim);
    add(&mut d, &one, None, true).unwrap();
    let before = disc_bytes(&sim);
    let error = add(&mut d, &two, Some(Revision::V250), false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("UDF"), "{error}");
    assert!(disc_bytes(&sim) == before);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_rewritable_disc_grows_and_keeps_its_files() {
    let dir = std::env::temp_dir().join(format!("libpyro-grow-{}", std::process::id()));
    let file = |name: &str| {
        std::fs::create_dir_all(dir.join(name)).unwrap();
        std::fs::write(dir.join(name).join(name), name.repeat(200_000)).unwrap();
        dir.join(name)
    };
    let (one, two, three) = (file("one"), file("two"), file("three"));
    for code in [0x1a, 0x43] {
        let sim = SimDrive::new(code, 100_000);
        let mut d = drive(&sim);
        let grow = Options {
            grow: true,
            ..Options::default()
        };
        // The first image has UDF, which a grown disc must not go on showing.
        let mut end = 0;
        for (n, source) in [&one, &two, &three].into_iter().enumerate() {
            let mut builder = IsoBuilder::new();
            builder.add(source, "/").unwrap();
            if n > 0 {
                assert!(keep_previous(&mut d, &mut builder).unwrap());
            }
            let options = libpyro::image::Options {
                start: if n > 0 {
                    append_address(&mut d).unwrap()
                } else {
                    0
                },
                udf: (n == 0).then_some(libpyro::udf::Revision::V102),
                ..Default::default()
            };
            let (bytes, sectors) = whole(builder, &options);
            let burning = if n > 0 {
                grow.clone()
            } else {
                Options::default()
            };
            let written = burn(
                &mut d,
                &mut bytes.as_slice(),
                sectors,
                &burning,
                &AtomicBool::new(false),
                &mut |_| {},
            )
            .unwrap();
            assert_eq!(written.start, options.start, "{code:#x}");
            assert!(written.start >= end, "{code:#x}: old data overwritten");
            end = written.start + written.sectors;
            if n == 0 {
                sim.state().sectors.insert(0, vec![9; SECTOR]);
            }
        }
        let mut builder = IsoBuilder::new();
        assert!(keep_previous(&mut d, &mut builder).unwrap());
        let (listing, _) = whole(builder, &Default::default());
        for name in ["ONE.;1", "TWO.;1", "THREE.;1"] {
            assert!(
                listing.windows(name.len()).any(|w| w == name.as_bytes()),
                "{code:#x}: {name}"
            );
        }
        let state = sim.state();
        assert_eq!(state.sectors[&0], vec![9; SECTOR], "{code:#x}");
        for lba in 16..32 {
            let id = state.sectors.get(&lba).map(|s| s[1..6].to_vec());
            assert_ne!(id.as_deref(), Some(&b"NSR02"[..]), "{lba}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_disc_without_a_file_system_cannot_grow() {
    let sim = SimDrive::new(0x1a, 1000);
    let mut d = drive(&sim);
    assert!(!keep_previous(&mut d, &mut IsoBuilder::new()).unwrap());
    let grow = Options {
        grow: true,
        ..Options::default()
    };
    let error = plan(&mut d, 100, &grow).unwrap_err();
    assert!(error.to_string().contains("no ISO 9660"), "{error}");
}

#[test]
fn only_a_primary_descriptor_counts_as_a_volume() {
    for (kind, id) in [(2, b"CD001"), (1, b"BEA01")] {
        let sim = SimDrive::new(0x1a, 1000);
        let mut d = drive(&sim);
        let mut sector = vec![0; SECTOR];
        sector[0] = kind;
        sector[1..6].copy_from_slice(id);
        sim.state().sectors.insert(16, sector);
        sim.state().formatted = true;
        assert!(!keep_previous(&mut d, &mut IsoBuilder::new()).unwrap());
    }
}
