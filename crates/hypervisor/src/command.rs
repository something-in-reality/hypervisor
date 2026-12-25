//! What `hypervisor <command>` does: it starts a guest's process and asks a running one.

use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use hypervisor_core::chain;
use hypervisor_core::config::{Config, Hardware, Host};
use hypervisor_core::log;
use serde::Serialize;

use crate::control::{self, Request};
use crate::store::{Guest, Store};
use crate::{ERROR, Error, file};

/// How long a guest may take to start.
const STARTS: Duration = Duration::from_secs(60);
/// How long a machine runs before its guest counts as started: the firmware powers off sooner if
/// nothing on the disk boots.
pub const BOOTS: Duration = Duration::from_secs(2);
/// What a process logs once the guest is its own.
pub const BEGINS: &str = concat!("hypervisor ", env!("CARGO_PKG_VERSION"), " runs the guest");

#[cfg(target_os = "macos")]
use vz::host;

#[cfg(not(target_os = "macos"))]
fn host() -> Host {
    unimplemented!("guests run on macOS")
}

/// Reads the guest's file for a start, and refuses what cannot start.
pub fn read(guest: &Guest, host: &Host) -> Result<(Config, Hardware), Error> {
    let config = guest.read()?;
    let hardware = config.hardware(&guest.name, host)?;
    let disk = guest.disk();
    fs::metadata(&disk).map_err(file(&disk))?;
    Ok((config, hardware))
}

/// Starts `guest` without a window, unless it runs, and returns once it boots.
pub fn start(guest: &Guest) -> Result<(), Error> {
    run(guest, BOOTS)
}

/// Starts `guest`, unless it runs, and returns once its machine has `ran` that long.
fn run(guest: &Guest, ran: Duration) -> Result<(), Error> {
    if control::state(&guest.socket()).is_some() {
        return Ok(());
    }
    read(guest, &host())?;
    let mut app = launch(guest)?;
    let started = started(guest, ran, || {
        app.try_wait().is_ok_and(|ended| ended.is_some())
    });
    // `open` waits for the app no longer; the app runs on.
    let _ = app.kill();
    let _ = app.wait();
    started
}

/// Asks macOS to run the app for `guest`, behind the other apps. The process returned ends when the app
/// does.
fn launch(guest: &Guest) -> Result<Child, Error> {
    let mut open = Command::new("/usr/bin/open");
    // The app does not inherit this process's environment.
    for (name, value) in std::env::vars().filter(|(name, _)| name.starts_with("HYPERVISOR_")) {
        open.args(["--env", &format!("{name}={value}")]);
    }
    open.args(["-n", "-g", "-W"]).arg(app()?);
    open.args(["--args", "run", &guest.name]);
    open.stdin(Stdio::null()).spawn().map_err(Error::Open)
}

/// The app that this program is part of, `<app>/Contents/MacOS/hypervisor`.
fn app() -> Result<PathBuf, Error> {
    let program = std::env::current_exe().and_then(fs::canonicalize);
    let program = program.map_err(Error::Open)?;
    match program.ancestors().nth(3) {
        Some(app) if app.extension().is_some_and(|extension| extension == "app") => Ok(app.into()),
        _ => Err(Error::Unbundled(program)),
    }
}

