//! `pyro`: disc burning on the command line.

mod app;
mod args;
mod read;
mod run;

use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use libpyro::config::Config;
use libpyro::drive::{self, Drive, DriveEntry};
use libpyro::sgio::SgDevice;
use libpyro::Result;

/// The drives of this computer.
struct Linux;

impl app::Host for Linux {
    type Transport = SgDevice;

    fn drives(&self) -> Result<Vec<DriveEntry>> {
        drive::list()
    }

    fn open(&self, path: &Path, config: &Config, exclusive: bool) -> Result<Drive<SgDevice>> {
        if exclusive {
            Drive::open_exclusive(path, config)
        } else {
            Drive::open(path, config)
        }
    }

    fn attended(&self) -> bool {
        std::io::stdin().is_terminal()
    }

    fn cancel_flag(&self) -> &'static AtomicBool {
        libpyro::interrupt::catch()
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let code = app::main(
        &args,
        &Linux,
        &mut std::io::stdin().lock(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    ExitCode::from(code)
}
