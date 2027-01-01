//! The command line, parsed without touching any file or drive.

use libpyro::erase::Spare;
use libpyro::image::{Boot, Mbr, MbrStyle, Video};
use libpyro::udf::Revision;
use std::path::PathBuf;

#[derive(Debug, Default, PartialEq)]
pub struct Common {
    pub device: Option<PathBuf>,
    pub configs: Vec<PathBuf>,
    pub yes: bool,
}

#[derive(Debug, PartialEq)]
pub enum Source {
    /// A finished image file, written as it is.
    Image(PathBuf),
    /// Files and directories as `SOURCE[=TARGET]`, built into an image.
    Files(Vec<String>),
}

#[derive(Debug, PartialEq)]
pub struct Burn {
    pub source: Source,
    /// `--map SOURCE TARGET`, taken as they are, beside the source's files.
    pub maps: Vec<(String, String)>,
    pub volume: String,
    pub joliet: bool,
    pub udf: Option<Revision>,
    pub video: Option<Video>,
    pub boot: Boot,
    /// Keep the files already on the disc.
    pub append: bool,
    /// Name the files as the burn reaches them, and those it cannot read back.
    pub each: bool,
    pub overburn: bool,
    pub layer_break: Option<u32>,
    pub keep_open: bool,
    pub simulate: bool,
    pub speed: Option<u16>,
    pub verify: bool,
}

#[derive(Debug, PartialEq)]
pub struct Audio {
    /// WAV files, in track order.
    pub files: Vec<PathBuf>,
    /// Two seconds of silence between tracks.
    pub gap: bool,
    pub keep_open: bool,
    pub simulate: bool,
    pub speed: Option<u16>,
    pub verify: bool,
    /// CD-TEXT: the album's title and performer.
    pub title: Option<String>,
    pub performer: Option<String>,
    pub overburn: bool,
}

/// What to do with what a disc or image holds.
#[derive(Debug, PartialEq)]
pub enum Read {
    List,
    Extract(PathBuf),
    Check,
    /// Compare the disc with a directory.
    Compare(PathBuf),
    /// Compare it with what `burn` would make of `--map SOURCE TARGET`,
    /// with `--each` naming files as they are taken up.
    CompareFiles(Vec<(String, String)>, bool),
}

#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    Version,
    Drives,
    Info,
    Iso {
        /// The file to write; None to only say how large it would be.
        output: Option<PathBuf>,
        files: Vec<String>,
        /// `--map SOURCE TARGET`, taken as they are.
        maps: Vec<(String, String)>,
        volume: String,
        joliet: bool,
        udf: Option<Revision>,
        video: Option<Video>,
        boot: Boot,
    },
    Burn(Burn),
    Audio(Audio),
    Read {
        action: Read,
        /// An image file instead of the disc in a drive.
        image: Option<PathBuf>,
    },
    Blank {
        full: bool,
    },
    Format {
        spare: Spare,
    },
    Close,
    /// Unlock and open the tray, and leave it open.
    Eject,
    Reload,
}

#[derive(Debug, PartialEq)]
pub struct Line {
    pub common: Common,
    pub command: Command,
}

/// The options with a value of the commands that read a disc.
fn reading_values(command: &str) -> &'static [&'static str] {
    if command == "check" {
        &["--image", "--against"]
    } else {
        &["--image"]
    }
}

/// Options that take a value, and those that do not, per command.
fn allowed(command: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match command {
        "drives" | "info" | "close" | "eject" | "reload" => (&[], &[]),
        "format" => (&["--spare"], &[]),
        "blank" => (&[], &["--full"]),
        "iso" => (
            &[
                "-o",
                "--volume",
                "--udf-version",
                "--boot",
                "--efi-boot",
                "--isohybrid-mbr",
                "--grub-mbr",
            ],
            &[
                "--size",
                "--no-joliet",
                "--udf",
                "--dvd-video",
                "--bd-video",
                "--boot-info-table",
            ],
        ),
        "ls" | "extract" => (reading_values(command), &[]),
        "check" => (reading_values(command), &["--each"]),
        "audio" => (
            &["--speed", "--title", "--performer"],
            &[
                "--keep-open",
                "--simulate",
                "--no-verify",
                "--no-gap",
                "--overburn",
            ],
        ),
        "burn" => (
            &[
                "--image",
                "--volume",
                "--udf-version",
                "--speed",
                "--boot",
                "--efi-boot",
                "--isohybrid-mbr",
                "--grub-mbr",
                "--layer-break",
            ],
            &[
                "--overburn",
                "--keep-open",
                "--simulate",
                "--no-verify",
                "--no-joliet",
                "--udf",
                "--dvd-video",
                "--bd-video",
                "--append",
                "--boot-info-table",
                "--each",
            ],
        ),
        _ => return None,
    })
}

