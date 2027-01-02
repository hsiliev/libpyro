//! What the commands that touch a drive do, written against any transport so
//! that the simulated drive can stand in.

use std::fs::File;
use std::io::{BufRead, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use libpyro::audio::{self, AudioDisc, CdText, Gap, TrackText};
use libpyro::burn::{
    append_address, burn, close_interrupted, has_udf, keep_previous, plan, Options, Plan, Progress,
    Written,
};
use libpyro::disc::{Family, Status};
use libpyro::drive::{Drive, Reload};
use libpyro::erase::Spare;
use libpyro::image::{self, Contents, IsoBuilder, IsoImage};
use libpyro::scsi::Transport;
use libpyro::verify::{verify, Bad};
use libpyro::{erase, Error, Result, SECTOR};

use crate::args::{Audio, Burn, Source};
use crate::names::Names;

/// Where questions are asked and answered.
pub struct Console<'a> {
    /// None when there is no one to ask.
    pub input: Option<&'a mut dyn BufRead>,
    pub output: &'a mut dyn Write,
    /// Answer every "are you sure" with yes.
    pub yes: bool,
}

impl<'a> Console<'a> {
    /// A console that only prints.
    pub fn printing(output: &'a mut dyn Write) -> Console<'a> {
        Console {
            input: None,
            output,
            yes: false,
        }
    }

    pub(crate) fn say(&mut self, text: &str) -> Result<()> {
        writeln!(self.output, "{text}")?;
        Ok(())
    }

    /// A line from the user, or nothing when there is no one to ask.
    fn ask(&mut self, question: &str) -> Result<Option<String>> {
        write!(self.output, "{question} ")?;
        self.output.flush()?;
        let mut answer = String::new();
        let read = match &mut self.input {
            // Nothing is being written while a question waits.
            Some(input) => libpyro::interrupt::uncaught(|| input.read_line(&mut answer))?,
            None => 0,
        };
        Ok((read > 0).then(|| answer.trim().to_string()))
    }

    /// Returns an error unless the user agrees to lose data.
    fn confirm(&mut self) -> Result<()> {
        if self.yes || self.ask("Type yes to continue:")?.as_deref() == Some("yes") {
            return Ok(());
        }
        Err(Error::Cancelled)
    }
}

/// How a command that could run ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// The disc does not hold what was sent.
    Damaged,
}

fn state(status: Status) -> &'static str {
    match status {
        Status::Blank => "blank",
        Status::Appendable => "appendable",
        Status::Complete => "complete",
        Status::Other => "in an unknown state",
    }
}

pub fn info<T: Transport>(drive: &mut Drive<T>, console: &mut Console) -> Result<()> {
    let id = drive.identity.clone();
    console.say(&format!("{} {} {}", id.vendor, id.product, id.firmware))?;
    let disc = drive.disc()?;
    console.say(&format!(
        "{}, {}, {} MiB free",
        disc.profile,
        state(disc.status),
        (u64::from(disc.free_sectors) * SECTOR as u64) >> 20
    ))?;
    let speeds: Vec<String> = drive.write_speeds().iter().map(u32::to_string).collect();
    if !speeds.is_empty() {
        console.say(&format!("Write speeds: {} kB/s", speeds.join(", ")))?;
    }
    if disc.interrupted {
        console.say("A burn was interrupted; run `pyro close` before appending.")?;
    }
    if !disc.formatted {
        console.say("Not formatted yet.")?;
    }
    Ok(())
}

pub fn blank<T: Transport>(drive: &mut Drive<T>, full: bool, console: &mut Console) -> Result<()> {
    let profile = drive.disc()?.profile;
    console.say(&format!("Blanking destroys everything on the {profile}."))?;
    console.confirm()?;
    console.say(if full {
        "Blanking, which takes many minutes..."
    } else {
        "Blanking..."
    })?;
    erase::blank(drive, !full)
}

pub fn format<T: Transport>(
    drive: &mut Drive<T>,
    spare: Spare,
    console: &mut Console,
) -> Result<()> {
    let profile = drive.disc()?.profile;
    console.say(&if profile.family() == Family::Overwritable {
        format!("Formatting destroys everything on the {profile}.")
    } else {
        format!("Formatting sets spare areas aside on the {profile}; it cannot be undone.")
    })?;
    console.confirm()?;
    erase::format(drive, spare)
}

pub fn close<T: Transport>(drive: &mut Drive<T>, console: &mut Console) -> Result<()> {
    if !drive.disc()?.interrupted {
        return console.say("Nothing to close.");
    }
    console.say("Closing the session a burn left open. This writes to the disc.")?;
    console.confirm()?;
    close_interrupted(drive)?;
    console.say("Closed.")
}

/// Splits `SOURCE[=TARGET]`. A file name may itself hold `=`. Without a target
/// a directory's contents go to the root, and a file goes there by its name.
fn source_and_target(argument: &str) -> Result<(PathBuf, String)> {
    let whole = Path::new(argument);
    let (source, target) = match argument.rsplit_once('=') {
        Some((s, t)) if !whole.exists() => (PathBuf::from(s), Some(t.to_string())),
        _ => (whole.to_path_buf(), None),
    };
    let target = match target {
        Some(t) => t,
        None if source.is_dir() => "/".into(),
        None => source
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::Input(format!("{argument}: give a target with `=`")))?
            .into(),
    };
    Ok((source, target))
}

