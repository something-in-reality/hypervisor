//! `hypervisor run` without a file: every guest of the hypervisor's directory
//! (`config::directory`), each run by a process of its own.
//!
//! A guest of the directory is a file `<name>.toml` beside a directory `<name>/` that holds
//! `disk.raw`, `<name>` not one of the directory's own entries (`config::RESERVED`). Each is run as `hypervisor run <directory>/<name>.toml`, a child of this process,
//! so a guest stays one process and one that fails ends no other, and is run again when it ends
//! (`Restarts`). A guest whose file or disk goes is stopped as launchd stops an agent: `SIGTERM`,
//! and `SIGKILL` if it has not ended after `KILL`. `SIGTERM` or `SIGINT` stops every guest at once
//! and ends the process once they have ended. Each line a guest logs is logged as
//! `<name>: <line>`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use hypervisor_core::config::RESERVED;
use hypervisor_core::plan::Stamp;
use rustix::process::{Pid, Signal, kill_process};

use crate::Error;
use crate::reconcile::reconcile;

/// How often the directory is listed and the guests' processes asked whether they ended.
const TICK: Duration = Duration::from_secs(1);
/// How long a stopping guest has before it is killed: a stop ends within 50 s, and launchd's
/// `ExitTimeOut` for this process is 60 s.
const KILL: Duration = Duration::from_secs(55);
/// A run that ends sooner than this after its start is short, and the next start waits.
const SHORT: Duration = Duration::from_secs(60);
/// The wait after a first short run; it doubles with each further one, up to `LONGEST`.
const FIRST: Duration = Duration::from_secs(10);
const LONGEST: Duration = Duration::from_secs(300);
/// How long the end waits for the guests' last lines to be logged.
const LAST_LINES: Duration = Duration::from_secs(1);

/// The guests among a directory's entries, by name, sorted: each `<name>.toml` for which
/// `disk(<name>)` holds.
pub fn listed(
    entries: impl IntoIterator<Item = OsString>,
    disk: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut names: Vec<String> = entries
        .into_iter()
        .filter_map(|entry| entry.into_string().ok())
        .filter_map(|entry| entry.strip_suffix(".toml").map(str::to_owned))
        .filter(|name| !name.is_empty() && !RESERVED.contains(&name.as_str()) && disk(name))
        .collect();
    names.sort();
    names
}

/// When each guest may be started again.
///
/// A guest starts at once when it was never run, when its last run lasted `SHORT` or longer (it
/// powered itself off, or was reset by force), and when its file changed since its last start
/// (`S`, the file's stamp). A run shorter than `SHORT` (a refused plan, a guest that already runs
/// elsewhere, a machine that does not start) makes the next start wait `FIRST` after its end,
/// doubling with each short run in a row up to `LONGEST`.
#[derive(Debug)]
pub struct Restarts<S> {
    runs: HashMap<String, Run<S>>,
}

#[derive(Debug)]
struct Run<S> {
    started: Instant,
    /// The file's stamp at the start.
    stamp: S,
    /// When it ended; `None` while it runs.
    ended: Option<Instant>,
    /// The short runs in a row that ended last, this one's included once it has ended.
    short: u32,
}

impl<S> Default for Restarts<S> {
    fn default() -> Self {
        Restarts {
            runs: HashMap::new(),
        }
    }
}

impl<S: PartialEq> Restarts<S> {
    /// How long after its end a guest waits whose last `short` runs in a row were short.
    pub fn wait(short: u32) -> Duration {
        match short {
            0 => Duration::ZERO,
            n => FIRST.saturating_mul(1 << (n - 1).min(16)).min(LONGEST),
        }
    }

    /// Whether the guest `name`, whose file's stamp is now `stamp`, may start at `now`: never
    /// while its run has not ended.
    pub fn due(&self, name: &str, stamp: &S, now: Instant) -> bool {
        let Some(run) = self.runs.get(name) else {
            return true;
        };
        let Some(ended) = run.ended else {
            return false;
        };
        run.stamp != *stamp || now >= ended + Self::wait(run.short)
    }

    /// Records the guest's start at `now`, with its file's stamp.
    pub fn started(&mut self, name: &str, now: Instant, stamp: S) {
        let short = self.runs.get(name).map_or(0, |run| run.short);
        self.runs.insert(
            name.to_owned(),
            Run {
                started: now,
                stamp,
                ended: None,
                short,
            },
        );
    }

    /// Forgets the guest's runs: it was stopped, not ended by itself.
    pub fn forget(&mut self, name: &str) {
        self.runs.remove(name);
    }

    /// Records the end of the guest's run at `now`, and returns how long the next start waits
    /// unless its file changes.
    pub fn ended(&mut self, name: &str, now: Instant) -> Duration {
        let Some(run) = self.runs.get_mut(name) else {
            return Duration::ZERO;
        };
        run.short = if now.saturating_duration_since(run.started) < SHORT {
            run.short + 1
        } else {
            0
        };
        run.ended = Some(now);
        Self::wait(run.short)
    }
}

