//! Writing UDF beside an ISO 9660 tree, over the same file data.
//!
//! The volume descriptors and the anchor sit in the first 257 sectors; the
//! session's own part of the partition follows: the file set, then one file
//! entry per node with the directories and link targets. To keep the files of
//! an earlier session the partition starts at the first of them instead, which
//! may be before this session and these descriptors.
//!
//! From UDF 2.50 the file set, entries and directories are in a metadata
//! partition: a file of the partition, with its entry before it and a mirror of
//! that entry after it, in another cluster. Both entries name the same blocks:
//! the metadata is not written twice.

use super::tag::seal_version;
use super::{Revision, ANCHOR, ANCHOR_TAG};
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
/// What a metadata file is aligned to and a multiple of: a Blu-ray cluster.
const CLUSTER: u32 = 32;
/// File types of the metadata file and its mirror.
const METADATA_FILE: u8 = 250;
const METADATA_MIRROR: u8 = 251;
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
    pub revision: Revision,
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

fn domain(d: &mut [u8], at: usize, revision: Revision) {
    let [low, high] = revision.number().to_le_bytes();
    entity(d, at, "*OSTA UDF Compliant", &[low, high]);
}

fn extent(d: &mut [u8], at: usize, sectors: u32, location: u32) {
    put32(d, at, sectors * SECTOR as u32);
    put32(d, at + 4, location);
}

impl Info {
    fn seal(&self, descriptor: &mut [u8], id: u16, location: u32) {
        seal_version(descriptor, id, location, self.revision.edition().1);
    }

    /// A sector with a descriptor's tag sealed over its first `length` bytes.
    fn sealed(&self, mut d: Vec<u8>, length: usize, id: u16, location: u32) -> Vec<u8> {
        self.seal(&mut d[..length], id, location);
        d
    }

    /// The partition's length in sectors: everything up to the last anchor.
    fn partition_length(&self) -> u32 {
        self.start + self.sectors - 1 - self.partition
    }

    /// The block of the partition the tree starts at.
    fn tree_block(&self) -> u32 {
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
        let [low, high] = self.revision.number().to_le_bytes();
        entity(&mut d, 20, "*UDF LV Info", &[low, high, 4, 5]);
        charset(&mut d, 52);
        dstring(&mut d[116..244], &self.volume_id);
        implementation(&mut d, 352);
        d
    }

    fn partition(&self) -> Vec<u8> {
        let mut d = vec![0; SECTOR];
        put16(&mut d, 20, 1); // allocated
        let name = format!("+{}", String::from_utf8_lossy(self.revision.edition().0));
        entity(&mut d, 24, &name, &[]);
        put32(&mut d, 184, 1); // read only
        put32(&mut d, 188, self.partition);
        put32(&mut d, 192, self.partition_length());
        implementation(&mut d, 196);
        d
    }

    fn logical_volume(&self, mirror: u32) -> (Vec<u8>, usize) {
        let mut d = vec![0; SECTOR];
        charset(&mut d, 20);
        dstring(&mut d[84..212], &self.volume_id);
        put32(&mut d, 212, SECTOR as u32);
        domain(&mut d, 216, self.revision);
        // The file set, in the last of the partition maps.
        extent(&mut d, 248, 1, self.file_set_block());
        let metadata = self.revision.has_metadata();
        put16(&mut d, 256, u16::from(metadata));
        implementation(&mut d, 272);
        extent(&mut d, 432, 2, self.start + INTEGRITY);
        // A type 1 map: the partition as it is.
        put(&mut d, 440, &[1, 6, 1, 0]);
        let mut maps = 6;
        if metadata {
            self.metadata_map(&mut d[446..510], mirror);
            maps += 64;
        }
        put32(&mut d, 264, maps);
        put32(&mut d, 268, 1 + u32::from(metadata));
        (d, 440 + maps as usize)
    }

    /// The block the file set is in, of the partition that holds it.
    fn file_set_block(&self) -> u32 {
        if self.revision.has_metadata() {
            0
        } else {
            self.tree_block()
        }
    }