/// Waits until a machine of `guest` has `ran` that long, or its process has `ended`.
fn started(guest: &Guest, ran: Duration, mut ended: impl FnMut() -> bool) -> Result<(), Error> {
    let asked = Instant::now();
    let boots = |started: SystemTime| started.elapsed().is_ok_and(|elapsed| elapsed >= ran);
    while asked.elapsed() < STARTS && !ended() {
        let started = control::state(&guest.socket()).and_then(|state| state.started);
        if started.is_some_and(boots) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    let log = fs::read_to_string(guest.log()).unwrap_or_default();
    let last = log.lines().rev().take_while(|line| *line != BEGINS);
    let said = last.filter_map(|line| line.strip_prefix(ERROR)).next();
    Err(Error::Unstarted {
        name: guest.name.clone(),
        said: said.unwrap_or("it does not answer").to_owned(),
    })
}

/// Powers `guest` off, if it runs, and waits until its process has ended.
pub fn stop(guest: &Guest) -> Result<(), Error> {
    loop {
        if let Ok(mut stream) = control::request(&guest.socket(), Request::Stop) {
            // The connection ends with the process, or because the process did not take it.
            let _ = stream.read_to_end(&mut Vec::new());
        }
        if guest.claim()?.is_some() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Shows `guest` in front of the other apps, and starts it first if it is off.
pub fn show(guest: &Guest) -> Result<(), Error> {
    run(guest, Duration::ZERO)?;
    // A window takes a moment to open.
    let shown: Option<Result<(), String>> =
        control::ask(&guest.socket(), Request::Show, Duration::from_secs(10));
    let name = guest.name.clone();
    shown
        .ok_or_else(|| Error::Off(name.clone()))?
        .map_err(|reason| Error::Refused { name, reason })
}

/// Every guest, as `list --json` prints it.
#[derive(Serialize)]
struct List {
    directory: PathBuf,
    guests: Vec<Listed>,
}

/// A guest, with the keys of its file.
#[derive(Serialize)]
struct Listed {
    name: String,
    running: bool,
    /// Whether the file was written after the guest started.
    changed: bool,
    #[serde(flatten)]
    config: Config,
}

/// Prints every guest as JSON. One whose file does not read is named on standard error.
pub fn list(store: &Store) -> Result<(), Error> {
    let listed = |guest: Guest| {
        let config = guest.read().map_err(|error| {
            log!("guest `{}`: {}", guest.name, chain(&error));
        });
        let state = control::state(&guest.socket());
        Some(Listed {
            running: state.is_some(),
            changed: state
                .and_then(|state| state.started)
                .is_some_and(|started| guest.changed_since(started).unwrap_or(false)),
            config: config.ok()?,
            name: guest.name,
        })
    };
    let list = List {
        directory: store.directory.clone(),
        guests: store.guests().into_iter().filter_map(listed).collect(),
    };
    let list = serde_json::to_string(&list);
    println!("{}", list.expect("a list writes as JSON"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    #[test]
    fn a_stop_ends_with_the_guests_process_and_not_with_a_connection() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("vm")).unwrap();
        fs::write(home.path().join("vm/config.toml"), "").unwrap();
        let guest = Store::at(home.path()).guest("vm").unwrap();
        stop(&guest).unwrap();

        let claim = guest.claim().unwrap();
        let listener = UnixListener::bind(guest.socket()).unwrap();
        let process = thread::spawn(move || {
            // It hangs up on two clients, and ends while the third waits.
            for _ in 0..2 {
                drop(listener.accept().unwrap());
            }
            let _third = listener.accept().unwrap();
            drop(claim);
        });
        stop(&guest).unwrap();
        assert!(guest.claim().unwrap().is_some());
        process.join().unwrap();
    }

    fn listed(name: &str, running: bool, changed: bool, file: &str) -> Listed {
        Listed {
            name: name.into(),
            running,
            changed,
            config: Config::parse(file).unwrap(),
        }
    }

    #[test]
    fn a_listed_guest_has_the_keys_of_its_file() {
        let guest = listed("vm", true, false, "memory = \"12GiB\"\nhome = true");
        let list = List {
            directory: "/Users/a/.hypervisor".into(),
            guests: vec![guest],
        };
        assert_eq!(
            serde_json::to_value(&list).unwrap(),
            serde_json::json!({
                "directory": "/Users/a/.hypervisor",
                "guests": [{
                    "name": "vm",
                    "running": true,
                    "changed": false,
                    "memory": "12GiB",
                    "disk_size": null,
                    "sound": { "output": true, "input": false },
                    "nested_virtualization": false,
                }],
            })
        );
    }

    #[test]
    fn a_guest_that_cannot_start_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::at(directory.path());
        let host = Host {
            cpus: 4,
            memory: 16 << 30,
            maximum_guest_memory: 16 << 30,
        };
        fs::create_dir(directory.path().join("vm")).unwrap();
        let write = |text| fs::write(directory.path().join("vm/config.toml"), text).unwrap();
        write("");
        let guest = store.guest("vm").unwrap();
        assert!(matches!(read(&guest, &host), Err(Error::File { .. })));
        fs::write(guest.disk(), "").unwrap();
        assert_eq!(read(&guest, &host).unwrap().1.memory, 14 << 30);
        for text in ["memory = \"17GiB\"", "memory = 1"] {
            write(text);
            assert!(
                matches!(read(&guest, &host), Err(Error::Config(_))),
                "{text}"
            );
        }
    }
}
