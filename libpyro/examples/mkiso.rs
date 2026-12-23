//! Writes an image of a directory to a file: `mkiso <directory> <image>`.

use std::fs::File;
use std::path::PathBuf;

use libpyro::image::{IsoBuilder, Options};

fn main() -> libpyro::Result<()> {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [source, target] = args.as_slice() else {
        return Err(libpyro::Error::Input(
            "usage: mkiso <directory> <image>".into(),
        ));
    };
    let mut builder = IsoBuilder::new();
    builder.add(source, "/")?;
    let mut image = builder.build(&Options::default())?;
    std::io::copy(&mut image, &mut File::create(target)?)?;
    Ok(())
}
