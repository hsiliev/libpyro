//! Writing a data image to any supported disc.

use std::io::{Cursor, Read};
use std::sync::atomic::AtomicBool;

use crate::crc::crc32;
use crate::disc::{Disc, Family, Profile, Status};
use crate::drive::Drive;
use crate::erase::Spare;
use crate::grow;
use crate::image::{Borrowed, IsoBuilder};
use crate::mmc::Close;
use crate::pipeline::{self, Shape};
use crate::scsi::Transport;
use crate::{erase, layer, udf, Error, Result, SECTOR};

/// Sectors at the start of an overwritable disc that are written last, so an
/// interrupted burn does not look like a finished one.
const HELD_BACK: u32 = 32;
/// Shortest track a CD may have.
const CD_MIN_TRACK: u32 = 300;
const WRITE_PARAMETERS: u8 = 0x05;
const FEATURE_INCREMENTAL: u16 = 0x0021;

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Leave the disc open for further sessions.
    pub keep_open: bool,
    /// Run the laser-off test write of CD-R/RW and DVD-R/RW.
    pub simulate: bool,
    /// Write speed in kB/s; the drive's maximum if absent.
    pub speed: Option<u16>,
    /// On a rewritable DVD or Blu-ray, add to what it holds instead of
    /// replacing it. The image must have been built for [`append_address`]
    /// with the earlier files kept. Other discs append sessions anyway.
    pub grow: bool,
    /// Write a CD past the capacity it states. The drive may refuse, and what
    /// is past the end may not read.
    pub overburn: bool,
    /// The first sector of the second layer of a DVD+R DL or DVD-R DL; the drive's choice
    /// if absent. It cannot be changed afterwards.
    pub layer_break: Option<u32>,
}

#[derive(Debug, Clone, Copy)]
pub enum Progress {
    Writing {
        done: u32,
        total: u32,
        /// Fill of the host buffer in percent.
        buffer: u8,
    },
    Closing,
}

/// How the disc will be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    CdTrackAtOnce,
    DvdIncremental,
    DvdDiscAtOnce,
    Append,
    Overwrite,
}

/// The plan for a job, made before anything on the disc changes.
#[derive(Debug, Clone, Copy)]
pub struct Plan {
    pub disc: Disc,
    pub method: Method,
    /// Sectors that will be written, padding included.
    pub sectors: u32,
    /// First address of the image on the disc.
    pub start: u32,
    pub needs_format: bool,
    /// Sectors per write command.
    pub chunk: u32,
}

/// What was written, for [`crate::verify::verify`].
#[derive(Debug, Clone)]
pub struct Written {
    pub start: u32,
    pub sectors: u32,
    pub(crate) chunk: u32,
    pub(crate) checksums: Vec<u32>,
}

/// Checks that an image of `sectors` can be written and chooses how.
pub fn plan<T: Transport>(drive: &mut Drive<T>, sectors: u32, options: &Options) -> Result<Plan> {
    if sectors == 0 {
        return Err(Error::Input("the image is empty".into()));
    }
    let disc = drive.disc()?;
    check_disc(&disc, options)?;
    let incremental = takes_incremental(drive, &disc)?;
    let method = choose_method(&disc, incremental, options)?;
    let start = grown_start(drive, method, options)?;
    let (total, chunk) = sized(drive, &disc, start.unwrap_or(0), sectors, options)?;
    let mut plan = Plan::new(disc, method, total, chunk);
    plan.start = start.unwrap_or(plan.start);
    Ok(plan)
}

/// The sectors to write from `start`, padding included, and per command.
fn sized<T: Transport>(
    drive: &mut Drive<T>,
    disc: &Disc,
    start: u32,
    sectors: u32,
    options: &Options,
) -> Result<(u32, u32)> {
    let (block, chunk) = transfer_size(disc.profile, drive.settings.transfer_sectors)?;
    let total = written_length(disc, start, sectors, block, options.overburn)?;
    if let Some(at) = options.layer_break {
        layer::check(drive, disc, total, at)?;
    }
    Ok((total, chunk))
}

/// Where an image that grows an overwritable disc starts; None if the job
/// does not grow one.
fn grown_start<T: Transport>(
    drive: &mut Drive<T>,
    method: Method,
    options: &Options,
) -> Result<Option<u32>> {
    if !options.grow || method != Method::Overwrite {
        return Ok(None);
    }
    grow::end_of_volume(drive)?.ok_or_else(no_volume).map(Some)
}

