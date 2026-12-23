//! The exact bytes libpyro sends to a drive, and how it reads the answers.
//! Command blocks follow MMC.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use libpyro::config::Config;
use libpyro::disc::{Profile, Status};
use libpyro::drive::Drive;
use libpyro::mmc::{sense_of, Close, Mmc};
use libpyro::scsi::{Data, ScsiError, Sense, Transport};
use libpyro::{erase, Error};

/// What was sent: the command block and any parameter data.
type Sent = Vec<(Vec<u8>, Vec<u8>)>;

/// Operation code and the answer to give to it.
type Reply = (u8, Result<Vec<u8>, Sense>);

/// Records every command and answers from a script, by operation code.
#[derive(Clone, Default)]
struct Script {
    sent: Arc<Mutex<Sent>>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
}

impl Script {
    fn reply(&self, opcode: u8, data: &[u8]) -> &Self {
        self.replies
            .lock()
            .unwrap()
            .push_back((opcode, Ok(data.to_vec())));
        self
    }

    fn fail(&self, opcode: u8, sense: Sense) -> &Self {
        self.replies.lock().unwrap().push_back((opcode, Err(sense)));
        self
    }

    fn take(&self) -> Sent {
        std::mem::take(&mut self.sent.lock().unwrap())
    }
}

impl Transport for Script {
    fn execute(&mut self, cdb: &[u8], data: Data<'_>, _: Duration) -> Result<usize, ScsiError> {
        let mut replies = self.replies.lock().unwrap();
        let at = replies.iter().position(|r| r.0 == cdb[0]);
        let reply = at.and_then(|i| replies.remove(i)).map(|r| r.1);
        let (out, n) = match data {
            Data::Out(list) => (list.to_vec(), list.len()),
            Data::None => (Vec::new(), 0),
            Data::In(buf) => {
                let answer = match &reply {
                    Some(Ok(a)) => a.clone(),
                    _ => Vec::new(),
                };
                let n = answer.len().min(buf.len());
                buf[..n].copy_from_slice(&answer[..n]);
                (Vec::new(), n)
            }
        };
        self.sent.lock().unwrap().push((cdb.to_vec(), out));
        match reply {
            Some(Err(sense)) => Err(ScsiError {
                opcode: cdb[0],
                sense: Some(sense),
                detail: String::new(),
            }),
            _ => Ok(n),
        }
    }
}

fn hex(text: &str) -> Vec<u8> {
    text.split_whitespace()
        .map(|b| u8::from_str_radix(b, 16).unwrap())
        .collect()
}

fn mmc() -> (Script, Mmc<Script>) {
    let script = Script::default();
    (script.clone(), Mmc::new(script))
}

#[test]
fn command_blocks() {
    let (script, mut mmc) = mmc();
    let _ = mmc.inquiry();
    mmc.test_unit_ready().unwrap();
    let _ = mmc.read_disc_information();
    let _ = mmc.read_track_information(0x0102_0304);
    let _ = mmc.read_format_capacities();
    let _ = mmc.read_capacity();
    mmc.synchronize_cache().unwrap();
    mmc.reserve_track(0x0102_0304).unwrap();
    mmc.send_opc().unwrap();
    mmc.set_cd_speed(0x0102, 0x0304).unwrap();
    mmc.blank(true).unwrap();
    mmc.blank(false).unwrap();
    mmc.prevent_removal(true).unwrap();
    mmc.prevent_removal(false).unwrap();
    mmc.eject().unwrap();
    mmc.load().unwrap();
    mmc.write(0x0102_0304, &[0; 2 * 2048]).unwrap();
    let _ = mmc.read(0x0506_0708, &mut [0; 3 * 2048]);
    let blocks: Vec<Vec<u8>> = script.take().into_iter().map(|c| c.0).collect();
    let ready = "00 00 00 00 00 00";
    let expected = [
        "12 00 00 00 60 00",
        ready,
        "51 00 00 00 00 00 00 00 22 00",
        "52 01 01 02 03 04 00 00 24 00",
        "23 00 00 00 00 00 00 00 fc 00",
        "25 00 00 00 00 00 00 00 00 00",
        "35 00 00 00 00 00 00 00 00 00",
        "53 00 00 00 00 01 02 03 04 00",
        "54 01 00 00 00 00 00 00 00 00",
        "bb 00 01 02 03 04 00 00 00 00 00 00",
        "a1 11 00 00 00 00 00 00 00 00 00 00",
        ready,
        "a1 10 00 00 00 00 00 00 00 00 00 00",
        ready,
        "1e 00 00 00 01 00",
        "1e 00 00 00 00 00",
        "1b 00 00 00 02 00",
        "1b 00 00 00 03 00",
        "2a 00 01 02 03 04 00 00 02 00",
        "28 00 05 06 07 08 00 00 03 00",
    ];
    assert_eq!(blocks, expected.map(hex));
}

