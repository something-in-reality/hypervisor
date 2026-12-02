//! `hypervisor`: runs one Linux guest from one configuration file.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use hypervisor_core::config::Config;
use hypervisor_core::plan::Plan;

mod agent;
#[cfg(target_os = "macos")]
mod clipboard;
mod connect;
mod console;
mod control;
mod forward;
mod home;
mod reconcile;
#[cfg(target_os = "macos")]
mod run;
mod saved;
mod stop;

#[derive(Parser)]
#[command(version, about)]
enum Command {
    /// Run the guest until it stops or the process is told to; re-reads the file when it changes.
    Run { configuration: PathBuf },
    /// Print what a candidate file changes against the running guest: live, at restart or refused.
    Plan { configuration: PathBuf },
    /// Attach to the guest's serial console; Control-] detaches.
    Console { configuration: PathBuf },
    /// Join standard input and output to a vsock port in the guest: `ssh -o
    /// ProxyCommand='hypervisor connect <file>' <user>@<name>`.
    Connect {
        configuration: PathBuf,
        /// The vsock port in the guest; sshd listens on 22.
        #[arg(default_value_t = 22)]
        port: u32,
    },
}

/// Why a command failed. `main` prints the error and its sources on one line (`chain`), so no
/// message repeats its source.
#[derive(Debug, thiserror::Error)]
enum Error {
    /// An operation on the file or directory at `path` failed.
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
    #[error("guest `{0}` already runs")]
    Runs(String),
    #[error("guest `{0}` does not run")]
    Stopped(String),
    #[error("guest `{name}` does not answer on vsock port {port}")]
    Unanswered { name: String, port: u32 },
    /// The plan of a start has a refused change; the message is the plan's lines.
    #[error("{}", .0.to_string().trim_end())]
    Refused(Plan),
    #[cfg(not(target_os = "macos"))]
    #[error("guests run on macOS only")]
    Unsupported,
    #[error("the home directory is unknown; set `HOME`")]
    Home,
    #[error("the handlers for `SIGTERM` and `SIGINT` were not installed")]
    Signals(#[source] std::io::Error),
    /// The loopback listener carried to the guest's SMB server was not bound.
    #[error("the listener for the guest's home was not bound")]
    Listen(#[source] std::io::Error),
}

/// An error and its sources on one line, joined with `: `.
fn chain(error: &dyn std::error::Error) -> String {
    let mut line = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        line.push_str(": ");
        line.push_str(&cause.to_string());
        source = cause.source();
    }
    line
}

/// Wraps an I/O error with the path it concerns.
fn file(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::File {
        path: path.to_owned(),
        source,
    }
}

/// The configuration in the file at `path`, and the user's home directory.
fn read(path: &Path) -> Result<(Config, PathBuf), Error> {
    let home = std::env::home_dir().ok_or(Error::Home)?;
    let text = std::fs::read_to_string(path).map_err(file(path))?;
    Ok((Config::parse(&text, &home)?, home))
}

fn main() -> ExitCode {
    let result = match Command::parse() {
        #[cfg(target_os = "macos")]
        Command::Run { configuration } => run::run(&configuration),
        #[cfg(target_os = "macos")]
        Command::Plan { configuration } => run::plan(&configuration),
        #[cfg(not(target_os = "macos"))]
        Command::Run { .. } | Command::Plan { .. } => Err(Error::Unsupported),
        Command::Console { configuration } => {
            read(&configuration).and_then(|(config, _)| console::console(&config))
        }
        Command::Connect {
            configuration,
            port,
        } => read(&configuration).and_then(|(config, _)| connect::connect(config, port)),
    };
    result.unwrap_or_else(|error| {
        eprintln!("{}", chain(&error));
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_prints_with_its_sources_on_one_line() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let error = file(Path::new("/guests/dev.toml"))(missing);
        assert_eq!(chain(&error), "`/guests/dev.toml`: entity not found");

        let error = Config::parse("name = \"dev\"\nmemory = \"16GB\"", Path::new("/Users/dyl"))
            .map_err(Error::from)
            .unwrap_err();
        let line = chain(&error);
        assert!(line.starts_with("invalid configuration: "), "{line}");
        assert!(line.contains("invalid size `16GB`"), "{line}");

        assert_eq!(
            chain(&Error::Stopped("dev".into())),
            "guest `dev` does not run"
        );
    }

    /// A refused start prints the plan's lines without a trailing newline.
    #[test]
    fn a_refused_start_prints_its_plan() {
        use hypervisor_core::config::{GIB, Host};
        use hypervisor_core::memory::Peer;
        let host = Host {
            cpus: 8,
            memory: 18 * GIB,
            maximum_guest_memory: 16 * GIB,
            nested_virtualization: false,
            rosetta: false,
        };
        let config = Config::parse("name = \"dev\"", Path::new("/Users/dyl")).unwrap();
        let peers = [Peer {
            name: "work".into(),
            memory: 15 * GIB,
        }];
        let plan = hypervisor_core::plan::plan(None, &config, &host, &peers);
        assert!(plan.refused());
        assert_eq!(
            chain(&Error::Refused(plan)),
            "memory none -> 1GiB refused: below the minimum 2GiB, work holds 15GiB"
        );
    }
}
