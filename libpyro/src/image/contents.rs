//! What a disc or image holds: listing it, copying it out, checking that all
//! of it can be read and (in `compare`) comparing it with a directory. UDF is preferred, as operating systems do, and
//! ISO 9660 read where there is none.

use std::ffi::OsString;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use super::import;
use super::tree::{self, Content, Node, Source};
use super::Placed;
use crate::udf::{self, Sectors, Volume};
use crate::{Error, Result, SECTOR};

/// Limits that no sound disc reaches.
const MOST_DEPTH: usize = 64;
const MOST_ENTRIES: usize = 1_000_000;
/// Sectors read at a time.
const CHUNK: usize = 16;

/// Bytes done and bytes in all.
pub type Progress<'a> = dyn FnMut(u64, u64) + 'a;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Directory,
    File,
    /// A symbolic link and what it points at.
    Link(PathBuf),
}

/// One file, directory or link.
#[derive(Debug, Clone)]
pub struct Item {
    /// Relative to the root; never leads outside it.
    pub path: PathBuf,
    pub kind: Kind,
    /// Bytes of a file or of a link's target.
    pub size: u64,
    /// Unix permission bits, without the ones that change identity.
    pub mode: u32,
    /// Modification time, in seconds since 1970.
    pub modified: i64,
    at: At,
}

/// Where the content of a file is.
#[derive(Debug, Clone)]
enum At {
    Udf(udf::Entry),
    Iso(u32),
    Nowhere,
}

pub(super) enum Reader<S: Sectors> {
    Udf(Volume<S>),
    Iso(S),
}

/// The files of a disc or image.
pub struct Contents<S: Sectors> {
    pub(super) reader: Reader<S>,
    pub(super) items: Vec<Item>,
}

/// Lets a volume be tried on a source without taking it.
pub(crate) struct Borrowed<'a, S>(pub(crate) &'a mut S);

impl<S: Sectors> Sectors for Borrowed<'_, S> {
    fn read(&mut self, sector: u32, buf: &mut [u8]) -> Result<()> {
        self.0.read(sector, buf)
    }

    fn count(&mut self) -> Result<u32> {
        self.0.count()
    }
}