/// Refuses the likely mistake of storing an image file instead of burning it.
fn check_not_an_image(files: &[String]) -> Result<()> {
    let [only] = files else { return Ok(()) };
    let path = Path::new(only);
    let iso = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("iso"));
    if iso && path.is_file() {
        return Err(Error::Input(format!(
            "to write the image use --image {only}; to store the file itself use {only}=/NAME"
        )));
    }
    Ok(())
}

pub fn collect(files: &[String], maps: &[(String, String)]) -> Result<IsoBuilder> {
    let mut builder = IsoBuilder::new();
    for argument in files {
        let (source, target) = source_and_target(argument)?;
        builder.add(&source, &target)?;
    }
    for (source, target) in maps {
        builder.add(Path::new(source), target)?;
    }
    Ok(builder)
}

pub fn build(
    files: &[String],
    maps: &[(String, String)],
    options: &image::Options,
) -> Result<IsoImage> {
    collect(files, maps)?.build(options)
}

/// The image to burn: a stream and its length.
enum Image {
    Files(IsoImage),
    File(File),
}

impl Image {
    /// The image again, from its start.
    fn rewound(&mut self) -> Result<&mut (dyn Read + Send)> {
        Ok(match self {
            Image::Files(image) => {
                image.rewind();
                image
            }
            Image::File(file) => {
                file.rewind()?;
                file
            }
        })
    }
}

/// The image's size in sectors, known before the disc is looked at.
fn measure(job: &Burn) -> Result<u32> {
    match &job.source {
        Source::Files(files) => {
            if job.maps.is_empty() {
                check_not_an_image(files)?;
            }
            Ok(build(files, &job.maps, &image_options(job, 0))?.sectors())
        }
        Source::Image(path) => {
            let length = std::fs::metadata(path)
                .map_err(|e| Error::Input(format!("{}: {e}", path.display())))?
                .len();
            if length % SECTOR as u64 != 0 {
                return Err(Error::Input(format!(
                    "{}: not a disc image (its size is not a multiple of {SECTOR})",
                    path.display()
                )));
            }
            u32::try_from(length / SECTOR as u64)
                .map_err(|_| Error::Input("the image is too large".into()))
        }
    }
}

fn image_options(job: &Burn, start: u32) -> image::Options {
    image::Options {
        volume_id: job.volume.clone(),
        joliet: job.joliet,
        udf: job.udf,
        video: job.video,
        boot: job.boot.clone(),
        start,
        ..image::Options::default()
    }
}

fn open_image(job: &Burn, start: u32) -> Result<Image> {
    match &job.source {
        Source::Files(files) => {
            let options = image_options(job, start);
            Ok(Image::Files(build(files, &job.maps, &options)?))
        }
        Source::Image(path) if start == 0 => Ok(Image::File(File::open(path)?)),
        Source::Image(_) => Err(Error::Input(format!(
            "this disc already has a session; an image made for sector 0 cannot follow it \
             (the next session starts at sector {start})"
        ))),
    }
}

/// The names of the files in the image. A finished image whose files cannot
/// be read has none, and is burned all the same.
fn names_of(job: &Burn, image: &Image) -> Names {
    let placed = match (image, &job.source) {
        (Image::Files(image), _) => image.placed().to_vec(),
        (Image::File(_), Source::Image(path)) => File::open(path)
            .map_err(Error::from)
            .and_then(|file| Contents::open(file, 0)?.placed())
            .unwrap_or_default(),
        (Image::File(_), Source::Files(_)) => Vec::new(),
    };
    Names::new(placed)
}

fn describe(plan: &Plan, append: bool, console: &mut Console) -> Result<()> {
    console.say(&format!(
        "Writing {} MiB to the {}.",
        (u64::from(plan.sectors) * SECTOR as u64).div_ceil(1 << 20),
        plan.disc.profile
    ))?;
    if plan.start > 0 {
        console.say(&format!("Writing from sector {}.", plan.start))?;
    }
    if plan.disc.profile.family() == Family::Overwritable && plan.start == 0 {
        console.say("Everything on the disc will be lost.")?;
    } else if plan.start > 0 && !append {
        console.say(
            "This adds a session. The files of earlier sessions will not be visible in it; \
             use --append to keep them.",
        )?;
    }
    Ok(())
}

fn show(progress: Progress, last: &mut u32, names: Option<&mut Names>, console: &mut Console) {
    if let (Progress::Writing { done, .. }, Some(names)) = (&progress, names) {
        if let Some(line) = names.at(*done) {
            let _ = console.output.write_all(line.as_bytes());
        }
    }
    // Progress is only for show: a failure to print must not stop a burn.
    let _ = match progress {
        Progress::Writing {
            done,
            total,
            buffer,
        } => {
            let Some(percent) = moved(done, total, last) else {
                return;
            };
            write!(
                console.output,
                "\rwriting {percent:3}%  buffer {buffer:3}%  sector {done}/{total}"
            )
        }
        Progress::Closing => writeln!(console.output, "\nclosing..."),
    };
    let _ = console.output.flush();
}