fn no_volume() -> Error {
    Error::Media("there is no ISO 9660 file system to add to".into())
}

/// The address an image that adds to the disc has to be built for.
pub fn append_address<T: Transport>(drive: &mut Drive<T>) -> Result<u32> {
    let disc = drive.disc()?;
    if disc.profile.family() == Family::Overwritable {
        return grow::end_of_volume(drive)?.ok_or_else(no_volume);
    }
    Ok(disc.next_address)
}

impl Plan {
    fn new(disc: Disc, method: Method, sectors: u32, chunk: u32) -> Plan {
        let overwrite = method == Method::Overwrite;
        Plan {
            disc,
            method,
            sectors,
            start: if overwrite { 0 } else { disc.next_address },
            needs_format: overwrite && !disc.formatted,
            chunk,
        }
    }
}

fn takes_incremental<T: Transport>(drive: &mut Drive<T>, disc: &Disc) -> Result<bool> {
    Ok(disc.profile.family() == Family::DvdMinus
        && drive.has_current_feature(FEATURE_INCREMENTAL)?)
}

/// Refuses a disc that cannot take this job.
fn check_disc(disc: &Disc, options: &Options) -> Result<()> {
    let profile = disc.profile;
    let family = profile.family();
    if family == Family::ReadOnly {
        return Err(Error::Media(format!("{profile} cannot be written")));
    }
    let open = matches!(disc.status, Status::Blank | Status::Appendable);
    if family != Family::Overwritable && !open {
        let hint = if profile.can_blank() {
            "; blank it first"
        } else {
            ""
        };
        return Err(Error::Media(format!("the {profile} is closed{hint}")));
    }
    if family != Family::Overwritable && disc.interrupted {
        // Appending into it would leave the unfinished file system in front.
        return Err(Error::Media(
            "an interrupted burn left a session open; close it first".into(),
        ));
    }
    check_extras(profile, options)
}

/// Refuses what only some kinds of disc have.
fn check_extras(profile: Profile, options: &Options) -> Result<()> {
    let family = profile.family();
    if options.overburn && family != Family::Cd {
        return Err(Error::Unsupported("only a CD can be overburnt".into()));
    }
    if options.simulate && !matches!(family, Family::Cd | Family::DvdMinus) {
        return Err(Error::Unsupported(format!("{profile} has no test write")));
    }
    Ok(())
}

/// `incremental` says whether a DVD-R/-RW takes incremental writing now.
fn choose_method(disc: &Disc, incremental: bool, options: &Options) -> Result<Method> {
    Ok(match disc.profile.family() {
        Family::Cd => Method::CdTrackAtOnce,
        Family::DvdMinus if incremental => Method::DvdIncremental,
        Family::DvdMinus if disc.status == Status::Blank && !options.keep_open => {
            Method::DvdDiscAtOnce
        }
        Family::DvdMinus => {
            return Err(Error::Media(
                "this disc only takes a single disc-at-once write; blank it fully to append".into(),
            ))
        }
        Family::AppendOnly => Method::Append,
        // check_disc has refused read-only discs.
        Family::Overwritable | Family::ReadOnly => Method::Overwrite,
    })
}

/// The recording block of the disc and the sectors to send per command.
fn transfer_size(profile: Profile, configured: Option<u8>) -> Result<(u32, u32)> {
    // DVD is recorded in blocks of 16 sectors, Blu-ray of 32.
    let (block, default) = match (profile.family(), profile.is_bd()) {
        (Family::Cd, _) => (1, 16),
        (_, true) => (32, 32),
        _ => (16, 16),
    };
    let chunk = configured.map_or(default, u32::from);
    if !(1..=32).contains(&chunk) || !chunk.is_multiple_of(block) {
        return Err(Error::Input(format!(
            "transfer_sectors must be a multiple of {block}, at most 32"
        )));
    }
    Ok((block, chunk))
}

/// Sectors to write for an image, padding included, if the disc has room.
fn written_length(
    disc: &Disc,
    start: u32,
    sectors: u32,
    block: u32,
    overburn: bool,
) -> Result<u32> {
    let shortest = if disc.profile.family() == Family::Cd {
        CD_MIN_TRACK
    } else {
        0
    };
    let total = sectors
        .max(shortest)
        .checked_next_multiple_of(block)
        .ok_or_else(|| Error::Input("the image is too large".into()))?;
    let free = disc.free_sectors.saturating_sub(start);
    if total > free && !overburn {
        return Err(Error::Media(format!(
            "the image needs {total} sectors and the disc has {free} free"
        )));
    }
    Ok(total)
}

