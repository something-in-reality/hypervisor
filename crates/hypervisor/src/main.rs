//! `hypervisor`: defines, runs and reaches Linux guests on a Mac. A guest is a directory of
//! `~/.hypervisor` and a launchd agent of the user's that runs it.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use hypervisor_core::chain;
use hypervisor_core::plan::Plan;

use control::{Display, Displayed};
use credential::Credential;
use define::Definition;
use store::Store;

mod agent;
mod connect;
mod console;
mod control;
mod credential;
mod define;
mod forward;
mod home;
mod launchd;
mod reconcile;
#[cfg(target_os = "macos")]
mod run;
#[cfg(target_os = "macos")]
mod session;
mod stop;
mod store;
mod ticker;

/// Linux guests on this Mac.
///
/// Each guest is a directory of ~/.hypervisor (or of `HYPERVISOR_HOME`) and a launchd agent of
/// yours that runs it, at login and again whenever it stops.
#[derive(Parser)]
#[command(version, about)]
enum Command {
    /// Define a guest, or replace its definition, and start it.
    ///
    /// The arguments are the whole definition: an option left out is its default. A new guest
    /// needs its disk image. Its launchd agent is loaded, which starts it; a running guest applies
    /// the new definition within 2 s. Prints each change and when it applies (`live`, `at
    /// restart`); when one is refused, nothing is written and the exit status is 1.
    Apply {
        #[command(flatten)]
        definition: Definition,
        /// The disk image of a guest that has no disk yet, raw or compressed with zstd; `-` reads
        /// standard input. Read only for a new guest.
        #[arg(long, value_name = "FILE")]
        image: Option<PathBuf>,
        /// A systemd credential of the new disk: FILE's bytes are written to
        /// /loader/credentials/<NAME>.cred on the image's EFI system partition. NAME is letters,
        /// digits, `.`, `_`, `-` and `@`. Read only with the image; not part of the definition.
        /// Repeatable.
        #[arg(long, value_name = "NAME=FILE", value_parser = credential::parse)]
        credential: Vec<Credential>,
    },
    /// Print what `apply` with these arguments would change, and change nothing.
    ///
    /// The exit status is 1 when a change is refused.
    Plan {
        #[command(flatten)]
        definition: Definition,
    },
    /// Stop a guest and remove it: its agent, its directory and its disk.
    Delete { guest: String },
    /// Print every guest: whether it runs, its memory, disk, open displays and labels.
    List {
        /// One JSON array: `name`, `running`, `memory`, `disk`, `labels`, `displays`.
        #[arg(long)]
        json: bool,
    },
    /// Run a guest in this process: its launchd agent's command.
    ///
    /// Runs until the guest powers off or restarts itself, or the process is sent SIGTERM, which
    /// powers the guest off within 50 s. Applies a changed definition within 2 s.
    Run { guest: String },
    /// Open a display of a running guest in a window, or close one.
    Display {
        guest: String,
        #[command(subcommand)]
        action: Option<Action>,
    },
    /// Attach to a running guest's serial console; Control-] detaches.
    Console { guest: String },
    /// Join standard input and output to a vsock port of a running guest.
    ///
    /// As ssh's proxy: `ssh -o ProxyCommand='hypervisor connect %n' <user>@<guest>`.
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
    /// A new disk's credentials were not written; the disk was not made.
    #[error(transparent)]
    Credential(#[from] credential::Error),
    #[cfg(target_os = "macos")]
    #[error(transparent)]
    Machine(#[from] vz::Error),
    #[error("guest `{0}` already runs")]
    Runs(String),
    #[error("guest `{0}` has not stopped after 60 s")]
    Unstopped(String),
    #[error("guest `{0}` does not exist")]
    Undefined(String),
    #[error("guest `{0}` has no disk; give its image with `--image`")]
    NoDisk(String),
    #[error("the image was not read")]
    Image(#[source] std::io::Error),
    #[error("`{command}` did not start")]
    Spawn {
        command: String,
        #[source]
        source: std::io::Error,
    },
    #[error("`{command}` failed: {said}")]
    Launchctl { command: String, said: String },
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

/// `hypervisor display`: asks the running guest `name` for `action`, and prints the display it
/// opened.
fn display(store: &Store, name: String, action: Action) -> Result<ExitCode, Error> {
    let request = match action {
        Action::Open => Display::Open,
        Action::Close { display } => Display::Close { display },
    };
    match control::display(&store.socket(&name), request) {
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
    let command = Command::parse();
    let result = Store::open().and_then(|store| match command {
        Command::Apply {
            definition,
            image,
            credential,
        } => define::apply(&store, &definition, image.as_deref(), &credential),
        Command::Plan { definition } => define::plan(&store, &definition),
        Command::Delete { guest } => define::delete(&store, &guest),
        Command::List { json } => define::list(&store, json),
        #[cfg(target_os = "macos")]
        Command::Run { guest } => run::run(&store, &guest),
        #[cfg(not(target_os = "macos"))]
        Command::Run { .. } => Err(Error::Unsupported),
        Command::Display { guest, action } => {
            display(&store, guest, action.unwrap_or(Action::Open))
        }
        Command::Console { guest } => console::console(&store.socket(&guest), guest),
        Command::Connect { guest, port } => connect::connect(&store.socket(&guest), guest, port),
    });
    result.unwrap_or_else(|error| {
        eprintln!("{}", chain(&error));
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use hypervisor_core::config::Config;

    use super::*;

    #[test]
    fn the_command_line_is_consistent() {
        use clap::CommandFactory;
        Command::command().debug_assert();
    }

    /// `--credential` is `apply`'s alone, beside `--image`, and its name is checked.
    #[test]
    fn a_credential_is_applys() {
        let parse = |arguments: &[&str]| Command::try_parse_from(arguments.iter().copied());
        let image = ["hypervisor", "apply", "vm", "--image", "base.raw.zst"];
        let credentials = ["--credential", "locket=/run/vm.cred", "--credential=b@c=/d"];
        match parse(&[&image[..], &credentials].concat()) {
            Ok(Command::Apply { credential, .. }) => assert_eq!(
                credential,
                [
                    credential::parse("locket=/run/vm.cred").unwrap(),
                    credential::parse("b@c=/d").unwrap(),
                ]
            ),
            _ => panic!("`apply` takes credentials"),
        }
        for refused in [
            &[&image[..], &["--credential", "../x=/f"]].concat()[..],
            &[&image[..], &["--credential", "x=-"]].concat(),
            &[
                "hypervisor",
                "plan",
                "vm",
                "--credential",
                "locket=/run/vm.cred",
            ],
        ] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn an_error_prints_with_its_sources() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let error = file(Path::new("/guests/dev.toml"))(missing);
        assert_eq!(chain(&error), "`/guests/dev.toml`: entity not found");

        let error = Config::parse("dev", Path::new("/h/dev"), "memory = \"16GB\"")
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
        let config = Config::parse("dev", Path::new("/h/dev"), "").unwrap();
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