/// The arguments sorted into words and options.
#[derive(Default)]
struct Words {
    common: Common,
    command: Option<String>,
    rest: Vec<String>,
    values: Vec<(String, String)>,
    flags: Vec<String>,
    maps: Vec<(String, String)>,
}

impl Words {
    fn read(args: &[String]) -> Result<Words, String> {
        let mut words = Words::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                words.rest.extend(args.by_ref().cloned());
            } else if arg.len() > 1 && arg.starts_with('-') {
                words.option(arg, &mut args)?;
            } else if words.command.is_none() {
                words.command = Some(arg.clone());
            } else {
                words.rest.push(arg.clone());
            }
        }
        Ok(words)
    }

    fn option<'a>(
        &mut self,
        arg: &str,
        args: &mut impl Iterator<Item = &'a String>,
    ) -> Result<(), String> {
        let (name, given) = match arg.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (arg, None),
        };
        if name == "--map" {
            let (None, Some(source), Some(target)) = (given.as_ref(), args.next(), args.next())
            else {
                return Err("--map needs a source and a target".into());
            };
            self.maps.push((source.clone(), target.clone()));
            return Ok(());
        }
        let takes_value = matches!(
            name,
            "-d" | "--device"
                | "--config"
                | "-o"
                | "--volume"
                | "--udf-version"
                | "--image"
                | "--against"
                | "--speed"
                | "--boot"
                | "--efi-boot"
                | "--isohybrid-mbr"
                | "--grub-mbr"
                | "--spare"
                | "--layer-break"
                | "--title"
                | "--performer"
        );
        if !takes_value {
            self.switch(arg);
            return Ok(());
        }
        let value = given
            .or_else(|| args.next().cloned())
            .ok_or_else(|| format!("{name} needs a value"))?;
        match name {
            "-d" | "--device" => self.common.device = Some(value.into()),
            "--config" => self.common.configs.push(value.into()),
            _ => self.values.push((name.to_string(), value)),
        }
        Ok(())
    }

    fn switch(&mut self, arg: &str) {
        match arg {
            "-y" | "--yes" => self.common.yes = true,
            _ => self.flags.push(arg.to_string()),
        }
    }

    fn value(&self, name: &str) -> Option<&String> {
        self.values.iter().rev().find(|v| v.0 == name).map(|v| &v.1)
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }

    fn speed(&self) -> Result<Option<u16>, String> {
        self.value("--speed")
            .map(|v| v.parse().map_err(|_| format!("speed in kB/s, not `{v}`")))
            .transpose()
    }

    fn volume(&self) -> String {
        self.value("--volume").map_or("PYRO", String::as_str).into()
    }

    /// Refuses options the command does not have.
    fn check(&self, command: &str) -> Result<(), String> {
        let (values, flags) =
            allowed(command).ok_or_else(|| format!("unknown command `{command}`"))?;
        let unknown = self
            .values
            .iter()
            .map(|v| &v.0)
            .find(|v| !values.contains(&v.as_str()))
            .or_else(|| self.flags.iter().find(|f| !flags.contains(&f.as_str())));
        if let Some(option) = unknown {
            return Err(format!("unknown option {option} for `{command}`"));
        }
        if !self.maps.is_empty() && !matches!(command, "iso" | "burn" | "check") {
            return Err(format!("unknown option --map for `{command}`"));
        }
        match self.rest.first() {
            Some(word) if !matches!(command, "iso" | "burn" | "audio" | "extract") => {
                Err(format!("unexpected `{word}`"))
            }
            _ => Ok(()),
        }
    }
}

fn layer_break(words: &Words) -> Result<Option<u32>, String> {
    let Some(text) = words.value("--layer-break") else {
        return Ok(None);
    };
    text.parse()
        .map(Some)
        .map_err(|_| format!("--layer-break takes a number of sectors, not {text}"))
}

fn spare(words: &Words) -> Result<Spare, String> {
    let Some(word) = words.value("--spare") else {
        return Ok(Spare::Default);
    };
    match word.as_str() {
        "none" => Ok(Spare::None),
        "least" => Ok(Spare::Least),
        "most" => Ok(Spare::Most),
        _ => Err(format!("--spare is none, least or most, not {word}")),
    }
}

