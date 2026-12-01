//! `hypervisor`: runs one Linux guest from one configuration file.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

mod console;
mod control;
mod forward;
mod home;
#[cfg(target_os = "macos")]
mod run;

#[derive(Parser)]
#[command(version, about)]
enum Command {
    /// Run the guest until it stops or the process is told to; re-reads the file when it changes.
    Run { configuration: PathBuf },
    /// Print what a candidate file changes against the running guest: live, at restart or refused.
    Plan { configuration: PathBuf },
    /// Attach to the guest's serial console; Control-] detaches.
    Console { configuration: PathBuf },
}

fn main() -> ExitCode {
    let _ = Command::parse();
    todo!()
}