/// The percentage to show if `done` of `total` has moved on by a thousandth,
/// which is what `last` remembers.
fn moved(done: u32, total: u32, last: &mut u32) -> Option<u64> {
    let thousandth = (u64::from(done) * 1000 / u64::from(total)) as u32;
    (thousandth != *last).then(|| {
        *last = thousandth;
        u64::from(thousandth) / 10
    })
}

/// Reads a disc back with `read`, showing how far it has got and, as each is
/// found, the ranges that did not survive.
fn read_back<R>(
    console: &mut Console,
    mut names: Option<&mut Names>,
    read: impl FnOnce(&mut dyn FnMut(u32, u32, Option<Bad>)) -> Result<R>,
) -> Result<R> {
    console.say("Verifying...")?;
    let mut last = u32::MAX;
    let report = read(&mut |done, total, bad| {
        if let Some((sector, count, differs)) = bad {
            let _ = write!(console.output, "\nbad sectors {sector} {count}\n");
            if let Some(names) = names.as_deref_mut() {
                let lines = names.failed(sector, count, differs);
                let _ = console.output.write_all(lines.as_bytes());
            }
        }
        if let Some(line) = names.as_deref_mut().and_then(|names| names.at(done)) {
            let _ = console.output.write_all(line.as_bytes());
        }
        if let Some(percent) = moved(done, total, &mut last) {
            let _ = write!(
                console.output,
                "\rverifying {percent:3}%  sector {done}/{total}"
            );
        }
        let _ = console.output.flush();
    });
    // Whatever follows, an error too, starts on its own line.
    if last != u32::MAX {
        let _ = writeln!(console.output);
    }
    report
}

/// How long to wait before a look for a tray the user has to push in: longer
/// once ten minutes have passed.
fn pace(look: u32) -> Duration {
    Duration::from_secs(if look < 120 { 5 } else { 10 })
}