/// The kind of video disc asked for.
fn video(words: &Words) -> Result<Option<Video>, String> {
    Ok(
        match (words.flag("--dvd-video"), words.flag("--bd-video")) {
            (true, true) => return Err("give --dvd-video or --bd-video, not both".into()),
            (true, false) => Some(Video::Dvd),
            (false, true) => Some(Video::BluRay),
            (false, false) => None,
        },
    )
}

/// The UDF that what was asked for brings with it.
fn implied_udf(words: &Words) -> Result<Option<Revision>, String> {
    Ok(match video(words)? {
        Some(Video::BluRay) => Some(Revision::V250),
        Some(Video::Dvd) => Some(Revision::V102),
        None => words.flag("--udf").then_some(Revision::V102),
    })
}

/// The UDF to add, if any: a version named, or the implied one.
fn udf(words: &Words) -> Result<Option<Revision>, String> {
    let implied = implied_udf(words)?;
    Ok(match words.value("--udf-version").map(String::as_str) {
        None => implied,
        Some("1.02") => Some(Revision::V102),
        Some("2.50") => Some(Revision::V250),
        Some("2.60") => Some(Revision::V260),
        Some(other) => return Err(format!("--udf-version is 1.02, 2.50 or 2.60, not {other}")),
    })
}

/// The boot code that makes the image bootable from a USB stick too.
fn mbr(words: &Words) -> Result<Option<Mbr>, String> {
    let named = |option, style| {
        let code = words.value(option)?.into();
        Some(Mbr { code, style })
    };
    let isolinux = named("--isohybrid-mbr", MbrStyle::Isolinux);
    let grub = named("--grub-mbr", MbrStyle::Grub);
    if isolinux.is_some() && grub.is_some() {
        return Err("give --isohybrid-mbr or --grub-mbr, not both".into());
    }
    let mbr = isolinux.or(grub);
    if mbr.is_some() && words.value("--boot").is_none() {
        return Err("a hybrid image needs --boot".into());
    }
    Ok(mbr)
}

/// The boot files, named by their paths in the image.
fn boot(words: &Words) -> Result<Boot, String> {
    let boot = Boot {
        bios: words.value("--boot").map(Into::into),
        efi: words.value("--efi-boot").map(Into::into),
        info_table: words.flag("--boot-info-table"),
        mbr: mbr(words)?,
    };
    if boot.info_table && boot.bios.is_none() {
        return Err("--boot-info-table needs --boot".into());
    }
    Ok(boot)
}

fn iso(words: Words) -> Result<Command, String> {
    let output = words.value("-o").map(PathBuf::from);
    if output.is_some() == words.flag("--size") {
        return Err("iso needs -o FILE, or --size to write none".into());
    }
    if words.rest.is_empty() && words.maps.is_empty() {
        return Err("nothing to put in the image".into());
    }
    Ok(Command::Iso {
        output,
        volume: words.volume(),
        joliet: !words.flag("--no-joliet"),
        udf: udf(&words)?,
        video: video(&words)?,
        boot: boot(&words)?,
        files: words.rest,
        maps: words.maps,
    })
}

/// What to burn: a finished image, or files.
fn source(words: &Words) -> Result<Source, String> {
    let no_files = words.rest.is_empty() && words.maps.is_empty();
    Ok(match (words.value("--image"), no_files) {
        (Some(_), true) if words.flag("--append") => {
            return Err("a finished image cannot be appended to earlier files".into())
        }
        (Some(_), true) if boot(words)?.wanted() => {
            return Err("the image is already made: give boot files when making it".into())
        }
        (Some(image), true) => Source::Image(image.into()),
        (Some(_), false) => return Err("give an image or files, not both".into()),
        (None, false) => Source::Files(words.rest.clone()),
        (None, true) => return Err("nothing to burn".into()),
    })
}

fn burn(words: Words) -> Result<Command, String> {
    let source = source(&words)?;
    Ok(Command::Burn(Burn {
        source,
        maps: words.maps.clone(),
        speed: words.speed()?,
        volume: words.volume(),
        joliet: !words.flag("--no-joliet"),
        udf: udf(&words)?,
        video: video(&words)?,
        boot: boot(&words)?,
        append: words.flag("--append"),
        each: words.flag("--each"),
        overburn: words.flag("--overburn"),
        layer_break: layer_break(&words)?,
        keep_open: words.flag("--keep-open"),
        simulate: words.flag("--simulate"),
        verify: !words.flag("--no-verify"),
    }))
}

