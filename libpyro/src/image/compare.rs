//! Comparing what a disc holds with a directory: the names, what each is, the
//! content of files and the targets of links. Times, permissions and owners
//! are not compared.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::contents::{at_path, copy, is_read_failure, Contents, Item, Kind, Meter, Progress};
use super::tree::{Content, IsoBuilder, Node, Source};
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

/// What `compare_tree` is doing, told as it happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step<'a> {
    /// A file is about to be compared.
    Reading(&'a Path),
    Found(&'a Path, Difference),
}

/// How what a disc holds compares with a tree.
#[derive(Debug, PartialEq, Eq)]
pub struct Comparison {
    /// By path; nothing if they hold the same.
    pub differences: Vec<(PathBuf, Difference)>,
    /// The files of the tree, and how many of them are on the disc as they are.
    pub files: usize,
    pub matching: usize,
}

/// Everything below a node of the tree, by its path from the root.
fn flatten<'a>(node: &'a Node, at: &Path, into: &mut BTreeMap<PathBuf, &'a Content>) {
    let Content::Directory(children) = &node.content else {
        return;
    };
    for (name, child) in children {
        let path = at.join(OsStr::from_bytes(name));
        flatten(child, &path, into);
        into.insert(path, &child.content);
    }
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
        // A link to a directory means the directory; anything else is refused.
        let full = fs::canonicalize(directory).map_err(|e| at_path(directory, e))?;
        fs::read_dir(&full).map_err(|e| at_path(directory, e))?;
        let mut tree = IsoBuilder::new();
        tree.add(&full, "/")?;
        let found = self.compare_tree(&tree, cancel, progress, &mut |_| {})?;
        Ok(found.differences)
    }

    /// The same for the tree a disc would be burned from.
    pub fn compare_tree(
        &mut self,
        tree: &IsoBuilder,
        cancel: &AtomicBool,
        progress: &mut Progress,
        each: &mut dyn FnMut(Step),
    ) -> Result<Comparison> {
        let mut there = BTreeMap::new();
        flatten(&tree.root, Path::new(""), &mut there);
        let is_file = |content: &&Content| matches!(content, Content::File { .. });
        let files = there.values().copied().filter(is_file).count();
        let mut matching = 0;
        let mut meter = Meter::new(&self.items, cancel, progress);
        let mut found = Vec::new();
        for item in &self.items {
            meter.go_on()?;
            let before = meter.done;
            let wanted = there.remove(&item.path);
            if item.kind == Kind::File && wanted.is_some() {
                each(Step::Reading(&item.path));
            }
            let difference = match wanted {
                None => Some(Difference::Extra),
                Some(content) => differs(&mut self.reader, item, content, &mut meter)?,
            };
            if item.kind == Kind::File {
                meter.skip(before + item.size);
            }
            if difference.is_none() && wanted.as_ref().is_some_and(is_file) {
                matching += 1;
            }
            if let Some(difference) = difference {
                each(Step::Found(&item.path, difference));
                found.push((item.path.clone(), difference));
            }
        }
        for path in there.into_keys() {
            each(Step::Found(&path, Difference::Missing));
            found.push((path, Difference::Missing));
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(Comparison {
            differences: found,
            files,
            matching,
        })
    }
}

/// How `item` differs from what the tree has in its place.
fn differs<S: Sectors>(
    reader: &mut super::contents::Reader<S>,
    item: &Item,
    wanted: &Content,
    meter: &mut Meter,
) -> Result<Option<Difference>> {
    let same = match (&item.kind, wanted) {
        (Kind::Directory, Content::Directory(_)) => true,
        (Kind::Link(to), Content::Symlink(target)) => to.as_os_str().as_bytes() == target,
        (
            Kind::File,
            Content::File {
                source: Source::Path(path),
                size,
            },
        ) if *size == item.size => return content(reader, item, path, meter),
        _ => false,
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