/// A guest's process.
struct Running {
    name: String,
    child: Child,
    /// The thread that logs the guest's lines; it ends when the guest's standard error closes.
    relay: JoinHandle<()>,
}

/// A guest asked to stop.
struct Stopping {
    running: Running,
    since: Instant,
    killed: bool,
}

/// Runs every guest of `directory` until `SIGTERM` or `SIGINT`, then stops them all.
pub fn guests(directory: &Path) -> Result<ExitCode, Error> {
    let program = std::env::current_exe().map_err(Error::Program)?;
    let (sender, terminate) = mpsc::channel();
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
    ])
    .map_err(Error::Signals)?;
    std::thread::spawn(move || {
        for _ in signals.forever() {
            // The receiver is gone only once the stop has begun.
            let _ = sender.send(());
        }
    });
    eprintln!("running the guests of `{}`", directory.display());

    let file = |name: &str| directory.join(format!("{name}.toml"));
    let mut held: Vec<(String, Result<Running, String>)> = Vec::new();
    let mut stopping: Vec<Stopping> = Vec::new();
    let mut restarts = Restarts::default();
    let mut unlisted: Option<String> = None;
    loop {
        let now = Instant::now();
        // The guests that ended by themselves.
        held.retain_mut(|(name, running)| {
            let Ok(Running { child, .. }) = running else {
                return true;
            };
            let Ok(Some(status)) = child.try_wait() else {
                return true;
            };
            let wait = restarts.ended(name, now);
            eprintln!("guest `{name}` ended: {}{}", status_of(status), again(wait));
            false
        });
        // The guests stopped here: a guest whose file and disk come back starts as a new one.
        stopping.retain_mut(|stop| {
            let ended = stop.ended(now);
            if ended {
                restarts.forget(&stop.running.name);
            }
            !ended
        });

        let listed = match std::fs::read_dir(directory) {
            Ok(entries) => {
                unlisted = None;
                listed(entries.flatten().map(|entry| entry.file_name()), |name| {
                    directory.join(name).join("disk.raw").exists()
                })
            }
            Err(error) => {
                let message = format!("`{}` is not listed: {error}", directory.display());
                if unlisted.as_ref() != Some(&message) {
                    eprintln!("{message}");
                }
                unlisted = Some(message);
                Vec::new()
            }
        };
        // A guest that runs is kept; one still stopping starts once it has ended.
        let wanted: Vec<String> = listed
            .into_iter()
            .filter(|name| {
                held.iter().any(|(held, _)| held == name)
                    || !stopping.iter().any(|stop| stop.running.name == *name)
                        && restarts.due(name, &Stamp::of(&file(name)), now)
            })
            .collect();
        reconcile(
            &mut held,
            &wanted,
            |name| {
                let path = file(name);
                let running = start(&program, &path, name)
                    .map_err(|error| format!("guest `{name}` not started: {error}"))?;
                restarts.started(name, now, Stamp::of(&path));
                eprintln!("guest `{name}` starts");
                Ok(running)
            },
            |running| {
                eprintln!(
                    "guest `{}` stops: its file or its disk is gone",
                    running.name
                );
                stopping.push(Stopping::new(running, now));
            },
        );

        match terminate.recv_timeout(TICK) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    eprintln!("stopping every guest");
    let now = Instant::now();
    stopping.extend(
        held.into_iter()
            .filter_map(|(_, running)| running.ok())
            .map(|running| Stopping::new(running, now)),
    );
    let mut ended = Vec::new();
    while !stopping.is_empty() {
        let now = Instant::now();
        let (gone, left): (Vec<_>, Vec<_>) = stopping
            .into_iter()
            .map(|mut stop| (stop.ended(now), stop))
            .partition(|(gone, _)| *gone);
        ended.extend(gone.into_iter().map(|(_, stop)| stop.running.relay));
        stopping = left.into_iter().map(|(_, stop)| stop).collect();
        std::thread::sleep(Duration::from_millis(100));
    }
    // A render server that outlives its guest holds the guest's pipe open: its relay is not
    // waited for past `LAST_LINES`.
    let waited = Instant::now();
    while ended.iter().any(|relay| !relay.is_finished()) && waited.elapsed() < LAST_LINES {
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(ExitCode::SUCCESS)
}

/// Starts `hypervisor run <path>`, its standard error logged line by line under `name`.
fn start(program: &Path, path: &Path, name: &str) -> std::io::Result<Running> {
    let mut child = Command::new(program)
        .arg("run")
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = child.stderr.take().expect("standard error is piped");
    let prefix = name.to_owned();
    let relay = std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::new();
        while reader
            .read_until(b'\n', &mut line)
            .is_ok_and(|read| read > 0)
        {
            let text = String::from_utf8_lossy(&line);
            eprintln!("{prefix}: {}", text.trim_end_matches('\n'));
            line.clear();
        }
    });
    Ok(Running {
        name: name.to_owned(),
        child,
        relay,
    })
}

