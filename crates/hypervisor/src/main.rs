//! Linux guests on a Mac: the app that runs a guest and shows its displays, and the command that
//! asks it.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use hypervisor_core::chain;

use store::Store;

mod agent;
mod command;
mod console;
mod control;
mod forward;
#[cfg(target_os = "macos")]
mod guest;
mod home;
#[cfg(target_os = "macos")]
mod session;
mod store;

/// Linux guests on this Mac.
///
/// A guest is a directory of ~/.hypervisor (or of `HYPERVISOR_HOME`) with a `config.toml` and a
/// `disk.raw`. Without a command, the app opens and shows the guest that ran last.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run a guest, without a window. Does nothing if it runs.
    Start { guest: String },
    /// Power a guest off and wait until it is. Does nothing if it is off.
    Stop { guest: String },
    /// Boot a running guest again, as its file now says.
    Restart { guest: String },
    /// Open a display of a guest in a new window. Starts the guest if it is off.
    Display { guest: String },
    /// Join the terminal to a running guest's serial console; Control-] leaves it.
    Console { guest: String },
    /// Print every guest, and whether it runs.
    List {
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run a guest in this process, without a window.
    #[command(hide = true)]
    Run { guest: String },
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("`{path}`")]
    File {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Config(#[from] hypervisor_core::config::Error),
    #[cfg(target_os = "macos")]
    #[error(transparent)]
    Machine(#[from] vz::Error),
    #[error("the home directory is unknown; set `HOME`")]
    Home,
    #[error("no guest; make a directory with a `config.toml` and a `disk.raw` in `{0}`")]
    NoGuest(PathBuf),
    #[error("guest `{0}` does not exist")]
    Undefined(String),
    #[error("guest `{0}` is off")]
    Off(String),
    #[error("`{0}` is in use by another machine or program")]
    InUse(PathBuf),
    /// The machine powered off before a system can have started on it.
    #[error("the guest powered off {after:.1} s after its start; does its disk boot by UEFI?")]
    Unbooted { after: f32 },
    #[error("guest `{name}`: {reason}")]
    Refused { name: String, reason: String },
    #[error("guest `{name}` did not start: {said}")]
    Unstarted { name: String, said: String },
    /// The machine failed while the guest ran.
    #[error("the guest's machine stopped: {0}")]
    Failed(String),
    #[error("the app was not opened")]
    Open(#[source] std::io::Error),
    #[error("`{0}` is not in Hypervisor.app, which runs the guests")]
    Unbundled(PathBuf),
    #[cfg(not(target_os = "macos"))]
    #[error("guests run on macOS")]
    Unsupported,
}

/// How [`report`] begins its line, by which `start` finds it in a guest's log.
const ERROR: &str = "error: ";

/// Prints `error` and what caused it on one line.
fn report(error: &Error) {
    eprintln!("{ERROR}{}", chain(error));
}

/// An I/O error with the path that it concerns.
fn file(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::File {
        path: path.to_owned(),
        source,
    }
}

#[cfg(not(target_os = "macos"))]
mod guest {
    pub fn run(_: &super::Store, _: Option<&str>) -> Result<(), super::Error> {
        Err(super::Error::Unsupported)
    }
}

fn main() -> ExitCode {
    let command = Cli::parse().command;
    let result = Store::open().and_then(|store| match command {
        None => guest::run(&store, None),
        Some(Command::Run { guest }) => guest::run(&store, Some(&guest)),
        Some(Command::Start { guest }) => command::start(&store.guest(&guest)?),
        Some(Command::Stop { guest }) => command::stop(&store.guest(&guest)?),
        Some(Command::Restart { guest }) => command::restart(&store.guest(&guest)?),
        Some(Command::Display { guest }) => command::display(&store.guest(&guest)?),
        Some(Command::Console { guest }) => console::console(&store.guest(&guest)?),
        Some(Command::List { json }) => command::list(&store, json),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(&error);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use hypervisor_core::config::Config;

    use super::*;

    #[test]
    fn the_command_line_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn an_error_prints_with_its_sources() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let error = file(Path::new("/guests/dev/config.toml"))(missing);
        assert_eq!(chain(&error), "`/guests/dev/config.toml`: entity not found");
        let error = Error::from(Config::parse("memory = \"16GB\"").unwrap_err());
        let line = chain(&error);
        assert!(line.starts_with("invalid configuration: "), "{line}");
        assert!(line.contains("invalid size `16GB`"), "{line}");
    }
}
