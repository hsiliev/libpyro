//! The files that go into an image.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::import;
use super::iso9660::{self, IsoImage, Options};
use crate::udf::Sectors;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy)]
pub(super) struct Meta {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: i64,
}

impl Meta {
    pub(super) const DIRECTORY: Meta = Meta {
        mode: 0o040_755,
        uid: 0,
        gid: 0,
        mtime: 0,
    };

    fn of(m: &fs::Metadata) -> Meta {
        Meta {
            mode: m.mode(),
            uid: m.uid(),
            gid: m.gid(),
            mtime: m.mtime(),
        }
    }
}

/// Where a file's data is.
#[derive(Debug, Clone)]
pub(super) enum Source {
    Path(PathBuf),
    /// Already on the disc, from an earlier session: its first sector.
    Disc(u32),
}

#[derive(Debug)]
pub(super) enum Content {
    Directory(BTreeMap<Vec<u8>, Node>),
    File { source: Source, size: u64 },
    Symlink(Vec<u8>),
}

#[derive(Debug)]
pub(super) struct Node {
    pub meta: Meta,
    pub content: Content,
}

/// Collects files and builds the image from them.
#[derive(Debug)]
pub struct IsoBuilder {
    pub(super) root: Node,
}

impl Node {
    fn empty_directory() -> Node {
        Node {
            meta: Meta::DIRECTORY,
            content: Content::Directory(BTreeMap::new()),
        }
    }
}

impl Default for IsoBuilder {
    fn default() -> Self {
        IsoBuilder {
            root: Node::empty_directory(),
        }
    }
}

impl IsoBuilder {
    pub fn new() -> Self {
        IsoBuilder::default()
    }

    /// Adds `source` at `target`, a path inside the image; directories are
    /// added with their contents, and missing parents are created. A target of
    /// `/` adds the contents of a directory to the root. Symbolic links are
    /// stored as links. Anything unreadable is an error: nothing is skipped.
    pub fn add(&mut self, source: &Path, target: &str) -> Result<()> {
        let node = read_node(source)?;
        let parts: Vec<&str> = target.split('/').filter(|p| !p.is_empty()).collect();
        if parts.iter().any(|&p| p == "." || p == "..") {
            return Err(Error::Input(format!(
                "{target}: `.` and `..` are not allowed"
            )));
        }
        let Some((name, parents)) = parts.split_last() else {
            return merge(&mut self.root, node, target);
        };
        let mut dir = &mut self.root;
        for part in parents {
            dir = children(dir, target)?
                .entry(part.as_bytes().to_vec())
                .or_insert_with(Node::empty_directory);
        }
        insert(
            children(dir, target)?,
            name.as_bytes().to_vec(),
            node,
            target,
        )
    }

    /// Keeps the files of the session starting at sector `start` of `disc`:
    /// the image will point at them without holding their data. Files added
    /// here take the place of earlier ones of the same name, so add first.
    pub fn keep_session(&mut self, disc: &mut impl Sectors, start: u32) -> Result<()> {
        let earlier = import::read_session(disc, start)?;
        keep(&mut self.root, earlier);
        Ok(())
    }

    /// Lays the image out. Files are read when the image is read.
    pub fn build(self, options: &Options) -> Result<IsoImage> {
        iso9660::build(self.root, options)
    }
}

type Children = BTreeMap<Vec<u8>, Node>;

fn children<'a>(node: &'a mut Node, target: &str) -> Result<&'a mut Children> {
    match &mut node.content {
        Content::Directory(children) => Ok(children),
        _ => Err(Error::Input(format!(
            "{target}: a parent is not a directory"
        ))),
    }
}

/// Adds a node under `name`, merging it with what is already there.
fn insert(into: &mut Children, name: Vec<u8>, node: Node, target: &str) -> Result<()> {
    match into.get_mut(&name) {
        Some(existing) => merge(existing, node, target),
        None => {
            into.insert(name, node);
            Ok(())
        }
    }
}

/// Two directories become one; anything else added twice is an error.
fn merge(into: &mut Node, from: Node, target: &str) -> Result<()> {
    let (Content::Directory(a), Content::Directory(b)) = (&mut into.content, from.content) else {
        return Err(Error::Input(format!("{target}: added twice")));
    };
    into.meta = from.meta;
    for (name, node) in b {
        insert(a, name, node, target)?;
    }
    Ok(())
}

/// Adds what `earlier` has and `new` lacks.
fn keep(new: &mut Node, earlier: Node) {
    let (Content::Directory(new), Content::Directory(earlier)) =
        (&mut new.content, earlier.content)
    else {
        return;
    };
    for (name, node) in earlier {
        match new.get_mut(&name) {
            Some(existing) => keep(existing, node),
            None => {
                new.insert(name, node);
            }
        }
    }
}

fn context(path: &Path) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error::Input(format!("{}: {e}", path.display()))
}

fn read_node(path: &Path) -> Result<Node> {
    let m = fs::symlink_metadata(path).map_err(context(path))?;
    let content = if m.is_dir() {
        Content::Directory(read_children(path)?)
    } else if m.is_file() {
        // Fail now rather than in the middle of a burn.
        fs::File::open(path).map_err(context(path))?;
        Content::File {
            source: Source::Path(path.to_path_buf()),
            size: m.len(),
        }
    } else if m.is_symlink() {
        let target = fs::read_link(path).map_err(context(path))?;
        Content::Symlink(target.as_os_str().as_bytes().to_vec())
    } else {
        return Err(Error::Input(format!(
            "{}: not a file, directory or symbolic link",
            path.display()
        )));
    };
    Ok(Node {
        meta: Meta::of(&m),
        content,
    })
}

fn read_children(path: &Path) -> Result<Children> {
    let mut children = BTreeMap::new();
    for entry in fs::read_dir(path).map_err(context(path))? {
        let entry = entry.map_err(context(path))?;
        children.insert(
            entry.file_name().as_bytes().to_vec(),
            read_node(&entry.path())?,
        );
    }
    Ok(children)
}