impl Stopping {
    /// Asks the guest to stop, with `SIGTERM`, as launchd does.
    fn new(running: Running, now: Instant) -> Stopping {
        signal(&running.child, Signal::TERM);
        Stopping {
            running,
            since: now,
            killed: false,
        }
    }

    /// Whether the guest's process has ended; it is killed once it has had `KILL`.
    fn ended(&mut self, now: Instant) -> bool {
        let name = &self.running.name;
        if let Ok(Some(status)) = self.running.child.try_wait() {
            eprintln!("guest `{name}` stopped: {}", status_of(status));
            return true;
        }
        if !self.killed && now.saturating_duration_since(self.since) >= KILL {
            eprintln!(
                "guest `{name}` has not stopped after {} s: killed",
                KILL.as_secs()
            );
            signal(&self.running.child, Signal::KILL);
            self.killed = true;
        }
        false
    }
}

/// Sends `signal` to the child. A child that has ended, not yet waited for, takes it without
/// effect; one waited for is not signalled, so no other process is.
fn signal(child: &Child, signal: Signal) {
    // The one failure is a process that no longer exists, whose end the next tick reads.
    let _ = kill_process(Pid::from_child(child), signal);
}

fn status_of(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("status {code}"),
        (None, Some(signal)) => format!("signal {signal}"),
        (None, None) => status.to_string(),
    }
}

/// What a log line says of the next start, `wait` after the end.
fn again(wait: Duration) -> String {
    if wait.is_zero() {
        String::new()
    } else {
        format!(
            "; started again in {} s unless its file changes",
            wait.as_secs()
        )
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_guest_is_a_file_with_its_disk() {
        let entries = [
            "vm.toml",
            "dev.toml",
            "vm",
            "dev",
            "nodisk.toml",
            ".toml",
            "x.toml.new",
            "running.toml",
        ]
        .map(OsString::from);
        let disks = ["vm", "dev", "x.toml.new", "running"];
        assert_eq!(listed(entries, |name| disks.contains(&name)), ["dev", "vm"]);
    }

    #[test]
    fn a_short_run_waits_and_a_long_one_does_not() {
        let mut restarts = Restarts::<u32>::default();
        let t = Instant::now();
        assert!(restarts.due("vm", &1, t));
        restarts.started("vm", t, 1);
        assert!(!restarts.due("vm", &1, t + Duration::from_secs(3600)));
        // Refused at once: 10 s, then 20 s, then 40 s.
        assert_eq!(restarts.ended("vm", t + Duration::from_secs(1)), FIRST);
        assert!(!restarts.due("vm", &1, t + Duration::from_secs(10)));
        assert!(restarts.due("vm", &1, t + Duration::from_secs(11)));
        restarts.started("vm", t + Duration::from_secs(11), 1);
        assert_eq!(
            restarts.ended("vm", t + Duration::from_secs(12)),
            Duration::from_secs(20)
        );
        // A changed file starts at once.
        assert!(restarts.due("vm", &2, t + Duration::from_secs(12)));
        restarts.started("vm", t + Duration::from_secs(12), 2);
        // A run of an hour that ends (the guest powered off) starts again at once.
        let end = t + Duration::from_secs(3612);
        assert_eq!(restarts.ended("vm", end), Duration::ZERO);
        assert!(restarts.due("vm", &2, end));
    }

    #[test]
    fn the_wait_doubles_to_five_minutes() {
        let waits: Vec<u64> = (0..8)
            .map(|short| Restarts::<()>::wait(short).as_secs())
            .collect();
        assert_eq!(waits, [0, 10, 20, 40, 80, 160, 300, 300]);
        assert_eq!(Restarts::<()>::wait(u32::MAX), LONGEST);
    }

    proptest! {
        /// Over any sequence of runs of one guest with its file unchanged: it is never due while
        /// it runs, always due `LONGEST` after an end, and due at the end itself exactly when
        /// the run lasted `SHORT` or longer.
        #[test]
        fn due_follows_the_runs(runs in proptest::collection::vec((0u64..200, 0u64..400), 1..12)) {
            let mut restarts = Restarts::<()>::default();
            let mut now = Instant::now();
            for (lasted, gap) in runs {
                prop_assert!(restarts.due("vm", &(), now));
                restarts.started("vm", now, ());
                now += Duration::from_secs(lasted);
                prop_assert!(!restarts.due("vm", &(), now));
                let wait = restarts.ended("vm", now);
                prop_assert!(wait <= LONGEST);
                prop_assert_eq!(restarts.due("vm", &(), now), lasted >= SHORT.as_secs());
                prop_assert!(restarts.due("vm", &(), now + LONGEST));
                now += wait.max(Duration::from_secs(gap));
            }
        }
    }
}
