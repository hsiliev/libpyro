//! Writing UDF 1.02 beside an ISO 9660 tree, over the same file data.
//!
//! The volume descriptors and the anchor sit in the first 257 sectors; the
//! session's own part of the partition follows: the file set, then one file
//! entry per node with the directories and link targets. To keep the files of
//! an earlier session the partition starts at the first of them instead, which
//! may be before this session and these descriptors.

use super::tag::seal;
use super::{ANCHOR, ANCHOR_TAG};
use crate::SECTOR;

/// First sector of the file set, from the start of the session; the partition
/// starts there too unless earlier files are kept.
pub(crate) const PARTITION: u32 = 257;
/// The volume descriptor sequence, its spare copy and the integrity sequence.
const MAIN: u32 = 32;
const SPARE: u32 = 48;
const INTEGRITY: u32 = 64;
/// Sectors of one volume descriptor sequence.
const SEQUENCE: u32 = 16;
const REVISION: u16 = 0x0102;
/// Largest run of one allocation descriptor, a sector multiple below 2^30.
const MAX_EXTENT: u64 = 0x3fff_f800;
/// The longest identifier a directory entry can hold.
const MAX_NAME: usize = 255;

pub(crate) enum NodeKind {
    Directory,
    File { size: u64, sector: u32 },
    Link(Vec<u8>),
}

pub(crate) struct Node {
    pub name: String,
    pub parent: usize,
    pub children: Vec<usize>,
    pub kind: NodeKind,
    /// Unix permission bits and owner.
    pub mode: u32,
    pub owner: (u32, u32),
    pub time: i64,
}

/// What the volume descriptors need to know.
pub(crate) struct Info {
    pub volume_id: String,
    pub created: i64,
    /// Address of the session.
    pub start: u32,
    /// Sectors of the whole image; the last holds the second anchor.
    pub sectors: u32,
    /// Address of the partition, at or before the file set.
    pub partition: u32,
}

fn put(d: &mut [u8], at: usize, bytes: &[u8]) {
    d[at..at + bytes.len()].copy_from_slice(bytes);
}

fn put16(d: &mut [u8], at: usize, v: u16) {
    put(d, at, &v.to_le_bytes());
}

fn put32(d: &mut [u8], at: usize, v: u32) {
    put(d, at, &v.to_le_bytes());
}

fn put64(d: &mut [u8], at: usize, v: u64) {
    put(d, at, &v.to_le_bytes());
}

/// A timestamp in UTC.
fn timestamp(seconds: i64) -> [u8; 12] {
    let (year, month, day, hour, minute, second) = crate::image::civil(seconds);
    let mut t = [0; 12];
    put16(&mut t, 0, 0x1000);
    put16(&mut t, 2, year as u16);
    put(&mut t, 4, &[month, day, hour, minute, second]);
    t
}

/// The OSTA compressed form of a name: bytes if they are enough, else UTF-16.
fn compressed(text: &str) -> Vec<u8> {
    if text.chars().all(|c| u32::from(c) < 256) {
        return std::iter::once(8)
            .chain(text.chars().map(|c| u32::from(c) as u8))
            .collect();
    }
    std::iter::once(16)
        .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
        .collect()
}

/// [`compressed`], cut to whole characters that fit in `room` bytes.
fn fitted(text: &str, room: usize) -> Vec<u8> {
    let mut text = text.to_string();
    while compressed(&text).len() > room {
        text.pop();
    }
    compressed(&text)
}

/// A fixed field holding a string, its used length in the last byte.
fn dstring(field: &mut [u8], text: &str) {
    if text.is_empty() {
        return;
    }
    let bytes = fitted(text, field.len() - 1);
    put(field, 0, &bytes);
    field[field.len() - 1] = bytes.len() as u8;
}

/// The one character set UDF allows.
fn charset(d: &mut [u8], at: usize) {
    put(d, at + 1, b"OSTA Compressed Unicode");
}

/// An entity identifier with its suffix.
fn entity(d: &mut [u8], at: usize, name: &str, suffix: &[u8]) {
    put(d, at + 1, name.as_bytes());
    put(d, at + 24, suffix);
}

fn implementation(d: &mut [u8], at: usize) {
    // Operating system class Unix, identifier Linux.
    entity(d, at, "*pyro", &[4, 5]);
}

fn domain(d: &mut [u8], at: usize) {
    let [low, high] = REVISION.to_le_bytes();
    entity(d, at, "*OSTA UDF Compliant", &[low, high]);
}

/// A sector with a descriptor's tag sealed over its first `length` bytes.
fn sealed(mut d: Vec<u8>, length: usize, id: u16, location: u32) -> Vec<u8> {
    seal(&mut d[..length], id, location);
    d
}

