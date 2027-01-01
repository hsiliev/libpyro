//! From arguments to an exit status, with the drives behind a trait.

use std::fs::File;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use libpyro::config::Config;
use libpyro::drive::{Drive, DriveEntry};
use libpyro::scsi::Transport;
use libpyro::{Error, Result};

use crate::args::{self, Command, Common, Line, Read};
use crate::read;
use crate::run::{self, Console, Outcome};

/// What the program needs from the computer.
pub trait Host {
    type Transport: Transport;
    fn drives(&self) -> Result<Vec<DriveEntry>>;
    fn open(&self, path: &Path, config: &Config, exclusive: bool)
        -> Result<Drive<Self::Transport>>;
    /// A flag set when the user asks to stop.
    fn cancel_flag(&self) -> &'static AtomicBool;
}

const HELP: &str = "\
pyro burns discs with its own code.

  pyro drives                     list the optical drives
  pyro ls                         list the files of a disc
  pyro extract DIR                copy the files into a new or empty directory
  pyro check                      read every file of a disc
  pyro check --against DIR        compare the disc with a directory
  pyro check --map SOURCE TARGET  ... or with what burn makes of these
                                  (--each names the files as it goes)
                                  (ls, extract and check take --image FILE)
  pyro info                       show the disc in the drive
  pyro burn SOURCE[=TARGET]...    build an image from files and write it
  pyro burn --image FILE          write a finished image
                                  (--each names the files as it goes)
  pyro audio TRACK.wav...         write an audio CD (44.1 kHz 16-bit stereo)
  pyro iso -o FILE SOURCE...      build an image file
  pyro iso --size SOURCE...       only say how many sectors it would take
  pyro blank [--full]             erase a CD-RW or DVD-RW
  pyro format                     format a rewritable disc, or a blank BD-R
  pyro close                      close a session an interrupted burn left open
  pyro eject                      unlock and open the tray
  pyro reload                     eject and load the disc

--map SOURCE TARGET, as often as needed, takes the two as they are.

Options:
  -d, --device DEV   the drive; needed when there is more than one
  --config DIR       more drive settings: DIR/<vendor>/<product>.toml
  -y, --yes          do not ask before destroying data

For burn:
  --volume NAME      name of the disc (PYRO)
  --no-joliet        leave out the Joliet names
  --udf              add a UDF 1.02 file system over the same data
  --udf-version V    the same with UDF 1.02, 2.50 (Blu-ray video) or 2.60
  --dvd-video        a DVD-Video: place the files of VIDEO_TS for players
  --bd-video         a Blu-ray video: a BDMV folder, with UDF 2.50
  --boot PATH        make the disc bootable by a BIOS; PATH is in the image
  --efi-boot PATH    the same for UEFI; PATH is a FAT image holding the loader
  --isohybrid-mbr FILE  also boot from a USB stick, with ISOLINUX's
                     isohdpfx.bin
  --grub-mbr FILE    the same with GRUB's boot_hybrid.img
  --boot-info-table  tell the --boot file where it is (isolinux, GRUB)
  --append           keep the files already on the disc 
  --keep-open        allow further sessions
  --simulate         test write with the laser off (CD, DVD-R, DVD-RW)
  --speed KBPS       write speed in kB/s
  --no-verify        do not read the disc back

For audio: --keep-open, --simulate, --speed, --no-verify, and
  --title TEXT       audio: write CD-TEXT with this album title and tracks
                     titled after their files
  --performer TEXT   audio: CD-TEXT performer of the album and its tracks
  --overburn         write a CD past its stated capacity; may fail
  --layer-break N    burn: sectors on the first layer of a DVD±R DL
  --spare SIZE       format: spare areas: none (BD-RE), least or most
  --no-gap           no two-second pause between tracks

Exit status: 0 done, 1 failed, 2 wrong usage.";

/// Drive settings: what is installed with a database, then the machine's, the
/// user's and the ones named on the command line, each over the one before.
fn config(home: Option<PathBuf>, extra: &[PathBuf]) -> Result<Config> {
    let mut config = Config::default();
    config.add_dir(Path::new("/usr/share/pyro/drives"));
    config.add_dir(Path::new("/etc/pyro/drives"));
    if let Some(home) = home {
        config.add_dir(&home.join(".config/pyro/drives"));
    }
    for path in extra {
        // A directory named on the command line has to exist.
        if !path.is_dir() {
            return Err(Error::Input(format!(
                "{}: not a directory of drive settings",
                path.display()
            )));
        }
        config.add_dir(path);
    }
    Ok(config)
}