/// The method that writes sessions, on media that have them.
fn sessions_method(family: Family) -> Option<Method> {
    match family {
        Family::Cd => Some(Method::CdTrackAtOnce),
        Family::DvdMinus => Some(Method::DvdIncremental),
        Family::AppendOnly => Some(Method::Append),
        Family::Overwritable | Family::ReadOnly => None,
    }
}

/// Whether the disc's last session has a UDF file system. An image added
/// without one leaves it behind.
pub fn has_udf<T: Transport>(drive: &mut Drive<T>) -> bool {
    let start = drive.session_start();
    udf::Volume::open(Borrowed(drive), start).is_ok()
}

/// Adds the files of the disc's last session to an image being built, so that
/// appending does not hide them. Returns false if the disc holds no session.
pub fn keep_previous<T: Transport>(drive: &mut Drive<T>, builder: &mut IsoBuilder) -> Result<bool> {
    let disc = drive.disc()?;
    if disc.profile.family() == Family::Overwritable {
        return keep_volume(drive, builder);
    }
    // An appendable disc counts its empty session too.
    if disc.status != Status::Appendable || disc.sessions < 2 {
        return Ok(false);
    }
    let start = drive.mmc.last_session_start()?;
    builder.keep_session(drive, start)?;
    Ok(true)
}

/// Keeps the files of the one volume an overwritable disc holds, if any.
fn keep_volume<T: Transport>(drive: &mut Drive<T>, builder: &mut IsoBuilder) -> Result<bool> {
    let holds = grow::end_of_volume(drive)?.is_some();
    if holds {
        builder.keep_session(drive, 0)?;
    }
    Ok(holds)
}

/// Closes the session an interrupted burn left open, so that the disc can be
/// appended to again. The unfinished data stays on the disc; the next session
/// takes its place as the one an operating system reads. Returns false if there
/// is nothing to close.
pub fn close_interrupted<T: Transport>(drive: &mut Drive<T>) -> Result<bool> {
    drive.recover_interrupted()?;
    let disc = drive.disc()?;
    let Some(method) = sessions_method(disc.profile.family()) else {
        return Ok(false);
    };
    if !disc.interrupted {
        return Ok(false);
    }
    drive.mmc.synchronize_cache()?;
    // The mode page must say that further sessions may follow.
    let open = Options {
        keep_open: true,
        ..Options::default()
    };
    if write_parameters(method).is_some() {
        let mut page = write_page(drive)?;
        set_parameters(&mut page, method, &open);
        drive.mmc.mode_select(&page)?;
    }
    // The last track is the unwritten one; the one before it was abandoned. A
    // drive may have closed it already.
    let _ = drive
        .mmc
        .close(Close::Track, disc.last_track.saturating_sub(1).max(1));
    drive.mmc.close(Close::Session, 0)?;
    Ok(true)
}