fn extent(d: &mut [u8], at: usize, sectors: u32, location: u32) {
    put32(d, at, sectors * SECTOR as u32);
    put32(d, at + 4, location);
}

impl Info {
    /// The partition's length in sectors: everything up to the last anchor.
    fn partition_length(&self) -> u32 {
        self.start + self.sectors - 1 - self.partition
    }

    /// The block of the partition the file set is in.
    fn file_set_block(&self) -> u32 {
        self.start + PARTITION - self.partition
    }

    fn primary(&self) -> Vec<u8> {
        let mut d = vec![0; SECTOR];
        dstring(&mut d[24..56], &self.volume_id);
        put16(&mut d, 56, 1);
        put16(&mut d, 58, 1);
        put16(&mut d, 60, 2);
        put16(&mut d, 62, 2);
        put32(&mut d, 64, 1);
        put32(&mut d, 68, 1);
        // The set identifier starts with 16 hexadecimal digits of its own.
        let set = format!("{:016x}{}", self.created, self.volume_id);
        dstring(&mut d[72..200], &set);
        charset(&mut d, 200);
        charset(&mut d, 264);
        put(&mut d, 376, &timestamp(self.created));
        implementation(&mut d, 388);
        d
    }

    fn implementation_use(&self) -> Vec<u8> {
        let mut d = vec![0; SECTOR];
        let [low, high] = REVISION.to_le_bytes();
        entity(&mut d, 20, "*UDF LV Info", &[low, high, 4, 5]);
        charset(&mut d, 52);
        dstring(&mut d[116..244], &self.volume_id);
        implementation(&mut d, 352);
        d
    }

    fn partition(&self) -> Vec<u8> {
        let mut d = vec![0; SECTOR];
        put16(&mut d, 20, 1); // allocated
        entity(&mut d, 24, "+NSR02", &[]);
        put32(&mut d, 184, 1); // read only
        put32(&mut d, 188, self.partition);
        put32(&mut d, 192, self.partition_length());
        implementation(&mut d, 196);
        d
    }

    fn logical_volume(&self) -> Vec<u8> {
        let mut d = vec![0; SECTOR];
        charset(&mut d, 20);
        dstring(&mut d[84..212], &self.volume_id);
        put32(&mut d, 212, SECTOR as u32);
        domain(&mut d, 216);
        extent(&mut d, 248, 1, self.file_set_block());
        put32(&mut d, 264, 6);
        put32(&mut d, 268, 1);
        implementation(&mut d, 272);
        extent(&mut d, 432, 2, self.start + INTEGRITY);
        // A type 1 map: the partition as it is.
        put(&mut d, 440, &[1, 6, 1, 0]);
        d
    }

    /// The volume descriptor sequence starting at sector `at` of the session.
    fn sequence(&self, at: u32) -> Vec<u8> {
        let unallocated = vec![0; SECTOR];
        let terminator = vec![0; SECTOR];
        let descriptors = [
            (self.primary(), 512, 1),
            (self.implementation_use(), 512, 4),
            (self.partition(), 512, 5),
            (self.logical_volume(), 446, 6),
            (unallocated, 24, 7),
            (terminator, 512, 8),
        ];
        let mut out = Vec::new();
        for (n, (mut d, length, id)) in (0u32..).zip(descriptors) {
            if id != 8 {
                put32(&mut d, 16, n); // volume descriptor sequence number
            }
            out.extend(sealed(d, length, id, self.start + at + n));
        }
        out.resize(SEQUENCE as usize * SECTOR, 0);
        out
    }

    fn anchor(&self, location: u32) -> Vec<u8> {
        let mut d = vec![0; SECTOR];
        extent(&mut d, 16, SEQUENCE, self.start + MAIN);
        extent(&mut d, 24, SEQUENCE, self.start + SPARE);
        sealed(d, 512, ANCHOR_TAG, location)
    }

    /// The last sector of the image.
    pub fn last_anchor(&self) -> Vec<u8> {
        self.anchor(self.start + self.sectors - 1)
    }

    /// Appends to `head`, which ends after the ISO descriptors, everything up
    /// to the partition.
    fn front(&self, head: &mut Vec<u8>, integrity: Vec<u8>) {
        for id in [b"BEA01", b"NSR02", b"TEA01"] {
            let mut d = vec![0; SECTOR];
            put(&mut d, 1, id);
            d[6] = 1;
            head.extend(d);
        }
        head.resize(MAIN as usize * SECTOR, 0);
        head.extend(self.sequence(MAIN));
        head.extend(self.sequence(SPARE));
        head.extend(integrity);
        head.resize(ANCHOR as usize * SECTOR, 0);
        head.extend(self.anchor(self.start + ANCHOR));
    }