    fn metadata_map(&self, map: &mut [u8], mirror: u32) {
        put(map, 0, &[2, 64]);
        let [low, high] = self.revision.number().to_le_bytes();
        entity(map, 4, "*UDF Metadata Partition", &[low, high]);
        put16(map, 36, 1); // volume sequence number
        put32(map, 40, self.tree_block());
        put32(map, 44, mirror);
        put32(map, 48, u32::MAX); // no bitmap: nothing is ever written
        put32(map, 52, CLUSTER);
        put16(map, 56, CLUSTER as u16);
    }

    /// The volume descriptor sequence starting at sector `at` of the session.
    fn sequence(&self, at: u32, mirror: u32) -> Vec<u8> {
        let unallocated = vec![0; SECTOR];
        let terminator = vec![0; SECTOR];
        let (logical, logical_length) = self.logical_volume(mirror);
        let descriptors = [
            (self.primary(), 512, 1),
            (self.implementation_use(), 512, 4),
            (self.partition(), 512, 5),
            (logical, logical_length, 6),
            (unallocated, 24, 7),
            (terminator, 512, 8),
        ];
        let mut out = Vec::new();
        for (n, (mut d, length, id)) in (0u32..).zip(descriptors) {
            if id != 8 {
                put32(&mut d, 16, n); // volume descriptor sequence number
            }
            out.extend(self.sealed(d, length, id, self.start + at + n));
        }
        out.resize(SEQUENCE as usize * SECTOR, 0);
        out
    }

    fn anchor(&self, location: u32) -> Vec<u8> {
        let mut d = vec![0; SECTOR];
        extent(&mut d, 16, SEQUENCE, self.start + MAIN);
        extent(&mut d, 24, SEQUENCE, self.start + SPARE);
        self.sealed(d, 512, ANCHOR_TAG, location)
    }

    /// The last sector of the image.
    pub fn last_anchor(&self) -> Vec<u8> {
        self.anchor(self.start + self.sectors - 1)
    }

    /// Appends to `head`, which ends after the ISO descriptors, everything up
    /// to the partition.
    fn front(&self, head: &mut Vec<u8>, integrity: Vec<u8>, mirror: u32) {
        for id in [b"BEA01", self.revision.edition().0, b"TEA01"] {
            let mut d = vec![0; SECTOR];
            put(&mut d, 1, id);
            d[6] = 1;
            head.extend(d);
        }
        head.resize(MAIN as usize * SECTOR, 0);
        head.extend(self.sequence(MAIN, mirror));
        head.extend(self.sequence(SPARE, mirror));
        head.extend(integrity);
        head.resize(ANCHOR as usize * SECTOR, 0);
        head.extend(self.anchor(self.start + ANCHOR));
    }

    /// `metadata` is the length of the metadata partition, if there is one.
    fn integrity(&self, files: u32, directories: u32, next_id: u64, metadata: u32) -> Vec<u8> {
        let mut d = vec![0; 2 * SECTOR];
        put(&mut d, 16, &timestamp(self.created));
        put32(&mut d, 28, 1); // closed
        put64(&mut d, 40, next_id);
        // A table of free sectors, all zero, then one of sizes.
        let sizes: &[u32] = if self.revision.has_metadata() {
            &[self.partition_length(), metadata]
        } else {
            &[self.partition_length()]
        };
        let partitions = sizes.len();
        put32(&mut d, 72, partitions as u32);
        put32(&mut d, 76, 46);
        for (n, &size) in sizes.iter().enumerate() {
            put32(&mut d, 80 + 4 * (partitions + n), size);
        }
        let used = 80 + 8 * partitions;
        implementation(&mut d, used);
        put32(&mut d, used + 32, files);
        put32(&mut d, used + 36, directories);
        for at in [40, 42, 44] {
            put16(&mut d, used + at, self.revision.number());
        }
        self.seal(&mut d[..used + 46], 9, self.start + INTEGRITY);
        self.seal(&mut d[SECTOR..SECTOR + 512], 8, self.start + INTEGRITY + 1);
        d
    }
}