/// Writes `sectors` sectors of `source` to the disc, formatting a new
/// overwritable disc first. On a disc with an earlier session the image must
/// have been built for the address [`Plan::start`].
///
/// An overwritable disc is written from its start: what was on it is lost.
///
/// A failed or cancelled burn leaves the disc unfinished; its data must not be
/// trusted.
pub fn burn<T: Transport>(
    drive: &mut Drive<T>,
    source: &mut (dyn Read + Send),
    sectors: u32,
    options: &Options,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> Result<Written> {
    drive.recover_interrupted()?;
    let plan = plan(drive, sectors, options)?;
    if plan.needs_format {
        erase::format(drive, Spare::Default)?;
    }
    let head = admitted_head(drive, &plan, source)?;
    let job = Job {
        source: &mut Cursor::new(head).chain(source),
        image_sectors: sectors,
        options,
        cancel,
        progress,
    };
    with_tray_locked(drive, |drive| write_all(drive, &plan, job))
}

/// For an image that grows a disc: its first sectors, once the disc is known
/// to take what they say it is. Nothing has been written yet.
fn admitted_head<T: Transport>(
    drive: &mut Drive<T>,
    plan: &Plan,
    source: &mut (dyn Read + Send),
) -> Result<Vec<u8>> {
    let mut head = Vec::new();
    if grows(plan) {
        let length = u64::from(grow::START) * SECTOR as u64;
        source.take(length).read_to_end(&mut head)?;
        grow::admits(drive, &head)?;
    }
    Ok(head)
}

/// Runs a burn with the tray locked, and unlocks it however the burn ends.
pub(crate) fn with_tray_locked<T: Transport, R>(
    drive: &mut Drive<T>,
    write: impl FnOnce(&mut Drive<T>) -> Result<R>,
) -> Result<R> {
    drive.mmc.prevent_removal(true)?;
    let result = write(drive);
    if result.is_err() {
        // End a write the drive may still be waiting on. The first error is
        // the one worth reporting.
        let _ = drive.mmc.synchronize_cache();
    }
    let unlock = drive.mmc.prevent_removal(false);
    let done = result?;
    unlock?;
    Ok(done)
}

/// What the caller of [`burn`] supplies.
struct Job<'a> {
    source: &'a mut (dyn Read + Send),
    image_sectors: u32,
    options: &'a Options,
    cancel: &'a AtomicBool,
    progress: &'a mut dyn FnMut(Progress),
}

/// Chunks written so far.
#[derive(Default)]
struct Sent {
    sectors: u32,
    checksums: Vec<u32>,
    /// The start of an overwritable disc, waiting to be written.
    head: Vec<(u32, Vec<u8>)>,
}

fn write_all<T: Transport>(drive: &mut Drive<T>, plan: &Plan, mut job: Job<'_>) -> Result<Written> {
    set_up(drive, plan, job.options)?;
    let mut sent = stream(drive, plan, &mut job)?;
    (job.progress)(Progress::Closing);
    drive.mmc.synchronize_cache()?;
    write_start(drive, plan, &mut sent)?;
    finish(drive, plan, job.options)?;
    Ok(Written {
        start: plan.start,
        sectors: plan.sectors,
        chunk: plan.chunk,
        checksums: sent.checksums,
    })
}

/// Everything the drive is told before the first write.
fn set_up<T: Transport>(drive: &mut Drive<T>, plan: &Plan, options: &Options) -> Result<()> {
    if let Some(speed) = options.speed.or(drive.settings.max_write_speed_kb) {
        drive.mmc.set_cd_speed(u16::MAX, speed)?;
    }
    prepare(drive, plan, options)
}

/// Writes what has to come last: the start of the disc.
fn write_start<T: Transport>(drive: &mut Drive<T>, plan: &Plan, sent: &mut Sent) -> Result<()> {
    if !grows(plan) {
        return write_head(drive, sent);
    }
    let first: Vec<u8> = sent.head.drain(..).flat_map(|h| h.1).collect();
    grow::switch(drive, &first)
}

/// Whether the image goes after what an overwritable disc holds.
fn grows(plan: &Plan) -> bool {
    plan.method == Method::Overwrite && plan.start > 0
}

fn write_head<T: Transport>(drive: &mut Drive<T>, sent: &mut Sent) -> Result<()> {
    if sent.head.is_empty() {
        return Ok(());
    }
    for (lba, data) in sent.head.drain(..) {
        drive.mmc.write(lba, &data)?;
    }
    drive.mmc.synchronize_cache()
}

fn stream<T: Transport>(drive: &mut Drive<T>, plan: &Plan, job: &mut Job<'_>) -> Result<Sent> {
    let shape = Shape {
        sectors: plan.sectors,
        length: u64::from(job.image_sectors) * SECTOR as u64,
        sector_size: SECTOR,
        chunk: plan.chunk,
        buffer_mib: drive.settings.buffer_mib,
    };
    let mut sent = Sent::default();
    pipeline::stream(job.source, &shape, job.cancel, job.progress, &mut |data| {
        write_chunk(drive, plan, data, &mut sent)
    })?;
    Ok(sent)
}

fn write_chunk<T: Transport>(
    drive: &mut Drive<T>,
    plan: &Plan,
    data: Vec<u8>,
    sent: &mut Sent,
) -> Result<()> {
    let lba = plan.start + sent.sectors;
    let sectors = (data.len() / SECTOR) as u32;
    sent.checksums.push(crc32(&data));
    if grows(plan) && sent.sectors < grow::HEAD {
        sent.head.push((sent.sectors, data.clone()));
    }
    if plan.method == Method::Overwrite && !grows(plan) && sent.sectors < HELD_BACK {
        // Invalidate the old file system now; the real start goes last.
        drive.mmc.write(lba, &vec![0; data.len()])?;
        sent.head.push((lba, data));
    } else {
        drive.mmc.write(lba, &data)?;
    }
    sent.sectors += sectors;
    Ok(())
}

