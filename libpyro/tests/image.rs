//! Builds images and reads them back the way an operating system would.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use libpyro::image::{Boot, Contents, IsoBuilder, IsoImage, Mbr, MbrStyle, Options};
use libpyro::{Error, SECTOR};

/// A scratch directory removed when the test ends.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let path = std::env::temp_dir().join(format!("libpyro-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Dir(path)
    }

    fn file(&self, path: &str, data: &[u8]) -> PathBuf {
        let full = self.0.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, data).unwrap();
        full
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn le32(d: &[u8]) -> usize {
    u32::from_le_bytes(d[..4].try_into().unwrap()) as usize
}

#[derive(Debug, PartialEq)]
enum Entry {
    Dir,
    File(Vec<u8>),
    Link(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Tree {
    Iso,
    Joliet,
    RockRidge,
}

/// Every entry of one tree as path and content.
fn walk(image: &[u8], tree: Tree) -> BTreeMap<String, Entry> {
    walk_from(image, tree, 0)
}

/// The same, of the session starting at sector `start`.
fn walk_from(image: &[u8], tree: Tree, start: usize) -> BTreeMap<String, Entry> {
    let mut descriptor = start + 16;
    // The Joliet descriptor is the first of type 2; a boot record may precede.
    while tree == Tree::Joliet && image[descriptor * SECTOR] != 2 {
        descriptor += 1;
    }
    let root = &image[descriptor * SECTOR + 156..];
    let mut out = BTreeMap::new();
    walk_dir(
        image,
        tree,
        le32(&root[2..]),
        le32(&root[10..]),
        "",
        &mut out,
    );
    out
}

/// The System Use entries of a record, following continuation areas.
fn system_use(image: &[u8], area: &[u8], out: &mut Vec<(Vec<u8>, Vec<u8>)>) {
    let mut at = 0;
    while at + 4 <= area.len() && area[at + 2] >= 4 {
        let len = usize::from(area[at + 2]);
        let (signature, body) = (area[at..at + 2].to_vec(), area[at + 4..at + len].to_vec());
        if signature == b"CE" {
            let from = le32(&body) * SECTOR + le32(&body[8..]);
            let size = le32(&body[16..]);
            assert!(
                from % SECTOR + size <= SECTOR,
                "continuation crosses a sector"
            );
            system_use(image, &image[from..from + size], out);
        } else {
            out.push((signature, body));
        }
        at += len;
    }
}

fn link_target(entries: &[(Vec<u8>, Vec<u8>)]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut continued = false;
    let mut found = false;
    for (signature, body) in entries {
        if signature != b"SL" {
            continue;
        }
        found = true;
        let mut at = 1;
        while at < body.len() {
            let (flags, len) = (body[at], usize::from(body[at + 1]));
            let text = match flags & 0x0e {
                2 => ".".to_string(),
                4 => "..".to_string(),
                8 => String::new(),
                _ => String::from_utf8(body[at + 2..at + 2 + len].to_vec()).unwrap(),
            };
            match parts.last_mut() {
                Some(last) if continued => last.push_str(&text),
                _ => parts.push(text),
            }
            continued = flags & 1 != 0;
            at += 2 + len;
        }
    }
    found.then(|| parts.join("/"))
}

/// Where the `..` record of a moved directory says it was.
fn parent_link(image: &[u8], sector: usize) -> Option<usize> {
    let own = &image[sector * SECTOR..];
    let up = &own[usize::from(own[0])..];
    let mut entries = Vec::new();
    system_use(image, &up[34..usize::from(up[0])], &mut entries);
    entries.iter().find(|e| e.0 == b"PL").map(|e| le32(&e.1))
}

fn walk_dir(
    image: &[u8],
    tree: Tree,
    sector: usize,
    size: usize,
    prefix: &str,
    out: &mut BTreeMap<String, Entry>,
) {
    let data = &image[sector * SECTOR..sector * SECTOR + size];
    let mut at = 0;
    let mut previous: Vec<u8> = Vec::new();
    while at < data.len() {
        let len = usize::from(data[at]);
        if len == 0 {
            at = (at / SECTOR + 1) * SECTOR;
            continue;
        }
        let r = &data[at..at + len];
        at += len;
        let id = &r[33..33 + usize::from(r[32])];
        if id == [0] || id == [1] {
            continue;
        }
        assert!(previous.as_slice() <= id, "records are not sorted");
        previous = id.to_vec();
        let mut entries = Vec::new();
        if tree == Tree::RockRidge {
            let start = 33 + id.len() + usize::from(id.len().is_multiple_of(2));
            system_use(image, &r[start..], &mut entries);
        }
        let name = match tree {
            Tree::Joliet => {
                let units: Vec<u16> = id
                    .chunks(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16(&units).unwrap()
            }
            Tree::Iso => String::from_utf8(id.to_vec()).unwrap(),
            Tree::RockRidge => {
                let bytes: Vec<u8> = entries
                    .iter()
                    .filter(|e| e.0 == b"NM")
                    .flat_map(|e| e.1[1..].to_vec())
                    .collect();
                String::from_utf8(bytes).unwrap()
            }
        };
        let path = format!("{prefix}/{name}");
        let (child, bytes) = (le32(&r[2..]), le32(&r[10..]));
        // A directory moved out of the way of the eight levels is listed where
        // it was, not where it now is.
        if entries.iter().any(|e| e.0 == b"RE") {
            continue;
        }
        if let Some((_, link)) = entries.iter().find(|e| e.0 == b"CL") {
            let moved = le32(link);
            assert_eq!(parent_link(image, moved), Some(sector), "{path}");
            out.insert(path.clone(), Entry::Dir);
            let size = le32(&image[moved * SECTOR + 10..]);
            walk_dir(image, tree, moved, size, &path, out);
        } else if r[25] & 2 != 0 {
            // Only a moved directory points back to where it was.
            if tree == Tree::RockRidge {
                assert_eq!(parent_link(image, child), None, "{path}");
            }
            out.insert(path.clone(), Entry::Dir);
            walk_dir(image, tree, child, bytes, &path, out);
        } else if let Some(target) = link_target(&entries) {
            out.insert(path, Entry::Link(target));
        } else {
            let content = image[child * SECTOR..child * SECTOR + bytes].to_vec();
            out.insert(path, Entry::File(content));
        }
    }
}

fn bytes(mut image: IsoImage) -> Vec<u8> {
    let sectors = image.sectors();
    let mut out = Vec::new();
    image.read_to_end(&mut out).unwrap();
    assert_eq!(out.len(), sectors as usize * SECTOR, "length announced");
    out
}

fn build(source: &Path, options: &Options) -> Vec<u8> {
    let mut builder = IsoBuilder::new();
    builder.add(source, "/").unwrap();
    bytes(builder.build(options).unwrap())
}

#[test]
fn every_tree_holds_the_files() {
    let d = Dir::new("trees");
    let long = "n".repeat(250);
    let big: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
    d.file("Read me.txt", b"hello");
    d.file("empty", b"");
    d.file("sub/deeper/Ünïcode.bin", &big);
    d.file(&long, b"long");
    for i in 0..300 {
        d.file(&format!("many/file number {i}"), format!("{i}").as_bytes());
    }
    let target = format!("../{}/./{}", "x".repeat(200), "y".repeat(400));
    symlink(&target, d.0.join("link")).unwrap();
    symlink("/etc/hostname", d.0.join("absolute")).unwrap();

    let image = build(&d.0, &Options::default());
    let rock = walk(&image, Tree::RockRidge);
    assert_eq!(rock["/Read me.txt"], Entry::File(b"hello".to_vec()));
    assert_eq!(rock["/empty"], Entry::File(Vec::new()));
    assert_eq!(rock["/sub/deeper/Ünïcode.bin"], Entry::File(big.clone()));
    assert_eq!(rock[&format!("/{long}")], Entry::File(b"long".to_vec()));
    assert_eq!(rock["/many/file number 299"], Entry::File(b"299".to_vec()));
    assert_eq!(rock["/link"], Entry::Link(target));
    assert_eq!(rock["/absolute"], Entry::Link("/etc/hostname".into()));
    assert_eq!(rock.len(), 309);

    let joliet = walk(&image, Tree::Joliet);
    assert_eq!(joliet["/Read me.txt;1"], Entry::File(b"hello".to_vec()));
    assert_eq!(
        joliet["/sub/deeper/Ünïcode.bin;1"],
        Entry::File(big.clone())
    );
    assert!(joliet.contains_key(&format!("/{};1", "n".repeat(103))));

    let iso = walk(&image, Tree::Iso);
    assert_eq!(iso["/READ_ME.TXT;1"], Entry::File(b"hello".to_vec()));
    assert_eq!(iso["/SUB/DEEPER/_N_CODE.BIN;1"], Entry::File(big));
}

/// Directory names in the order of a path table, with parent numbers.
fn path_table(image: &[u8], big_endian: bool) -> Vec<(u16, String)> {
    let pvd = &image[16 * SECTOR..];
    let size = le32(&pvd[132..]);
    let sector = if big_endian {
        u32::from_be_bytes(pvd[148..152].try_into().unwrap()) as usize
    } else {
        le32(&pvd[140..])
    };
    let table = &image[sector * SECTOR..sector * SECTOR + size];
    let mut at = 0;
    let mut out = Vec::new();
    while at < table.len() {
        let len = usize::from(table[at]);
        let parent: [u8; 2] = table[at + 6..at + 8].try_into().unwrap();
        let parent = if big_endian {
            u16::from_be_bytes(parent)
        } else {
            u16::from_le_bytes(parent)
        };
        out.push((
            parent,
            String::from_utf8_lossy(&table[at + 8..at + 8 + len]).into(),
        ));
        at += 8 + len + len % 2;
    }
    out
}

#[test]
fn volume_descriptor_and_path_tables() {
    let d = Dir::new("tables");
    d.file("b/c/file", b"1");
    d.file("a/file", b"2");
    let options = Options {
        volume_id: "BACKUP".into(),
        created: 951_827_696,
        ..Options::default()
    };
    let image = build(&d.0, &options);
    let pvd = &image[16 * SECTOR..17 * SECTOR];
    assert_eq!(&pvd[1..6], b"CD001");
    assert_eq!(&pvd[40..46], b"BACKUP");
    assert_eq!(le32(&pvd[80..]) * SECTOR, image.len());
    assert_eq!(&pvd[813..829], b"2000022912345600");
    assert_eq!(&image[18 * SECTOR..18 * SECTOR + 6], b"\xffCD001");
    for big_endian in [false, true] {
        let want = [(1, "\0"), (1, "A"), (1, "B"), (3, "C")];
        let got = path_table(&image, big_endian);
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            assert_eq!((g.0, g.1.as_str()), w);
        }
    }
}

#[test]
fn trees_can_be_left_out() {
    let d = Dir::new("plain");
    d.file("a", b"1");
    let options = Options {
        joliet: false,
        rock_ridge: false,
        ..Options::default()
    };
    let image = build(&d.0, &options);
    assert_eq!(&image[17 * SECTOR..17 * SECTOR + 6], b"\xffCD001");
    assert_eq!(walk(&image, Tree::Iso)["/A.;1"], Entry::File(b"1".to_vec()));
}

#[test]
fn a_later_session_uses_absolute_addresses() {
    let d = Dir::new("session");
    d.file("a", b"data");
    let options = Options {
        start: 1000,
        ..Options::default()
    };
    let image = build(&d.0, &options);
    // Addresses are those on the disc: place the image where it will be.
    let mut disc = vec![0; 1000 * SECTOR];
    disc.extend(image);
    let root = &disc[1016 * SECTOR + 156..];
    let mut out = BTreeMap::new();
    walk_dir(
        &disc,
        Tree::RockRidge,
        le32(&root[2..]),
        le32(&root[10..]),
        "",
        &mut out,
    );
    assert_eq!(out["/a"], Entry::File(b"data".to_vec()));
}

#[test]
fn files_over_4_gib_use_several_extents() {
    let d = Dir::new("large");
    let path = d.file("huge", b"");
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(4_300_000_000)
        .unwrap();
    let mut builder = IsoBuilder::new();
    builder.add(&d.0, "/").unwrap();
    let mut image = builder.build(&Options::default()).unwrap();
    let mut head = vec![0; 64 * SECTOR];
    image.read_exact(&mut head).unwrap();
    let pvd = &head[16 * SECTOR..];
    let root = le32(&pvd[158..]) * SECTOR;
    let mut at = root;
    let mut extents = Vec::new();
    while head[at] != 0 {
        let r = &head[at..at + usize::from(head[at])];
        if r[25] & 2 == 0 {
            extents.push((le32(&r[10..]), r[25] & 0x80 != 0));
        }
        at += r.len();
    }
    assert_eq!(
        extents,
        [(0xffff_f800, true), (4_300_000_000 - 0xffff_f800, false)]
    );
}

#[test]
fn files_are_added_at_targets_and_merged() {
    let d = Dir::new("targets");
    let one = d.file("one", b"1");
    d.file("dir/two", b"2");
    d.file("other/three", b"3");
    let mut builder = IsoBuilder::new();
    builder.add(&one, "/x/y/renamed").unwrap();
    builder.add(&d.0.join("dir"), "x").unwrap();
    builder.add(&d.0.join("other"), "x").unwrap();
    for (source, target) in [
        (&one, "x/two"),
        (&one, "x/two/below"),
        (&one, "x/two/below/more"),
        (&one, "x/../escape"),
        (&one, "/"),
    ] {
        let error = builder.add(source, target);
        assert!(matches!(error, Err(Error::Input(_))), "{target}");
    }
    let tree = walk(
        &bytes(builder.build(&Options::default()).unwrap()),
        Tree::RockRidge,
    );
    let paths: Vec<&str> = tree.keys().map(String::as_str).collect();
    assert_eq!(paths, ["/x", "/x/three", "/x/two", "/x/y", "/x/y/renamed"]);
}

#[test]
fn input_that_cannot_be_stored_is_refused() {
    let d = Dir::new("refused");
    let mut builder = IsoBuilder::new();
    assert!(builder.add(&d.0.join("missing"), "m").is_err());
    let _socket = std::os::unix::net::UnixListener::bind(d.0.join("socket")).unwrap();
    assert!(builder.add(&d.0, "/").is_err());
    for volume_id in ["", "A_NAME_OF_SEVENTEEN", &"x".repeat(33)] {
        let options = Options {
            volume_id: volume_id.into(),
            ..Options::default()
        };
        assert!(IsoBuilder::new().build(&options).is_err(), "{volume_id}");
    }
}

#[test]
fn a_file_that_changes_size_fails_the_read() {
    for new in [b"1".as_slice(), b"1234567"] {
        let d = Dir::new("changed");
        let path = d.file("a", b"1234");
        let mut builder = IsoBuilder::new();
        builder.add(&d.0, "/").unwrap();
        let mut image = builder.build(&Options::default()).unwrap();
        fs::write(path, new).unwrap();
        let error = image.read_to_end(&mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains("changed"), "{error}");
    }
}

fn both16(d: &[u8]) -> u16 {
    let v = u16::from_le_bytes([d[0], d[1]]);
    assert_eq!(v, u16::from_be_bytes([d[2], d[3]]), "byte orders differ");
    v
}

fn both32(d: &[u8]) -> u32 {
    let v = u32::from_le_bytes(d[..4].try_into().unwrap());
    assert_eq!(
        v,
        u32::from_be_bytes(d[4..8].try_into().unwrap()),
        "byte orders differ"
    );
    v
}

/// The records of the root directory in the ISO tree.
fn root_records(image: &[u8]) -> Vec<Vec<u8>> {
    let root = &image[16 * SECTOR + 156..];
    let mut at = both32(&root[2..]) as usize * SECTOR;
    let mut out = Vec::new();
    while image[at] != 0 {
        let len = usize::from(image[at]);
        out.push(image[at..at + len].to_vec());
        at += len;
    }
    out
}

fn set_time(path: &Path, seconds: u64) {
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
    fs::File::open(path).unwrap().set_modified(time).unwrap();
}

#[test]
fn record_and_descriptor_fields() {
    use std::os::unix::fs::MetadataExt;
    let d = Dir::new("fields");
    let file = d.file("a", b"12345");
    d.file("sub/inner/x", b"");
    set_time(&file, 951_827_696);
    let meta = fs::metadata(&file).unwrap();
    let image = build(
        &d.0,
        &Options {
            created: 951_827_696,
            ..Options::default()
        },
    );
    let records = root_records(&image);
    let a = &records[2];
    assert_eq!(a.len() % 2, 0);
    assert_eq!((a[1], a[37]), (0, 0));
    // The rest of the file's sector is zero.
    let data = both32(&a[2..]) as usize * SECTOR;
    assert!(image[data + 5..data + SECTOR].iter().all(|&b| b == 0));
    assert_eq!(both32(&a[10..]), 5);
    assert_eq!(a[18..28], [100, 2, 29, 12, 34, 56, 0, 0, 0, 0]);
    assert_eq!(both16(&a[28..]), 1);
    assert_eq!(&a[32..37], b"\x04A.;1");
    // Rock Ridge: a pad byte, then PX, TF and NM.
    let su = &a[38..];
    assert_eq!(&su[..4], b"PX\x2c\x01");
    assert_eq!(both32(&su[4..]), meta.mode());
    assert_eq!(both32(&su[12..]), 1);
    assert_eq!(both32(&su[20..]), meta.uid());
    assert_eq!(both32(&su[28..]), meta.gid());
    assert_eq!(&su[44..49], b"TF\x1a\x01\x0e");
    for time in su[49..70].chunks(7) {
        assert_eq!(time, [100, 2, 29, 12, 34, 56, 0]);
    }
    assert_eq!(&su[70..76], b"NM\x06\x01\x00a");

    // "." of the root: SP first, ER last, two links plus one per directory.
    let dot = &records[0];
    assert_eq!(&dot[32..34], [1, 0]);
    assert_eq!(&dot[34..41], b"SP\x07\x01\xbe\xef\x00");
    assert_eq!(both32(&dot[41 + 12..]), 3);
    assert_eq!(&records[1][32..34], [1, 1]);
    assert_eq!(&records[1][34..36], b"PX");
    assert_eq!(dot[25], 2);
    let serials: Vec<u32> = records
        .iter()
        .skip(2)
        .map(|r| {
            let at = r.windows(2).position(|w| w == b"PX").unwrap();
            both32(&r[at + 36..])
        })
        .collect();
    assert_eq!(serials, [2, 3]);
    assert!(image
        .windows(14)
        .any(|w| w == b"ER\x3f\x01\x0a\x23\x0a\x01RRIP_1"));

    for (sector, kind) in [(16, 1), (17, 2)] {
        let v = &image[sector * SECTOR..(sector + 1) * SECTOR];
        assert_eq!((v[0], v[6], v[881]), (kind, 1, 1));
        assert_eq!(v[189], 0, "the root's identifier");
        assert_eq!(&v[813..830], b"2000022912345600\0");
        assert_eq!((both16(&v[120..]), both16(&v[124..])), (1, 1));
        assert_eq!(both16(&v[128..]), 2048);
        assert_eq!(&v[847..864], b"0000000000000000\0");
    }
    let joliet = &image[17 * SECTOR..];
    assert_eq!(&joliet[88..91], b"%/E");
    assert_eq!(&joliet[40..50], b"\0P\0Y\0R\0O\0 ");
    assert_eq!(&image[16 * SECTOR + 40..16 * SECTOR + 46], b"PYRO  ");
    assert_eq!(image.len() % (16 * SECTOR), 0);
}

#[test]
fn every_name_length_fits_the_records() {
    let d = Dir::new("lengths");
    for n in 1..=250 {
        d.file(&"f".repeat(n), format!("{n}").as_bytes());
    }
    let image = build(&d.0, &Options::default());
    let rock = walk(&image, Tree::RockRidge);
    for n in 1..=250 {
        let name = format!("/{}", "f".repeat(n));
        assert_eq!(rock[&name], Entry::File(format!("{n}").into_bytes()));
    }
}

#[test]
fn default_creation_time_is_now() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!((Options::default().created - now).abs() < 60);
}

#[test]
fn reading_in_pieces_fills_every_byte() {
    let d = Dir::new("pieces");
    d.file("a", b"abc");
    d.file("b", &vec![9; 3 * SECTOR]);
    let options = Options {
        created: 0,
        ..Options::default()
    };
    let whole = build(&d.0, &options);
    let mut builder = IsoBuilder::new();
    builder.add(&d.0, "/").unwrap();
    let mut image = builder.build(&options).unwrap();
    assert_eq!(image.read(&mut []).unwrap(), 0);
    let mut pieces = Vec::new();
    loop {
        let mut buf = [0xaa; 1000];
        let n = image.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        pieces.extend_from_slice(&buf[..n]);
    }
    assert_eq!(pieces, whole);
}

#[test]
fn many_directories_fill_the_path_table_in_order() {
    let d = Dir::new("manydirs");
    for i in 0..120 {
        d.file(&format!("directory_number_{i:03}/x"), b"");
    }
    let image = build(&d.0, &Options::default());
    for big_endian in [false, true] {
        let table = path_table(&image, big_endian);
        assert_eq!(table.len(), 121);
        assert_eq!(table[120], (1, "DIRECTORY_NUMBER_119".to_string()));
    }
    assert_eq!(walk(&image, Tree::Joliet).len(), 240);
}

#[test]
fn path_tables_point_at_the_directories() {
    let d = Dir::new("pointers");
    d.file("abc/x", b"");
    // A name this long does not fit its record.
    d.file(&"n".repeat(250), b"");
    let options = Options {
        volume_id: "SIXTEEN_LETTERS_".into(),
        ..Options::default()
    };
    let image = build(&d.0, &options);
    let pvd = &image[16 * SECTOR..];
    let table = le32(&pvd[140..]) * SECTOR;
    let size = le32(&pvd[132..]);
    let root = &image[table..table + 10];
    let child = &image[table + 10..table + size];
    assert_eq!(le32(&root[2..]), le32(&pvd[158..]));
    // Extended attribute length and the pad after an odd name are zero.
    assert_eq!((root[1], root[9], child[1], child[11]), (0, 0, 0, 0));
    let records = root_records(&image);
    assert_eq!(le32(&child[2..]), le32(&records[2][2..]));
    // Unused bytes of directory and continuation sectors are zero.
    let start = le32(&pvd[158..]) * SECTOR;
    let used: usize = records.iter().map(Vec::len).sum();
    assert!(image[start + used..start + SECTOR].iter().all(|&b| b == 0));
    let long = &records[3];
    let at = long.windows(2).position(|w| w == b"CE").unwrap();
    let ce = &long[at + 4..];
    let area = le32(ce) * SECTOR;
    let end = le32(&ce[8..]) + le32(&ce[16..]);
    assert!(image[area + end..area + SECTOR].iter().all(|&b| b == 0));
}

/// A disc with a session of `first`, then `second` written over what it keeps.
fn two_sessions(first: &Path, second: &Path, options: &Options) -> (Vec<u8>, usize) {
    two_sessions_with(first, second, options, options)
}

fn two_sessions_with(
    first: &Path,
    second: &Path,
    before: &Options,
    options: &Options,
) -> (Vec<u8>, usize) {
    let mut disc = build(first, before);
    let start = disc.len() / SECTOR + 100;
    disc.resize(start * SECTOR, 0);
    let mut builder = IsoBuilder::new();
    builder.add(second, "/").unwrap();
    builder
        .keep_session(&mut std::io::Cursor::new(&disc), 0)
        .unwrap();
    let options = Options {
        start: start as u32,
        ..options.clone()
    };
    disc.extend(bytes(builder.build(&options).unwrap()));
    (disc, start)
}

#[test]
fn a_new_session_keeps_the_earlier_files() {
    let d = Dir::new("sessions");
    let long = "n".repeat(200);
    d.file("first/old.txt", b"old");
    d.file("first/replaced", b"before");
    d.file("first/empty", b"");
    d.file("first/dir/inside", &[7; 5000]);
    d.file(&format!("first/dir/{long}"), b"long name");
    d.file("first/dir/Ünïcode – файл", b"unicode");
    symlink("../old.txt", d.0.join("first/dir/link")).unwrap();
    symlink("/etc/hostname", d.0.join("first/absolute")).unwrap();
    d.file("second/replaced", b"after");
    d.file("second/dir/added", b"added");
    d.file("second/fresh", b"fresh");
    let options = Options {
        volume_id: "KEEP".into(),
        ..Options::default()
    };
    let (disc, start) = two_sessions(&d.0.join("first"), &d.0.join("second"), &options);

    let file = |b: &[u8]| Entry::File(b.to_vec());
    let long_name = format!("/dir/{long}");
    let expected: BTreeMap<String, Entry> = [
        ("/old.txt", file(b"old")),
        ("/replaced", file(b"after")),
        ("/empty", file(b"")),
        ("/fresh", file(b"fresh")),
        ("/dir", Entry::Dir),
        ("/dir/inside", file(&[7; 5000])),
        (long_name.as_str(), file(b"long name")),
        ("/dir/Ünïcode – файл", file(b"unicode")),
        ("/dir/added", file(b"added")),
        ("/dir/link", Entry::Link("../old.txt".into())),
        ("/absolute", Entry::Link("/etc/hostname".into())),
    ]
    .map(|(k, v)| (k.to_string(), v))
    .into();
    assert_eq!(walk_from(&disc, Tree::RockRidge, start), expected);
    // Old data is pointed at, not written again.
    assert!(disc.len() / SECTOR - start < 200);
    let joliet = walk_from(&disc, Tree::Joliet, start);
    assert_eq!(joliet["/old.txt;1"], file(b"old"));

    // The same through UDF, whether or not the first session had it: then
    // its files are below the place a partition usually starts.
    use libpyro::udf::Revision::{V102, V250};
    let cases = [Some(V102), None]
        .into_iter()
        .flat_map(|f| [(f, V102), (f, V250)]);
    for (first_udf, revision) in cases {
        let first = Options {
            udf: first_udf,
            ..options.clone()
        };
        let second = Options {
            udf: Some(revision),
            ..options.clone()
        };
        let (disc, start) =
            two_sessions_with(&d.0.join("first"), &d.0.join("second"), &first, &second);
        assert_eq!(
            through_udf(&d, &disc, start),
            expected,
            "{first_udf:?} {revision:?}"
        );
        assert!(disc.len() / SECTOR - start < 400);
    }
}

/// What the UDF volume of the session at `start` holds.
fn through_udf(d: &Dir, disc: &[u8], start: usize) -> BTreeMap<String, Entry> {
    let udf = libpyro::udf::Volume::open(std::io::Cursor::new(disc), start as u32);
    assert!(udf.is_ok(), "{:?}", udf.err());
    let target = d.0.join("extracted");
    let _ = std::fs::remove_dir_all(&target);
    libpyro::image::Contents::open(std::io::Cursor::new(disc), start as u32)
        .unwrap()
        .extract(&target, &Default::default(), &mut |_, _| {})
        .unwrap();
    let mut out = BTreeMap::new();
    let mut pending = vec![target.clone()];
    while let Some(directory) = pending.pop() {
        for found in std::fs::read_dir(directory).unwrap() {
            let path = found.unwrap().path();
            let name = format!("/{}", path.strip_prefix(&target).unwrap().display());
            let kind = std::fs::symlink_metadata(&path).unwrap().file_type();
            let entry = if kind.is_symlink() {
                Entry::Link(std::fs::read_link(&path).unwrap().display().to_string())
            } else if kind.is_dir() {
                pending.push(path);
                Entry::Dir
            } else {
                Entry::File(std::fs::read(path).unwrap())
            };
            out.insert(name, entry);
        }
    }
    out
}

#[test]
fn sessions_without_rock_ridge_are_kept_by_their_best_names() {
    for (joliet, name) in [(true, "/Mixed Case.text"), (false, "/MIXED_CASE.TEX")] {
        let d = Dir::new("plain-sessions");
        d.file("first/Mixed Case.text", b"x");
        d.file("second/new", b"y");
        let options = Options {
            joliet,
            rock_ridge: false,
            ..Options::default()
        };
        let (disc, start) = two_sessions(&d.0.join("first"), &d.0.join("second"), &options);
        // Read back as the next import would.
        let mut builder = IsoBuilder::new();
        builder
            .keep_session(&mut std::io::Cursor::new(&disc), start as u32)
            .unwrap();
        let next = Options::default();
        let image = bytes(builder.build(&Options { start: 0, ..next }).unwrap());
        let root = le32(&image[16 * SECTOR + 158..]);
        let listed = String::from_utf8_lossy(&image[root * SECTOR..][..SECTOR]).into_owned();
        assert!(
            listed.contains(name.trim_start_matches('/')),
            "{joliet}: {listed}"
        );
    }
}

#[test]
fn what_cannot_be_kept_is_refused() {
    let nothing = std::io::Cursor::new(vec![0; 40 * SECTOR]);
    let mut builder = IsoBuilder::new();
    let error = builder.keep_session(&mut { nothing }, 0).unwrap_err();
    assert!(error.to_string().contains("no ISO 9660"), "{error}");
}

/// The boot catalog: (platform, bootable, sectors to load, first sector).
fn boot_entries(image: &[u8]) -> Vec<(u8, u8, usize, usize)> {
    let record = &image[17 * SECTOR..][..SECTOR];
    assert_eq!(&record[..7], b"\x00CD001\x01");
    assert_eq!(&record[7..30], b"EL TORITO SPECIFICATION");
    let catalog = &image[le32(&record[71..]) * SECTOR..][..SECTOR];
    let sum = catalog[..32].chunks(2).fold(0u16, |s, w| {
        s.wrapping_add(u16::from_le_bytes([w[0], w[1]]))
    });
    assert_eq!(
        (catalog[0], sum, &catalog[30..32]),
        (1, 0, &[0x55, 0xaa][..])
    );
    let entry = |platform: u8, e: &[u8]| {
        let count = usize::from(u16::from_le_bytes([e[6], e[7]]));
        (platform, e[0], count, le32(&e[8..]))
    };
    let mut out = vec![entry(catalog[1], &catalog[32..64])];
    let mut at = 64;
    while catalog[at] & 0xfe == 0x90 {
        out.push(entry(catalog[at + 1], &catalog[at + 32..at + 64]));
        at += 64;
    }
    out
}

fn bootable(bios: Option<&str>, efi: Option<&str>, info_table: bool) -> Options {
    Options {
        boot: Boot {
            bios: bios.map(Into::into),
            efi: efi.map(Into::into),
            info_table,
            mbr: None,
        },
        ..Options::default()
    }
}

#[test]
fn a_bootable_image_names_its_boot_files() {
    let d = Dir::new("boot");
    let loader: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
    d.file("isolinux/loader.bin", &loader);
    d.file("efi.img", &[3; 3000]);
    let both = bootable(Some("isolinux/loader.bin"), Some("/efi.img"), false);
    let image = build(&d.0, &both);
    let entries = boot_entries(&image);
    let [(0, 0x88, 10, bios), (0xef, 0x88, 6, efi)] = entries[..] else {
        panic!("{entries:?}");
    };
    assert_eq!(image[bios * SECTOR..][..5000], loader);
    assert_eq!(image[efi * SECTOR..][..3000], [3; 3000]);
    // The other trees still follow the boot record.
    assert_eq!(walk(&image, Tree::Joliet).len(), 3);
    assert_eq!(walk(&image, Tree::RockRidge).len(), 3);

    let only_efi = build(&d.0, &bootable(None, Some("efi.img"), false));
    assert!(matches!(boot_entries(&only_efi)[..], [(0xef, 0x88, 6, _)]));
}

#[test]
fn the_boot_info_table_says_where_the_loader_is() {
    let d = Dir::new("boot-table");
    let loader: Vec<u8> = (0..70_000u32).map(|i| (i * 7) as u8).collect();
    d.file("loader.bin", &loader);
    let options = bootable(Some("loader.bin"), None, true);
    let mut builder = IsoBuilder::new();
    builder.add(&d.0, "/").unwrap();
    let mut stream = builder.build(&options).unwrap();
    // Read in small pieces, so that the table spans several reads.
    let mut image = Vec::new();
    let mut piece = [0; 7];
    loop {
        let n = stream.read(&mut piece).unwrap();
        if n == 0 {
            break;
        }
        image.extend_from_slice(&piece[..n]);
    }
    let [(0, 0x88, 4, at)] = boot_entries(&image)[..] else {
        panic!("one entry");
    };
    let written = &image[at * SECTOR..][..loader.len()];
    let sum = loader[64..].chunks(4).fold(0u32, |s, w| {
        let mut word = [0; 4];
        word[..w.len()].copy_from_slice(w);
        s.wrapping_add(u32::from_le_bytes(word))
    });
    assert_eq!(written[..8], loader[..8]);
    assert_eq!(le32(&written[8..]), 16);
    assert_eq!(le32(&written[12..]), at);
    assert_eq!(le32(&written[16..]), loader.len());
    assert_eq!(le32(&written[20..]), sum as usize);
    assert_eq!(written[24..64], [0; 40]);
    assert_eq!(written[64..], loader[64..]);
}

#[test]
fn a_boot_file_has_to_be_usable() {
    let d = Dir::new("boot-refused");
    d.file("short", b"tiny");
    d.file("empty", b"");
    let refused = |options: Options| {
        let mut builder = IsoBuilder::new();
        builder.add(&d.0, "/").unwrap();
        builder.build(&options).err().unwrap().to_string()
    };
    assert!(refused(bootable(Some("missing"), None, false)).contains("missing"));
    assert!(refused(bootable(None, Some("empty"), false)).contains("empty"));
    assert!(refused(bootable(Some("short"), None, true)).contains("short"));
}

/// Options for an image that a USB stick also boots, with `code` as the MBR.
fn hybrid(code: std::path::PathBuf, style: MbrStyle, efi: Option<&str>) -> Options {
    let mut options = bootable(Some("loader.bin"), efi, false);
    options.boot.mbr = Some(Mbr { code, style });
    options
}

#[test]
fn a_hybrid_image_has_a_partition_table_for_usb_sticks() {
    let d = Dir::new("hybrid");
    d.file("in/loader.bin", &[1; 5000]);
    d.file("in/efi.img", &[3; 3000]);
    d.file("mbr.bin", &[0x90; 512]);
    let data = d.0.join("in");
    for (style, extra) in [(MbrStyle::Isolinux, 0), (MbrStyle::Grub, 4)] {
        let image = build(&data, &hybrid(d.0.join("mbr.bin"), style, Some("efi.img")));
        let entries = boot_entries(&image);
        let (bios, efi) = (entries[0].3, entries[1].3);
        assert_eq!(image[..432], [0x90; 432]);
        let address = u64::from_le_bytes(image[432..440].try_into().unwrap());
        assert_eq!(address, bios as u64 * 4 + extra);
        assert_eq!(image[510..512], [0x55, 0xaa]);
        // Bootable, its type, first sector and sectors of 512 bytes.
        let partition = |n: usize| {
            let e = &image[446 + 16 * n..][..16];
            (e[0], e[4], le32(&e[8..]), le32(&e[12..]))
        };
        assert_eq!(partition(0), (0x80, 0x17, 0, image.len() / 512));
        assert_eq!(partition(1), (0, 0xef, efi * 4, 6));
        assert_eq!(partition(2), (0, 0, 0, 0));
    }
    let image = build(&data, &hybrid(d.0.join("mbr.bin"), MbrStyle::Grub, None));
    assert_eq!(image[446 + 16..510], [0; 48]);
}

#[test]
fn a_hybrid_image_needs_a_bios_file_code_and_the_start_of_the_disc() {
    let d = Dir::new("hybrid-refused");
    d.file("in/loader.bin", &[1; 5000]);
    d.file("mbr.bin", &[0x90; 432]);
    d.file("short.bin", &[0x90; 100]);
    let refused = |options: Options| {
        let mut builder = IsoBuilder::new();
        builder.add(&d.0.join("in"), "/").unwrap();
        builder.build(&options).err().unwrap().to_string()
    };
    let good = hybrid(d.0.join("mbr.bin"), MbrStyle::Isolinux, None);
    let mut no_bios = good.clone();
    no_bios.boot.bios = None;
    assert!(refused(no_bios).contains("BIOS"));
    let later = Options {
        start: 1000,
        ..good.clone()
    };
    assert!(refused(later).contains("start of the disc"));
    let short = hybrid(d.0.join("short.bin"), MbrStyle::Isolinux, None);
    assert!(refused(short).contains("432"));
    let missing = hybrid(d.0.join("missing.bin"), MbrStyle::Isolinux, None);
    assert!(refused(missing).contains("missing.bin"));
}

/// An IFO of one sector, in a set of `end` + 1, with its titles, or for the
/// manager its empty table of titles, at `titles`.
fn ifo(end: u32, titles: u32, sectors: usize) -> Vec<u8> {
    let mut d = vec![0; sectors * SECTOR];
    d[0x0c..0x10].copy_from_slice(&end.to_be_bytes());
    d[0xc4..0xc8].copy_from_slice(&titles.to_be_bytes());
    d
}

#[test]
fn a_dvd_video_has_its_files_where_the_ifos_say() {
    let d = Dir::new("dvd-video");
    // A manager of 8 sectors, then a title set of 30.
    let manager = ifo(7, 1, 2);
    d.file("disc/VIDEO_TS/VIDEO_TS.IFO", &manager);
    d.file("disc/VIDEO_TS/VIDEO_TS.BUP", &manager);
    let title = ifo(29, 4, 1);
    d.file("disc/VIDEO_TS/VTS_01_0.IFO", &title);
    d.file("disc/VIDEO_TS/VTS_01_0.BUP", &title);
    d.file("disc/VIDEO_TS/VTS_01_1.VOB", &[3; 20 * SECTOR]);
    d.file("disc/extra.txt", b"extra");
    let options = Options {
        udf: Some(libpyro::udf::Revision::V102),
        video: Some(libpyro::image::Video::Dvd),
        ..Options::default()
    };
    let image = build(&d.0.join("disc"), &options);
    let at = |data: &[u8]| -> Vec<usize> {
        let sectors = image.chunks(SECTOR).enumerate();
        sectors
            .filter(|s| s.1.starts_with(data))
            .map(|s| s.0)
            .collect()
    };
    let first = at(&manager[..SECTOR])[0];
    assert_eq!(at(&manager[..SECTOR]), [first, first + 6]);
    assert_eq!(at(&title[..SECTOR]), [first + 8, first + 37]);
    assert_eq!(at(&[3; SECTOR])[0], first + 12);
    assert!(at(b"extra")[0] >= first + 38);
    let mut contents = libpyro::image::Contents::open(std::io::Cursor::new(image), 0).unwrap();
    let unread = contents.check(&Default::default(), &mut |_, _| {}).unwrap();
    assert!(unread.is_empty());
    assert_eq!(contents.entries().len(), 7);

    for (options, part) in [
        (
            Options {
                udf: None,
                ..options.clone()
            },
            "UDF",
        ),
        (options.clone(), "VIDEO_TS.IFO is missing"),
    ] {
        let mut builder = IsoBuilder::new();
        let source = if part == "UDF" {
            "disc"
        } else {
            "disc/VIDEO_TS"
        };
        builder.add(&d.0.join(source), "/").unwrap();
        let error = builder.build(&options).err().unwrap().to_string();
        assert!(error.contains(part), "{error}");
    }
}

/// How many levels deep each directory of the primary path table is.
fn levels(image: &[u8]) -> Vec<usize> {
    let mut levels: Vec<usize> = Vec::new();
    for (parent, _) in path_table(image, false) {
        let above = levels.get(usize::from(parent) - 1).copied();
        levels.push(above.map_or(1, |l| l + 1));
    }
    levels
}

#[test]
fn directories_past_eight_levels_are_moved_for_iso_9660() {
    let d = Dir::new("deep");
    // Two chains, so that two directories of the same name are moved.
    d.file(
        "1/2/3/4/5/6/7/nine/10/11/12/13/14/15/16/17/18/file",
        b"deep",
    );
    d.file("a/b/c/d/e/f/g/nine/file", b"other");
    d.file("a/b/c/d/e/f/g/h", b"level eight");
    symlink("file", d.0.join("a/b/c/d/e/f/g/nine/link")).unwrap();
    let image = build(&d.0, &Options::default());

    assert_eq!(levels(&image).into_iter().max(), Some(8));
    // The directory moved into has a link for each of the three: the long
    // chain is moved twice.
    let holder = root_records(&image)
        .into_iter()
        .map(|r| {
            let mut entries = Vec::new();
            let id = usize::from(r[32]);
            system_use(
                &image,
                &r[33 + id + usize::from(id % 2 == 0)..],
                &mut entries,
            );
            entries
        })
        .find(|e| e.iter().any(|e| e.0 == b"NM" && e.1[1..] == *b"rr_moved"))
        .unwrap();
    let px = holder.iter().find(|e| e.0 == b"PX").unwrap();
    assert_eq!(le32(&px.1[8..]), 2 + 3);
    // Joliet has no such limit: the tree as it is, but for symbolic links.
    let mut logical: BTreeMap<String, Entry> = walk(&image, Tree::Joliet)
        .into_iter()
        .map(|(path, entry)| (path.trim_end_matches(";1").to_string(), entry))
        .collect();
    assert!(!logical.contains_key("/rr_moved"));
    let link = "/a/b/c/d/e/f/g/nine/link".to_string();
    assert!(logical.insert(link, Entry::Link("file".into())).is_some());
    let mut rock = walk(&image, Tree::RockRidge);
    assert_eq!(rock.remove("/rr_moved"), Some(Entry::Dir));
    assert_eq!(rock, logical);

    let listed: Vec<String> = Contents::open(std::io::Cursor::new(image), 0)
        .unwrap()
        .entries()
        .iter()
        .map(|item| format!("/{}", item.path.display()))
        .collect();
    assert_eq!(listed, logical.keys().cloned().collect::<Vec<_>>());
}

#[test]
fn paths_stay_within_the_255_characters_of_iso_9660() {
    let d = Dir::new("long");
    // Seven directories and a file, each name as long as ISO 9660 keeps.
    let chain: Vec<String> = (1..=7).map(|n| format!("{n}").repeat(31)).collect();
    d.file(
        &format!("{}/{}.data", chain.join("/"), "f".repeat(26)),
        b"long",
    );
    let image = build(&d.0, &Options::default());

    // Identifiers and the separators between them, which is what is limited.
    let longest = walk(&image, Tree::Iso).keys().map(|p| p.len() - 1).max();
    assert!(longest <= Some(255), "{longest:?}");
    let mut rock = walk(&image, Tree::RockRidge);
    assert_eq!(rock.remove("/rr_moved"), Some(Entry::Dir));
    assert!(rock.values().any(|e| *e == Entry::File(b"long".to_vec())));
    assert_eq!(rock.len(), 8);
}

#[test]
fn a_path_of_255_characters_stays_and_one_of_256_is_moved() {
    let moved = |name: &str, file: String| {
        let d = Dir::new(name);
        // Seven directories and their separators: 224 characters.
        let chain: Vec<String> = (1..=7).map(|n| format!("{n}").repeat(31)).collect();
        d.file(&format!("{}/{file}", chain.join("/")), b"x");
        let image = build(&d.0, &Options::default());
        walk(&image, Tree::RockRidge).contains_key("/rr_moved")
    };
    // With `;1`, identifiers of 31 and 32 characters.
    assert!(!moved("path-255", format!("{}.dat", "f".repeat(25))));
    assert!(moved("path-256", format!("{}.dat", "f".repeat(26))));
}

#[test]
fn what_is_already_called_rr_moved_is_left_alone() {
    // A directory of that name takes the moved ones; a file of that name
    // makes pyro choose another.
    for (name, own, used) in [
        ("dir", "rr_moved/mine", "/rr_moved"),
        ("file", "rr_moved", "/rr_moved_"),
    ] {
        let d = Dir::new(&format!("taken-{name}"));
        d.file("z/1/2/3/4/5/6/nine/file", b"deep");
        d.file(own, b"mine");
        let image = build(&d.0, &Options::default());

        assert_eq!(levels(&image).into_iter().max(), Some(8), "{name}");
        let rock = walk(&image, Tree::RockRidge);
        assert_eq!(rock.get(used), Some(&Entry::Dir), "{name}");
        assert_eq!(
            rock.get(&format!("/{own}")),
            Some(&Entry::File(b"mine".to_vec()))
        );
        let listed = Contents::open(std::io::Cursor::new(image), 0).unwrap();
        let has = |path: &str| listed.entries().iter().any(|i| i.path == Path::new(path));
        assert!(has(own) && has("z/1/2/3/4/5/6/nine/file"), "{name}");
        assert!(!has("rr_moved_"), "{name}");
    }
}

#[test]
fn the_boot_catalog_follows_the_long_names() {
    let d = Dir::new("catalog");
    d.file("loader.bin", &[1; 4096]);
    // Too long for a directory record: kept in a continuation area.
    let long = "n".repeat(250);
    d.file(&long, b"named");
    let image = build(&d.0, &bootable(Some("loader.bin"), None, false));

    let catalog = le32(&image[17 * SECTOR + 71..]) * SECTOR;
    assert_eq!(image[catalog], 1, "validation entry");
    assert_eq!(image[catalog + 30..catalog + 32], [0x55, 0xaa]);
    let rock = walk(&image, Tree::RockRidge);
    assert_eq!(rock[&format!("/{long}")], Entry::File(b"named".to_vec()));
}

#[test]
fn a_later_session_fills_the_boot_info_table() {
    let first = Dir::new("table-first");
    first.file("old", b"old");
    let second = Dir::new("table-second");
    second.file("loader.bin", &[0; 4096]);
    let options = bootable(Some("loader.bin"), None, true);
    let (disc, start) = two_sessions_with(&first.0, &second.0, &Options::default(), &options);

    // The catalog's first entry names the loader's sector.
    let catalog = le32(&disc[(start + 17) * SECTOR + 71..]) * SECTOR;
    let loader = le32(&disc[catalog + 40..]);
    let table = &disc[loader * SECTOR + 8..];
    assert_eq!(le32(table), start + 16, "primary descriptor");
    assert_eq!(le32(&table[4..]), loader, "the file itself");
    assert_eq!(le32(&table[8..]), 4096, "its length");
}
