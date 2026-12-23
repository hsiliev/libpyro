//! Burning and verifying audio CDs on the simulated drive.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use libpyro::audio::{burn, verify, AudioDisc, CdText, Gap, TrackText, AUDIO_SECTOR};
use libpyro::burn::Options;
use libpyro::config::Config;
use libpyro::disc::Status;
use libpyro::drive::Drive;
use libpyro::sim::SimDrive;
use libpyro::Error;

/// A directory of WAV files with noise in them.
struct Waves(PathBuf, Vec<PathBuf>);

/// Noise, so that a shifted comparison cannot match by chance.
fn noise(seed: u32, bytes: usize) -> Vec<u8> {
    let mut x = seed;
    (0..bytes)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 24) as u8
        })
        .collect()
}

fn wav(data: &[u8]) -> Vec<u8> {
    let mut f = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0".to_vec();
    f.extend(44100u32.to_le_bytes());
    f.extend((44100u32 * 4).to_le_bytes());
    f.extend([4, 0, 16, 0]);
    f.extend(b"data");
    f.extend((data.len() as u32).to_le_bytes());
    f.extend(data);
    f
}

impl Waves {
    fn new(name: &str, sectors: &[usize]) -> Waves {
        let dir = std::env::temp_dir().join(format!("pyro-audio-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files = sectors
            .iter()
            .enumerate()
            .map(|(n, &s)| {
                let path = dir.join(format!("{n}.wav"));
                std::fs::write(&path, wav(&noise(n as u32 + 1, s * AUDIO_SECTOR - 400))).unwrap();
                path
            })
            .collect();
        Waves(dir, files)
    }

    fn disc(&self) -> AudioDisc {
        AudioDisc::open(&self.1, Gap::Standard).unwrap()
    }
}

impl Drop for Waves {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn drive(code: u16) -> (SimDrive, Drive<SimDrive>) {
    let sim = SimDrive::new(code, 10_000);
    let drive = Drive::new(sim.clone(), &Config::default()).unwrap();
    (sim, drive)
}

fn record(d: &mut Drive<SimDrive>, disc: &AudioDisc, options: &Options) -> libpyro::Result<()> {
    burn(d, disc, options, &AtomicBool::new(false), &mut |_| {})
}

fn check(d: &mut Drive<SimDrive>, disc: &AudioDisc) -> libpyro::audio::AudioReport {
    verify(d, disc, &AtomicBool::new(false), &mut |_, _| {}).unwrap()
}

#[test]
fn tracks_land_where_the_cue_sheet_says() {
    let waves = Waves::new("land", &[400, 350]);
    let disc = waves.disc();
    let (sim, mut d) = drive(0x0a);
    record(&mut d, &disc, &Options::default()).unwrap();
    assert_eq!(sim.state().cue, disc.layout().cue_sheet());
    let second = disc.layout().tracks[1].start;
    {
        let state = sim.state();
        assert_eq!(state.status, Status::Complete);
        assert!(!state.locked);
        // The pause before the first track, then each track with its silence.
        assert_eq!(state.sectors[&(-150i32 as u32)], vec![0; AUDIO_SECTOR]);
        assert_eq!(state.sectors[&0][..], noise(1, AUDIO_SECTOR));
        assert_eq!(state.sectors[&399][AUDIO_SECTOR - 400..], [0; 400]);
        assert_eq!(state.sectors[&(second - 1)], vec![0; AUDIO_SECTOR]);
        assert_eq!(state.sectors[&second][..], noise(2, AUDIO_SECTOR));
    }
    let report = check(&mut d, &disc);
    assert!(report.passed(), "{report:?}");
    assert_eq!(report.offset, Some(0));
}

#[test]
fn verify_allows_for_the_drive_offset() {
    let waves = Waves::new("offset", &[300, 300]);
    let disc = waves.disc();
    for offset in [1, 30, -12, -2000, 2000] {
        let (sim, mut d) = drive(0x09);
        record(&mut d, &disc, &Options::default()).unwrap();
        sim.state().read_offset = offset;
        let report = check(&mut d, &disc);
        assert!(report.passed(), "{offset}: {report:?}");
        assert_eq!(report.offset, Some(offset));
    }
}

#[test]
fn verify_finds_damage() {
    let waves = Waves::new("damage", &[300, 300]);
    let disc = waves.disc();
    let (sim, mut d) = drive(0x09);
    record(&mut d, &disc, &Options::default()).unwrap();
    sim.state().sectors.insert(100, vec![1; AUDIO_SECTOR]);
    sim.state().sectors.remove(&500);
    let report = check(&mut d, &disc);
    assert_eq!(report.offset, Some(0));
    assert_eq!(report.different.len(), 1, "{report:?}");
    assert!(report.different[0].0 <= 100);
    assert_eq!(report.unreadable.len(), 1, "{report:?}");
    // Nothing matches at any offset.
    sim.state().sectors.iter_mut().for_each(|(_, s)| s.fill(3));
    let report = check(&mut d, &disc);
    assert!(!report.passed());
    assert_eq!(report.offset, None);
}

#[test]
fn damage_where_the_offset_is_measured_leaves_the_rest_comparable() {
    let waves = Waves::new("probe", &[300, 300]);
    let disc = waves.disc();
    for gone in [false, true] {
        let (sim, mut d) = drive(0x09);
        record(&mut d, &disc, &Options::default()).unwrap();
        match gone {
            true => drop(sim.state().sectors.remove(&5)),
            false => drop(sim.state().sectors.insert(5, vec![1; AUDIO_SECTOR])),
        }
        let report = check(&mut d, &disc);
        assert_eq!(report.offset, None, "{report:?}");
        let damaged = [report.different, report.unreadable].concat();
        assert_eq!(damaged, [(0, 16)]);
    }
}

#[test]
fn the_offset_is_found_in_audio_that_starts_with_silence() {
    let waves = Waves::new("late", &[400]);
    let mut sound = vec![0; 100 * AUDIO_SECTOR + 1001 * 4];
    sound.extend(noise(9, 200 * AUDIO_SECTOR));
    std::fs::write(&waves.1[0], wav(&sound)).unwrap();
    let disc = waves.disc();
    for offset in [30, -2000, 2000] {
        let (sim, mut d) = drive(0x09);
        record(&mut d, &disc, &Options::default()).unwrap();
        sim.state().read_offset = offset;
        let report = check(&mut d, &disc);
        assert_eq!(report.offset, Some(offset), "{report:?}");
        assert!(report.passed(), "{report:?}");
    }
}

#[test]
fn the_offset_is_found_by_the_last_sound_on_the_disc() {
    let waves = Waves::new("end", &[400]);
    // All but the last sector is silent, and so is the last.
    let mut sound = vec![0; 398 * AUDIO_SECTOR];
    sound.extend(noise(9, AUDIO_SECTOR));
    sound.resize(400 * AUDIO_SECTOR, 0);
    std::fs::write(&waves.1[0], wav(&sound)).unwrap();
    let disc = waves.disc();
    let (sim, mut d) = drive(0x09);
    record(&mut d, &disc, &Options::default()).unwrap();
    sim.state().read_offset = -30;
    let report = check(&mut d, &disc);
    assert_eq!(report.offset, Some(-30), "{report:?}");
}

#[test]
fn tracks_may_fill_the_disc() {
    let waves = Waves::new("full", &[400]);
    let sim = SimDrive::new(0x09, 400);
    let mut d = Drive::new(sim, &Config::default()).unwrap();
    record(&mut d, &waves.disc(), &Options::default()).unwrap();
}

#[test]
fn the_write_settings_reach_the_drive() {
    let waves = Waves::new("page", &[300]);
    let config = std::env::temp_dir().join(format!("pyro-audio-opc-{}", std::process::id()));
    std::fs::create_dir_all(config.join("PYRO")).unwrap();
    std::fs::write(config.join("PYRO/default.toml"), "send_opc = true\n").unwrap();
    let mut settings = Config::default();
    settings.add_dir(&config);
    for send_opc in [false, true] {
        let sim = SimDrive::new(0x09, 10_000);
        // Whatever an earlier writer left in the mode page.
        sim.state().write_page[3..9].fill(0x55);
        let config = if send_opc {
            settings.clone()
        } else {
            Config::default()
        };
        let mut d = Drive::new(sim.clone(), &config).unwrap();
        record(&mut d, &waves.disc(), &Options::default()).unwrap();
        let state = sim.state();
        assert_eq!(state.write_page[3..6], [0, 0, 0]);
        assert_eq!(state.write_page[8], 0);
        assert_eq!(state.log.iter().any(|c| c[0] == 0x54), send_opc);
    }
    std::fs::remove_dir_all(config).unwrap();
}

#[test]
fn a_silent_disc_verifies() {
    let waves = Waves::new("silent", &[300]);
    std::fs::write(&waves.1[0], wav(&[0; 4000])).unwrap();
    let disc = waves.disc();
    let (_, mut d) = drive(0x09);
    record(&mut d, &disc, &Options::default()).unwrap();
    let report = check(&mut d, &disc);
    assert!(report.passed());
    assert_eq!(report.offset, Some(0), "nothing to measure it by");
}

#[test]
fn test_write_and_open_disc() {
    let waves = Waves::new("modes", &[300]);
    let disc = waves.disc();
    let (sim, mut d) = drive(0x0a);
    let simulate = Options {
        simulate: true,
        ..Options::default()
    };
    record(&mut d, &disc, &simulate).unwrap();
    assert!(sim.state().sectors.is_empty());
    assert_eq!(sim.state().status, Status::Blank);
    let open = Options {
        keep_open: true,
        speed: Some(706),
        ..Options::default()
    };
    record(&mut d, &disc, &open).unwrap();
    assert_eq!(sim.state().status, Status::Appendable);
    assert!(sim.state().log.iter().any(|c| c[0] == 0xbb));
}

#[test]
fn discs_that_cannot_take_audio_are_refused() {
    let waves = Waves::new("refuse", &[300]);
    let disc = waves.disc();
    let refused = |d: &mut Drive<SimDrive>, part: &str| {
        let error = record(d, &disc, &Options::default())
            .unwrap_err()
            .to_string();
        assert!(error.contains(part), "{error}");
    };
    refused(&mut drive(0x1a).1, "only CD-R and CD-RW");
    let (sim, mut d) = drive(0x0a);
    sim.state().status = Status::Appendable;
    refused(&mut d, "blank disc");
    let (sim, mut d) = drive(0x09);
    sim.state().capacity = 299;
    refused(&mut d, "free");
    let (sim, mut d) = drive(0x09);
    sim.state().mastering = false;
    refused(&mut d, "session-at-once");
    assert!(sim.state().sectors.is_empty());
}

#[test]
fn a_burn_stops_on_cancel_or_a_file_cut_short() {
    let waves = Waves::new("stop", &[300]);
    let disc = waves.disc();
    let (sim, mut d) = drive(0x09);
    let cancel = AtomicBool::new(false);
    let result = burn(&mut d, &disc, &Options::default(), &cancel, &mut |_| {
        cancel.store(true, Ordering::Relaxed)
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(!sim.state().locked);

    std::fs::write(&waves.1[0], wav(&[0; 100])).unwrap();
    let (_, mut d) = drive(0x09);
    let error = record(&mut d, &disc, &Options::default()).unwrap_err();
    assert!(error.to_string().contains("stopped early") || error.to_string().contains("failed"));
}

/// The strings of one pack type, in track order.
fn texts(packs: &[[u8; 18]], kind: u8) -> Vec<String> {
    let bytes: Vec<u8> = packs
        .iter()
        .filter(|p| p[0] == kind)
        .flat_map(|p| p[4..16].to_vec())
        .collect();
    let mut texts: Vec<String> = bytes
        .split(|&b| b == 0)
        .map(|t| t.iter().map(|&b| char::from(b)).collect())
        .collect();
    while texts.last().is_some_and(String::is_empty) {
        texts.pop();
    }
    texts
}

#[test]
fn cd_text_is_written_to_the_lead_in_and_read_back() {
    let waves = Waves::new("text", &[300, 300]);
    let text = CdText {
        title: "Café".into(),
        performer: "A performer with a long name".into(),
        tracks: ["One", "Two"]
            .map(|title| TrackText {
                title: title.into(),
                performer: "A performer with a long name".into(),
            })
            .into(),
    };
    let disc = waves.disc().with_text(&text).unwrap();
    let (sim, mut d) = drive(0x09);
    record(&mut d, &disc, &Options::default()).unwrap();
    let packs = d.cd_text().unwrap();
    assert_eq!(texts(&packs, 0x80), ["Café", "One", "Two"]);
    assert_eq!(texts(&packs, 0x81), [&*text.performer; 3]);
    assert_eq!(sim.state().cue[3], 0x41);
    // The audio is where it would be without the text.
    assert_eq!(sim.state().sectors[&0][..], noise(1, AUDIO_SECTOR));
    assert!(check(&mut d, &disc).passed());

    // A disc whose text differs does not pass.
    let other = waves.disc();
    assert!(check(&mut d, &other).passed(), "no text asked for");
    let mut changed = text.clone();
    changed.title = "Cafe".into();
    let report = check(&mut d, &waves.disc().with_text(&changed).unwrap());
    assert!(report.text_differs && !report.passed());
}

#[test]
fn cd_text_that_cannot_be_written_is_refused() {
    let waves = Waves::new("bad-text", &[300]);
    let text = |title: &str, tracks: usize| CdText {
        title: title.into(),
        performer: String::new(),
        tracks: vec![TrackText::default(); tracks],
    };
    for (bad, part) in [
        (text("Ω", 1), "ISO 8859-1"),
        (text("a\tb", 1), "ISO 8859-1"),
        (text("x", 2), "tracks"),
        (text(&"x".repeat(4000), 1), "too long"),
    ] {
        let error = waves.disc().with_text(&bad).err().unwrap().to_string();
        assert!(error.contains(part), "{error}");
    }
}