/// The drive named, or the only one there is. pyro does not guess among
/// several.
fn device(host: &impl Host, common: &Common) -> Result<PathBuf> {
    if let Some(device) = &common.device {
        return Ok(device.clone());
    }
    match host.drives()?.as_slice() {
        [only] => Ok(only.path.clone()),
        [] => Err(Error::Input("no optical drive found".into())),
        drives => Err(Error::Input(format!(
            "there are {} drives; choose one with -d (see `pyro drives`)",
            drives.len()
        ))),
    }
}

fn open<H: Host>(host: &H, common: &Common, exclusive: bool) -> Result<Drive<H::Transport>> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let config = config(home, &common.configs)?;
    host.open(&device(host, common)?, &config, exclusive)
}

fn list(host: &impl Host, output: &mut dyn Write) -> Result<()> {
    for d in host.drives()? {
        let path = d.path.display();
        writeln!(output, "{path}  {} {} {}", d.vendor, d.model, d.firmware)?;
    }
    Ok(())
}

/// Builds an image into `file`, or without one says how large it would be.
fn iso(
    file: Option<&Path>,
    files: &[String],
    maps: &[(String, String)],
    options: libpyro::image::Options,
    output: &mut dyn Write,
) -> Result<()> {
    let mut image = run::build(files, maps, &options)?;
    match file {
        Some(file) => {
            std::io::copy(&mut image, &mut File::create(file)?)?;
            Ok(())
        }
        None => say(output, &format!("{} sectors", image.sectors())),
    }
}

/// The commands on a drive that change the disc or the tray.
fn change<H: Host>(
    host: &H,
    command: Command,
    common: &Common,
    console: &mut Console,
) -> Result<Outcome> {
    let drive = &mut open(host, common, true)?;
    match command {
        Command::Burn(job) => return run::burn_disc(drive, &job, console, host.cancel_flag()),
        Command::Audio(job) => return run::audio_disc(drive, &job, console, host.cancel_flag()),
        other => maintain(drive, other, console)?,
    }
    Ok(Outcome::Done)
}

/// The commands that write no files.
fn maintain<T: Transport>(
    drive: &mut Drive<T>,
    command: Command,
    console: &mut Console,
) -> Result<()> {
    match command {
        Command::Blank { full } => run::blank(drive, full, console),
        Command::Format { spare } => run::format(drive, spare, console),
        Command::Close => run::close(drive, console),
        Command::Eject => drive.eject(),
        _ => drive.reload().map(drop),
    }
}

fn say(output: &mut dyn Write, text: &str) -> Result<()> {
    writeln!(output, "{text}")?;
    Ok(())
}

fn info(host: &impl Host, common: &Common, output: &mut dyn Write) -> Result<()> {
    let mut drive = open(host, common, false)?;
    run::info(&mut drive, &mut Console::printing(output))
}

/// `ls`, `extract` and `check`, of an image file or else a drive's disc.
fn reading(
    host: &impl Host,
    common: &Common,
    action: &Read,
    image: Option<PathBuf>,
    output: &mut dyn Write,
    console: &mut Console,
) -> Result<Outcome> {
    let cancel = host.cancel_flag();
    if let Some(image) = image {
        return read::image(&image, action, output, console, cancel);
    }
    let mut drive = open(host, common, false)?;
    let start = drive.session_start();
    read::disc(drive, start, action, output, console, cancel)
}

/// Runs one command. `output` takes what was asked for; the console takes
/// questions and progress.
fn execute(
    host: &impl Host,
    line: Line,
    output: &mut dyn Write,
    console: &mut Console,
) -> Result<Outcome> {
    match line.command {
        Command::Help => say(output, HELP),
        Command::Version => say(output, concat!("pyro ", env!("CARGO_PKG_VERSION"))),
        Command::Drives => list(host, output),
        Command::Info => info(host, &line.common, output),
        Command::Iso {
            output: file,
            files,
            maps,
            volume,
            joliet,
            udf,
            video,
            boot,
        } => {
            let options = libpyro::image::Options {
                volume_id: volume,
                joliet,
                udf,
                video,
                boot,
                ..Default::default()
            };
            iso(file.as_deref(), &files, &maps, options, output)
        }
        Command::Read { action, image } => {
            return reading(host, &line.common, &action, image, output, console);
        }
        command => return change(host, command, &line.common, console),
    }?;
    Ok(Outcome::Done)
}

