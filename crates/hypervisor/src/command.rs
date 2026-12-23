//! What `hypervisor <command>` does: it starts a guest's process and asks a running one.

use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use hypervisor_core::chain;
use hypervisor_core::config::{Bytes, Config, Hardware, Host};
use serde::Serialize;

use crate::control::{self, Request};
use crate::store::{Guest, Store};
use crate::{Error, file};

/// How long a guest may take to start, or to power off and start again.
const STARTS: Duration = Duration::from_secs(60);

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

/// Starts `guest` without a window, unless it runs.
pub fn start(guest: &Guest) -> Result<(), Error> {
    if control::state(&guest.socket()).is_some() {
        return Ok(());
    }
    read(guest, &host())?;
    launch(guest)?;
    started(guest, None)
}

/// Asks macOS to run the app for `guest`, behind the other apps.
fn launch(guest: &Guest) -> Result<(), Error> {
    let mut open = Command::new("/usr/bin/open");
    // The app does not inherit this process's environment.
    for (name, value) in std::env::vars().filter(|(name, _)| name.starts_with("HYPERVISOR_")) {
        open.args(["--env", &format!("{name}={value}")]);
    }
    open.args(["-n", "-g"]).arg(app()?);
    let output = open.args(["--args", "run", &guest.name]).output();
    let output = output.map_err(Error::Open)?;
    match output.status.success() {
        true => Ok(()),
        false => Err(Error::Open(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))),
    }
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

/// Waits until `guest` has started after `before`, or its process has ended.
fn started(guest: &Guest, before: Option<SystemTime>) -> Result<(), Error> {
    let asked = Instant::now();
    let mut answered = false;
    while asked.elapsed() < STARTS {
        match control::state(&guest.socket()) {
            Some(state) if state.started > before => return Ok(()),
            Some(_) => answered = true,
            None if answered => break,
            None => {}
        }
        thread::sleep(Duration::from_millis(50));
    }
    let log = fs::read_to_string(guest.log()).unwrap_or_default();
    Err(Error::Unstarted {
        name: guest.name.clone(),
        said: log.lines().last().unwrap_or_default().to_owned(),
    })
}

/// Powers `guest` off, if it runs, and waits until its process has ended.
pub fn stop(guest: &Guest) -> Result<(), Error> {
    let socket = guest.socket();
    if let Ok(mut stream) = control::request(&socket, Request::Stop) {
        // The connection ends with the process.
        let _ = stream.read_to_end(&mut Vec::new());
    }
    Ok(())
}

/// Boots `guest` again as its file now says.
pub fn restart(guest: &Guest) -> Result<(), Error> {
    let running = control::state(&guest.socket()).ok_or_else(|| Error::Off(guest.name.clone()))?;
    ask::<()>(guest, Request::Restart)?;
    started(guest, running.started)
}

/// Opens a display of `guest` in a new window, and starts the guest first if it is off.
pub fn display(guest: &Guest) -> Result<(), Error> {
    start(guest)?;
    ask::<usize>(guest, Request::Display).map(drop)
}

/// Asks the running `guest`, which may refuse.
fn ask<T: serde::de::DeserializeOwned>(guest: &Guest, request: Request) -> Result<T, Error> {
    // A window takes a moment to open.
    let answer: Option<Result<T, String>> =
        control::ask(&guest.socket(), request, Duration::from_secs(10));
    let name = guest.name.clone();
    answer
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

/// Prints every guest. One whose file does not read is named on standard error.
pub fn list(store: &Store, json: bool) -> Result<(), Error> {
    let listed = |guest: Guest| {
        let config = guest.read().map_err(|error| {
            eprintln!("guest `{}`: {}", guest.name, chain(&error));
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
    match json {
        true => {
            let list = serde_json::to_string(&list);
            println!("{}", list.expect("a list writes as JSON"));
        }
        false => print!("{}", table(&list.guests)),
    }
    Ok(())
}

fn table(guests: &[Listed]) -> String {
    let size = |size: Option<Bytes>| size.map_or_else(|| "-".to_owned(), |size| size.to_string());
    let heading = ["NAME", "STATE", "MEMORY", "DISK"].map(str::to_owned);
    let rows = guests.iter().map(|guest| {
        let state = match (guest.running, guest.changed) {
            (false, _) => "stopped",
            (true, false) => "running",
            (true, true) => "running (file changed)",
        };
        let sizes = [guest.config.memory, guest.config.disk_size].map(size);
        let [memory, disk] = sizes;
        [guest.name.clone(), state.to_owned(), memory, disk]
    });
    let rows: Vec<[String; 4]> = std::iter::once(heading).chain(rows).collect();
    let width = |column: usize| rows.iter().map(|row| row[column].len()).max().unwrap_or(0);
    let widths = [0, 1, 2, 3].map(width);
    let mut table = String::new();
    for row in &rows {
        let cells = row.iter().zip(widths);
        let cells: Vec<String> = cells
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        table.push_str(cells.join("  ").trim_end());
        table.push('\n');
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(name: &str, running: bool, changed: bool, file: &str) -> Listed {
        Listed {
            name: name.into(),
            running,
            changed,
            config: Config::parse(file).unwrap(),
        }
    }

    #[test]
    fn the_table() {
        let guests = [
            listed(
                "vm",
                true,
                false,
                "memory = \"12GiB\"\ndisk_size = \"200GiB\"",
            ),
            listed("dev", true, true, ""),
            listed("scratch", false, false, ""),
        ];
        let expected = "\
NAME     STATE                   MEMORY  DISK
vm       running                 12GiB   200GiB
dev      running (file changed)  -       -
scratch  stopped                 -       -
";
        assert_eq!(table(&guests), expected);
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
                    "sound": { "output": true, "input": true },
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
