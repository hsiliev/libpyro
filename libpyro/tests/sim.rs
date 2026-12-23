//! The simulated drive must refuse what a real one would, or tests against it
//! prove little.

use libpyro::disc::Status;
use libpyro::mmc::{sense_of, Close, Mmc};
use libpyro::scsi::{Data, Sense, Transport};
use libpyro::sim::SimDrive;
use libpyro::Result;

fn sense<T>(result: Result<T>) -> Option<Sense> {
    result.err().as_ref().and_then(sense_of)
}

static SECTORS_16: [u8; 16 * 2048] = [0; 16 * 2048];

fn mmc(code: u16, capacity: u32) -> (SimDrive, Mmc<SimDrive>) {
    let sim = SimDrive::new(code, capacity);
    (sim.clone(), Mmc::new(sim))
}

#[test]
fn a_new_disc_is_blank_and_untouched() {
    let sim = SimDrive::new(0x0a, 1000);
    let s = sim.state();
    assert_eq!(s.status, Status::Blank);
    assert!(!s.formatted && !s.locked && !s.finalized && !s.track_open && !s.pending_write);
    assert_eq!((s.next, s.track, s.sessions, s.busy_writes), (0, 1, 0, 0));
    assert_eq!((s.write_page.len(), s.write_page[0]), (0x34, 0x05));
    assert!(s.sectors.is_empty() && s.log.is_empty() && s.incremental);
}

#[test]
fn sequential_writes_must_follow_each_other_and_fit() {
    let (sim, mut mmc) = mmc(0x1b, 48);
    assert_eq!(
        sense(mmc.write(16, &SECTORS_16)),
        Some(Sense::new(5, 0x21, 0))
    );
    assert_eq!(
        sense(mmc.write(0, &SECTORS_16[..2048])),
        Some(Sense::new(5, 0x24, 0))
    );
    for lba in [0, 16, 32] {
        mmc.write(lba, &SECTORS_16).unwrap();
    }
    assert!(sim.state().track_open);
    assert_eq!(
        sense(mmc.write(48, &SECTORS_16)),
        Some(Sense::new(5, 0x21, 0))
    );
    assert_eq!(
        sense(mmc.close(Close::Session, 0)),
        Some(Sense::new(5, 0x72, 3))
    );
    assert_eq!(
        sense(mmc.close(Close::Track, 2)),
        Some(Sense::new(5, 0x24, 0))
    );
    mmc.close(Close::Track, 1).unwrap();
    mmc.close(Close::Session, 0).unwrap();
    mmc.close(Close::Finalize, 0).unwrap();
    let s = sim.state();
    assert_eq!(
        (s.track, s.sessions, s.finalized, s.track_open),
        (2, 1, true, false)
    );
    drop(s);
    assert_eq!(
        sense(mmc.write(0, &SECTORS_16)),
        Some(Sense::new(5, 0x64, 0))
    );
}

#[test]
fn modes_and_formats_are_required() {
    let (_, mut overwritable) = mmc(0x1a, 100);
    assert_eq!(
        sense(overwritable.write(0, &SECTORS_16)),
        Some(Sense::new(5, 0x64, 0))
    );
    overwritable.format(100, 0x26, 0, 0).unwrap();
    assert_eq!(
        sense(overwritable.write(1, &SECTORS_16)),
        Some(Sense::new(5, 0x24, 0))
    );
    overwritable.write(16, &SECTORS_16).unwrap();
    for (code, write_type) in [(0x09, 1), (0x11, 0), (0x11, 2)] {
        let (sim, mut mmc) = mmc(code, 100);
        sim.state().write_page[2] = 3;
        assert_eq!(
            sense(mmc.write(0, &SECTORS_16)),
            Some(Sense::new(5, 0x64, 0))
        );
        sim.state().write_page[2] = write_type;
        mmc.write(0, &SECTORS_16).unwrap();
    }
    let (_, mut rom) = mmc(0x10, 100);
    assert_eq!(
        sense(rom.write(0, &SECTORS_16)),
        Some(Sense::new(5, 0x64, 0))
    );
    assert_eq!(sense(rom.blank(true)), Some(Sense::new(5, 0x20, 0)));
    assert_eq!(sense(rom.format(1, 0, 0, 0)), Some(Sense::new(5, 0x20, 0)));
}

