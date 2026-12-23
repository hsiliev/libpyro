//! Comparing what a disc holds with a directory: the names, what each is, the
//! content of files and the targets of links. Times, permissions and owners
//! are not compared.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::contents::{at_path, copy, is_read_failure, Contents, Item, Kind, Meter, Progress};
use crate::udf::Sectors;
use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Difference {
    /// In the directory and not on the disc.
    Missing,
    /// On the disc and not in the directory.
    Extra,
    /// Another kind, content or link target.
    Differs,
    /// The disc's copy cannot be read.
    Unreadable,
}

/// Everything below `root`, by its path from there. Links are not followed.
fn walk(root: &Path) -> Result<BTreeMap<PathBuf, fs::Metadata>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(directory) = pending.pop() {
        let full = root.join(&directory);
        for entry in fs::read_dir(&full).map_err(|e| at_path(&full, e))? {
            let entry = entry.map_err(|e| at_path(&full, e))?;
            let path = directory.join(entry.file_name());
            let meta = entry.metadata().map_err(|e| at_path(&entry.path(), e))?;
            if meta.is_dir() {
                pending.push(path.clone());
            }
            found.insert(path, meta);
        }
    }
    Ok(found)
}

/// Takes what should be the same as `file` and remembers whether it was.
struct Same {
    file: File,
    same: bool,
    /// The file failed, not what is compared with it.
    failed: Option<io::Error>,
}

impl Write for Same {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.same {
            let mut expected = vec![0; buf.len()];
            match self.file.read_exact(&mut expected) {
                Ok(()) => self.same = expected == buf,
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => self.same = false,
                Err(e) => self.failed = Some(e),
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<S: Sectors> Contents<S> {
    /// How what the disc holds differs from `directory`, by path; nothing if
    /// they hold the same.
    pub fn compare(
        &mut self,
        directory: &Path,
        cancel: &AtomicBool,
        progress: &mut Progress,
    ) -> Result<Vec<(PathBuf, Difference)>> {
        let mut there = walk(directory)?;
        let mut meter = Meter::new(&self.items, cancel, progress);
        let mut found = Vec::new();
        for item in &self.items {
            meter.go_on()?;
            let before = meter.done;
            let difference = match there.remove(&item.path) {
                None => Some(Difference::Extra),
                Some(meta) => {
                    let path = directory.join(&item.path);
                    differs(&mut self.reader, item, &path, &meta, &mut meter)?
                }
            };
            if item.kind == Kind::File {
                meter.skip(before + item.size);
            }
            found.extend(difference.map(|d| (item.path.clone(), d)));
        }
        found.extend(there.into_keys().map(|p| (p, Difference::Missing)));
        found.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(found)
    }
}

/// How `item` differs from what is at `path`.
fn differs<S: Sectors>(
    reader: &mut super::contents::Reader<S>,
    item: &Item,
    path: &Path,
    meta: &fs::Metadata,
    meter: &mut Meter,
) -> Result<Option<Difference>> {
    let same = match &item.kind {
        Kind::Directory => meta.is_dir(),
        Kind::Link(to) => {
            meta.is_symlink() && fs::read_link(path).map_err(|e| at_path(path, e))? == *to
        }
        Kind::File if meta.is_file() && meta.len() == item.size => {
            return content(reader, item, path, meter)
        }
        Kind::File => false,
    };
    Ok((!same).then_some(Difference::Differs))
}

/// The same for a file of the same length as the disc's.
fn content<S: Sectors>(
    reader: &mut super::contents::Reader<S>,
    item: &Item,
    path: &Path,
    meter: &mut Meter,
) -> Result<Option<Difference>> {
    let mut compared = Same {
        file: File::open(path).map_err(|e| at_path(path, e))?,
        same: true,
        failed: None,
    };
    let copied = copy(reader, item, &mut meter.writer(&mut compared));
    meter.go_on()?;
    if let Some(e) = compared.failed {
        return Err(at_path(path, e));
    }
    match copied {
        Ok(()) => Ok((!compared.same).then_some(Difference::Differs)),
        Err(e) if is_read_failure(&e) => Ok(Some(Difference::Unreadable)),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_ends_early_differs() {
        let path = std::env::temp_dir().join(format!("pyro-same-{}", std::process::id()));
        fs::write(&path, b"a").unwrap();
        let mut same = Same {
            file: File::open(&path).unwrap(),
            same: true,
            failed: None,
        };
        same.write_all(b"ab").unwrap();
        fs::remove_file(&path).unwrap();
        assert!(!same.same && same.failed.is_none());
    }
}