#[test]
fn closing_formatting_and_mode_pages() {
    let (script, mut mmc) = mmc();
    mmc.close(Close::Track, 0x0102).unwrap();
    mmc.close(Close::Session, 0).unwrap();
    mmc.close(Close::Finalize, 0).unwrap();
    mmc.close(Close::BackgroundFormat, 0).unwrap();
    mmc.format(0x0102_0304, 0x26, 0, 0x0a0b0c).unwrap();
    let mut page = vec![0x85, 0x02, 0x11, 0x22];
    mmc.mode_select(&page).unwrap();
    let sent = script.take();
    let closes: Vec<_> = sent
        .iter()
        .filter(|c| c.0[0] == 0x5b)
        .map(|c| c.0.clone())
        .collect();
    assert_eq!(
        closes,
        [
            "5b 01 01 00 01 02 00 00 00 00",
            "5b 01 02 00 00 00 00 00 00 00",
            "5b 01 06 00 00 00 00 00 00 00",
            "5b 01 00 00 00 00 00 00 00 00",
        ]
        .map(hex)
    );
    assert_eq!(sent[8].0, hex("04 11 00 00 00 00"));
    assert_eq!(sent[8].1, hex("00 82 00 08 01 02 03 04 98 0a 0b 0c"));
    assert_eq!(sent[9].0, hex("55 10 00 00 00 00 00 00 0c 00"));
    page[0] = 0x05;
    assert_eq!(sent[9].1, [vec![0; 8], page].concat());
}

#[test]
fn replies_are_cut_to_their_length() {
    let (script, mut mmc) = mmc();
    // A block descriptor of 4 bytes precedes the page.
    script.reply(
        0x5a,
        &hex("00 0e 00 00 00 00 00 04 aa aa aa aa 05 02 11 22 ff"),
    );
    assert_eq!(mmc.mode_sense(5).unwrap(), hex("05 02 11 22"));
    assert_eq!(script.take()[0].0, hex("5a 00 05 00 00 00 00 00 fc 00"));
    script.reply(0x5a, &hex("00 0a 00 00 00 00 00 00 05 09"));
    assert!(mmc.mode_sense(5).is_err());

    script
        .reply(0x46, &hex("00 00 01 00 00 00 00 1a"))
        .reply(0x46, &hex("00 00 00 04 00 00 00 1a"));
    script.take();
    assert_eq!(mmc.get_configuration().unwrap().len(), 8);
    let blocks = script.take();
    assert_eq!(blocks[0].0, hex("46 00 00 00 00 00 00 00 08 00"));
    assert_eq!(blocks[1].0, hex("46 00 00 00 00 00 00 01 04 00"));
    script.reply(0x46, &hex("ff ff ff ff 00 00 00 1a"));
    let _ = mmc.get_configuration();
    assert_eq!(script.take()[1].0[7..9], [0xff, 0xfe]);

    script.reply(0x25, &hex("01 02 03 04 00 00 08 00"));
    assert_eq!(mmc.read_capacity().unwrap(), 0x0102_0304);
    script.reply(0x28, &[0; 2048]);
    assert!(mmc.read(0, &mut [0; 4096]).is_err());
}

#[test]
fn a_busy_drive_is_asked_again_and_other_errors_are_not() {
    let (script, mut mmc) = mmc();
    script
        .fail(0x35, Sense::new(2, 4, 8))
        .fail(0x35, Sense::new(2, 4, 7));
    mmc.synchronize_cache().unwrap();
    assert_eq!(script.take().len(), 3);
    script.fail(0x35, Sense::new(3, 0x0c, 0));
    let error = mmc.synchronize_cache().unwrap_err();
    assert_eq!(sense_of(&error), Some(Sense::new(3, 0x0c, 0)));
    assert_eq!(sense_of(&Error::Cancelled), None);
}

/// Profile `code` with features 0x0010 (not current) and 0x0021.
fn configuration(script: &Script, code: u8, incremental: bool) {
    let mut d = vec![0, 0, 0, 0x14, 0, 0, 0, code];
    d.extend([0x00, 0x10, 0x00, 0x04, 9, 9, 9, 9]);
    d.extend([0x00, 0x21, u8::from(incremental), 0x00]);
    script.reply(0x46, &d[..8]).reply(0x46, &d);
}

fn drive(script: &Script) -> Drive<Script> {
    let mut inquiry = vec![5, 0, 0, 0, 0, 0, 0, 0];
    inquiry.extend(b"ACME    Burner          1.23");
    script.reply(0x12, &inquiry);
    let drive = Drive::new(script.clone(), &Config::default()).unwrap();
    script.take();
    drive
}