#[test]
fn faults_the_lock_and_the_log() {
    let (sim, mut mmc) = mmc(0x0a, 100);
    sim.state().write_page[2] = 1;
    sim.state().bad_write = Some(5);
    assert_eq!(
        sense(mmc.write(0, &SECTORS_16)),
        Some(Sense::new(3, 0x0c, 0))
    );
    mmc.prevent_removal(true).unwrap();
    assert_eq!(sense(mmc.eject()), Some(Sense::new(5, 0x53, 2)));
    mmc.load().unwrap();
    mmc.prevent_removal(false).unwrap();
    mmc.eject().unwrap();
    assert_eq!(sim.state().log.last(), Some(&[0x1b, 0, 0]));
    let error = sim
        .clone()
        .execute(&[0xff], Data::None, std::time::Duration::ZERO)
        .unwrap_err();
    assert_eq!(
        (error.opcode, error.sense),
        (0xff, Some(Sense::new(5, 0x20, 0)))
    );
}

#[test]
fn answers_describe_the_disc() {
    let (sim, mut mmc) = mmc(0x0a, 0x300);
    let be = |d: &[u8]| d.iter().fold(0u32, |v, &b| v << 8 | u32::from(b));
    let config = mmc.get_configuration().unwrap();
    assert_eq!(
        (be(&config[..4]), config.len(), be(&config[6..8])),
        (12, 16, 0x0a)
    );
    assert_eq!(config[10], 1);
    sim.state().next = 0x100;
    sim.state().sessions = 2;
    let info = mmc.read_disc_information().unwrap();
    assert_eq!((info.len(), info[2], info[4], info[6]), (34, 0x10, 3, 1));
    let track = mmc.read_track_information(0xff).unwrap();
    assert_eq!(
        (track.len(), be(&track[12..16]), be(&track[16..20])),
        (36, 0x100, 0x200)
    );
    let caps = mmc.read_format_capacities().unwrap();
    assert_eq!(
        (caps[3], be(&caps[4..8]), caps[8], be(&caps[9..12])),
        (16, 0x300, 1, 0x800)
    );
    assert_eq!(caps.len(), 20);
    mmc.blank(false).unwrap();
    let s = sim.state();
    assert_eq!(
        (s.next, s.track, s.sessions, s.incremental),
        (0, 1, 0, true)
    );
}

#[test]
fn whole_replies() {
    let (sim, mut mmc) = mmc(0x1a, 0x1000);
    assert_eq!(
        mmc.get_configuration().unwrap(),
        [0, 0, 0, 8, 0, 0, 0, 0x1a, 0, 0x21, 1, 0]
    );
    let caps = [
        0, 0, 0, 16, 0, 0, 0x10, 0, 1, 0, 8, 0, 0, 0, 0x10, 0, 0x98, 0, 0, 0,
    ];
    assert_eq!(mmc.read_format_capacities().unwrap(), caps);
    let mut track = [0; 36];
    track[7] = 1;
    track[18] = 0x10;
    assert_eq!(mmc.read_track_information(0xff).unwrap(), track);
    sim.state().busy_writes = 1;
    mmc.format(0x1000, 0x26, 0, 0).unwrap();
    let busy = sim
        .clone()
        .execute(
            &[0x2a, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            Data::Out(&SECTORS_16),
            std::time::Duration::ZERO,
        )
        .unwrap_err();
    assert_eq!(busy.sense, Some(Sense::new(2, 4, 8)));
}