    fn integrity(&self, files: u32, directories: u32, next_id: u64) -> Vec<u8> {
        let mut d = vec![0; 2 * SECTOR];
        put(&mut d, 16, &timestamp(self.created));
        put32(&mut d, 28, 1); // closed
        put64(&mut d, 40, next_id);
        put32(&mut d, 72, 1);
        put32(&mut d, 76, 46);
        put32(&mut d, 84, self.partition_length());
        implementation(&mut d, 88);
        put32(&mut d, 120, files);
        put32(&mut d, 124, directories);
        for at in [128, 130, 132] {
            put16(&mut d, at, REVISION);
        }
        seal(&mut d[..134], 9, self.start + INTEGRITY);
        seal(&mut d[SECTOR..SECTOR + 512], 8, self.start + INTEGRITY + 1);
        d
    }
}

/// Where a node's file entry and, for a directory or link, its data are.
struct Place {
    entry: u32,
    data: u32,
    bytes: u64,
}

pub(crate) struct Tree {
    nodes: Vec<Node>,
    places: Vec<Place>,
    /// Blocks of the partition the tree takes.
    blocks: u32,
}

/// Length of a directory entry, padded to four bytes.
fn identifier_length(name: usize) -> usize {
    (38 + name).next_multiple_of(4)
}

/// The path components a symbolic link is stored as.
fn components(target: &[u8]) -> Vec<u8> {
    let target = String::from_utf8_lossy(target);
    let mut out = Vec::new();
    if target.starts_with('/') {
        out.extend([2, 0, 0, 0]);
    }
    for part in target.split('/').filter(|p| !p.is_empty()) {
        match part {
            ".." => out.extend([3, 0, 0, 0]),
            "." => out.extend([4, 0, 0, 0]),
            name => {
                let name = fitted(name, MAX_NAME);
                out.extend([5, name.len() as u8, 0, 0]);
                out.extend(name);
            }
        }
    }
    out
}

impl Tree {
    /// `nodes` starts with the root; children are given by index. The tree
    /// starts at block `first` of the partition.
    pub fn new(nodes: Vec<Node>, first: u32) -> Tree {
        // The file set and the sector that ends it come first.
        let mut next = first + 2;
        let mut places = Vec::with_capacity(nodes.len());
        for node in &nodes {
            let bytes = data_length(&nodes, node);
            places.push(Place {
                entry: next,
                data: next + 1,
                bytes,
            });
            next += 1 + bytes.div_ceil(SECTOR as u64) as u32;
        }
        Tree {
            nodes,
            places,
            blocks: next - first,
        }
    }

    pub fn blocks(&self) -> u32 {
        self.blocks
    }

    /// Appends everything from the end of the ISO descriptors to the end of
    /// the tree to `head`.
    pub fn write(&self, info: &Info, head: &mut Vec<u8>) {
        let directories = self
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Directory))
            .count();
        let files = self.nodes.len() - directories;
        let next_id = Self::unique_id(self.nodes.len()).max(16);
        let integrity = info.integrity(files as u32, directories as u32, next_id);
        info.front(head, integrity);
        let mut out = file_set(info);
        for (n, node) in self.nodes.iter().enumerate() {
            out.extend(self.file_entry(info, n));
            let data = match &node.kind {
                NodeKind::Directory => self.directory(n),
                NodeKind::Link(target) => components(target),
                NodeKind::File { .. } => continue,
            };
            let start = out.len();
            out.extend(data);
            out.resize(start + (out.len() - start).next_multiple_of(SECTOR), 0);
        }
        head.extend(out);
    }

    /// Identifiers for files and directories; the root's is 0.
    fn unique_id(n: usize) -> u64 {
        match n {
            0 => 0,
            _ => 15 + n as u64,
        }
    }

    /// Where a node's file entry is, as a directory names it.
    fn link_to(&self, d: &mut [u8], at: usize, n: usize) {
        put32(d, at, SECTOR as u32);
        put32(d, at + 4, self.places[n].entry);
        put32(d, at + 12, Self::unique_id(n) as u32);
    }

    fn identifier(&self, out: &mut Vec<u8>, directory: usize, node: usize, parent: bool) {
        let name = if parent {
            Vec::new()
        } else {
            fitted(&self.nodes[node].name, MAX_NAME)
        };
        let mut d = vec![0; identifier_length(name.len())];
        put16(&mut d, 16, 1); // file version
        let is_directory = matches!(self.nodes[node].kind, NodeKind::Directory);
        d[18] = u8::from(is_directory) << 1 | u8::from(parent) << 3;
        d[19] = name.len() as u8;
        self.link_to(&mut d, 20, node);
        put(&mut d, 38, &name);
        // The tag names the block the entry starts in.
        let block = self.places[directory].data + (out.len() / SECTOR) as u32;
        seal(&mut d, 257, block);
        out.extend(d);
    }

    fn directory(&self, n: usize) -> Vec<u8> {
        let mut out = Vec::new();
        self.identifier(&mut out, n, self.nodes[n].parent, true);
        for &child in &self.nodes[n].children {
            self.identifier(&mut out, n, child, false);
        }
        out
    }

    fn file_entry(&self, info: &Info, n: usize) -> Vec<u8> {
        let (node, place) = (&self.nodes[n], &self.places[n]);
        let (kind, size, first) = match &node.kind {
            NodeKind::Directory => (4, place.bytes, place.data),
            NodeKind::Link(_) => (12, place.bytes, place.data),
            // Data sectors are disc addresses; extents count from the
            // partition.
            NodeKind::File { size, sector } => (5, *size, sector.saturating_sub(info.partition)),
        };
        let mut d = vec![0; SECTOR];
        put16(&mut d, 20, 4); // strategy
        put16(&mut d, 24, 1);
        d[27] = kind;
        put32(&mut d, 36, node.owner.0);
        put32(&mut d, 40, node.owner.1);
        // Read, write and execute for others, group and owner.
        let permissions = node.mode & 7 | (node.mode & 0o70) << 2 | (node.mode & 0o700) << 4;
        put32(&mut d, 44, permissions);
        let links = node
            .children
            .iter()
            .filter(|&&c| matches!(self.nodes[c].kind, NodeKind::Directory))
            .count();
        put16(&mut d, 48, 1 + links as u16);
        put64(&mut d, 56, size);
        put64(&mut d, 64, size.div_ceil(SECTOR as u64));
        for at in [72, 84, 96] {
            put(&mut d, at, &timestamp(node.time));
        }
        put32(&mut d, 108, 1); // checkpoint
        implementation(&mut d, 128);
        put64(&mut d, 160, Self::unique_id(n));
        let length = allocation(&mut d[176..], first, size);
        put32(&mut d, 172, length as u32);
        sealed(d, 176 + length, 261, place.entry)
    }
}