/// Where a node's file entry and, for a directory or link, its data are.
struct Place {
    entry: u32,
    data: u32,
    bytes: u64,
}

/// Where the metadata file is, from the start of the tree.
#[derive(Clone, Copy)]
struct Metadata {
    /// The block after its entry it starts at.
    offset: u32,
    sectors: u32,
}

pub(crate) struct Tree {
    nodes: Vec<Node>,
    places: Vec<Place>,
    metadata: Option<Metadata>,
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
    /// starts at block `first` of the partition, which is sector `address` of
    /// the disc.
    pub fn new(nodes: Vec<Node>, first: u32, address: u32, revision: Revision) -> Tree {
        // A metadata partition numbers its blocks from its own start.
        let base = if revision.has_metadata() { 0 } else { first };
        // The file set and the sector that ends it come first.
        let mut next = base + 2;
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
        let used = next - base;
        let metadata = revision.has_metadata().then(|| Metadata {
            offset: (address + 1).next_multiple_of(CLUSTER) - address,
            sectors: used.next_multiple_of(CLUSTER),
        });
        Tree {
            nodes,
            places,
            metadata,
            // The mirror's entry follows the metadata file.
            blocks: metadata.map_or(used, |m| m.offset + m.sectors + 1),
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
        let length = self.metadata.map_or(0, |m| m.sectors);
        let integrity = info.integrity(files as u32, directories as u32, next_id, length);
        let mirror = info.tree_block() + self.blocks - 1;
        info.front(head, integrity, mirror);
        let start = head.len();
        if let Some(metadata) = self.metadata {
            head.extend(self.metadata_entry(info, METADATA_FILE, info.tree_block()));
            head.resize(start + metadata.offset as usize * SECTOR, 0);
        }
        head.extend(self.descriptors(info));
        if self.metadata.is_some() {
            head.resize(start + (self.blocks - 1) as usize * SECTOR, 0);
            head.extend(self.metadata_entry(info, METADATA_MIRROR, mirror));
        }
    }

    /// The file set, then every node's entry with its data.
    fn descriptors(&self, info: &Info) -> Vec<u8> {
        let mut out = file_set(info);
        for (n, node) in self.nodes.iter().enumerate() {
            out.extend(self.file_entry(info, n));
            let data = match &node.kind {
                NodeKind::Directory => self.directory(info, n),
                NodeKind::Link(target) => components(target),
                NodeKind::File { .. } => continue,
            };
            let start = out.len();
            out.extend(data);
            out.resize(start + (out.len() - start).next_multiple_of(SECTOR), 0);
        }
        out
    }

    /// The entry, at block `block`, of the metadata file or its mirror.
    fn metadata_entry(&self, info: &Info, kind: u8, block: u32) -> Vec<u8> {
        let Some(metadata) = self.metadata else {
            return Vec::new();
        };
        let size = u64::from(metadata.sectors) * SECTOR as u64;
        let data = info.tree_block() + metadata.offset;
        let entry = Entry {
            kind,
            size,
            owner: (0, 0),
            permissions: 0,
            links: 0,
            time: info.created,
            unique_id: 0,
            content: Content::Blocks(data),
        };
        entry.written(info, block)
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
        put16(d, at + 8, u16::from(self.metadata.is_some()));
        put32(d, at + 12, Self::unique_id(n) as u32);
    }

    fn identifier(
        &self,
        info: &Info,
        out: &mut Vec<u8>,
        directory: usize,
        node: usize,
        parent: bool,
    ) {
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
        info.seal(&mut d, 257, block);
        out.extend(d);
    }

    fn directory(&self, info: &Info, n: usize) -> Vec<u8> {
        let mut out = Vec::new();
        self.identifier(info, &mut out, n, self.nodes[n].parent, true);
        for &child in &self.nodes[n].children {
            self.identifier(info, &mut out, n, child, false);
        }
        out
    }

    fn file_entry(&self, info: &Info, n: usize) -> Vec<u8> {
        let (node, place) = (&self.nodes[n], &self.places[n]);
        let (kind, size, content) = match &node.kind {
            NodeKind::Directory => (4, place.bytes, Content::Blocks(place.data)),
            NodeKind::Link(_) => (12, place.bytes, Content::Blocks(place.data)),
            // Data sectors are disc addresses; extents count from the
            // partition.
            NodeKind::File { size, sector } => {
                let block = sector.saturating_sub(info.partition);
                let content = if self.metadata.is_some() {
                    Content::Physical(block)
                } else {
                    Content::Blocks(block)
                };
                (5, *size, content)
            }
        };
        let links = node
            .children
            .iter()
            .filter(|&&c| matches!(self.nodes[c].kind, NodeKind::Directory))
            .count();
        let entry = Entry {
            kind,
            size,
            owner: node.owner,
            // Read, write and execute for others, group and owner.
            permissions: node.mode & 7 | (node.mode & 0o70) << 2 | (node.mode & 0o700) << 4,
            links: 1 + links as u16,
            time: node.time,
            unique_id: Self::unique_id(n),
            content,
        };
        entry.written(info, place.entry)
    }
}

/// Where an entry's content is.
enum Content {
    /// From this block of the partition the entry is in.
    Blocks(u32),
    /// From this block of the physical partition, for an entry in the metadata
    /// partition.
    Physical(u32),
}

/// What a file entry says.
struct Entry {
    kind: u8,
    size: u64,
    owner: (u32, u32),
    permissions: u32,
    links: u16,
    time: i64,
    unique_id: u64,
    content: Content,
}

impl Entry {
    /// The entry's sector, for block `block` of its partition. From UDF 2.00
    /// it is an extended file entry, which also has a creation time.
    fn written(&self, info: &Info, block: u32) -> Vec<u8> {
        let extended = info.revision.has_metadata();
        let mut d = vec![0; SECTOR];
        put16(&mut d, 20, 4); // strategy
        put16(&mut d, 24, 1);
        d[27] = self.kind;
        put32(&mut d, 36, self.owner.0);
        put32(&mut d, 40, self.owner.1);
        put32(&mut d, 44, self.permissions);
        put16(&mut d, 48, self.links);
        put64(&mut d, 56, self.size);
        let recorded = self.size.div_ceil(SECTOR as u64);
        // Where the fields after the size are, and where the entry ends.
        let (blocks, times, rest, header): (usize, &[usize], usize, usize) = if extended {
            put64(&mut d, 64, self.size); // no streams
            (72, &[80, 92, 104], 128, 216)
        } else {
            (64, &[72, 84, 96], 108, 176)
        };
        put64(&mut d, blocks, recorded);
        for &at in times {
            put(&mut d, at, &timestamp(self.time));
        }
        put32(&mut d, rest, 1); // checkpoint
        implementation(&mut d, header - 48);
        put64(&mut d, header - 16, self.unique_id);
        let length = match self.content {
            Content::Blocks(first) => allocation(&mut d[header..], SHORT, first, self.size),
            Content::Physical(first) => {
                put16(&mut d, 34, 1); // long descriptors
                allocation(&mut d[header..], LONG, first, self.size)
            }
        };
        put32(&mut d, header - 4, length as u32);
        info.sealed(d, header + length, if extended { 266 } else { 261 }, block)
    }
}

/// The runs of at most [`MAX_EXTENT`] bytes that `size` bytes from block
/// `first` take: (bytes, block).
fn runs(first: u32, size: u64) -> impl Iterator<Item = (u32, u32)> {
    (0..size.div_ceil(MAX_EXTENT)).map(move |n| {
        let done = n * MAX_EXTENT;
        let bytes = (size - done).min(MAX_EXTENT) as u32;
        (bytes, first + (done / SECTOR as u64) as u32)
    })
}

/// Bytes of a short and of a long allocation descriptor.
const SHORT: usize = 8;
const LONG: usize = 16;

/// Allocation descriptors of `width` bytes for `size` bytes from block
/// `first`; a long one names the first partition. Returns their length.
fn allocation(out: &mut [u8], width: usize, first: u32, size: u64) -> usize {
    let mut length = 0;
    for ((bytes, block), d) in runs(first, size).zip(out.chunks_exact_mut(width)) {
        put32(d, 0, bytes);
        put32(d, 4, block);
        length += width;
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
    put16(&mut d, 408, u16::from(info.revision.has_metadata()));
    domain(&mut d, 416, info.revision);
    info.seal(&mut d[..512], 256, first);
    info.seal(&mut d[SECTOR..SECTOR + 512], 8, first + 1);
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
        let length = allocation(&mut out, SHORT, 10, 2 * MAX_EXTENT + 5);
        assert_eq!(length, 24);
        assert_eq!(out[..8], [0, 0xf8, 0xff, 0x3f, 10, 0, 0, 0]);
        let second = 10 + (MAX_EXTENT / 2048) as u32;
        assert_eq!(out[12..16], second.to_le_bytes());
        assert_eq!(out[16..20], 5u32.to_le_bytes());
    }

    /// A volume with a later session's addresses, a kept file below them and
    /// every kind of entry, with nothing taken from this computer.
    fn volume(revision: Revision) -> Vec<u8> {
        let node = |name: &str, parent, kind| Node {
            name: name.into(),
            parent,
            children: Vec::new(),
            kind,
            mode: 0o754,
            owner: (7, 9),
            time: 1_000_000_000,
        };
        let file = |size, sector| NodeKind::File { size, sector };
        let mut nodes = vec![
            node("", 0, NodeKind::Directory),
            node("sub", 0, NodeKind::Directory),
            // The last character a byte holds, and the first it does not.
            node("\u{ff}", 0, file(MAX_EXTENT + 5, 4000)),
            node("\u{100}", 0, NodeKind::Link(b"/a/../b/./c".to_vec())),
            node("deeper", 1, NodeKind::Directory),
        ];
        for n in 0..60 {
            let name = format!("a-file-with-a-rather-long-name-{n:02}");
            nodes.push(node(&name, 1, file(n, 6000 + n as u32)));
        }
        for n in 1..nodes.len() {
            let parent = nodes[n].parent;
            nodes[parent].children.push(n);
        }
        let info = Info {
            revision,
            // As long as a name may be.
            volume_id: "PINNED-0123456789-0123456789-012".into(),
            created: 1_500_000_000,
            start: 5000,
            sectors: 2000,
            partition: 4000,
        };
        let address = info.start + PARTITION;
        let tree = Tree::new(nodes, info.tree_block(), address, revision);
        let mut out = vec![0; 19 * SECTOR];
        tree.write(&info, &mut out);
        assert_eq!(out.len(), (PARTITION + tree.blocks()) as usize * SECTOR);
        out.extend(info.last_anchor());
        out
    }

    /// FNV-1a.
    fn fingerprint(data: &[u8]) -> u64 {
        data.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
    }

    /// The bytes themselves are the product: a change to any of them has to be
    /// meant, and checked against Linux's reader and 7-Zip's.
    #[test]
    fn the_bytes_of_a_volume_are_pinned() {
        let found = [Revision::V102, Revision::V250, Revision::V260].map(|r| {
            let out = volume(r);
            (out.len() / SECTOR, fingerprint(&out))
        });
        assert_eq!(
            found,
            [
                (331, 8_251_750_587_082_221_066),
                (378, 17_248_602_331_313_511_356),
                (378, 12_032_731_961_661_016_396)
            ]
        );
    }

    #[test]
    fn a_metadata_file_starts_a_cluster_after_its_entry() {
        let root = || Node {
            name: String::new(),
            parent: 0,
            children: Vec::new(),
            kind: NodeKind::Directory,
            mode: 0o755,
            owner: (0, 0),
            time: 0,
        };
        // The entry itself is on a cluster boundary, or just before one.
        for (address, offset) in [(320, 32), (319, 1)] {
            let tree = Tree::new(vec![root()], 0, address, Revision::V250);
            // The file set, its end and the root, in one cluster, then the
            // mirror's entry.
            assert_eq!(tree.blocks(), offset + 32 + 1, "{address}");
        }
    }
}