fn audio(words: Words) -> Result<Command, String> {
    if words.rest.is_empty() {
        return Err("nothing to burn".into());
    }
    Ok(Command::Audio(Audio {
        speed: words.speed()?,
        gap: !words.flag("--no-gap"),
        keep_open: words.flag("--keep-open"),
        simulate: words.flag("--simulate"),
        verify: !words.flag("--no-verify"),
        title: words.value("--title").cloned(),
        performer: words.value("--performer").cloned(),
        overburn: words.flag("--overburn"),
        files: words.rest.into_iter().map(PathBuf::from).collect(),
    }))
}

/// The commands that only act on the drive.
fn drive_command(name: &str, words: &Words) -> Option<Command> {
    Some(match name {
        "drives" => Command::Drives,
        "info" => Command::Info,
        "blank" => Command::Blank {
            full: words.flag("--full"),
        },
        "close" => Command::Close,
        "eject" => Command::Eject,
        "reload" => Command::Reload,
        _ => return None,
    })
}

fn read(name: &str, words: Words) -> Result<Command, String> {
    let image = words.value("--image").map(PathBuf::from);
    let action = match (name, words.rest.as_slice()) {
        ("ls", _) => Read::List,
        ("check", _) if words.flag("--each") && words.maps.is_empty() => {
            return Err("--each goes with --map".into())
        }
        ("check", _) => match words.value("--against") {
            Some(_) if !words.maps.is_empty() => {
                return Err("give --against or --map, not both".into())
            }
            Some(directory) => Read::Compare(directory.into()),
            None if words.maps.is_empty() => Read::Check,
            None => Read::CompareFiles(words.maps.clone(), words.flag("--each")),
        },
        (_, [directory]) => Read::Extract(directory.into()),
        _ => return Err("extract needs one directory to extract into".into()),
    };
    Ok(Command::Read { action, image })
}

fn command(name: &str, words: Words) -> Result<Command, String> {
    if name == "format" && words.rest.is_empty() {
        let spare = spare(&words)?;
        return Ok(Command::Format { spare });
    }
    if let Some(command) = drive_command(name, &words) {
        return Ok(command);
    }
    match name {
        "ls" | "extract" | "check" => read(name, words),
        "iso" => iso(words),
        "audio" => audio(words),
        _ => burn(words),
    }
}

