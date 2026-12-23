//! Lists the drives and what is in them. Sends only commands that read.

use libpyro::config::Config;
use libpyro::drive::{self, Drive};

fn main() -> libpyro::Result<()> {
    for entry in drive::list()? {
        println!(
            "{}: {} {} {}",
            entry.path.display(),
            entry.vendor,
            entry.model,
            entry.firmware
        );
        match Drive::open(&entry.path, &Config::default()).and_then(|mut d| d.disc()) {
            Ok(disc) => println!(
                "  {}: {:?}, {} sectors free{}",
                disc.profile,
                disc.status,
                disc.free_sectors,
                if disc.formatted { "" } else { ", unformatted" }
            ),
            Err(e) => println!("  {e}"),
        }
    }
    Ok(())
}
