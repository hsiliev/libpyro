//! Reads volumes made by genisoimage, an independent implementation. The tests
//! are skipped where it is not installed.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use std::process::Command;

use libpyro::image::{IsoBuilder, Options, Video};
use libpyro::udf::{Entry, Kind, Revision, Sectors, Volume};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let path = std::env::temp_dir().join(format!("pyro-udf-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("tree/sub/deeper")).unwrap();
        Dir(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn walk<S: Sectors>(
    volume: &mut Volume<S>,
    directory: &Entry,
    path: &str,
    out: &mut BTreeMap<String, Vec<u8>>,
) {
    for entry in volume.list(directory).unwrap() {
        let path = format!("{path}/{}", entry.name);
        if entry.kind == Kind::Directory {
            out.insert(format!("{path}/"), Vec::new());
            walk(volume, &entry, &path, out);
        } else {
            let mut data = Vec::new();
            volume.copy(&entry, &mut data).unwrap();
            assert_eq!(data.len() as u64, entry.size, "{path}");
            out.insert(path, data);
        }
    }
}

#[test]
fn reads_what_genisoimage_wrote() {
    let dir = Dir::new("read");
    let content = |n: usize| (0..n).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    let mut wanted = BTreeMap::new();
    for (name, size) in [
        ("/empty", 0),
        ("/one.txt", 1),
        ("/sub/exactly-a-sector", 2048),
        ("/sub/deeper/big.bin", 3_000_000),
        ("/sub/Ünïcode – файл.txt", 5000),
    ] {
        fs::write(dir.0.join(format!("tree{name}")), content(size)).unwrap();
        wanted.insert(name.to_string(), content(size));
    }
    // Enough names that the directory takes more than one sector.
    for n in 0..80 {
        let name = format!("/sub/a-file-with-a-rather-long-name-number-{n:03}");
        fs::write(dir.0.join(format!("tree{name}")), "x").unwrap();
        wanted.insert(name, b"x".to_vec());
    }
    wanted.insert("/sub/".into(), Vec::new());
    wanted.insert("/sub/deeper/".into(), Vec::new());

    let image = dir.0.join("out.iso");
    let made = Command::new("genisoimage")
        .args([
            "-quiet",
            "-udf",
            "-V",
            "FOREIGN",
            "-input-charset",
            "utf-8",
            "-o",
        ])
        .args([&image, &dir.0.join("tree")])
        .status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("skipped: genisoimage is not available");
        return;
    }

    let mut volume = Volume::open(File::open(&image).unwrap(), 0).unwrap();
    assert_eq!(volume.name(), "FOREIGN");
    let root = volume.root().unwrap();
    assert_eq!(root.kind, Kind::Directory);
    let mut found = BTreeMap::new();
    walk(&mut volume, &root, "", &mut found);
    assert_eq!(found, wanted);
}

#[test]
fn what_is_not_udf_is_refused() {
    let zeros = std::io::Cursor::new(vec![0; 600 * 2048]);
    let error = Volume::open(zeros, 0).err().unwrap().to_string();
    assert!(error.contains("no UDF volume"), "{error}");
    let short = std::io::Cursor::new(vec![0; 2048]);
    assert!(Volume::open(short, 0).is_err());
}

fn build(tree: &std::path::Path, options: &Options) -> Vec<u8> {
    let mut builder = IsoBuilder::new();
    builder.add(tree, "/").unwrap();
    let mut image = builder.build(options).unwrap();
    let mut bytes = Vec::new();
    image.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes.len(), image.sectors() as usize * 2048);
    bytes
}

/// Every sector from 16 on that carries a descriptor tag must be intact and
/// say where it is.
#[test]
fn reads_what_pyro_wrote() {
    let dir = Dir::new("write");
    let content = |n: usize| (0..n).map(|i| (i % 253) as u8).collect::<Vec<_>>();
    let mut wanted = BTreeMap::new();
    for (name, size) in [
        ("/empty", 0),
        ("/sub/exactly-a-sector", 2048),
        ("/sub/deeper/big.bin", 100_000),
        ("/sub/Ünïcode – файл.txt", 5000),
        ("/sub/naïve.txt", 3),
    ] {
        fs::write(dir.0.join(format!("tree{name}")), content(size)).unwrap();
        wanted.insert(name.to_string(), content(size));
    }
    for n in 0..80 {
        let name = format!("/sub/a-file-with-a-rather-long-name-number-{n:03}");
        fs::write(dir.0.join(format!("tree{name}")), "x").unwrap();
        wanted.insert(name, b"x".to_vec());
    }
    for (name, target) in [("/up", "../x/./y"), ("/absolute", "/etc/hostname")] {
        std::os::unix::fs::symlink(target, dir.0.join(format!("tree{name}"))).unwrap();
        wanted.insert(name.to_string(), target.as_bytes().to_vec());
    }
    wanted.insert("/sub/".into(), Vec::new());
    wanted.insert("/sub/deeper/".into(), Vec::new());

    let revisions = [Revision::V102, Revision::V250, Revision::V260];
    for (revision, start) in revisions.iter().flat_map(|&r| [(r, 0), (r, 5000)]) {
        let options = Options {
            udf: Some(revision),
            volume_id: "BRIDGE".into(),
            start,
            ..Options::default()
        };
        let bytes = build(&dir.0.join("tree"), &options);
        // The descriptors name disc addresses, so put the session where it
        // belongs.
        let mut disc = vec![0; start as usize * 2048];
        disc.extend(&bytes);
        let mut volume = Volume::open(std::io::Cursor::new(&disc), start).unwrap();
        assert_eq!(volume.name(), "BRIDGE");
        let root = volume.root().unwrap();
        let mut found = BTreeMap::new();
        walk(&mut volume, &root, "", &mut found);
        assert_eq!(found, wanted);
        // The ISO 9660 side is still there.
        assert_eq!(&bytes[16 * 2048..16 * 2048 + 6], b"\x01CD001");
        let recognition: Vec<&[u8]> = (19..22)
            .map(|s| &bytes[s * 2048 + 1..s * 2048 + 6])
            .collect();
        // UDF 2.00 brought the third edition of ECMA-167.
        let (nsr, tag_version) = match revision {
            Revision::V102 => (b"NSR02", 2),
            _ => (b"NSR03", 3),
        };
        assert_eq!(recognition, [b"BEA01", nsr, b"TEA01"]);
        assert_eq!(bytes[256 * 2048 + 2], tag_version, "{revision:?}");
        // The second anchor is in the last sector.
        let last = &bytes[bytes.len() - 2048..];
        assert_eq!(last[..2], [2, 0]);
        let mut at = [0; 4];
        at.copy_from_slice(&last[12..16]);
        assert_eq!(
            u32::from_le_bytes(at),
            start + (bytes.len() / 2048 - 1) as u32
        );
    }
}

/// 7-Zip reads metadata partitions on its own account.
#[test]
fn another_reader_reads_udf_2() {
    let dir = Dir::new("seven");
    let content = |n: usize| (0..n).map(|i| (i % 249) as u8).collect::<Vec<_>>();
    fs::write(dir.0.join("tree/sub/deeper/big.bin"), content(100_000)).unwrap();
    fs::write(dir.0.join("tree/one"), content(1)).unwrap();
    for n in 0..80 {
        let name = format!("tree/sub/a-file-with-a-rather-long-name-number-{n:03}");
        fs::write(dir.0.join(name), "x").unwrap();
    }
    for revision in [Revision::V250, Revision::V260] {
        let options = Options {
            udf: Some(revision),
            ..Options::default()
        };
        let image = dir.0.join("out.iso");
        fs::write(&image, build(&dir.0.join("tree"), &options)).unwrap();
        let out = dir.0.join(format!("out-{revision:?}"));
        let made = Command::new("7z")
            .args(["x", "-tudf", "-bso0", &format!("-o{}", out.display())])
            .arg(&image)
            .status();
        let Ok(made) = made else {
            eprintln!("skipped: 7z is not available");
            return;
        };
        assert!(made.success(), "{revision:?}");
        for name in ["one", "sub/deeper/big.bin"] {
            let found = fs::read(out.join(name)).unwrap();
            assert_eq!(found, fs::read(dir.0.join("tree").join(name)).unwrap());
        }
        assert_eq!(fs::read_dir(out.join("sub")).unwrap().count(), 81);
    }
}

#[test]
fn a_blu_ray_video_needs_its_folder_and_udf_2_50() {
    let dir = Dir::new("bluray");
    let folder = dir.0.join("tree/BDMV");
    fs::create_dir_all(&folder).unwrap();
    let build = |revision| {
        let mut builder = IsoBuilder::new();
        builder.add(&dir.0.join("tree"), "/").unwrap();
        let options = Options {
            udf: revision,
            video: Some(Video::BluRay),
            ..Options::default()
        };
        builder.build(&options).map(drop).map_err(|e| e.to_string())
    };
    let refused = |revision, why: &str| {
        let error = build(revision).unwrap_err();
        assert!(error.contains(why), "{error}");
    };
    refused(Some(Revision::V250), "BDMV/index.bdmv");
    fs::write(folder.join("index.bdmv"), "INDX0200").unwrap();
    refused(Some(Revision::V250), "BDMV/MovieObject.bdmv");
    fs::write(folder.join("MovieObject.bdmv"), "MOBJ0200").unwrap();
    assert_eq!(build(Some(Revision::V250)), Ok(()));
    refused(Some(Revision::V102), "UDF 2.50");
    refused(Some(Revision::V260), "UDF 2.50");
    refused(None, "UDF 2.50");
}