#[test]
fn identity_and_disc_fields() {
    let script = Script::default();
    let mut d = drive(&script);
    assert_eq!(
        (
            d.identity.vendor.as_str(),
            d.identity.product.as_str(),
            d.identity.firmware.as_str()
        ),
        ("ACME", "Burner", "1.23")
    );
    configuration(&script, 0x0a, false);
    // Appendable, erasable, 0x0102 sessions, last track 0x0304.
    script.reply(0x51, &hex("00 20 11 01 02 00 04 00 00 01 00 03"));
    let mut track = [0u8; 36];
    track[7] = 1;
    track[12..20].copy_from_slice(&hex("00 00 01 00 00 00 02 00"));
    script.reply(0x52, &track);
    let disc = d.disc().unwrap();
    assert_eq!(disc.profile, Profile::CdRw);
    assert_eq!(disc.status, Status::Appendable);
    assert!(disc.erasable && disc.formatted);
    assert_eq!((disc.sessions, disc.last_track), (0x0102, 0x0304));
    assert_eq!((disc.next_address, disc.free_sectors), (256, 512));
    assert_eq!(
        script.take().last().unwrap().0,
        hex("52 01 00 00 00 ff 00 00 24 00")
    );

    // A short answer leaves the rest empty, and an unknown address unused.
    configuration(&script, 0x09, false);
    script
        .reply(0x51, &hex("00 20 00"))
        .reply(0x52, &track[..7]);
    let disc = d.disc().unwrap();
    assert_eq!(
        (disc.sessions, disc.last_track, disc.erasable),
        (0, 0, false)
    );
    assert_eq!((disc.next_address, disc.free_sectors), (0, 0));

    configuration(&script, 0, false);
    assert!(matches!(d.disc(), Err(Error::Media(_))));
}

#[test]
fn space_of_overwritable_discs() {
    let script = Script::default();
    let mut d = drive(&script);
    // Current capacity 0x100 (formatted), one formattable of 0x900, and bytes
    // past the list that must be ignored.
    let caps =
        "00 00 00 10 00 00 01 00 02 00 08 00 00 00 09 00 98 00 00 00 ff ff ff ff 00 00 00 00";
    for (code, free, formatted) in [(0x12, 0x100, true), (0x1a, 0x900, true)] {
        configuration(&script, code, false);
        script.reply(0x23, &hex(caps));
        let disc = d.disc().unwrap();
        assert_eq!((disc.free_sectors, disc.formatted), (free, formatted));
    }
    configuration(&script, 0x43, false);
    script.reply(0x23, &hex(&caps.replacen("02 00 08", "01 00 08", 1)));
    let disc = d.disc().unwrap();
    assert_eq!((disc.free_sectors, disc.formatted), (0x900, false));
}

#[test]
fn the_method_follows_the_incremental_feature() {
    use libpyro::burn::{plan, Method, Options};
    let script = Script::default();
    let mut d = drive(&script);
    for (incremental, method) in [
        (true, Method::DvdIncremental),
        (false, Method::DvdDiscAtOnce),
    ] {
        configuration(&script, 0x11, false);
        script.reply(
            0x52,
            &hex("00 00 00 00 00 00 00 01 00 00 00 00 00 00 00 00 00 00 10 00"),
        );
        configuration(&script, 0x11, incremental);
        assert_eq!(
            plan(&mut d, 16, &Options::default()).unwrap().method,
            method
        );
    }
}

#[test]
fn erasing_locks_the_tray_and_picks_the_format() {
    let script = Script::default();
    let mut d = drive(&script);
    configuration(&script, 0x0a, false);
    erase::blank(&mut d, false).unwrap();
    let sent: Vec<Vec<u8>> = script.take().into_iter().map(|c| c.0).collect();
    let tail = [
        "1e 00 00 00 01 00",
        "a1 10 00 00 00 00 00 00 00 00 00 00",
        "00 00 00 00 00 00",
        "1e 00 00 00 00 00",
    ];
    assert_eq!(sent[sent.len() - 4..], tail.map(hex));

    let offered =
        "00 00 00 18 00 00 01 00 01 00 08 00 00 00 09 00 98 00 00 00 00 00 07 00 c0 00 08 00";
    for (code, list) in [
        (0x1a, "00 82 00 08 ff ff ff ff 98 00 00 00"),
        (0x43, "00 82 00 08 00 00 07 00 c0 00 08 00"),
    ] {
        configuration(&script, code, false);
        script.reply(0x23, &hex(offered)).reply(0x23, &hex(offered));
        erase::format(&mut d, erase::Spare::Default).unwrap();
        let sent = script.take();
        assert_eq!(sent.iter().find(|c| c.0[0] == 0x04).unwrap().1, hex(list));
    }
}

#[test]
fn a_missing_feature_is_not_current_and_read_only_discs_have_no_space() {
    use libpyro::burn::{plan, Method, Options};
    let script = Script::default();
    let mut d = drive(&script);
    configuration(&script, 0x10, false);
    assert_eq!(d.disc().unwrap().free_sectors, 0);
    let bare = hex("00 00 00 08 00 00 00 11 00 10 00 00");
    script.reply(0x46, &bare[..8]).reply(0x46, &bare);
    script.reply(
        0x52,
        &hex("00 00 00 00 00 00 00 01 00 00 00 00 00 00 00 00 00 00 10 00"),
    );
    script.reply(0x46, &bare[..8]).reply(0x46, &bare);
    let plan = plan(&mut d, 16, &Options::default()).unwrap();
    assert_eq!(plan.method, Method::DvdDiscAtOnce);
}