/// Parses the arguments after the program name. The error is a message for the
/// user.
pub fn parse(args: &[String]) -> Result<Line, String> {
    let mut words = Words::read(args)?;
    let name = words.command.clone().unwrap_or_else(|| "help".into());
    let common = std::mem::take(&mut words.common);
    let command = if words.flag("--version") {
        Command::Version
    } else if name == "help" || words.flag("--help") || words.flag("-h") {
        Command::Help
    } else {
        words.check(&name)?;
        command(&name, words)?
    };
    Ok(Line { common, command })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Result<Line, String> {
        let args: Vec<String> = text.split_whitespace().map(String::from).collect();
        parse(&args)
    }

    fn command(text: &str) -> Command {
        line(text).unwrap().command
    }

    #[test]
    fn simple_commands() {
        assert_eq!(command(""), Command::Help);
        assert_eq!(command("help"), Command::Help);
        assert_eq!(command("burn --help"), Command::Help);
        assert_eq!(command("--version"), Command::Version);
        assert_eq!(command("drives"), Command::Drives);
        assert_eq!(command("info"), Command::Info);
        assert_eq!(command("blank"), Command::Blank { full: false });
        assert_eq!(command("blank --full"), Command::Blank { full: true });
        assert_eq!(
            command("format"),
            Command::Format {
                spare: Spare::Default
            }
        );
        assert_eq!(command("close"), Command::Close);
        assert_eq!(command("eject"), Command::Eject);
        assert_eq!(command("reload"), Command::Reload);
    }

    #[test]
    fn common_options_go_anywhere() {
        let got = line("-d /dev/sr1 info --config a.toml --config=b.toml -y").unwrap();
        assert_eq!(got.common.device, Some("/dev/sr1".into()));
        assert_eq!(got.common.configs, ["a.toml", "b.toml"].map(PathBuf::from));
        assert!(got.common.yes);
    }

    #[test]
    fn burning_files_or_an_image() {
        assert_eq!(
            command("burn photos notes.txt=/docs/notes.txt"),
            Command::Burn(Burn {
                source: Source::Files(vec!["photos".into(), "notes.txt=/docs/notes.txt".into()]),
                maps: Vec::new(),
                volume: "PYRO".into(),
                joliet: true,
                udf: None,
                video: None,
                boot: Boot::default(),
                append: false,
                each: false,
                overburn: false,
                layer_break: None,
                keep_open: false,
                simulate: false,
                speed: None,
                verify: true,
            })
        );
        assert_eq!(
            command("burn --image x.iso --keep-open --simulate --speed 706 --no-verify"),
            Command::Burn(Burn {
                source: Source::Image("x.iso".into()),
                maps: Vec::new(),
                volume: "PYRO".into(),
                joliet: true,
                udf: None,
                video: None,
                boot: Boot::default(),
                append: false,
                each: false,
                overburn: false,
                layer_break: None,
                keep_open: true,
                simulate: true,
                speed: Some(706),
                verify: false,
            })
        );
    }

    #[test]
    fn burning_audio() {
        let audio = |gap, keep_open, simulate, speed, verify| {
            Command::Audio(Audio {
                title: None,
                performer: None,
                overburn: false,
                files: ["1.wav", "2.wav"].map(PathBuf::from).into(),
                gap,
                keep_open,
                simulate,
                speed,
                verify,
            })
        };
        assert_eq!(
            command("audio 1.wav 2.wav"),
            audio(true, false, false, None, true)
        );
        assert_eq!(
            command("audio --no-gap --keep-open --simulate --speed 706 --no-verify 1.wav 2.wav"),
            audio(false, true, true, Some(706), false)
        );
    }

    #[test]
    fn overburning_layer_break_and_spare_areas() {
        for (word, spare) in [
            ("none", Spare::None),
            ("least", Spare::Least),
            ("most", Spare::Most),
        ] {
            let format = command(&format!("format --spare {word}"));
            assert_eq!(format, Command::Format { spare });
        }
        let Command::Burn(job) = command("burn --overburn --layer-break 2048 d") else {
            panic!("not burn");
        };
        assert_eq!((job.overburn, job.layer_break), (true, Some(2048)));
        let Command::Audio(job) = command("audio --overburn 1.wav") else {
            panic!("not audio");
        };
        assert!(job.overburn);
        for bad in ["format --spare some", "burn --layer-break x d"] {
            assert!(line(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn hybrid_boot_options() {
        let mbr = |line| match command(line) {
            Command::Iso { boot, .. } => boot.mbr.map(|m| m.style),
            _ => panic!("not iso"),
        };
        assert_eq!(mbr("iso -o a --boot b d"), None);
        assert_eq!(
            mbr("iso -o a --boot b --isohybrid-mbr m d"),
            Some(MbrStyle::Isolinux)
        );
        assert_eq!(
            mbr("iso -o a --boot b --grub-mbr=m d"),
            Some(MbrStyle::Grub)
        );
        for bad in [
            "iso -o a --grub-mbr m d",
            "iso -o a --boot b --grub-mbr m --isohybrid-mbr m d",
        ] {
            assert!(line(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn audio_with_cd_text() {
        let Command::Audio(job) = command("audio --title Album --performer=Band 1.wav") else {
            panic!("not audio");
        };
        assert_eq!(job.title.as_deref(), Some("Album"));
        assert_eq!(job.performer.as_deref(), Some("Band"));
    }

    #[test]
    fn a_dvd_video_has_udf() {
        let Command::Iso { udf, video, .. } = command("iso -o x --dvd-video disc") else {
            panic!("not iso");
        };
        assert_eq!((udf, video), (Some(Revision::V102), Some(Video::Dvd)));
        let Command::Burn(job) = command("burn --dvd-video disc") else {
            panic!("not burn");
        };
        assert_eq!(
            (job.udf, job.video),
            (Some(Revision::V102), Some(Video::Dvd))
        );
    }

    #[test]
    fn a_blu_ray_video_has_udf_2_50() {
        let Command::Burn(job) = command("burn --bd-video disc") else {
            panic!("not burn");
        };
        assert_eq!(
            (job.udf, job.video),
            (Some(Revision::V250), Some(Video::BluRay))
        );
        assert!(line("burn --bd-video --dvd-video disc").is_err());
    }

    #[test]
    fn a_udf_version_is_chosen_by_name() {
        let udf = |text: &str| match command(&format!("burn {text} d")) {
            Command::Burn(job) => job.udf,
            _ => panic!("not burn"),
        };
        assert_eq!(udf(""), None);
        assert_eq!(udf("--udf"), Some(Revision::V102));
        assert_eq!(udf("--udf-version 1.02"), Some(Revision::V102));
        assert_eq!(udf("--udf-version 2.50"), Some(Revision::V250));
        assert_eq!(udf("--udf --udf-version=2.60"), Some(Revision::V260));
        assert!(line("iso -o x --udf-version 2.01 d").is_err());
        assert!(line("info --udf-version 2.50").is_err());
    }

    #[test]
    fn building_an_image() {
        assert_eq!(
            command(
                "iso -o out.iso --volume BACKUP --no-joliet --udf --boot b/loader \
                 --efi-boot efi.img --boot-info-table -- -odd-name"
            ),
            Command::Iso {
                udf: Some(Revision::V102),
                video: None,
                boot: Boot {
                    bios: Some("b/loader".into()),
                    efi: Some("efi.img".into()),
                    mbr: None,
                    info_table: true,
                },
                output: Some("out.iso".into()),
                files: vec!["-odd-name".into()],
                maps: Vec::new(),
                volume: "BACKUP".into(),
                joliet: false,
            }
        );
    }

    #[test]
    fn reading() {
        let read = |action, image: Option<&str>| Command::Read {
            action,
            image: image.map(Into::into),
        };
        assert_eq!(command("ls"), read(Read::List, None));
        assert_eq!(
            command("check --image a.iso"),
            read(Read::Check, Some("a.iso"))
        );
        assert_eq!(
            command("extract out"),
            read(Read::Extract("out".into()), None)
        );
        assert_eq!(
            command("check --against photos"),
            read(Read::Compare("photos".into()), None)
        );
        assert_eq!(
            command("check --map /a x --map /b y/z"),
            read(
                Read::CompareFiles(
                    vec![("/a".into(), "x".into()), ("/b".into(), "y/z".into())],
                    false
                ),
                None
            )
        );
        for wrong in ["check --map /a x --against photos", "ls --map /a x"] {
            assert!(
                parse(&wrong.split(' ').map(String::from).collect::<Vec<_>>()).is_err(),
                "{wrong}"
            );
        }
    }

    #[test]
    fn a_source_and_its_target_can_be_two_arguments() {
        let pairs = |list: &[(&str, &str)]| -> Vec<(String, String)> {
            list.iter().map(|&(s, t)| (s.into(), t.into())).collect()
        };
        let Command::Burn(burn) = command("burn --map /a=b x=y notes --map -c d/e") else {
            panic!()
        };
        assert_eq!(burn.maps, pairs(&[("/a=b", "x=y"), ("-c", "d/e")]));
        assert_eq!(burn.source, Source::Files(vec!["notes".into()]));
        let Command::Iso { files, maps, .. } = command("iso --size --map a b") else {
            panic!()
        };
        assert_eq!((files, maps), (Vec::new(), pairs(&[("a", "b")])));
    }

    #[test]
    fn mistakes_are_explained() {
        for (text, part) in [
            ("fly", "unknown command"),
            ("burn --boot a --image x.iso", "already made"),
            ("iso -o x.iso --boot-info-table f", "--boot"),
            ("burn --append --image x.iso", "cannot be appended"),
            ("audio", "nothing to burn"),
            ("extract", "one directory"),
            ("extract a b", "one directory"),
            ("ls a", "unexpected"),
            ("audio x.wav --volume X", "unknown option"),
            ("burn", "nothing to burn"),
            ("burn --image x.iso more", "not both"),
            ("burn x --speed fast", "speed"),
            ("burn x --speed", "needs a value"),
            ("burn x --turbo", "unknown option"),
            ("info --full", "unknown option"),
            ("info extra", "unexpected"),
            ("iso files", "-o"),
            ("iso --size -o x.iso files", "--size"),
            ("iso -o x.iso", "nothing to put"),
            ("burn --map a", "a source and a target"),
            ("burn --map=a b", "a source and a target"),
            ("burn --image x.iso --map a b", "not both"),
            ("info --map a b", "unknown option --map"),
        ] {
            let error = line(text).unwrap_err();
            assert!(error.contains(part), "{text}: {error}");
        }
    }
}
