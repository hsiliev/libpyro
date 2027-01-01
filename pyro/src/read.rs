//! `pyro ls`, `extract` and `check`, with or without `--against`: reading what a disc or image holds.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use libpyro::image::{Contents, Difference, Item, Kind, Step};
use libpyro::udf::Sectors;
use libpyro::{Error, Result};

use crate::args::Read;
use crate::run::{collect, Console, Outcome};

/// A name from a disc, without characters that could drive the terminal.
pub fn printable(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn line(item: &Item) -> String {
    let name = printable(&item.path);
    match &item.kind {
        Kind::Directory => format!("{:>12}  {name}/", ""),
        Kind::Link(to) => format!("{:>12}  {name} -> {}", "", printable(to)),
        Kind::File => format!("{:>12}  {name}", item.size),
    }
}

/// Reports how far a read has got, once for each thousandth: a percentage,
/// and the bytes of the files so far as sectors.
fn percent<'a>(output: &'a mut dyn Write) -> impl FnMut(u64, u64) + 'a {
    let mut last = u64::MAX;
    move |done, total| {
        let now = done.saturating_mul(1000) / total.max(1);
        if now != last {
            last = now;
            let line = format!(
                "\rreading {:3}%  sector {}/{}",
                now / 10,
                done / 2048,
                total / 2048
            );
            // In one write, so that half a number is never read. Progress
            // that cannot be shown does not stop the reading.
            let _ = output
                .write_all(line.as_bytes())
                .and_then(|()| output.flush());
        }
    }
}

fn check<S: Sectors>(
    contents: &mut Contents<S>,
    output: &mut dyn Write,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    let unreadable = contents.check(cancel, &mut percent(console.output))?;
    console.say("")?;
    for path in &unreadable {
        writeln!(output, "unreadable: {}", printable(path))?;
    }
    if !unreadable.is_empty() {
        return Ok(Outcome::Damaged);
    }
    console.say("Every file can be read.")?;
    Ok(Outcome::Done)
}

fn what(difference: Difference) -> &'static str {
    match difference {
        Difference::Missing => "missing",
        Difference::Extra => "only on the disc",
        Difference::Differs => "differs",
        Difference::Unreadable => "unreadable",
    }
}

fn compare<S: Sectors>(
    contents: &mut Contents<S>,
    directory: &Path,
    output: &mut dyn Write,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    let found = contents.compare(directory, cancel, &mut percent(console.output))?;
    console.say("")?;
    let same = format!("The disc holds what {} does.", printable(directory));
    differences(&found, &same, output, console)
}

fn compare_files<S: Sectors>(
    contents: &mut Contents<S>,
    maps: &[(String, String)],
    each: bool,
    output: &mut dyn Write,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    let tree = collect(&[], maps)?;
    // The first failure to name something; the comparison goes on.
    let mut failed = Ok(());
    let mut tell = |step: Step| {
        let (kind, path) = match step {
            Step::Reading(path) => ("file", path),
            Step::Found(path, difference) => (what(difference), path),
        };
        if each && failed.is_ok() {
            // The line of the progress does not end: begin a new one.
            failed =
                writeln!(output, "\n{kind}: {}", printable(path)).and_then(|()| output.flush());
        }
    };
    let found = contents.compare_tree(&tree, cancel, &mut percent(console.output), &mut tell)?;
    failed?;
    console.say("")?;
    console.say(&format!(
        "{} of {} files match.",
        found.matching, found.files
    ))?;
    let same = "The disc holds what was given.";
    if each && !found.differences.is_empty() {
        return Ok(Outcome::Damaged);
    }
    differences(&found.differences, same, output, console)
}

/// Lists what differs, or says `same` if nothing does.
fn differences(
    found: &[(PathBuf, Difference)],
    same: &str,
    output: &mut dyn Write,
    console: &mut Console,
) -> Result<Outcome> {
    for (path, difference) in found {
        writeln!(output, "{}: {}", what(*difference), printable(path))?;
    }
    if !found.is_empty() {
        return Ok(Outcome::Damaged);
    }
    console.say(same)?;
    Ok(Outcome::Done)
}

fn run<S: Sectors>(
    mut contents: Contents<S>,
    action: &Read,
    output: &mut dyn Write,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    match action {
        Read::List => {
            for item in contents.entries() {
                writeln!(output, "{}", line(item))?;
            }
        }
        Read::Extract(target) => {
            contents.extract(target, cancel, &mut percent(console.output))?;
            console.say("\nExtracted.")?;
        }
        Read::Check => return check(&mut contents, output, console, cancel),
        Read::Compare(directory) => {
            return compare(&mut contents, directory, output, console, cancel)
        }
        Read::CompareFiles(maps, each) => {
            return compare_files(&mut contents, maps, *each, output, console, cancel)
        }
    }
    Ok(Outcome::Done)
}

/// Reads an image file.
pub fn image(
    path: &Path,
    action: &Read,
    output: &mut dyn Write,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    let file = File::open(path).map_err(|e| Error::Input(format!("{}: {e}", path.display())))?;
    run(Contents::open(file, 0)?, action, output, console, cancel)
}

/// Reads the last session of the disc in a drive.
pub fn disc(
    drive: impl Sectors,
    start: u32,
    action: &Read,
    output: &mut dyn Write,
    console: &mut Console,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    run(
        Contents::open(drive, start)?,
        action,
        output,
        console,
        cancel,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_thousandth_is_reported_with_the_sector_it_got_to() {
        let mut out = Vec::new();
        {
            let mut report = percent(&mut out);
            for sector in [0, 1, 4, 4000] {
                report(sector * 2048, 4000 * 2048);
            }
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\rreading   0%  sector 0/4000\rreading   0%  sector 4/4000\
             \rreading 100%  sector 4000/4000"
        );
    }
}
