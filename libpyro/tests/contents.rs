//! Listing, extracting and checking what an image or disc holds.

use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io::{Cursor, Read};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

use libpyro::image::{Contents, Difference, IsoBuilder, Kind, Options, Step};
use libpyro::udf::Sectors;
use libpyro::{Error, SECTOR};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let path =
            std::env::temp_dir().join(format!("pyro-contents-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Dir(path)
    }

    fn file(&self, name: &str, content: &[u8]) {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every path below `root`, with a file's content or a link's target.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let content = if meta.is_symlink() {
                let target = std::fs::read_link(&path).unwrap();
                format!("-> {}", target.display()).into_bytes()
            } else if meta.is_dir() {
                pending.push(path.clone());
                Vec::new()
            } else {
                std::fs::read(&path).unwrap()
            };
            out.insert(name, content);
        }
    }
    out
}

fn source(test: &str) -> Dir {
    let d = Dir::new(test);
    d.file("empty", b"");
    d.file("small.txt", b"small");
    d.file("sub/Ünïcode – файл", &[7; 100_000]);
    symlink("../small.txt", d.0.join("sub/link")).unwrap();
    d
}

fn image(source: &Path, options: &Options) -> Vec<u8> {
    let mut builder = IsoBuilder::new();
    builder.add(source, "/").unwrap();
    let mut out = Vec::new();
    builder
        .build(options)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn each_kind() -> [(&'static str, Options); 2] {
    let udf = Options {
        udf: Some(libpyro::udf::Revision::V102),
        ..Options::default()
    };
    [("iso", Options::default()), ("udf", udf)]
}

#[test]
fn an_image_is_listed_and_extracted_as_it_was_made() {
    let source = source("listed");
    for (name, options) in each_kind() {
        let mut contents = Contents::open(Cursor::new(image(&source.0, &options)), 0).unwrap();
        let listed: Vec<(String, u64)> = contents
            .entries()
            .iter()
            .map(|e| (e.path.display().to_string(), e.size))
            .collect();
        let expected = [
            ("empty", 0),
            ("small.txt", 5),
            ("sub", 0),
            ("sub/link", 12),
            ("sub/Ünïcode – файл", 100_000),
        ];
        assert_eq!(listed, expected.map(|(p, n)| (p.to_string(), n)), "{name}");
        assert_eq!(
            contents.entries()[3].kind,
            Kind::Link(PathBuf::from("../small.txt")),
            "{name}"
        );
        let target = Dir::new(name);
        let into = target.0.join("out");
        contents
            .extract(&into, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
        assert_eq!(tree(&into), tree(&source.0), "{name}");
    }
}

#[test]
fn extracting_never_writes_over_anything() {
    let source = source("kept");
    let mut contents =
        Contents::open(Cursor::new(image(&source.0, &Options::default())), 0).unwrap();
    let target = Dir::new("occupied");
    target.file("kept", b"mine");
    let error = contents
        .extract(&target.0, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap_err();
    assert!(error.to_string().contains("not empty"), "{error}");
    assert_eq!(tree(&target.0).len(), 1);
}

/// An image with one sector that cannot be read.
struct Scratched(Cursor<Vec<u8>>, u32);

impl Sectors for Scratched {
    fn read(&mut self, sector: u32, buf: &mut [u8]) -> libpyro::Result<()> {
        if (sector..sector + (buf.len() / SECTOR) as u32).contains(&self.1) {
            return Err(Error::Media("scratched".into()));
        }
        Sectors::read(&mut self.0, sector, buf)
    }

    fn count(&mut self) -> libpyro::Result<u32> {
        Sectors::count(&mut self.0)
    }
}

#[test]
fn checking_names_the_files_that_cannot_be_read() {
    let source = source("checked");
    for (name, options) in each_kind() {
        let bytes = image(&source.0, &options);
        let at = bytes.windows(100).position(|w| w == [7; 100]).unwrap() / SECTOR;
        let cancel = AtomicBool::new(false);
        let mut sound = Contents::open(Cursor::new(bytes.clone()), 0).unwrap();
        let mut seen = (0, 0);
        let unread = sound.check(&cancel, &mut |done, total| seen = (done, total));
        assert_eq!(unread.unwrap(), Vec::<PathBuf>::new(), "{name}");
        assert_eq!(seen, (100_005, 100_005), "{name}");

        let disc = Scratched(Cursor::new(bytes), at as u32 + 10);
        let mut contents = Contents::open(disc, 0).unwrap();
        let unread = contents.check(&cancel, &mut |_, _| {}).unwrap();
        assert_eq!(unread, [PathBuf::from("sub/Ünïcode – файл")], "{name}");
        let target = Dir::new("damaged");
        let error = contents
            .extract(&target.0, &cancel, &mut |_, _| {})
            .unwrap_err();
        assert!(error.to_string().contains("scratched"), "{error}");
    }
}

#[test]
fn a_udf_volume_that_cannot_be_read_says_why() {
    let source = source("layout");
    let (_, options) = each_kind().into_iter().nth(1).unwrap();
    let mut bytes = image(&source.0, &options);
    // No ISO 9660 descriptor, and a UDF partition map of another kind, in the
    // logical volume descriptor with its tag sealed again.
    bytes[16 * SECTOR + 1] = 0;
    let at = (32..48)
        .map(|n| n * SECTOR)
        .find(|&at| bytes[at..at + 2] == [6, 0])
        .unwrap();
    (bytes[at + 440], bytes[at + 441]) = (2, 64);
    reseal(&mut bytes[at..at + SECTOR]);
    let error = Contents::open(Cursor::new(bytes), 0).err().unwrap();
    assert!(matches!(error, Error::Unsupported(_)), "{error}");
}

/// Recomputes the checksums of a UDF descriptor tag.
fn reseal(d: &mut [u8]) {
    let length = usize::from(u16::from_le_bytes([d[10], d[11]]));
    let crc = d[16..16 + length].iter().fold(0u16, |crc, &b| {
        (0..8).fold(crc ^ u16::from(b) << 8, |c, _| {
            (c << 1) ^ if c & 0x8000 != 0 { 0x1021 } else { 0 }
        })
    });
    d[8..10].copy_from_slice(&crc.to_le_bytes());
    let sum = (0..16)
        .filter(|&i| i != 4)
        .fold(0u8, |s, i| s.wrapping_add(d[i]));
    d[4] = sum;
}

#[test]
fn nothing_readable_is_an_error() {
    let blank = Cursor::new(vec![0; 600 * SECTOR]);
    let error = Contents::open(blank, 0).err().unwrap();
    assert!(error.to_string().contains("no"), "{error}");
}

#[test]
fn extracting_restores_permissions_and_times() {
    let source = Dir::new("modes-source");
    source.file("dir/tool", b"#!");
    source.file("dir/read-only", b"r");
    let then = UNIX_EPOCH + Duration::from_secs(1_234_567_890);
    let set = |name: &str, mode: u32| {
        let path = source.0.join(name);
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(then)
            .unwrap();
        std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    };
    set("dir/tool", 0o4751);
    set("dir/read-only", 0o444);
    set("dir", 0o555);
    for (name, options) in each_kind() {
        let mut contents = Contents::open(Cursor::new(image(&source.0, &options)), 0).unwrap();
        let target = Dir::new(&format!("modes-{name}"));
        contents
            .extract(&target.0, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
        // The owner can always change what was extracted, and nothing gets
        // another's identity from a disc.
        for (path, mode) in [
            ("dir/tool", 0o751),
            ("dir/read-only", 0o644),
            ("dir", 0o755),
        ] {
            let meta = std::fs::metadata(target.0.join(path)).unwrap();
            assert_eq!(meta.permissions().mode() & 0o7777, mode, "{name} {path}");
            assert_eq!(meta.modified().unwrap(), then, "{name} {path}");
        }
    }
    std::fs::set_permissions(source.0.join("dir"), Permissions::from_mode(0o755)).unwrap();
}

/// What comparing `disc` with `directory` finds, as text.
fn differences<S: Sectors>(disc: S, directory: &Path) -> Vec<(String, Difference)> {
    let mut contents = Contents::open(disc, 0).unwrap();
    let cancel = AtomicBool::new(false);
    let found = contents
        .compare(directory, &cancel, &mut |_, _| {})
        .unwrap();
    let text = |p: PathBuf| p.display().to_string();
    found.into_iter().map(|(p, d)| (text(p), d)).collect()
}

#[test]
fn a_disc_is_compared_with_the_directory_it_was_made_from() {
    let source = source("compared");
    for (name, options) in each_kind() {
        let bytes = image(&source.0, &options);
        let found = differences(Cursor::new(bytes.clone()), &source.0);
        assert_eq!(found, [], "{name}");

        let changed = self::source("changed");
        // Same length, other content; another length; another link target; a
        // file where the disc has a directory; one more and one less.
        changed.file("small.txt", b"smalL");
        changed.file("empty", b"not");
        std::fs::remove_file(changed.0.join("sub/link")).unwrap();
        symlink("elsewhere", changed.0.join("sub/link")).unwrap();
        std::fs::remove_file(changed.0.join("sub/Ünïcode – файл")).unwrap();
        changed.file("new/file", b"");
        let expected = [
            ("empty", Difference::Differs),
            ("new", Difference::Missing),
            ("new/file", Difference::Missing),
            ("small.txt", Difference::Differs),
            ("sub/link", Difference::Differs),
            ("sub/Ünïcode – файл", Difference::Extra),
        ];
        let found = differences(Cursor::new(bytes.clone()), &changed.0);
        assert_eq!(found, expected.map(|(p, d)| (p.to_string(), d)), "{name}");

        let at = bytes.chunks(SECTOR).position(|s| s[..8] == [7; 8]).unwrap();
        let disc = Scratched(Cursor::new(bytes), at as u32);
        let found = differences(disc, &source.0);
        let unread = ("sub/Ünïcode – файл".to_string(), Difference::Unreadable);
        assert_eq!(found, [unread], "{name}");
    }
    let mut contents =
        Contents::open(Cursor::new(image(&source.0, &Options::default())), 0).unwrap();
    for (directory, cancel, part) in [
        ("missing", false, "missing"),
        ("small.txt", false, "small.txt"),
        ("", true, "cancelled"),
    ] {
        let error = contents
            .compare(
                &source.0.join(directory),
                &AtomicBool::new(cancel),
                &mut |_, _| {},
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains(part), "{directory}: {error}");
    }
}

#[test]
fn a_udf_tree_is_read_down_to_64_levels() {
    let udf = &each_kind()[1].1;
    // `levels` directories inside one another, the last holding a file.
    let opened = |levels: usize| {
        let source = Dir::new(&format!("deep-{levels}"));
        source.file(&format!("{}f", "d/".repeat(levels)), b"x");
        Contents::open(Cursor::new(image(&source.0, udf)), 0).map(|c| c.entries().len())
    };
    assert_eq!(opened(63).unwrap(), 64);
    assert!(opened(64).is_err());
}

#[test]
fn progress_counts_a_file_that_was_not_read() {
    let source = source("progress");
    let bytes = image(&source.0, &Options::default());
    let changed = self::source("progress-changed");
    // Another length, so the disc's content is not looked at.
    changed.file("sub/Ünïcode – файл", b"short");
    let mut contents = Contents::open(Cursor::new(bytes), 0).unwrap();
    let mut seen = (0, 0);
    contents
        .compare(&changed.0, &AtomicBool::new(false), &mut |done, total| {
            seen = (done, total)
        })
        .unwrap();
    assert_eq!(seen.0, seen.1);
}

#[test]
fn a_disc_is_compared_with_the_tree_it_was_burned_from() {
    let source = source("tree-compared");
    let tree = |extra: &str| {
        let mut builder = IsoBuilder::new();
        builder
            .add(&source.0.join("small.txt"), "/a/renamed")
            .unwrap();
        builder.add(&source.0.join("empty"), extra).unwrap();
        builder
    };
    let mut image = Vec::new();
    tree("/empty")
        .build(&Options::default())
        .unwrap()
        .read_to_end(&mut image)
        .unwrap();
    let mut contents = Contents::open(Cursor::new(image), 0).unwrap();
    let mut told = Vec::new();
    let mut compare = |builder: &IsoBuilder| {
        told.clear();
        let found = contents
            .compare_tree(
                builder,
                &AtomicBool::new(false),
                &mut |_, _| {},
                &mut |step| {
                    told.push(match step {
                        Step::Reading(path) => (path.to_path_buf(), None),
                        Step::Found(path, difference) => (path.to_path_buf(), Some(difference)),
                    })
                },
            )
            .unwrap();
        (found, told.clone())
    };
    let (same, steps) = compare(&tree("/empty"));
    // Each file as it is taken up; a directory is not one.
    assert_eq!(steps, [("a/renamed".into(), None), ("empty".into(), None)]);
    assert_eq!(
        (same.differences, same.matching, same.files),
        (vec![], 2, 2)
    );
    let (other, steps) = compare(&tree("/elsewhere"));
    assert_eq!(
        steps,
        [
            ("a/renamed".into(), None),
            ("empty".into(), Some(Difference::Extra)),
            ("elsewhere".into(), Some(Difference::Missing)),
        ]
    );
    assert_eq!(
        other.differences,
        [
            (PathBuf::from("elsewhere"), Difference::Missing),
            (PathBuf::from("empty"), Difference::Extra),
        ]
    );
    assert_eq!((other.matching, other.files), (1, 2));
}

#[test]
fn where_each_file_lies_is_told() {
    for (name, options) in each_kind() {
        let source = source(&format!("placed-{name}"));
        let mut builder = IsoBuilder::new();
        builder.add(&source.0, "/").unwrap();
        let mut built = builder.build(&options).unwrap();
        let mut told = built.placed().to_vec();
        let mut bytes = Vec::new();
        built.read_to_end(&mut bytes).unwrap();
        // The empty file and the link have no sectors.
        assert_eq!(told.len(), 2, "{name}");
        for file in &told {
            let data = std::fs::read(source.0.join(&file.path)).unwrap();
            let from = file.sector as usize * SECTOR;
            assert_eq!(&bytes[from..][..data.len()], data, "{name}");
            assert_eq!(file.sectors as usize, data.len().div_ceil(SECTOR), "{name}");
        }
        // The same is found by reading the image.
        let mut read = Contents::open(Cursor::new(bytes), 0)
            .unwrap()
            .placed()
            .unwrap();
        told.sort_by_key(|file| file.sector);
        read.sort_by_key(|file| file.sector);
        assert_eq!(read, told, "{name}");
    }
}