impl<S: Sectors> Contents<S> {
    /// Reads the tree of the session starting at sector `start`.
    pub fn open(mut source: S, start: u32) -> Result<Contents<S>> {
        let udf = Volume::open(Borrowed(&mut source), start).map(|_| ());
        let (reader, mut items) = match udf {
            Ok(()) => {
                let mut volume = Volume::open(source, start)?;
                let items = udf_items(&mut volume)?;
                (Reader::Udf(volume), items)
            }
            Err(no_udf) => {
                let items = iso_tree(&mut source, start, no_udf)?;
                (Reader::Iso(source), items)
            }
        };
        items.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Contents { reader, items })
    }

    pub fn entries(&self) -> &[Item] {
        &self.items
    }

    /// Where the data of each file lies, counted from sector 0 of the source.
    pub fn placed(&mut self) -> Result<Vec<Placed>> {
        let mut placed = Vec::new();
        for item in &self.items {
            let runs = match (&mut self.reader, &item.at) {
                (Reader::Udf(volume), At::Udf(entry)) => volume
                    .extents(entry)?
                    .iter()
                    .filter_map(|run| Some((run.sector?, run.bytes.into())))
                    .collect(),
                (Reader::Iso(_), At::Iso(first)) => vec![(*first, item.size)],
                _ => Vec::new(),
            };
            let runs = runs
                .into_iter()
                .filter(|&(_, bytes): &(u32, u64)| bytes > 0);
            placed.extend(runs.map(|(sector, bytes)| Placed {
                sector,
                sectors: bytes.div_ceil(SECTOR as u64) as u32,
                path: item.path.clone(),
            }));
        }
        Ok(placed)
    }

    /// Copies everything into `target`, which must be new or empty. Nothing
    /// there is written over, and no link is followed.
    pub fn extract(
        &mut self,
        target: &Path,
        cancel: &AtomicBool,
        progress: &mut Progress,
    ) -> Result<()> {
        empty_directory(target)?;
        let mut meter = Meter::new(&self.items, cancel, progress);
        for item in &self.items {
            meter.go_on()?;
            create(&mut self.reader, item, &target.join(&item.path), &mut meter)?;
        }
        // Directories last and the deepest first: filling one changes its
        // time, and its permissions may forbid it.
        for item in self
            .items
            .iter()
            .rev()
            .filter(|i| i.kind == Kind::Directory)
        {
            let path = target.join(&item.path);
            fs::File::open(&path)
                .and_then(|directory| restore(&directory, item, 0o700))
                .map_err(|e| at_path(&path, e))?;
        }
        Ok(())
    }

    /// Reads every file and returns those that cannot be read in full.
    pub fn check(&mut self, cancel: &AtomicBool, progress: &mut Progress) -> Result<Vec<PathBuf>> {
        let mut meter = Meter::new(&self.items, cancel, progress);
        let mut unreadable = Vec::new();
        for item in self.items.iter().filter(|i| i.kind == Kind::File) {
            meter.go_on()?;
            let before = meter.done;
            let copied = copy(&mut self.reader, item, &mut meter.writer(&mut io::sink()));
            meter.go_on()?;
            match copied {
                Ok(()) => {}
                Err(e) if is_read_failure(&e) => {
                    unreadable.push(item.path.clone());
                    meter.skip(before + item.size);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(unreadable)
    }
}

/// Makes one item at `path`, where nothing may be yet.
fn create<S: Sectors>(
    reader: &mut Reader<S>,
    item: &Item,
    path: &Path,
    meter: &mut Meter,
) -> Result<()> {
    match &item.kind {
        Kind::Directory => fs::create_dir(path).map_err(|e| at_path(path, e)),
        Kind::Link(to) => symlink(to, path).map_err(|e| at_path(path, e)),
        Kind::File => {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .map_err(|e| at_path(path, e))?;
            let copied = copy(reader, item, &mut meter.writer(&mut file));
            meter.go_on()?;
            copied?;
            restore(&file, item, 0o600).map_err(|e| at_path(path, e))
        }
    }
}

/// Gives what was extracted the disc's permissions and time. The owner keeps
/// `own`, so that it can still be changed and removed.
fn restore(file: &fs::File, item: &Item, own: u32) -> io::Result<()> {
    file.set_permissions(Permissions::from_mode(item.mode | own))?;
    let since = Duration::from_secs(item.modified.unsigned_abs());
    let time = if item.modified < 0 {
        UNIX_EPOCH.checked_sub(since)
    } else {
        UNIX_EPOCH.checked_add(since)
    };
    time.map_or(Ok(()), |t| file.set_modified(t))
}

pub(super) fn is_read_failure(error: &Error) -> bool {
    match error {
        Error::Scsi(e) => e.sense.is_some_and(|s| !s.is_no_medium()),
        Error::Media(_) | Error::Io(_) => true,
        _ => false,
    }
}

pub(super) fn copy<S: Sectors>(
    reader: &mut Reader<S>,
    item: &Item,
    out: &mut dyn Write,
) -> Result<()> {
    match (reader, &item.at) {
        (Reader::Udf(volume), At::Udf(entry)) => volume.copy(entry, out),
        (Reader::Iso(source), At::Iso(first)) => copy_run(source, *first, item.size, out),
        _ => Ok(()),
    }
}

/// Copies `bytes` that lie in consecutive sectors from `first` on.
pub(crate) fn copy_run(
    source: &mut impl Sectors,
    first: u32,
    bytes: u64,
    out: &mut dyn Write,
) -> Result<()> {
    let mut buf = vec![0; CHUNK * SECTOR];
    let (mut sector, mut left) = (first, bytes);
    while left > 0 {
        let wanted = left.min(buf.len() as u64) as usize;
        let part = &mut buf[..wanted.next_multiple_of(SECTOR)];
        source.read(sector, part)?;
        out.write_all(&part[..wanted])?;
        sector = sector.saturating_add((part.len() / SECTOR) as u32);
        left -= wanted as u64;
    }
    Ok(())
}

/// Counts what is copied, and stops the copying when asked to.
pub(super) struct Meter<'a, 'p> {
    pub(super) done: u64,
    total: u64,
    cancel: &'a AtomicBool,
    progress: &'a mut Progress<'p>,
}

pub(super) struct Metered<'m, 'a, 'p> {
    meter: &'m mut Meter<'a, 'p>,
    out: &'m mut dyn Write,
}

impl<'a, 'p> Meter<'a, 'p> {
    pub(super) fn new(
        items: &[Item],
        cancel: &'a AtomicBool,
        progress: &'a mut Progress<'p>,
    ) -> Self {
        let files = items.iter().filter(|i| i.kind == Kind::File);
        Meter {
            done: 0,
            total: files.map(|i| i.size).sum(),
            cancel,
            progress,
        }
    }

    pub(super) fn go_on(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    pub(super) fn skip(&mut self, to: u64) {
        self.done = to;
        (self.progress)(self.done, self.total);
    }

    pub(super) fn writer<'m>(&'m mut self, out: &'m mut dyn Write) -> Metered<'m, 'a, 'p> {
        Metered { meter: self, out }
    }
}

impl Write for Metered<'_, '_, '_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.meter.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        self.out.write_all(buf)?;
        self.meter.skip(self.meter.done + buf.len() as u64);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

fn empty_directory(target: &Path) -> Result<()> {
    fs::create_dir_all(target).map_err(|e| at_path(target, e))?;
    if fs::read_dir(target)
        .map_err(|e| at_path(target, e))?
        .next()
        .is_some()
    {
        return Err(Error::Input(format!("{}: not empty", target.display())));
    }
    Ok(())
}

pub(super) fn at_path(path: &Path, error: io::Error) -> Error {
    Error::Input(format!("{}: {error}", path.display()))
}

/// The items of the ISO 9660 tree, read because UDF could not be opened. With
/// neither file system, a UDF volume that is there but unreadable says why.
fn iso_tree(source: &mut impl Sectors, start: u32, no_udf: Error) -> Result<Vec<Item>> {
    let root = import::read_session(source, start).map_err(|no_iso| match no_udf {
        Error::Input(_) => no_iso,
        other => other,
    })?;
    let mut items = Vec::new();
    iso_items(root, Path::new(""), &mut items)?;
    Ok(items)
}

/// The path of a child of `parent`, unless the name could lead elsewhere.
fn child(parent: &Path, name: Vec<u8>) -> Result<PathBuf> {
    let unsafe_name = matches!(&name[..], b"" | b"." | b"..") || name.contains(&b'/');
    if unsafe_name || name.contains(&0) {
        return Err(Error::Input(format!(
            "the disc has a file with the name {:?}",
            String::from_utf8_lossy(&name)
        )));
    }
    Ok(parent.join(OsString::from_vec(name)))
}

fn iso_items(directory: Node, path: &Path, out: &mut Vec<Item>) -> Result<()> {
    let Content::Directory(children) = directory.content else {
        return Ok(());
    };
    for (name, node) in children {
        let path = child(path, name)?;
        let (kind, size, at) = describe(&node);
        out.push(Item {
            path: path.clone(),
            kind,
            size,
            mode: node.meta.mode & 0o777,
            modified: node.meta.mtime,
            at,
        });
        iso_items(node, &path, out)?;
    }
    Ok(())
}

fn describe(node: &Node) -> (Kind, u64, At) {
    match &node.content {
        tree::Content::Directory(_) => (Kind::Directory, 0, At::Nowhere),
        Content::Symlink(target) => {
            let to = PathBuf::from(OsString::from_vec(target.clone()));
            (Kind::Link(to), target.len() as u64, At::Nowhere)
        }
        Content::File { source, size } => match source {
            Source::Disc(first) => (Kind::File, *size, At::Iso(*first)),
            Source::Path(_) => (Kind::File, *size, At::Nowhere),
        },
    }
}

fn udf_items<S: Sectors>(volume: &mut Volume<S>) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut pending = vec![(PathBuf::new(), volume.root()?, 0)];
    while let Some((path, directory, depth)) = pending.pop() {
        for entry in volume.list(&directory)? {
            if depth >= MOST_DEPTH || items.len() >= MOST_ENTRIES {
                return Err(Error::Input("the directory tree has no end".into()));
            }
            let path = child(&path, entry.name.clone().into_bytes())?;
            items.push(udf_item(volume, path.clone(), &entry)?);
            if entry.kind == udf::Kind::Directory {
                pending.push((path, entry, depth + 1));
            }
        }
    }
    Ok(items)
}

fn udf_item<S: Sectors>(volume: &mut Volume<S>, path: PathBuf, entry: &udf::Entry) -> Result<Item> {
    let (kind, size, at) = match entry.kind {
        udf::Kind::Directory => (Kind::Directory, 0, At::Nowhere),
        udf::Kind::Link => {
            let mut target = Vec::new();
            volume.copy(entry, &mut target)?;
            let size = target.len() as u64;
            let to = PathBuf::from(OsString::from_vec(target));
            (Kind::Link(to), size, At::Nowhere)
        }
        udf::Kind::File => (Kind::File, entry.size, At::Udf(entry.clone())),
    };
    Ok(Item {
        path,
        kind,
        size,
        mode: entry.mode,
        modified: entry.modified,
        at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_lead_elsewhere_are_refused() {
        for name in ["", ".", "..", "a/b", "nul\0"] {
            assert!(child(Path::new("x"), name.into()).is_err(), "{name:?}");
        }
        assert_eq!(
            child(Path::new("x"), "..a".into()).unwrap(),
            Path::new("x/..a")
        );
    }

    #[test]
    fn a_missing_disc_is_not_a_file_that_cannot_be_read() {
        let scsi = |sense| {
            Error::Scsi(crate::scsi::ScsiError {
                opcode: 0x28,
                sense,
                detail: String::new(),
            })
        };
        let sense = |key, asc| Some(crate::scsi::Sense::new(key, asc, 0));
        assert!(is_read_failure(&scsi(sense(3, 0x11))));
        assert!(!is_read_failure(&scsi(sense(2, 0x3a))));
        assert!(!is_read_failure(&scsi(None)));
        assert!(!is_read_failure(&Error::Input("no".into())));
    }
}
