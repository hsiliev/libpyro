//! Rock Ridge relocation: ISO 9660 allows eight levels of directories and paths
//! of 255 characters, so directories past either are moved into one near the
//! top. Rock Ridge entries say where they really are.

use std::collections::HashSet;

use super::iso9660::Item;
use super::names;
use super::tree::{Content, Meta, Node};

/// The levels ISO 9660 allows, the root being the first.
const LEVELS: usize = 8;
/// The characters it allows in a path: its identifiers and the separators
/// between them.
const PATH: usize = 255;
/// What the directory the others are moved into is called, if need be with `_`
/// after it.
const NAME: &str = "rr_moved";

/// Where a relocated directory is in the primary tree.
pub(super) struct Moved {
    /// The directory it was moved into.
    pub to: usize,
    /// Its identifier there; it keeps its own where it really is.
    pub id: Vec<u8>,
}

/// The directory to move into: one at the top with that name, or a new one at
/// the end of the items, whose index is then `added`.
fn destination(items: &mut Vec<Item>) -> (usize, Option<usize>) {
    let mut name = NAME.as_bytes().to_vec();
    loop {
        let top = items[0].children.iter().copied();
        match top.into_iter().find(|&c| items[c].name == name) {
            Some(c) if items[c].directory => return (c, None),
            Some(_) => name.push(b'_'),
            None => break,
        }
    }
    let at = items.len();
    let node = Node {
        meta: Meta {
            mtime: items[0].meta.mtime,
            ..Meta::DIRECTORY
        },
        content: Content::Directory(Default::default()),
    };
    items.push(Item::new(&node, name, 0));
    items[0].children.push(at);
    (at, Some(at))
}

/// The characters of the longest file identifier in directory `dir`.
fn longest_file(items: &[Item], dir: usize) -> usize {
    let children = items[dir].children.iter().map(|&c| &items[c]);
    let files = children.filter(|c| !c.directory);
    files.map(|c| c.ids[0].len()).max().unwrap_or(0)
}

/// Marks the directories that are too deep or whose files have paths too long,
/// and returns the index of the directory added for them, if one had to be.
/// Items must be named, and list parents before their children.
pub(super) fn relocate(items: &mut Vec<Item>) -> Option<usize> {
    // Where each directory is: its level, and the characters of the path down
    // to it, the separator after it included.
    let mut level = vec![1; items.len()];
    let mut path = vec![0; items.len()];
    let mut deep = Vec::new();
    for i in 1..items.len() {
        if !items[i].directory {
            continue;
        }
        let own = items[i].ids[0].len() + 1;
        level[i] = level[items[i].parent] + 1;
        path[i] = path[items[i].parent] + own;
        if level[i] > LEVELS || path[i] + longest_file(items, i) > PATH {
            deep.push(i);
            level[i] = 3;
            path[i] = NAME.len() + 1 + own;
        }
    }
    if deep.is_empty() {
        return None;
    }
    let (to, added) = destination(items);
    for i in deep {
        items[i].moved = Some(Moved { to, id: Vec::new() });
    }
    added
}

/// Gives the moved directories identifiers that are unique where they went.
pub(super) fn name_moved(items: &mut [Item]) {
    let Some(to) = items.iter().find_map(|i| i.moved.as_ref().map(|m| m.to)) else {
        return;
    };
    let mut taken = HashSet::new();
    for &c in &items[to].children {
        names::iso(&mut taken, &items[c].name, items[c].directory);
    }
    for item in items {
        if let Some(moved) = &mut item.moved {
            moved.id = names::iso(&mut taken, &item.name, true).into_bytes();
        }
    }
}
