//! `hypervisor`: runs one Linux guest from one configuration file.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use hypervisor_core::config::Config;
use hypervisor_core::plan::Plan;

#[cfg(target_os = "macos")]
mod clipboard;
mod console;
mod control;
mod forward;
mod home;
mod reconcile;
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
        Command::Console { configuration } => read(&configuration).and_then(|(config, _)| {
            let socket = config.control_socket();
            // No hypervisor answering at the socket is what "does not run" means, whatever the
            // error.
            let stream = control::request(&socket, control::Request::Console)
                .map_err(|_| Error::Stopped(config.name.clone()))?;
            console::join(stream).map_err(file(&socket))?;
            Ok(ExitCode::SUCCESS)
        }),
        Command::Connect {
            configuration,
            port,
        } => read(&configuration).and_then(|(config, _)| {
            let stream =
                control::request(&config.control_socket(), control::Request::Connect { port })
                    .map_err(|_| Error::Stopped(config.name.clone()))?;
            let guest = control::receive_descriptor(&stream).map_err(|_| Error::Unanswered {
                name: config.name,
                port,
            })?;
            // ssh's side is standard input and output; the command ends with the guest's stream.
            // The first line on the control stream names the side that ended first, for the
            // hypervisor's log.
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    forward::copy(std::io::stdin(), &guest);
                    let _ = (&stream).write_all(b"ssh closed it\n");
                });
                forward::copy(&guest, std::io::stdout());
                let _ = (&stream).write_all(b"the guest closed it\n");
                std::process::exit(0)
            })
        }),
    };
    result.unwrap_or_else(|error| {
        eprintln!("{}", chain(&error));
        ExitCode::FAILURE
    })
}