/// Reloads the disc, waiting for the user to push in a tray that cannot close
/// itself.
fn reload_disc<T: Transport>(
    drive: &mut Drive<T>,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<()> {
    if drive.reload()? == Reload::NeedsUser {
        console.say("Push the tray closed. Waiting for the disc (Ctrl-C stops).")?;
        let wait = |look| {
            if cfg!(test) {
                Duration::ZERO
            } else {
                pace(look)
            }
        };
        drive.wait_for_user(wait, cancel)?;
    }
    Ok(())
}

/// Asks before writing, unless it is a test write.
fn agree(simulate: bool, console: &mut Console) -> Result<()> {
    if simulate {
        console.say("Test write: the laser stays off.")
    } else {
        console.confirm()
    }
}

/// Reads the audio CD back.
fn check_audio<T: Transport>(
    drive: &mut Drive<T>,
    disc: &AudioDisc,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    let report = read_back(console, None, |show| {
        audio::verify(drive, disc, cancel, &mut |done, total| {
            show(done, total, None)
        })
    })?;
    if let (true, Some(offset)) = (report.passed(), report.offset) {
        console.say(&format!(
            "Verified: the disc holds what was sent (drive sample offset {offset})."
        ))?;
        return Ok(Outcome::Done);
    }
    if report.text_differs {
        console.say("The CD-TEXT on the disc is not what was sent.")?;
    }
    console.say(&format!(
        "VERIFY FAILED. Unreadable (sector, count): {:?}. Different: {:?}.",
        report.unreadable, report.different
    ))?;
    Ok(Outcome::Damaged)
}

/// Reloads and then reads back, if asked to.
fn finished<T: Transport>(
    drive: &mut Drive<T>,
    simulate: bool,
    check: bool,
    console: &mut Console,
    cancel: &AtomicBool,
    read_back: impl FnOnce(&mut Drive<T>, &mut Console) -> Result<Outcome>,
) -> Result<Outcome> {
    if simulate {
        // Drives report the disc wrongly after a test write until reloaded.
        reload_disc(drive, console, cancel)?;
        console.say("Test write finished.")?;
    } else if !check {
        console.say("Written, not verified.")?;
    } else {
        reload_disc(drive, console, cancel)?;
        return read_back(drive, console);
    }
    Ok(Outcome::Done)
}

/// The CD-TEXT asked for, with each track titled after its file.
fn cd_text(job: &Audio) -> Option<CdText> {
    if job.title.is_none() && job.performer.is_none() {
        return None;
    }
    let performer = job.performer.clone().unwrap_or_default();
    let tracks = job.files.iter().map(|file| TrackText {
        title: file
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        performer: performer.clone(),
    });
    Some(CdText {
        title: job.title.clone().unwrap_or_default(),
        tracks: tracks.collect(),
        performer,
    })
}

/// The tracks to write, as the job describes them.
fn tracks(job: &Audio) -> Result<AudioDisc> {
    let gap = if job.gap { Gap::Standard } else { Gap::None };
    let disc = AudioDisc::open(&job.files, gap)?;
    match cd_text(job) {
        Some(text) => disc.with_text(&text),
        None => Ok(disc),
    }
}

pub fn audio_disc<T: Transport>(
    drive: &mut Drive<T>,
    job: &Audio,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    let disc = tracks(job)?;
    drive.recover_interrupted()?;
    let options = Options {
        keep_open: job.keep_open,
        simulate: job.simulate,
        speed: job.speed,
        grow: false,
        overburn: job.overburn,
        ..Options::default()
    };
    audio::check(drive, &disc, &options)?;
    let seconds = disc.layout().end() / 75;
    console.say(&format!(
        "Writing an audio CD of {} tracks, {}:{:02}.",
        job.files.len(),
        seconds / 60,
        seconds % 60
    ))?;
    agree(job.simulate, console)?;
    let mut last = u32::MAX;
    audio::burn(drive, &disc, &options, cancel, &mut |p| {
        show(p, &mut last, None, console)
    })?;
    finished(
        drive,
        job.simulate,
        job.verify,
        console,
        cancel,
        |drive, console| check_audio(drive, &disc, console, cancel),
    )
}

fn warn_of_lost_udf<T: Transport>(
    drive: &mut Drive<T>,
    job: &Burn,
    console: &mut Console,
) -> Result<()> {
    if job.udf.is_none() && has_udf(drive) {
        console.say(
            "The disc has UDF and what is added will not: systems will show the disc \
             through ISO 9660 alone. Use --udf or --udf-version to keep UDF.",
        )?;
    }
    Ok(())
}

/// The image of a burn that keeps the disc's earlier files, which have to be
/// read before the image's size is known.
fn appended<T: Transport>(
    drive: &mut Drive<T>,
    job: &Burn,
    console: &mut Console,
) -> Result<IsoImage> {
    let Source::Files(files) = &job.source else {
        return Err(Error::Input("only files can be appended".into()));
    };
    let mut builder = collect(files, &job.maps)?;
    let kept = keep_previous(drive, &mut builder)?;
    console.say(if kept {
        "The files already on the disc stay visible."
    } else {
        "The disc holds no session: there is nothing to keep."
    })?;
    let start = if kept {
        warn_of_lost_udf(drive, job, console)?;
        append_address(drive)?
    } else {
        drive.disc()?.next_address
    };
    builder.build(&image_options(job, start))
}

/// The plan for a burn and the image it will write.
fn planned<T: Transport>(
    drive: &mut Drive<T>,
    job: &Burn,
    options: &Options,
    console: &mut Console,
) -> Result<(u32, Plan, Image)> {
    if job.append {
        drive.recover_interrupted()?;
        let image = appended(drive, job, console)?;
        let sectors = image.sectors();
        let plan = plan(drive, sectors, options)?;
        return Ok((sectors, plan, Image::Files(image)));
    }
    // The source is checked before the drive is touched.
    let sectors = measure(job)?;
    drive.recover_interrupted()?;
    let plan = plan(drive, sectors, options)?;
    let image = open_image(job, plan.start)?;
    Ok((sectors, plan, image))
}

/// Plans the burn, opens the image and asks the user. Nothing is written yet.
fn prepare<T: Transport>(
    drive: &mut Drive<T>,
    job: &Burn,
    console: &mut Console,
) -> Result<(u32, Options, Image)> {
    let options = Options {
        keep_open: job.keep_open,
        simulate: job.simulate,
        speed: job.speed,
        grow: job.append,
        overburn: job.overburn,
        layer_break: job.layer_break,
    };
    let (sectors, plan, image) = planned(drive, job, &options, console)?;
    describe(&plan, job.append, console)?;
    agree(job.simulate, console)?;
    Ok((sectors, options, image))
}

/// Reads back what was written.
fn check<T: Transport>(
    drive: &mut Drive<T>,
    written: &Written,
    image: &mut Image,
    mut names: Option<&mut Names>,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    if let Some(names) = names.as_deref_mut() {
        names.read_back(written.start);
    }
    let report = read_back(console, names, |show| {
        verify(drive, written, image.rewound()?, cancel, show)
    })?;
    if report.passed() {
        console.say("Verified: the disc holds what was sent.")?;
        return Ok(Outcome::Done);
    }
    console.say(&format!(
        "VERIFY FAILED. Unreadable (sector, count): {:?}. Different: {:?}.",
        report.unreadable, report.different
    ))?;
    Ok(Outcome::Damaged)
}

fn write<T: Transport>(
    drive: &mut Drive<T>,
    image: &mut Image,
    sectors: u32,
    options: &Options,
    mut names: Option<&mut Names>,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Written> {
    let mut last = u32::MAX;
    let mut progress = |p| show(p, &mut last, names.as_deref_mut(), console);
    match image {
        Image::Files(i) => burn(drive, i, sectors, options, cancel, &mut progress),
        Image::File(f) => burn(drive, f, sectors, options, cancel, &mut progress),
    }
}

pub fn burn_disc<T: Transport>(
    drive: &mut Drive<T>,
    job: &Burn,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    let (sectors, options, mut image) = prepare(drive, job, console)?;
    let mut names = job.each.then(|| names_of(job, &image));
    let written = write(
        drive,
        &mut image,
        sectors,
        &options,
        names.as_mut(),
        console,
        cancel,
    )?;
    finished(
        drive,
        job.simulate,
        job.verify,
        console,
        cancel,
        |drive, console| check(drive, &written, &mut image, names.as_mut(), console, cancel),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use libpyro::config::Config;
    use libpyro::sim::SimDrive;
    use std::fs;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let path = std::env::temp_dir().join(format!("pyro-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(path.join("data")).unwrap();
            fs::write(path.join("data/a.txt"), "a").unwrap();
            Dir(path)
        }

        fn path(&self, name: &str) -> String {
            self.0.join(name).to_str().unwrap().into()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn drive(code: u16) -> (SimDrive, Drive<SimDrive>) {
        let sim = SimDrive::new(code, 10_000);
        let drive = Drive::new(sim.clone(), &Config::default()).unwrap();
        (sim, drive)
    }

    fn job(source: Source) -> Burn {
        Burn {
            source,
            maps: Vec::new(),
            volume: "TEST".into(),
            joliet: true,
            udf: None,
            video: None,
            boot: Default::default(),
            append: false,
            each: false,
            overburn: false,
            layer_break: None,
            keep_open: false,
            simulate: false,
            speed: None,
            verify: true,
        }
    }

    /// Runs `what` with the given typed input and returns what was printed.
    fn talk<R>(input: &str, what: impl FnOnce(&mut Console) -> R) -> (R, String) {
        let mut input = input.as_bytes();
        let mut output = Vec::new();
        let result = what(&mut Console {
            input: Some(&mut input),
            output: &mut output,
            yes: false,
        });
        (result, String::from_utf8(output).unwrap())
    }

    fn burn_with(d: &mut Drive<SimDrive>, job: &Burn, input: &str) -> (Result<Outcome>, String) {
        talk(input, |c| burn_disc(d, job, c, &AtomicBool::new(false)))
    }

    #[test]
    fn a_mapped_target_is_taken_as_it_is() {
        let dir = Dir::new("maps");
        let (sim, mut d) = drive(0x0a);
        let mapped = Burn {
            maps: vec![(dir.path("data"), "x=y".into())],
            ..job(Source::Files(Vec::new()))
        };
        let (result, _) = burn_with(&mut d, &mapped, "yes\n");
        assert_eq!(result.unwrap(), Outcome::Done);
        let root = sim.state().sectors[&16][158..162].to_vec();
        let root = u32::from_le_bytes(root.try_into().unwrap());
        let listed = String::from_utf8_lossy(&sim.state().sectors[&root]).into_owned();
        assert!(listed.contains("x=y"), "{listed}");
    }

    #[test]
    fn files_are_burned_and_verified_after_a_yes() {
        let dir = Dir::new("burn");
        let (sim, mut d) = drive(0x1a);
        let job = job(Source::Files(vec![dir.path("data")]));
        let (result, text) = burn_with(&mut d, &job, "yes\n");
        assert_eq!(result.unwrap(), Outcome::Done, "{text}");
        for part in [
            "Everything on the disc will be lost",
            "writing 100%",
            "%  sector ",
            "\rverifying 100%  sector ",
            "Verified",
        ] {
            assert!(text.contains(part), "{text}");
        }
        assert!(!sim.state().sectors.is_empty());
    }

    #[test]
    fn nothing_is_written_without_a_yes() {
        let dir = Dir::new("no");
        for answer in ["", "no\n", "y\n"] {
            let (sim, mut d) = drive(0x09);
            let job = job(Source::Files(vec![dir.path("data")]));
            let (result, _) = burn_with(&mut d, &job, answer);
            assert!(matches!(result, Err(Error::Cancelled)), "{answer:?}");
            assert!(sim.state().sectors.is_empty());
        }
    }

    #[test]
    fn a_test_write_needs_no_yes() {
        let dir = Dir::new("simulate");
        let (sim, mut d) = drive(0x0a);
        let job = Burn {
            simulate: true,
            ..job(Source::Files(vec![dir.path("data")]))
        };
        assert_eq!(burn_with(&mut d, &job, "").0.unwrap(), Outcome::Done);
        assert!(sim.state().sectors.is_empty());
    }

    #[test]
    fn an_image_file_is_written_as_it_is() {
        let dir = Dir::new("image");
        fs::write(dir.path("x.iso"), vec![7; 32 * SECTOR]).unwrap();
        let (sim, mut d) = drive(0x1b);
        let job = Burn {
            keep_open: true,
            verify: false,
            ..job(Source::Image(dir.path("x.iso").into()))
        };
        let (result, text) = burn_with(&mut d, &job, "yes\n");
        assert!(text.contains("not verified"));
        assert_eq!(result.unwrap(), Outcome::Done);
        assert_eq!(sim.state().sectors[&31], vec![7; SECTOR]);
        // An image made for sector 0 cannot be a second session.
        let (result, _) = burn_with(&mut d, &job, "yes\n");
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("already has a session"));
    }

    #[test]
    fn files_can_be_appended_with_a_warning() {
        let dir = Dir::new("append");
        let (_, mut d) = drive(0x0a);
        let job = Burn {
            keep_open: true,
            ..job(Source::Files(vec![dir.path("data")]))
        };
        burn_with(&mut d, &job, "yes\n").0.unwrap();
        let (result, text) = burn_with(&mut d, &job, "yes\n");
        assert_eq!(result.unwrap(), Outcome::Done);
        assert!(text.contains("\nWriting from sector "), "{text}");
        assert!(
            text.contains("earlier sessions will not be visible"),
            "{text}"
        );
    }

    #[test]
    fn appending_keeps_the_earlier_files() {
        let dir = Dir::new("keep");
        fs::write(dir.path("later.txt"), "later").unwrap();
        let (sim, mut d) = drive(0x0a);
        let first = Burn {
            keep_open: true,
            append: true,
            ..job(Source::Files(vec![dir.path("data")]))
        };
        let (result, text) = burn_with(&mut d, &first, "yes\n");
        assert_eq!(result.unwrap(), Outcome::Done);
        assert!(text.contains("nothing to keep"), "{text}");
        let second = Burn {
            source: Source::Files(vec![dir.path("later.txt")]),
            ..first
        };
        let (result, text) = burn_with(&mut d, &second, "yes\n");
        assert_eq!(result.unwrap(), Outcome::Done);
        assert!(text.contains("stay visible"), "{text}");
        let start = sim.state().sessions_at.0;
        let root = sim.state().sectors[&(start + 16)][158..162].to_vec();
        let root = u32::from_le_bytes(root.try_into().unwrap());
        let listed = String::from_utf8_lossy(&sim.state().sectors[&root]).into_owned();
        for name in ["a.txt", "later.txt"] {
            assert!(listed.contains(name), "{name}");
        }
    }

    #[test]
    fn leaving_udf_behind_is_said() {
        use libpyro::udf::Revision::V102;
        let dir = Dir::new("lose-udf");
        for (first, then, warned) in [
            (Some(V102), None, true),
            (Some(V102), Some(V102), false),
            (None, None, false),
        ] {
            // A CD with sessions, and a DVD+RW whose volume grows.
            for profile in [0x0a, 0x1a] {
                let (_, mut d) = drive(profile);
                let mut burn = Burn {
                    keep_open: profile == 0x0a,
                    udf: first,
                    ..job(Source::Files(vec![dir.path("data")]))
                };
                burn_with(&mut d, &burn, "yes\n").0.unwrap();
                fs::write(dir.path("later.txt"), "later").unwrap();
                burn.source = Source::Files(vec![dir.path("later.txt")]);
                (burn.udf, burn.append) = (then, true);
                let (result, text) = burn_with(&mut d, &burn, "yes\n");
                assert_eq!(
                    result.unwrap_or_else(|e| panic!("{profile:#x} {first:?} {then:?} {e} {text}")),
                    Outcome::Done
                );
                let found = text.contains("The disc has UDF");
                assert_eq!(found, warned, "{profile:#x} {first:?} {then:?} {text}");
            }
        }
    }

    #[test]
    fn formatting_a_bd_r_is_said_to_be_for_good() {
        let (_, mut d) = drive(0x41);
        let (result, text) = talk("yes\n", |c| format(&mut d, Spare::Default, c));
        result.unwrap();
        assert!(text.contains("cannot be undone"), "{text}");
        let (_, mut d) = drive(0x43);
        let (result, text) = talk("yes\n", |c| format(&mut d, Spare::Default, c));
        result.unwrap();
        assert!(text.contains("destroys everything"), "{text}");
    }

    #[test]
    fn a_title_puts_cd_text_on_the_disc() {
        let dir = Dir::new("cd-text");
        wav(&dir.path("01 First.wav"), 100_000);
        let (_, mut d) = drive(0x09);
        let job = Audio {
            title: Some("Album".into()),
            ..audio(vec![dir.path("01 First.wav")])
        };
        let (result, text) = play(&mut d, &job, "yes\n");
        assert_eq!(result.unwrap(), Outcome::Done, "{text}");
        let written: String = d
            .cd_text()
            .unwrap()
            .iter()
            .filter(|p| p[0] == 0x80)
            .flat_map(|p| p[4..16].iter().map(|&b| char::from(b)))
            .collect();
        assert!(written.starts_with("Album\0"), "{written:?}");
        assert!(written.contains("01 First"), "{written:?}");
    }

    #[test]
    fn a_wrong_source_is_refused_before_the_disc_is_touched() {
        let dir = Dir::new("wrong");
        fs::write(dir.path("odd.iso"), "not sectors").unwrap();
        for (source, part) in [
            (Source::Files(vec![dir.path("odd.iso")]), "--image"),
            (
                Source::Image(dir.path("odd.iso").into()),
                "multiple of 2048",
            ),
            (Source::Image(dir.path("missing").into()), "missing"),
            (Source::Files(vec![dir.path("missing")]), "missing"),
        ] {
            let (sim, mut d) = drive(0x09);
            let error = burn_with(&mut d, &job(source), "yes\n").0.unwrap_err();
            assert!(error.to_string().contains(part), "{error}");
            assert!(sim.state().log.iter().all(|c| c[0] == 0x12));
        }
    }

    /// A CD-quality WAV file of `samples` samples of noise.
    fn wav(path: &str, samples: u32) {
        let mut x = samples;
        let data: Vec<u8> = (0..samples * 4)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        let mut f = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0".to_vec();
        f.extend(44100u32.to_le_bytes());
        f.extend((44100u32 * 4).to_le_bytes());
        f.extend([4, 0, 16, 0]);
        f.extend(b"data");
        f.extend((data.len() as u32).to_le_bytes());
        f.extend(data);
        fs::write(path, f).unwrap();
    }

    fn audio(files: Vec<String>) -> Audio {
        Audio {
            files: files.into_iter().map(PathBuf::from).collect(),
            gap: true,
            keep_open: false,
            simulate: false,
            speed: None,
            verify: true,
            title: None,
            performer: None,
            overburn: false,
        }
    }

    fn play(d: &mut Drive<SimDrive>, job: &Audio, input: &str) -> (Result<Outcome>, String) {
        talk(input, |c| audio_disc(d, job, c, &AtomicBool::new(false)))
    }

    #[test]
    fn audio_is_burned_and_verified_after_a_yes() {
        let dir = Dir::new("audio");
        wav(&dir.path("1.wav"), 100_000);
        wav(&dir.path("2.wav"), 3_000_000);
        let job = audio(vec![dir.path("1.wav"), dir.path("2.wav")]);
        let (sim, mut d) = {
            let sim = SimDrive::new(0x0a, 100_000);
            (sim.clone(), Drive::new(sim, &Config::default()).unwrap())
        };
        assert!(matches!(
            play(&mut d, &job, "no\n").0,
            Err(Error::Cancelled)
        ));
        assert!(sim.state().sectors.is_empty());
        sim.state().read_offset = 7;
        let (result, text) = play(&mut d, &job, "yes\n");
        assert_eq!(result.unwrap(), Outcome::Done, "{text}");
        for part in [
            "2 tracks, 1:14",
            "writing 100%",
            "\rverifying 100%  sector ",
            "Verified",
            "offset 7",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    #[test]
    fn audio_test_write_unverified_and_failed_check() {
        let dir = Dir::new("audio-modes");
        wav(&dir.path("1.wav"), 100_000);
        let files = vec![dir.path("1.wav")];
        let (sim, mut d) = drive(0x09);
        let job = Audio {
            simulate: true,
            ..audio(files.clone())
        };
        let (result, text) = play(&mut d, &job, "");
        assert_eq!(result.unwrap(), Outcome::Done, "{text}");
        assert!(sim.state().sectors.is_empty());
        let job = Audio {
            verify: false,
            ..audio(files.clone())
        };
        assert!(play(&mut d, &job, "yes\n").1.contains("not verified"));
        let disc = AudioDisc::open(&job.files, Gap::Standard).unwrap();
        sim.state().sectors.insert(100, vec![0; 2352]);
        let cancel = AtomicBool::new(false);
        let (result, text) = talk("", |c| check_audio(&mut d, &disc, c, &cancel));
        assert_eq!(result.unwrap(), Outcome::Damaged);
        assert!(text.contains("VERIFY FAILED"), "{text}");
        let (result, _) = play(&mut d, &audio(vec![dir.path("missing.wav")]), "yes\n");
        assert!(result.unwrap_err().to_string().contains("missing.wav"));
    }

    #[test]
    fn each_file_is_named_when_asked_while_writing_and_reading_back() {
        let dir = Dir::new("each");
        fs::write(dir.path("data/b.bin"), vec![1; 100 * SECTOR]).unwrap();
        let iso = dir.path("a.iso");
        let mut builder = IsoBuilder::new();
        builder.add(Path::new(&dir.path("data")), "/").unwrap();
        let mut image = builder.build(&image::Options::default()).unwrap();
        std::io::copy(&mut image, &mut File::create(&iso).unwrap()).unwrap();
        for source in [
            Source::Files(vec![dir.path("data")]),
            Source::Image(iso.into()),
        ] {
            let (_, mut d) = drive(0x1a);
            let named = Burn {
                each: true,
                ..job(source)
            };
            let (result, text) = burn_with(&mut d, &named, "yes\n");
            assert_eq!(result.unwrap(), Outcome::Done, "{text}");
            let (writing, reading) = text.split_once("Verifying...").unwrap();
            assert!(
                writing.contains("file: ") && writing.contains("b.bin\n"),
                "{text}"
            );
            assert!(reading.contains("b.bin\n"), "{text}");
        }
        let (_, mut d) = drive(0x1a);
        let (_, text) = burn_with(&mut d, &job(Source::Files(vec![dir.path("data")])), "yes\n");
        assert!(!text.contains("file: "), "{text}");
    }

    #[test]
    fn a_disc_that_differs_fails_the_check() {
        let (sim, mut d) = drive(0x1b);
        let image = vec![7; 32 * SECTOR];
        let cancel = AtomicBool::new(false);
        let written = burn(
            &mut d,
            &mut image.as_slice(),
            32,
            &Options::default(),
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        sim.state().sectors.insert(3, vec![0; SECTOR]);
        let dir = Dir::new("differs");
        fs::write(dir.path("a.iso"), &image).unwrap();
        let mut again = Image::File(File::open(dir.path("a.iso")).unwrap());
        let (result, text) = talk("", |c| {
            check(&mut d, &written, &mut again, None, c, &cancel)
        });
        assert_eq!(result.unwrap(), Outcome::Damaged);
        assert!(text.contains("\nbad sectors 0 16\n"), "{text}");
        assert!(text.contains("VERIFY FAILED"), "{text}");
    }

    /// Burns on a drive whose tray the user pushes in after `looks` looks,
    /// or never.
    fn burn_on_a_slim_drive(
        name: &str,
        looks: Option<u32>,
        cancel: &AtomicBool,
    ) -> (Result<Outcome>, String) {
        let dir = Dir::new(name);
        fs::create_dir_all(dir.path("drives/PYRO")).unwrap();
        fs::write(
            dir.path("drives/PYRO/default.toml"),
            "tray_can_close=false\n",
        )
        .unwrap();
        let mut config = Config::default();
        config.add_dir(Path::new(&dir.path("drives")));
        let sim = SimDrive::new(0x1a, 10_000);
        sim.state().pushed_in_after = looks;
        let mut d = Drive::new(sim, &config).unwrap();
        let job = job(Source::Files(vec![dir.path("data")]));
        talk("yes\n", |console| burn_disc(&mut d, &job, console, cancel))
    }

    #[test]
    fn a_tray_that_cannot_close_is_watched_until_the_user_pushes_it_in() {
        let (result, text) = burn_on_a_slim_drive("tray", Some(3), &AtomicBool::new(false));
        assert_eq!(result.unwrap(), Outcome::Done, "{text}");
        assert!(text.contains("Push the tray closed"), "{text}");
        assert!(text.contains("Verified"), "{text}");
    }

    #[test]
    fn a_tray_pushed_in_after_an_hour_is_still_verified() {
        let (result, text) = burn_on_a_slim_drive("tray-late", Some(420), &AtomicBool::new(false));
        assert_eq!(result.unwrap(), Outcome::Done, "{text}");
        assert!(text.contains("Verified"), "{text}");
    }

    #[test]
    fn the_tray_is_looked_at_less_often_after_ten_minutes() {
        let waited: Duration = (0..120).map(pace).sum();
        assert_eq!(waited, Duration::from_secs(600));
        assert_eq!(pace(119), Duration::from_secs(5));
        assert_eq!(pace(120), Duration::from_secs(10));
        assert_eq!(pace(100_000), Duration::from_secs(10));
    }

    #[test]
    fn sources_and_targets() {
        let dir = Dir::new("targets");
        let file = dir.path("data/a.txt");
        let odd = dir.path("k=v");
        fs::write(&odd, "").unwrap();
        for (argument, target) in [
            (dir.path("data"), "/"),
            (file.clone(), "a.txt"),
            (format!("{file}=/docs/b"), "/docs/b"),
            (odd.clone(), "k=v"),
        ] {
            assert_eq!(
                source_and_target(&argument).unwrap().1,
                target,
                "{argument}"
            );
        }
        assert!(source_and_target("/..").is_ok());
    }

    #[test]
    fn info_lists_the_write_speeds_of_the_disc_in_the_drive() {
        let (sim, mut d) = drive(0x1a);
        sim.state().speeds = vec![5540, 1385];
        let (result, text) = talk("", |c| info(&mut d, c));
        result.unwrap();
        assert!(text.contains("Write speeds: 1385, 5540 kB/s\n"), "{text}");
        // A drive that cannot say: no line, and no failure.
        sim.state().speeds.clear();
        let (result, text) = talk("", |c| info(&mut d, c));
        result.unwrap();
        assert!(!text.contains("Write speeds"), "{text}");
    }

    #[test]
    fn info_blank_format_and_close() {
        let (sim, mut d) = drive(0x0a);
        let (result, text) = talk("", |c| info(&mut d, c));
        result.unwrap();
        assert!(text.contains("CD-RW, blank, 19 MiB free"), "{text}");
        assert!(talk("no\n", |c| blank(&mut d, false, c)).0.is_err());
        talk("yes\n", |c| blank(&mut d, true, c)).0.unwrap();
        assert!(sim.state().log.iter().any(|c| c[0] == 0xa1 && c[1] == 0x10));
        assert!(talk("", |c| close(&mut d, c))
            .1
            .contains("Nothing to close"));
        sim.state().track_open = true;
        assert!(talk("", |c| info(&mut d, c)).1.contains("pyro close"));
        assert!(talk("yes\n", |c| close(&mut d, c)).1.contains("Closed"));
        let (sim, mut d) = drive(0x1a);
        assert!(talk("", |c| info(&mut d, c)).1.contains("Not formatted"));
        talk("yes\n", |c| format(&mut d, Spare::Default, c))
            .0
            .unwrap();
        assert!(sim.state().formatted);
    }
}
