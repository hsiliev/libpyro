//! The commands a burn sends, in order, apart from the writes themselves and
//! the questions about the disc.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use libpyro::burn::{burn, close_interrupted, plan, Options, Progress};
use libpyro::config::Config;
use libpyro::drive::Drive;
use libpyro::scsi::{Data, ScsiError, Transport};
use libpyro::sim::SimDrive;
use libpyro::{Error, SECTOR};

#[derive(Clone)]
struct Recorder {
    sim: SimDrive,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Transport for Recorder {
    fn execute(&mut self, cdb: &[u8], data: Data<'_>, t: Duration) -> Result<usize, ScsiError> {
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let entry = match cdb[0] {
            0x1e => Some(format!("lock {}", cdb[4])),
            0x35 => Some("sync".into()),
            0x53 => Some(format!("reserve {}", hex(&cdb[5..9]))),
            0x54 => Some("opc".into()),
            // The format of the structure sent: where the layers break.
            0xbf => Some(format!("layer break {:02x}", cdb[7])),
            // Function and track number.
            0x5b => Some(format!("close {} {}", cdb[2], cdb[5])),
            0x04 => Some("format".into()),
            0xbb => Some(format!("speed {}", hex(&cdb[2..6]))),
            // Bytes 2 to 8 of write parameters page 05h.
            0x55 => match &data {
                Data::Out(list) => Some(format!("mode {}", hex(&list[10..17]))),
                _ => None,
            },
            _ => None,
        };
        self.sent.lock().unwrap().extend(entry);
        self.sim.execute(cdb, data, t)
    }
}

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

fn recorder(code: u16, config: &str) -> (Recorder, Drive<Recorder>) {
    let recorder = Recorder {
        sim: SimDrive::new(code, 10_000),
        sent: Default::default(),
    };
    let drive = configured(config, |c| Drive::new(recorder.clone(), c).unwrap());
    (recorder, drive)
}

fn run(drive: &mut Drive<Recorder>, sectors: u32, options: &Options) -> libpyro::Result<()> {
    let image = vec![7; sectors as usize * SECTOR];
    let cancel = AtomicBool::new(false);
    burn(
        drive,
        &mut image.as_slice(),
        sectors,
        options,
        &cancel,
        &mut |_| {},
    )
    .map(|_| ())
}

fn sent(recorder: &Recorder) -> Vec<String> {
    std::mem::take(&mut recorder.sent.lock().unwrap())
}

#[test]
fn cd_track_at_once() {
    let (r, mut d) = recorder(0x09, "send_opc=true\n");
    let open = Options {
        keep_open: true,
        speed: Some(0x0102),
        ..Options::default()
    };
    run(&mut d, 400, &open).unwrap();
    let expected = [
        "lock 1",
        "speed ffff0102",
        "mode 41c40800000000",
        "opc",
        "sync",
        "close 1 1",
        "close 2 0",
        "lock 0",
    ];
    assert_eq!(sent(&r), expected);
    // The next session closes its own track and, not kept open, the disc.
    run(&mut d, 400, &Options::default()).unwrap();
    let second = sent(&r);
    assert_eq!(second[1], "mode 41040800000000");
    assert_eq!(
        second[second.len() - 3..],
        ["close 1 2", "close 2 0", "lock 0"]
    );
}

#[test]
fn dvd_minus_incremental_and_disc_at_once() {
    let (r, mut d) = recorder(0x11, "send_opc=true\n");
    let simulate = Options {
        simulate: true,
        ..Options::default()
    };
    run(&mut d, 32, &simulate).unwrap();
    // A test write closes nothing.
    assert_eq!(
        sent(&r),
        ["lock 1", "mode 70250810000000", "sync", "lock 0"]
    );

    r.sim.state().incremental = false;
    r.sim.state().next = 0;
    run(&mut d, 32, &Options::default()).unwrap();
    let expected = [
        "lock 1",
        "mode 42050800000000",
        "reserve 00000020",
        "sync",
        "lock 0",
    ];
    assert_eq!(sent(&r), expected);
}

#[test]
fn a_dvd_r_dl_is_told_its_layer_break_before_the_track_is_reserved() {
    let (r, mut d) = recorder(0x15, "");
    r.sim.state().incremental = false;
    let options = Options {
        layer_break: Some(416),
        ..Options::default()
    };
    run(&mut d, 800, &options).unwrap();
    let expected = [
        "lock 1",
        "mode 42050800000000",
        "layer break 21",
        "reserve 00000320",
        "sync",
        "lock 0",
    ];
    assert_eq!(sent(&r), expected);
}

#[test]
fn append_only_and_overwritable() {
    let (r, mut d) = recorder(0x1b, "");
    run(&mut d, 32, &Options::default()).unwrap();
    let expected = [
        "lock 1",
        "sync",
        "close 1 1",
        "close 2 0",
        "close 6 0",
        "lock 0",
    ];
    assert_eq!(sent(&r), expected);

    let (r, mut d) = recorder(0x1a, "");
    run(&mut d, 64, &Options::default()).unwrap();
    // The held-back start is written between two cache flushes.
    let expected = [
        "format",
        "lock 1",
        "sync",
        "sync",
        "close 0 0",
        "close 2 0",
        "lock 0",
    ];
    assert_eq!(sent(&r), expected);
    assert!(!plan(&mut d, 64, &Options::default()).unwrap().needs_format);
    run(&mut d, 64, &Options::default()).unwrap();
    assert_eq!(
        sent(&r)[0],
        "lock 1",
        "a formatted disc is not formatted again"
    );
    assert!(
        !plan(&mut drive_of(0x1b), 16, &Options::default())
            .unwrap()
            .needs_format
    );
}

fn drive_of(code: u16) -> Drive<Recorder> {
    recorder(code, "").1
}

#[test]
fn closing_an_interrupted_session() {
    for (code, mode) in [(0x0a, Some("mode 41c40800000000")), (0x1b, None)] {
        let (r, mut d) = recorder(code, "");
        let open = Options {
            keep_open: true,
            ..Options::default()
        };
        run(&mut d, 400, &open).unwrap();
        let cancel = AtomicBool::new(false);
        let image = vec![0; 2000 * SECTOR];
        let cancelled = burn(
            &mut d,
            &mut image.as_slice(),
            2000,
            &open,
            &cancel,
            &mut |_| cancel.store(true, std::sync::atomic::Ordering::Relaxed),
        );
        assert!(cancelled.is_err());
        let log = sent(&r);
        assert_eq!(log[log.len() - 2..], ["sync", "lock 0"]);
        assert!(close_interrupted(&mut d).unwrap());
        let mut expected = vec!["sync"];
        expected.extend(mode);
        expected.extend(["close 1 2", "close 2 0"]);
        assert_eq!(sent(&r), expected);
    }
    for code in [0x1a, 0x10] {
        assert!(!close_interrupted(&mut drive_of(code)).unwrap());
    }
}

#[test]
fn limits_of_a_plan() {
    let size = |d: &mut Drive<Recorder>, sectors| plan(d, sectors, &Options::default());
    let mut cd = drive_of(0x09);
    assert_eq!(size(&mut cd, 10_000).unwrap().sectors, 10_000);
    assert!(matches!(size(&mut cd, 10_001), Err(Error::Media(_))));
    for (chunk, ok) in [(1, true), (32, true), (0, false), (33, false)] {
        let (_, mut d) = recorder(0x09, &format!("transfer_sectors={chunk}\n"));
        assert_eq!(size(&mut d, 400).is_ok(), ok, "{chunk}");
    }
    // A DVD-R that only takes disc-at-once cannot be left open.
    let (r, mut d) = recorder(0x11, "");
    r.sim.state().incremental = false;
    let open = Options {
        keep_open: true,
        ..Options::default()
    };
    assert!(plan(&mut d, 16, &open).is_err());
}

#[test]
fn progress_shows_the_buffer_emptying() {
    // 1 MiB of buffer holds 32 chunks of 32 KiB.
    let (_, mut d) = recorder(0x1b, "buffer_mib=1\n");
    let image = vec![0; 100 * 16 * SECTOR];
    let mut levels = Vec::new();
    burn(
        &mut d,
        &mut image.as_slice(),
        100 * 16,
        &Options::default(),
        &AtomicBool::new(false),
        &mut |p| {
            if let Progress::Writing { buffer, .. } = p {
                // Slow enough for the reader to keep up.
                std::thread::sleep(Duration::from_millis(2));
                levels.push(buffer);
            }
        },
    )
    .unwrap();
    assert_eq!(levels.len(), 100);
    assert!(
        levels[10..50].iter().all(|&l| (90..=100).contains(&l)),
        "{levels:?}"
    );
    assert_eq!(levels[99], 0);
}

#[test]
fn a_finished_rewritable_disc_is_accepted_and_a_closed_cd_is_not() {
    let (r, mut d) = recorder(0x1a, "");
    r.sim.state().status = libpyro::disc::Status::Complete;
    assert!(plan(&mut d, 16, &Options::default()).is_ok());
    let (r, mut d) = recorder(0x0a, "");
    r.sim.state().status = libpyro::disc::Status::Complete;
    let error = plan(&mut d, 16, &Options::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("closed; blank it first"), "{error}");
}

#[test]
fn only_the_first_32_sectors_are_held_back() {
    let (r, mut d) = recorder(0x1a, "");
    run(&mut d, 64, &Options::default()).unwrap();
    let writes = r.sim.state().log.iter().filter(|c| c[0] == 0x2a).count();
    // Four chunks of 16 sectors, the first two written twice.
    assert_eq!(writes, 6);
}

/// Reads slowly, so that only a writer that waits finds the buffer full.
struct Slow(usize);

impl std::io::Read for Slow {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        std::thread::sleep(Duration::from_millis(1));
        let n = buf.len().min(self.0);
        self.0 -= n;
        Ok(n)
    }
}

fn levels(buffer_mib: u16, source: &mut (dyn std::io::Read + Send)) -> Vec<u8> {
    let config = format!("buffer_mib={buffer_mib}\n");
    let (_, mut d) = recorder(0x1b, &config);
    let mut levels = Vec::new();
    let cancel = AtomicBool::new(false);
    burn(
        &mut d,
        source,
        64 * 16,
        &Options::default(),
        &cancel,
        &mut |p| {
            if let Progress::Writing { buffer, .. } = p {
                levels.push(buffer);
                // The drive is slower than the source on any machine.
                std::thread::sleep(Duration::from_millis(5));
            }
        },
    )
    .unwrap();
    levels
}

#[test]
fn the_buffer_is_filled_before_writing_starts() {
    let levels = levels(1, &mut Slow(64 * 16 * SECTOR));
    assert!(levels[0] >= 90, "{levels:?}");
    // Halfway through draining, the gauge is about half.
    assert!((30..=70).contains(&levels[47]), "{levels:?}");
}

#[test]
fn a_buffer_setting_of_zero_still_writes() {
    assert_eq!(levels(0, &mut Slow(64 * 16 * SECTOR)).len(), 64);
}