/// Write type, track mode and link size for mode page 05h, if the method
/// uses that page.
fn write_parameters(method: Method) -> Option<(u8, u8, u8)> {
    match method {
        Method::CdTrackAtOnce => Some((1, 4, 0)),
        Method::DvdIncremental => Some((0, 5, 16)),
        Method::DvdDiscAtOnce => Some((2, 5, 0)),
        Method::Append | Method::Overwrite => None,
    }
}

fn set_parameters(page: &mut [u8], method: Method, options: &Options) {
    let Some((write_type, track_mode, link)) = write_parameters(method) else {
        return;
    };
    // Buffer underrun protection, test write, write type.
    page[2] = 0x40 | (u8::from(options.simulate) << 4) | write_type;
    let multisession = if options.keep_open { 0xc0 } else { 0 };
    page[3] = multisession | track_mode;
    if method == Method::DvdIncremental {
        page[3] |= 0x20; // fixed packets
        page[2] |= 0x20; // link size valid
    }
    page[4] = 8; // 2048-byte mode 1 sectors
    page[5] = link;
    page[8] = 0; // session format
}

pub(crate) fn write_page<T: Transport>(drive: &mut Drive<T>) -> Result<Vec<u8>> {
    let page = drive.mmc.mode_sense(WRITE_PARAMETERS)?;
    if page.len() < 16 {
        return Err(Error::Unsupported(
            "the write parameters page is too short".into(),
        ));
    }
    Ok(page)
}

/// Sets the write parameters and reserves space as the method needs.
fn prepare<T: Transport>(drive: &mut Drive<T>, plan: &Plan, options: &Options) -> Result<()> {
    if write_parameters(plan.method).is_some() {
        set_write_mode(drive, plan.method, options)?;
    }
    // Before a track is reserved, which has to fit around the break.
    if let Some(at) = options.layer_break {
        layer::send(drive, plan.disc.profile, at)?;
    }
    if plan.method == Method::DvdDiscAtOnce {
        drive.mmc.reserve_track(plan.sectors)?;
    }
    calibrate(drive, plan.method)
}

/// Calibrates the laser before a CD, if the drive's settings ask for it.
fn calibrate<T: Transport>(drive: &mut Drive<T>, method: Method) -> Result<()> {
    if method == Method::CdTrackAtOnce && drive.settings.send_opc == Some(true) {
        drive.mmc.send_opc()?;
    }
    Ok(())
}

/// Tells the drive how the next write is laid out (mode page 05h).
fn set_write_mode<T: Transport>(
    drive: &mut Drive<T>,
    method: Method,
    options: &Options,
) -> Result<()> {
    let mut page = write_page(drive)?;
    set_parameters(&mut page, method, options);
    drive.mmc.mode_select(&page)
}

/// The CLOSE TRACK/SESSION functions that end a burn, in order.
fn closing_steps(method: Method, profile: Profile, keep_open: bool) -> &'static [Close] {
    use Close::{BackgroundFormat, Finalize, Session, Track};
    match method {
        Method::Overwrite if matches!(profile, Profile::DvdPlusRw | Profile::DvdPlusRwDl) => {
            &[BackgroundFormat, Session]
        }
        Method::Overwrite | Method::DvdDiscAtOnce => &[],
        Method::CdTrackAtOnce | Method::DvdIncremental => &[Track, Session],
        Method::Append if keep_open => &[Track, Session],
        Method::Append => &[Track, Session, Finalize],
    }
}

fn finish<T: Transport>(drive: &mut Drive<T>, plan: &Plan, options: &Options) -> Result<()> {
    if !options.simulate {
        for &step in closing_steps(plan.method, plan.disc.profile, options.keep_open) {
            // Sequential tracks are numbered from 1; this is the one just written.
            let track = match step {
                Close::Track => plan.disc.last_track.max(1),
                _ => 0,
            };
            drive.mmc.close(step, track)?;
        }
    }
    drive.mmc.wait_ready()
}
