//! `hypervisor`: runs one Linux guest from one configuration file, and reaches the running ones
//! by name.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use hypervisor_core::chain;
use hypervisor_core::config::{self, Config};
use hypervisor_core::plan::Plan;

use control::{Display, Displayed};

mod agent;
mod connect;
mod console;
mod control;
mod forward;
mod guests;
mod home;
mod reconcile;
#[cfg(target_os = "macos")]
mod run;
#[cfg(target_os = "macos")]
mod session;
mod stop;
mod ticker;

#[derive(Parser)]
#[command(version, about)]
enum Command {
    /// Run the guest of the file until it stops or the process is told to; re-reads the file when
    /// it changes. Without a file, run every guest of the hypervisor's directory, each
    /// `<name>.toml` whose `<name>/disk.raw` exists, in a process of its own; again whenever one
    /// stops; stop one whose file or disk goes. The launchd agent's command.
    Run { configuration: Option<PathBuf> },
    /// Print what a candidate file changes against the running guest: live, at restart or refused.
    Plan { configuration: PathBuf },
    /// Print the running guests, each with its open displays.
    List,
    /// Open a display of a running guest in a window, or close one.
    Display {
        guest: String,
        #[command(subcommand)]
        action: Option<Action>,
    },
    /// Attach to a running guest's serial console; Control-] detaches.
    Console { guest: String },
    /// Join standard input and output to a vsock port in a running guest: `ssh -o
    /// ProxyCommand='hypervisor connect %n' <user>@<guest>`.
    Connect {
        guest: String,
        /// The vsock port in the guest; sshd listens on 22.
        #[arg(default_value_t = 22)]
        port: u32,
    },
}

/// What `display` does; `open` when none is given.
#[derive(Subcommand)]
enum Action {
    /// Open the lowest display that is off in a new window, and print its number.
    Open,
    /// Close display `display`, as its window's close button does.
    Close { display: usize },
}

/// Why a command failed. `main` prints the error and its sources (`chain`), so no message
/// repeats its source.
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
    /// The guest refused a display request; the hypervisor's reason.
    #[error("guest `{name}`: {reason}")]
    Display { name: String, reason: String },
    /// The plan of a start has a refused change; the message is the plan's lines.
    #[error("{}", .0.to_string().trim_end())]
    Refused(Plan),
    #[cfg(not(target_os = "macos"))]
    #[error("guests run on macOS only")]
    Unsupported,
    #[error("the home directory is unknown; set `HOME`")]
    Home,
    #[error("the path of this program is unknown")]
    Program(#[source] std::io::Error),
    #[error("the handlers for `SIGTERM` and `SIGINT` were not installed")]
    Signals(#[source] std::io::Error),
    /// The loopback listener carried to the guest's SMB server was not bound.
    #[error("the listener for the guest's home was not bound")]
    Listen(#[source] std::io::Error),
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

/// The directory of links to the running guests' control sockets (`config::running`).
fn running() -> Result<PathBuf, Error> {
    Ok(config::running(&std::env::home_dir().ok_or(Error::Home)?))
}

/// The control socket of the running guest `name`, by its link.
fn socket(name: &str) -> Result<PathBuf, Error> {
    Ok(running()?.join(name))
}

/// `hypervisor list`: a line per running guest, its name and its open displays' numbers.
fn list() -> Result<ExitCode, Error> {
    let running = running()?;
    for (name, _) in control::guests(&running) {
        let open = match control::display(&running.join(&name), Display::List) {
            Some(Displayed::Open(open)) => open,
            _ => Vec::new(),
        };
        let numbers: Vec<String> = open.iter().map(|open| open.display.to_string()).collect();
        println!(
            "{}",
            [name]
                .into_iter()
                .chain(numbers)
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// `hypervisor display`: asks the running guest `name` for `action`, and prints the display it
/// opened.
fn display(name: String, action: Action) -> Result<ExitCode, Error> {
    let request = match action {
        Action::Open => Display::Open,
        Action::Close { display } => Display::Close { display },
    };
    match control::display(&socket(&name)?, request) {
        None => Err(Error::Stopped(name)),
        Some(Displayed::Refused(reason)) => Err(Error::Display { name, reason }),
        Some(Displayed::Opened(display)) => {
            println!("{display}");
            Ok(ExitCode::SUCCESS)
        }
        Some(Displayed::Closed | Displayed::Open(_)) => Ok(ExitCode::SUCCESS),
    }
}

fn main() -> ExitCode {
    let result = match Command::parse() {
        Command::Run {
            configuration: None,
        } => std::env::home_dir()
            .ok_or(Error::Home)
            .and_then(|home| guests::guests(&config::directory(&home))),
        #[cfg(target_os = "macos")]
        Command::Run {
            configuration: Some(configuration),
        } => run::run(&configuration),
        #[cfg(target_os = "macos")]
        Command::Plan { configuration } => run::plan(&configuration),
        #[cfg(not(target_os = "macos"))]
        Command::Run {
            configuration: Some(_),
        }
        | Command::Plan { .. } => Err(Error::Unsupported),
        Command::List => list(),
        Command::Display { guest, action } => display(guest, action.unwrap_or(Action::Open)),
        Command::Console { guest } => {
            socket(&guest).and_then(|socket| console::console(&socket, guest))
        }
        Command::Connect { guest, port } => {
            socket(&guest).and_then(|socket| connect::connect(&socket, guest, port))
        }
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
    fn an_error_prints_with_its_sources() {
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
        let refused = Error::Display {
            name: "dev".into(),
            reason: "display 3 is not open".into(),
        };
        assert_eq!(chain(&refused), "guest `dev`: display 3 is not open");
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