/// The whole program: returns the exit status.
pub fn main(
    args: &[String],
    host: &impl Host,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> u8 {
    let line = match args::parse(args) {
        Ok(line) => line,
        Err(message) => {
            let _ = writeln!(errors, "pyro: {message}\nTry `pyro help`.");
            return 2;
        }
    };
    let mut console = Console {
        input: Some(input),
        output: errors,
        yes: line.common.yes,
    };
    let result = execute(host, line, output, &mut console);
    let message = match result {
        Ok(Outcome::Done) => return 0,
        Ok(Outcome::Damaged) => return 1,
        Err(Error::Cancelled) => "cancelled. An unfinished disc must not be relied on.".into(),
        Err(e) => e.to_string(),
    };
    let _ = writeln!(console.output, "\npyro: {message}");
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use libpyro::sim::SimDrive;

    /// A computer with `count` simulated drives holding the same disc.
    struct Fake {
        sim: SimDrive,
        count: usize,
    }

    impl Host for Fake {
        type Transport = SimDrive;

        fn drives(&self) -> Result<Vec<DriveEntry>> {
            Ok((0..self.count)
                .map(|n| DriveEntry {
                    path: format!("/dev/sr{n}").into(),
                    vendor: "PYRO".into(),
                    model: "SIM".into(),
                    firmware: "1".into(),
                })
                .collect())
        }

        fn open(&self, _: &Path, config: &Config, _: bool) -> Result<Drive<SimDrive>> {
            Drive::new(self.sim.clone(), config)
        }

        fn cancel_flag(&self) -> &'static AtomicBool {
            static NEVER: AtomicBool = AtomicBool::new(false);
            &NEVER
        }
    }

    fn host(count: usize) -> Fake {
        Fake {
            sim: SimDrive::new(0x1a, 10_000),
            count,
        }
    }

    /// Returns the exit status, standard output and standard error.
    fn pyro(host: &Fake, command: &str, input: &str) -> (u8, String, String) {
        let args: Vec<String> = command.split_whitespace().map(String::from).collect();
        run_words(host, &args, input)
    }

    fn run_words(host: &Fake, args: &[String], input: &str) -> (u8, String, String) {
        let (mut out, mut errors) = (Vec::new(), Vec::new());
        let code = main(args, host, &mut input.as_bytes(), &mut out, &mut errors);
        let text = |b| String::from_utf8(b).unwrap();
        (code, text(out), text(errors))
    }

    #[test]
    fn the_size_of_an_image_is_told_without_writing_it() {
        let dir = std::env::temp_dir().join(format!("pyro-size-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("in")).unwrap();
        std::fs::write(dir.join("in/a.txt"), vec![1; 5000]).unwrap();
        let (files, iso) = (dir.join("in"), dir.join("a.iso"));
        for udf in ["", "--udf-version 2.50"] {
            let size = format!("iso --size {udf} {}", files.display());
            let (code, out, errors) = pyro(&host(1), &size, "");
            assert_eq!((code, errors.as_str()), (0, ""), "{udf}");
            let build = format!("iso -o {} {udf} {}", iso.display(), files.display());
            assert_eq!(pyro(&host(1), &build, "").0, 0);
            let sectors = std::fs::metadata(&iso).unwrap().len() / 2048;
            assert_eq!(out, format!("{sectors} sectors\n"), "{udf}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_is_asked_for_goes_to_standard_output() {
        let host = host(2);
        for (command, part) in [
            ("help", "pyro burn SOURCE"),
            ("--version", "pyro 0."),
            ("drives", "/dev/sr1  PYRO SIM 1"),
            ("-d /dev/sr0 info", "DVD+RW"),
        ] {
            let (code, out, errors) = pyro(&host, command, "");
            assert_eq!((code, errors.as_str()), (0, ""), "{command}");
            assert!(out.contains(part), "{command}: {out}");
        }
    }

    #[test]
    fn mistakes_and_failures_have_their_status() {
        for (count, command, status, part) in [
            (1, "fly", 2, "Try `pyro help`"),
            (0, "info", 1, "no optical drive"),
            (2, "info", 1, "there are 2 drives"),
            (1, "info --config /nonexistent.toml", 1, "nonexistent"),
            (1, "blank", 1, "cancelled"),
            (1, "iso -o /nonexistent/x.iso /etc/hostname", 1, "pyro:"),
        ] {
            let (code, _, errors) = pyro(&host(count), command, "");
            assert_eq!(code, status, "{command}: {errors}");
            assert!(errors.contains(part), "{command}: {errors}");
        }
    }

    #[test]
    fn an_image_is_built_and_burned() {
        let dir = std::env::temp_dir().join(format!("pyro-app-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, "a").unwrap();
        let iso = dir.join("a.iso");
        let host = host(1);
        let build = format!("iso -o {} {}", iso.display(), file.display());
        assert_eq!(pyro(&host, &build, "").0, 0);
        let burn = format!("burn --image {}", iso.display());
        let (code, out, errors) = pyro(&host, &burn, "yes\n");
        assert_eq!((code, out.as_str()), (0, ""), "{errors}");
        assert!(errors.contains("Verified"), "{errors}");
        assert_eq!(pyro(&host, "format -y", "").0, 0);
        assert_eq!(pyro(&host, "reload", "").0, 0);
        assert!(pyro(&host, "close", "").2.contains("Nothing to close"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn eject_unlocks_the_tray_and_leaves_it_open() {
        let host = host(1);
        host.sim.state().locked = true;
        assert_eq!(pyro(&host, "eject", "").0, 0);
        let state = host.sim.state();
        assert!(!state.locked);
        assert!(state.tray.is_some());
    }

    #[test]
    fn a_disc_and_an_image_are_listed_extracted_and_checked() {
        let dir = std::env::temp_dir().join(format!("pyro-read-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("in")).unwrap();
        std::fs::write(dir.join("in/a\tb"), "hello").unwrap();
        let iso = dir.join("a.iso");
        let host = host(1);
        let build = format!("iso -o {} {}", iso.display(), dir.join("in").display());
        assert_eq!(pyro(&host, &build, "").0, 0);
        let burn = format!("burn -y --image {}", iso.display());
        assert_eq!(pyro(&host, &burn, "").0, 0);
        let image = format!(" --image {}", iso.display());
        for (n, from) in [String::new(), image].iter().enumerate() {
            let (code, out, errors) = pyro(&host, &format!("ls{from}"), "");
            assert_eq!(code, 0, "{errors}");
            // A tab in a name is not sent to the terminal.
            assert_eq!(out, "           5  a?b\n", "{from}");
            let target = dir.join(format!("out{n}"));
            let extract = format!("extract {}{from}", target.display());
            assert_eq!(pyro(&host, &extract, "").0, 0, "{from}");
            assert_eq!(
                std::fs::read_to_string(target.join("a\tb")).unwrap(),
                "hello"
            );
            let (code, out, errors) = pyro(&host, &format!("check{from}"), "");
            assert_eq!((code, out.as_str()), (0, ""), "{errors}");
            assert!(errors.contains("Every file can be read"), "{errors}");
            let against = format!("check --against {}{from}", dir.join("in").display());
            let (code, out, errors) = pyro(&host, &against, "");
            assert_eq!((code, out.as_str()), (0, ""), "{errors}");
            assert!(errors.contains("holds what"), "{errors}");
        }
        // The files a disc was burned from, named as `burn` takes them.
        let file = dir.join("in/a\tb").display().to_string();
        let check = |target: &str| {
            let words = ["check", "--map", &file, target].map(String::from);
            run_words(&host, &words, "")
        };
        let (code, out, errors) = check("/a\tb");
        assert_eq!((code, out.as_str()), (0, ""), "{errors}");
        assert!(errors.contains("1 of 1 files match."), "{errors}");
        assert!(errors.contains("holds what was given"), "{errors}");
        let (code, out, errors) = check("/other");
        assert_eq!(
            (code != 0, out.as_str()),
            (true, "only on the disc: a?b\nmissing: other\n")
        );
        assert!(errors.contains("0 of 1 files match."), "{errors}");
        // Told as it goes: each file, and each problem once.
        let each = |target: &str| {
            let words = ["check", "--each", "--map", &file, target].map(String::from);
            run_words(&host, &words, "")
        };
        let (code, out, errors) = each("/a\tb");
        assert_eq!((code, out.as_str()), (0, "\nfile: a?b\n"), "{errors}");
        let (code, out, _) = each("/other");
        assert_eq!(
            (code != 0, out.as_str()),
            (true, "\nonly on the disc: a?b\n\nmissing: other\n")
        );
        assert_eq!(pyro(&host, "check --each", "").0, 2);
        std::fs::write(dir.join("in/a\tb"), "other").unwrap();
        std::fs::write(dir.join("in/new"), "").unwrap();
        let against = format!("check --against {}", dir.join("in").display());
        let (code, out, _) = pyro(&host, &against, "");
        assert_eq!(
            (code != 0, out.as_str()),
            (true, "differs: a?b\nmissing: new\n")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_are_read_from_the_home_directory() {
        let home = std::env::temp_dir().join(format!("pyro-home-{}", std::process::id()));
        std::fs::create_dir_all(home.join(".config/pyro/drives/V")).unwrap();
        std::fs::write(home.join(".config/pyro/drives/V/P.toml"), "nonsense").unwrap();
        let drive = libpyro::drive::Identity {
            vendor: "V".into(),
            product: "P".into(),
            firmware: String::new(),
        };
        let theirs = config(Some(home.clone()), &[]).unwrap();
        assert!(theirs.settings_for(&drive).is_err());
        assert!(config(None, &[]).unwrap().settings_for(&drive).is_ok());
        std::fs::remove_dir_all(&home).unwrap();
    }
}