/// Short allocation descriptors for `size` bytes from block `first`. Returns
/// their length.
fn allocation(out: &mut [u8], first: u32, size: u64) -> usize {
    let mut length = 0;
    let mut done = 0;
    while done < size && length + 8 <= out.len() {
        let bytes = (size - done).min(MAX_EXTENT);
        put32(out, length, bytes as u32);
        put32(out, length + 4, first + (done / SECTOR as u64) as u32);
        done += bytes;
        length += 8;
    }
    length
}

/// Bytes a node keeps in the tree: a directory's entries or a link's path.
fn data_length(nodes: &[Node], node: &Node) -> u64 {
    match &node.kind {
        NodeKind::Directory => {
            let children = node.children.iter().map(|&c| &nodes[c].name);
            let entries: usize = children
                .map(|name| identifier_length(fitted(name, MAX_NAME).len()))
                .sum();
            (identifier_length(0) + entries) as u64
        }
        NodeKind::Link(target) => components(target).len() as u64,
        NodeKind::File { .. } => 0,
    }
}

/// The file set descriptor and its terminator.
fn file_set(info: &Info) -> Vec<u8> {
    let mut d = vec![0; 2 * SECTOR];
    put(&mut d, 16, &timestamp(info.created));
    put16(&mut d, 28, 3);
    put16(&mut d, 30, 3);
    put32(&mut d, 32, 1);
    put32(&mut d, 36, 1);
    charset(&mut d, 48);
    dstring(&mut d[112..240], &info.volume_id);
    charset(&mut d, 240);
    dstring(&mut d[304..336], &info.volume_id);
    // The root's file entry follows the terminator.
    let first = info.file_set_block();
    put32(&mut d, 400, SECTOR as u32);
    put32(&mut d, 404, first + 2);
    domain(&mut d, 416);
    seal(&mut d[..512], 256, first);
    seal(&mut d[SECTOR..SECTOR + 512], 8, first + 1);
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_use_bytes_when_they_can() {
        assert_eq!(compressed("né"), [8, b'n', 0xe9]);
        assert_eq!(compressed("ж"), [16, 0x04, 0x36]);
        assert_eq!(fitted("abcdef", 4), [8, b'a', b'b', b'c']);
    }

    #[test]
    fn large_files_take_several_extents() {
        let mut out = [0; 64];
        let length = allocation(&mut out, 10, 2 * MAX_EXTENT + 5);
        assert_eq!(length, 24);
        assert_eq!(out[..8], [0, 0xf8, 0xff, 0x3f, 10, 0, 0, 0]);
        let second = 10 + (MAX_EXTENT / 2048) as u32;
        assert_eq!(out[12..16], second.to_le_bytes());
        assert_eq!(out[16..20], 5u32.to_le_bytes());
    }
}
