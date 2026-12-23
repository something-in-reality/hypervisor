//! The guest's home on the Mac: an SMB mount at `~/<name>` through a loopback forward.

use std::fs;
use std::io::{self, Read};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hypervisor_core::chain;

use crate::forward::{self, Forward, Listen};

/// How long `mount_smbfs` may take.
const MOUNT: Duration = Duration::from_secs(10);
/// How long `diskutil` may take.
const UNMOUNTS: Duration = Duration::from_secs(5);
/// How long each other command may take: `mount`, `ls`, `mkdir` and `rmdir`.
const LIST: Duration = Duration::from_secs(2);
/// How often a running command is asked whether it has ended.
const POLL: Duration = Duration::from_millis(5);
/// How long a killed command is waited for, so that what it did is in the Mac's listing.
const KILL: Duration = Duration::from_secs(3);

/// The waits before mounting again after a mount timed out: after the first, then after every
/// other in a row.
const BACKOFF: [Duration; 2] = [Duration::from_secs(60), Duration::from_secs(300)];

/// What a command on the mount point that was killed at its limit most likely waited for.
///
/// A command the app runs is the app's to macOS, which holds its `open` of a point on a network
/// volume until the owner has allowed the app's identity that access; no command here asks.
const CONSENT: &str = "the likely cause is that macOS has not been allowed to give this app \
                       access to files on network volumes: allow it under System Settings > \
                       Privacy & Security > Files & Folders (Network Volumes), or give it Full \
                       Disk Access";

/// How often the mount is looked after.
const TICK: Duration = Duration::from_secs(2);

/// Keeps a guest's home mounted while its machine runs, on a thread of its own. Dropping it unmounts
/// the home.
pub struct Keeper {
    ended: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Keeper {
    /// Mounts `home` once `dial` reaches the guest's SMB server.
    pub fn new<Guest: AsFd + Send + Sync + 'static>(
        home: Home,
        dial: impl Fn() -> io::Result<Guest> + Clone + Send + Sync + 'static,
    ) -> io::Result<Keeper> {
        let loopback = Listen::Tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        let smb = forward::serve(loopback, dial.clone())?;
        let ended = Arc::new(AtomicBool::new(false));
        let over = Arc::clone(&ended);
        let thread = thread::spawn(move || {
            let mut mount = Mount::default();
            while !over.load(Ordering::Relaxed) {
                let served = mount.held.is_some() || dial().is_ok();
                mount.tick(Some(home.clone()), served, &smb, &Children(&over));
                thread::park_timeout(TICK);
            }
            match home.unmount(&Children(&AtomicBool::new(false))) {
                Ok(()) => eprintln!("the guest's home is unmounted"),
                Err(error) => eprintln!("{}", chain(&error)),
            }
        });
        Ok(Keeper {
            ended,
            thread: Some(thread),
        })
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// Why the guest's home was not mounted, or not unmounted.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `/sbin/mount` could not be run, so what is mounted is not known.
    #[error("the Mac's mounts could not be listed")]
    Unlisted(#[source] io::Error),
    /// The Mac lists a file system at the point after `diskutil unmount force`; with what that
    /// said, or its exit status.
    #[error("`{point}` is still mounted: {said}")]
    Mounted { point: PathBuf, said: String },
    /// The mount point is a directory with entries, which a mount would hide.
    #[error("`{0}` holds files; the guest's home stays unmounted")]
    Occupied(PathBuf),
    /// The mount point holds a file system that does not answer, as a mount whose server is
    /// gone does: `ls` was killed at `LIST`.
    #[error("`{0}` does not answer, so the guest's home stays unmounted; {CONSENT}")]
    Dead(PathBuf),
    /// The mount point could not be listed or created, or `mount_smbfs` could not be run.
    #[error("mount of `{point}` failed")]
    Io {
        point: PathBuf,
        #[source]
        source: io::Error,
    },
    /// `mount_smbfs` ran and failed, with its exit status and what it wrote to standard error.
    #[error("mount of `{point}` refused: {}", said(.status, .stderr))]
    Refused {
        point: PathBuf,
        status: ExitStatus,
        stderr: String,
    },
    /// `mount_smbfs` was killed at `MOUNT`.
    #[error("mount of `{0}` timed out; {CONSENT}")]
    TimedOut(PathBuf),
}

/// How long the next mount waits after a mount ended with `result`: after a command was killed
/// at its limit, as when macOS waits for the owner to allow access to network volumes or the
/// point does not answer, and after a file system at the point could not be unmounted, 60 s,
/// and 5 minutes when the mount before had `waited` too. `None`, the next mount may start at
/// once.
fn backoff(result: &Result<(), Error>, waited: bool) -> Option<Duration> {
    match (result, waited) {
        (Err(Error::TimedOut(_) | Error::Dead(_) | Error::Mounted { .. }), false) => {
            Some(BACKOFF[0])
        }
        (Err(Error::TimedOut(_) | Error::Dead(_) | Error::Mounted { .. }), true) => {
            Some(BACKOFF[1])
        }
        _ => None,
    }
}

/// What a tick does with the guest's home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Keep,
    Mount,
    /// Unmount the mount this run made: the configuration no longer wants it, or the Mac no
    /// longer lists it, and the next tick mounts it again.
    Unmount,
}

/// The tick's step, from whether the configuration wants the home, whether this run holds a
/// mount (`Some`) and whether the Mac lists it, and whether a mount may start now.
fn step(wanted: bool, held: Option<bool>, ready: bool) -> Step {
    match (wanted, held) {
        (false, Some(_)) | (true, Some(false)) => Step::Unmount,
        (true, None) if ready => Step::Mount,
        _ => Step::Keep,
    }
}

/// The guest's home as one run holds it, from tick to tick.
#[derive(Default)]
pub struct Mount {
    /// The mount this run made.
    held: Option<Home>,
    /// The last failure to mount, logged once until it changes.
    refused: Option<String>,
    /// After a mount timed out, when the next may start.
    retry: Option<Instant>,
}

impl Mount {
    /// Brings the mount to `wanted`, the home the configuration asks for, logging what changes.
    ///
    /// The home is mounted through `smb`, the forward to the guest's SMB server, once the
    /// guest's agent has `answered`, and not while a mount that timed out backs off (`backoff`).
    ///
    /// A mount is held to be there while `smb` carries a connection, which is the mount's own.
    /// Once it carries none, as after the guest's smbd restarted, the Mac's listing is asked
    /// (`Home::mounted`); a mount it no longer lists is unmounted, and the next tick mounts it
    /// again.
    ///
    /// The Mac's commands are run by `run`.
    pub fn tick(&mut self, wanted: Option<Home>, answered: bool, smb: &Forward, run: &dyn Run) {
        if wanted.is_none() {
            self.retry = None;
        }
        let waiting = self.retry.is_some_and(|next| Instant::now() < next);
        // A listing that cannot be had leaves the mount held.
        let listed = self
            .held
            .as_ref()
            .map(|home| smb.carried() > 0 || home.mounted(run).unwrap_or(true));
        match step(wanted.is_some(), listed, answered && !waiting) {
            Step::Keep => {}
            Step::Unmount => {
                if let (Some(home), Some(false)) = (&wanted, listed) {
                    eprintln!(
                        "the guest's home at `{}` is no longer mounted",
                        home.point.display()
                    );
                }
                let unmounted = self.held.as_ref().map(|home| home.unmount(run));
                match unmounted {
                    Some(Err(error)) => self.refuse(&error),
                    _ => self.held = None,
                }
            }
            Step::Mount => {
                if let (Some(home), Some(address)) = (wanted, smb.address()) {
                    let result = home.mount(address.port(), run);
                    let waited = self.retry.is_some();
                    self.retry = backoff(&result, waited).map(|wait| Instant::now() + wait);
                    match result {
                        Ok(()) => {
                            eprintln!("mounted the guest's home at `{}`", home.point.display());
                            self.held = Some(home);
                            self.refused = None;
                        }
                        Err(error) => self.refuse(&error),
                    }
                }
            }
        }
    }

    /// Logs a failure, once until it changes.
    fn refuse(&mut self, error: &Error) {
        let message = chain(error);
        if self.refused.as_ref() != Some(&message) {
            eprintln!("{message}");
            self.refused = Some(message);
        }
    }
}

/// Runs the Mac's commands for a `Home`.
pub trait Run {
    /// Runs `command` to its end or for `limit`, and returns its status and output.
    ///
    /// # Errors
    ///
    /// A command that could not be started, `TimedOut` for one killed at `limit`, and
    /// `Interrupted` for one that was not started or was killed for another reason. A killed
    /// command may have done what it was run for.
    fn run(&self, command: Command, limit: Duration) -> io::Result<Output>;
}

/// Runs each command as a child process, until `.0` is set: then no command is started, and one
/// that runs is killed.
pub struct Children<'a>(pub &'a AtomicBool);

impl Run for Children<'_> {
    fn run(&self, command: Command, limit: Duration) -> io::Result<Output> {
        run(command, limit, self.0)
    }
}

/// The mount of the guest's home at a mount point on the Mac.
///
/// Whether the home is mounted is what the Mac's listing says (`mounted`), after every command:
/// a mount is there when the point is listed, whatever became of `mount_smbfs`, and it is gone
/// when the point is no longer listed, whatever `diskutil` answered.
///
/// Every question about the point and every change to it is a command with a limit (`Run`): a
/// file-system call on a point whose server is gone blocks its thread for as long as the kernel
/// likes, and a thread cannot be killed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    /// `~/<name>`
    pub point: PathBuf,
    /// The SMB share's name: the guest's name.
    pub share: String,
}

impl Home {
    /// Whether a file system is mounted at the point, by `/sbin/mount`'s listing, which is read
    /// from the kernel's table without asking any file system.
    ///
    /// # Errors
    ///
    /// `Error::Unlisted`, when the listing could not be had.
    pub fn mounted(&self, run: &dyn Run) -> Result<bool, Error> {
        let listing = run
            .run(Command::new("/sbin/mount"), LIST)
            .map_err(Error::Unlisted)?;
        let point = resolved(&self.point);
        Ok(listed(&String::from_utf8_lossy(&listing.stdout), &point))
    }

    /// Mounts `//guest:@127.0.0.1:<port>/<share>` at the point with `mount_smbfs -N -o
    /// nobrowse,soft` (never asking for a password), creating the point. A file system already
    /// mounted there, which an earlier run left, is unmounted first (`clear`). The home is
    /// mounted when the Mac lists it after `mount_smbfs`, also when that was killed.
    ///
    /// # Errors
    ///
    /// A point that holds files is left alone: `Error::Occupied`. A point that cannot be listed
    /// within `LIST`, also after an unmount by force, is not mounted: `Error::Dead`. A mount
    /// that takes longer than `MOUNT` is killed: `Error::TimedOut`. After an error the empty
    /// point is removed.
    pub fn mount(&self, port: u16, run: &dyn Run) -> Result<(), Error> {
        let failed = |source| Error::Io {
            point: self.point.clone(),
            source,
        };
        let timed_out = |error: &io::Error| error.kind() == io::ErrorKind::TimedOut;
        self.clear(run)?;
        let entries = || run.run(command("ls", &["-A"], &self.point), LIST);
        let entries = entries().or_else(|error| {
            if !timed_out(&error) {
                return Err(failed(error));
            }
            // The point does not answer though nothing is listed there.
            let _ = run.run(unmount(&self.point), UNMOUNTS);
            entries().map_err(|error| match timed_out(&error) {
                true => Error::Dead(self.point.clone()),
                false => failed(error),
            })
        })?;
        if !entries.stdout.is_empty() {
            return Err(Error::Occupied(self.point.clone()));
        }
        let result = run
            .run(command("mkdir", &["-p"], &self.point), LIST)
            .and_then(|_| run.run(mount_smbfs(port, &self.share, &self.point), MOUNT));
        if self.mounted(run).unwrap_or(false) {
            return Ok(());
        }
        let _ = run.run(command("rmdir", &[], &self.point), LIST);
        Err(match result {
            Ok(output) => Error::Refused {
                point: self.point.clone(),
                status: output.status,
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            },
            Err(error) if timed_out(&error) => Error::TimedOut(self.point.clone()),
            Err(error) => failed(error),
        })
    }

    /// Unmounts the file system the Mac lists at the point, with `diskutil unmount force`: the
    /// one unmount the Mac permits the owner (`umount` answers "Operation not permitted", after
    /// waiting on the server; killed while it waits, it holds up every unmount after it).
    ///
    /// # Errors
    ///
    /// `Error::Mounted` when the point is listed afterwards, and `Error::Unlisted`.
    fn clear(&self, run: &dyn Run) -> Result<(), Error> {
        if !self.mounted(run)? {
            return Ok(());
        }
        let command = unmount(&self.point);
        let program = command.get_program().display().to_string();
        let said = match run.run(command, UNMOUNTS) {
            Ok(output) => format!(
                "`{program}`: {}",
                said(&output.status, &String::from_utf8_lossy(&output.stderr))
            ),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => format!("{error}; {CONSENT}"),
            Err(error) => error.to_string(),
        };
        match self.mounted(run)? {
            false => Ok(()),
            true => Err(Error::Mounted {
                point: self.point.clone(),
                said,
            }),
        }
    }

    /// Unmounts the point (`clear`) and removes the empty mount point, within two listings, the
    /// unmount and `rmdir` (11 s). The Mac does not list the point afterwards.
    ///
    /// # Errors
    ///
    /// Those of `clear`: the point is, or may be, mounted still.
    pub fn unmount(&self, run: &dyn Run) -> Result<(), Error> {
        self.clear(run)?;
        let _ = run.run(command("rmdir", &[], &self.point), LIST);
        Ok(())
    }
}

/// `point` as the Mac lists it: with its directory's symbolic links resolved. The point itself
/// is not asked.
fn resolved(point: &Path) -> PathBuf {
    point
        .parent()
        .and_then(|directory| fs::canonicalize(directory).ok())
        .zip(point.file_name())
        .map_or_else(
            || point.to_owned(),
            |(directory, name)| directory.join(name),
        )
}

/// Runs `command` with its output captured; after `limit` it is killed and the run fails with
/// `TimedOut`. Once `ended` is set the command is not started, or is killed, and the run fails
/// with `Interrupted`. A killed command is waited for `KILL`, and a pipe a child of the command
/// keeps open not past the limit.
fn run(mut command: Command, limit: Duration, ended: &AtomicBool) -> io::Result<Output> {
    fn read(pipe: Option<impl Read + Send + 'static>) -> Receiver<Vec<u8>> {
        let (sender, bytes) = mpsc::channel();
        thread::spawn(move || {
            let mut read = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut read);
            }
            let _ = sender.send(read);
        });
        bytes
    }
    let stopped = |command: &Command| {
        ended.load(Ordering::Relaxed).then(|| {
            let program = command.get_program().display();
            io::Error::new(
                io::ErrorKind::Interrupted,
                format!("`{program}` was stopped"),
            )
        })
    };
    if let Some(error) = stopped(&command) {
        return Err(error);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (stdout, stderr) = (read(child.stdout.take()), read(child.stderr.take()));
    let deadline = Instant::now() + limit;
    let left = || deadline.saturating_duration_since(Instant::now());
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Output {
                status,
                stdout: stdout.recv_timeout(left()).unwrap_or_default(),
                stderr: stderr.recv_timeout(left()).unwrap_or_default(),
            });
        }
        let error = stopped(&command).or_else(|| {
            left().is_zero().then(|| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "`{}` timed out after {} s",
                        command.get_program().display(),
                        limit.as_secs_f32()
                    ),
                )
            })
        });
        if let Some(error) = error {
            let _ = child.kill();
            let killed = Instant::now();
            while child.try_wait()?.is_none() {
                if killed.elapsed() >= KILL {
                    thread::spawn(move || child.wait());
                    return Err(io::Error::new(
                        error.kind(),
                        format!("{error} and has not died"),
                    ));
                }
                thread::sleep(POLL);
            }
            return Err(error);
        }
        thread::sleep(POLL.min(left()));
    }
}

/// Whether `/sbin/mount`'s `listing` has a file system mounted at `point`.
fn listed(listing: &str, point: &Path) -> bool {
    let needle = format!(" on {} (", point.display());
    listing.lines().any(|line| line.contains(&needle))
}

/// `program`, found on `PATH`, with `arguments` and then `point`.
fn command(program: &str, arguments: &[&str], point: &Path) -> Command {
    let mut command = Command::new(program);
    command.args(arguments).arg("--").arg(point);
    command
}

fn mount_smbfs(port: u16, share: &str, point: &Path) -> Command {
    let mut command = Command::new("/sbin/mount_smbfs");
    command
        .args(["-N", "-o", "nobrowse,soft"])
        .arg(format!("//guest:@127.0.0.1:{port}/{share}"))
        .arg(point);
    command
}

fn unmount(point: &Path) -> Command {
    let mut command = Command::new("/usr/sbin/diskutil");
    command.args(["unmount", "force"]).arg(point);
    command
}

/// What a failed command said, on one line: the non-empty lines of its standard error, trimmed
/// and joined with `; `, or its exit status when it wrote none.
fn said(status: &ExitStatus, stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        status.to_string()
    } else {
        lines.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::ffi::OsStr;
    use std::os::unix::process::ExitStatusExt;
    use std::rc::Rc;

    use proptest::prelude::*;

    use std::net::TcpStream;
    use std::os::unix::net::UnixStream;

    use super::*;

    /// Never set.
    static RUNS: AtomicBool = AtomicBool::new(false);

    /// How a faked command ends.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Ends {
        /// It does what it is run for and exits 0.
        Works,
        /// It exits 0 and has done nothing.
        Lies,
        /// It exits 1 with `Operation not permitted` and has done nothing.
        Refuses,
        /// It is killed with this error, having done nothing.
        Killed(io::ErrorKind),
        /// It is killed with this error as it does what it is run for.
        KilledDone(io::ErrorKind),
    }

    /// The Mac's mount table and the commands that change it, faked; `ls`, `mkdir` and `rmdir`
    /// are run.
    struct Mac {
        /// The points mounted, shared between the fakes of one Mac.
        table: Rc<RefCell<Vec<PathBuf>>>,
        mount_smbfs: Ends,
        diskutil: Ends,
        /// `/sbin/mount`, when it cannot be run.
        unlisted: bool,
        /// Set by a command killed with `Interrupted`: no command is started after it.
        ended: Cell<bool>,
        /// The programs run.
        calls: RefCell<Vec<String>>,
    }

    impl Mac {
        fn new() -> Mac {
            Mac {
                table: Rc::default(),
                mount_smbfs: Ends::Works,
                diskutil: Ends::Works,
                unlisted: false,
                ended: Cell::new(false),
                calls: RefCell::default(),
            }
        }

        /// Another process on the same Mac.
        fn again(&self) -> Mac {
            Mac {
                table: self.table.clone(),
                ..Mac::new()
            }
        }

        fn lists(&self, home: &Home) -> bool {
            self.table.borrow().contains(&home.point)
        }

        fn calls(&self) -> Vec<String> {
            self.calls.take()
        }
    }

    impl Run for Mac {
        fn run(&self, command: Command, limit: Duration) -> io::Result<Output> {
            let killed = |kind| Err(io::Error::new(kind, "killed"));
            if self.ended.get() {
                return killed(io::ErrorKind::Interrupted);
            }
            let program = Path::new(command.get_program());
            let name = program.file_name().unwrap().to_str().unwrap().to_owned();
            self.calls.borrow_mut().push(name.clone());
            let point = command.get_args().last().map(PathBuf::from);
            let (ends, change): (Ends, fn(&mut Vec<PathBuf>, PathBuf)) = match name.as_str() {
                "mount" if self.unlisted => return killed(io::ErrorKind::NotFound),
                "mount" => {
                    let listing: String = self
                        .table
                        .borrow()
                        .iter()
                        .map(|point| {
                            let point = resolved(point);
                            format!("//guest:@127.0.0.1:1/dev on {} (smbfs)\n", point.display())
                        })
                        .collect();
                    return Ok(Output {
                        status: ExitStatus::from_raw(0),
                        stdout: listing.into_bytes(),
                        stderr: Vec::new(),
                    });
                }
                "mount_smbfs" => (self.mount_smbfs, |table, point| table.push(point)),
                "diskutil" => (self.diskutil, |table, point| {
                    table.retain(|at| *at != point)
                }),
                _ => return run(command, limit, &RUNS),
            };
            if matches!(ends, Ends::Works | Ends::KilledDone(_)) {
                change(&mut self.table.borrow_mut(), point.unwrap());
            }
            let exit = |code: i32, stderr: &str| {
                Ok(Output {
                    status: ExitStatus::from_raw(code << 8),
                    stdout: Vec::new(),
                    stderr: stderr.into(),
                })
            };
            match ends {
                Ends::Works | Ends::Lies => exit(0, ""),
                Ends::Refuses => exit(1, &format!("{name}: Operation not permitted\n")),
                Ends::Killed(kind) | Ends::KilledDone(kind) => {
                    self.ended.set(kind == io::ErrorKind::Interrupted);
                    killed(kind)
                }
            }
        }
    }

    fn home(dir: &Path) -> Home {
        Home {
            point: dir.join("dev"),
            share: "dev".into(),
        }
    }

    fn arguments(command: &Command) -> Vec<&OsStr> {
        command.get_args().collect()
    }

    #[test]
    fn step_follows_the_configuration_and_the_listing() {
        for (wanted, held, ready, expected) in [
            (true, None, true, Step::Mount),
            (true, None, false, Step::Keep),
            (true, Some(true), true, Step::Keep),
            (true, Some(false), true, Step::Unmount),
            (true, Some(false), false, Step::Unmount),
            (false, Some(true), true, Step::Unmount),
            (false, Some(false), false, Step::Unmount),
            (false, None, true, Step::Keep),
        ] {
            assert_eq!(
                step(wanted, held, ready),
                expected,
                "{wanted} {held:?} {ready}"
            );
        }
    }

    #[test]
    fn listed_finds_a_point_with_a_space() {
        let listing = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
            //guest@127.0.0.1:40445/dev on /Users/dyl/my dev (smbfs, nodev, nosuid, mounted by dyl)\n";
        assert!(listed(listing, Path::new("/Users/dyl/my dev")));
        assert!(!listed(listing, Path::new("/Users/dyl/my")));
        assert!(!listed(listing, Path::new("/Users/dyl/dev")));
        assert!(!listed("", Path::new("/Users/dyl/my dev")));
    }

    #[test]
    fn mount_smbfs_names_the_share_through_the_port() {
        let command = mount_smbfs(40445, "dev", Path::new("/Users/dyl/my dev"));
        assert_eq!(command.get_program(), "/sbin/mount_smbfs");
        assert_eq!(
            arguments(&command),
            [
                "-N",
                "-o",
                "nobrowse,soft",
                "//guest:@127.0.0.1:40445/dev",
                "/Users/dyl/my dev"
            ]
        );
    }

    #[test]
    fn the_unmount_is_diskutils_by_force() {
        let force = unmount(Path::new("/Users/dyl/dev"));
        assert_eq!(force.get_program(), "/usr/sbin/diskutil");
        assert_eq!(arguments(&force), ["unmount", "force", "/Users/dyl/dev"]);
    }

    /// The Mac lists a point under a symbolic link by the directory the link names.
    #[test]
    fn a_point_is_listed_with_its_directory_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap().join("real");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
        assert_eq!(resolved(&dir.path().join("link/dev")), real.join("dev"));
        assert_eq!(resolved(&real.join("dev")), real.join("dev"));
        let missing = dir.path().join("missing/dev");
        assert_eq!(resolved(&missing), missing);
        let mac = Mac::new();
        let home = home(&dir.path().join("link"));
        home.mount(40445, &mac).unwrap();
        assert!(home.mounted(&mac).unwrap());
        home.unmount(&mac).unwrap();
        assert!(!mac.lists(&home));
    }

    #[test]
    fn a_mount_and_an_unmount_run_these_commands() {
        let dir = tempfile::tempdir().unwrap();
        let (mac, home) = (Mac::new(), home(dir.path()));
        home.mount(40445, &mac).unwrap();
        assert_eq!(
            mac.calls(),
            ["mount", "ls", "mkdir", "mount_smbfs", "mount"]
        );
        assert!(mac.lists(&home) && home.point.is_dir());
        home.unmount(&mac).unwrap();
        assert_eq!(mac.calls(), ["mount", "diskutil", "mount", "rmdir"]);
        assert!(!mac.lists(&home) && !home.point.exists());
        // Nothing mounted: nothing unmounted.
        home.unmount(&mac).unwrap();
        assert_eq!(mac.calls(), ["mount", "rmdir"]);
    }

    /// `mount_smbfs` killed at its limit as the mount was made: the home is mounted.
    #[test]
    fn a_mount_made_as_its_command_was_killed_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let mac = Mac {
            mount_smbfs: Ends::KilledDone(io::ErrorKind::TimedOut),
            ..Mac::new()
        };
        let (home, smb) = (home(dir.path()), smb());
        let mut mount = Mount::default();
        mount.tick(Some(home.clone()), true, &smb, &mac);
        assert_eq!((&mount.held, &mount.refused), (&Some(home.clone()), &None));
        mount.tick(None, true, &smb, &mac);
        assert!(mount.held.is_none() && !mac.lists(&home));
    }

    /// The stop ends the ticker as `mount_smbfs` makes the mount: the tick learns nothing more,
    /// and the stop's unmount finds the mount in the listing.
    #[test]
    fn a_mount_made_as_the_tick_was_ended_is_unmounted_by_the_stop() {
        let dir = tempfile::tempdir().unwrap();
        let tick = Mac {
            mount_smbfs: Ends::KilledDone(io::ErrorKind::Interrupted),
            ..Mac::new()
        };
        let (home, smb) = (home(dir.path()), smb());
        let mut mount = Mount::default();
        mount.tick(Some(home.clone()), true, &smb, &tick);
        assert_eq!(mount.held, None);
        assert_eq!(tick.calls(), ["mount", "ls", "mkdir", "mount_smbfs"]);
        assert!(tick.lists(&home));
        let stop = tick.again();
        home.unmount(&stop).unwrap();
        assert_eq!(stop.calls(), ["mount", "diskutil", "mount", "rmdir"]);
        assert!(!stop.lists(&home));
    }

    /// An unmount is believed from the listing alone: `diskutil` that answers 0, is refused or
    /// is killed with the point listed still has failed, and says what it said.
    #[test]
    fn an_unmount_that_leaves_the_point_listed_has_failed() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(dir.path());
        for (diskutil, said) in [
            (Ends::Lies, "`/usr/sbin/diskutil`: exit status: 0"),
            (
                Ends::Refuses,
                "`/usr/sbin/diskutil`: diskutil: Operation not permitted",
            ),
            (
                Ends::Killed(io::ErrorKind::TimedOut),
                &format!("killed; {CONSENT}"),
            ),
        ] {
            let mac = Mac {
                diskutil,
                ..Mac::new()
            };
            mac.table.borrow_mut().push(home.point.clone());
            let error = home.unmount(&mac).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("`{}` is still mounted: {said}", home.point.display())
            );
            assert_eq!(mac.calls(), ["mount", "diskutil", "mount"]);
            // A mount does not start over a file system it cannot unmount, and backs off.
            let result = home.mount(40445, &mac);
            assert!(matches!(result, Err(Error::Mounted { .. })));
            assert_eq!(backoff(&result, false), Some(BACKOFF[0]));
        }
        // Killed as it unmounted: the listing says so.
        let mac = Mac {
            diskutil: Ends::KilledDone(io::ErrorKind::TimedOut),
            ..Mac::new()
        };
        mac.table.borrow_mut().push(home.point.clone());
        home.unmount(&mac).unwrap();

        let unlisted = Mac {
            unlisted: true,
            ..mac.again()
        };
        let error = home.unmount(&unlisted).unwrap_err();
        assert!(matches!(error, Error::Unlisted(_)), "{error}");
        assert_eq!(unlisted.calls(), ["mount"]);
    }

    /// A mount an earlier run left, its server gone, is unmounted before the mount.
    #[test]
    fn a_mount_clears_what_an_earlier_run_left() {
        let dir = tempfile::tempdir().unwrap();
        let (mac, home) = (Mac::new(), home(dir.path()));
        mac.table.borrow_mut().push(home.point.clone());
        home.mount(40445, &mac).unwrap();
        assert_eq!(
            mac.calls(),
            [
                "mount",
                "diskutil",
                "mount",
                "ls",
                "mkdir",
                "mount_smbfs",
                "mount"
            ]
        );
        assert!(mac.lists(&home));
    }

    /// A tick whose unmount fails holds the mount, logs once and unmounts again the next tick.
    #[test]
    fn a_tick_holds_a_mount_it_could_not_unmount() {
        let dir = tempfile::tempdir().unwrap();
        let (home, smb) = (home(dir.path()), smb());
        let stuck = Mac {
            diskutil: Ends::Refuses,
            ..Mac::new()
        };
        let mut mount = Mount::default();
        mount.tick(Some(home.clone()), true, &smb, &stuck);
        assert_eq!(mount.held, Some(home.clone()));
        for _ in 0..2 {
            mount.tick(None, true, &smb, &stuck);
            assert_eq!(mount.held, Some(home.clone()));
            assert!(mount.refused.as_ref().unwrap().contains("is still mounted"));
        }
        mount.tick(None, true, &smb, &stuck.again());
        assert_eq!(mount.held, None);
        assert!(!stuck.lists(&home));
    }

    fn ends() -> impl Strategy<Value = Ends> {
        let kind = prop_oneof![
            Just(io::ErrorKind::TimedOut),
            Just(io::ErrorKind::Interrupted)
        ];
        prop_oneof![
            Just(Ends::Works),
            Just(Ends::Lies),
            Just(Ends::Refuses),
            kind.clone().prop_map(Ends::Killed),
            kind.prop_map(Ends::KilledDone),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// However the commands end, a mount succeeds exactly when the Mac then lists the
        /// point, an unmount succeeds only when it does not, and, the tick's commands ended at
        /// any command, an unmount by a process whose commands work leaves the point unlisted.
        #[test]
        fn the_listing_decides(
            (mount_smbfs, diskutil) in (ends(), ends()),
            left: bool,
            unlisted: bool,
        ) {
            let dir = tempfile::tempdir().unwrap();
            let home = home(dir.path());
            let mac = Mac { mount_smbfs, diskutil, unlisted, ..Mac::new() };
            if left {
                mac.table.borrow_mut().push(home.point.clone());
            }
            let mounted = home.mount(40445, &mac);
            if mounted.is_ok() {
                prop_assert!(mac.lists(&home));
            } else if !mac.ended.get() && !unlisted {
                prop_assert_eq!(
                    mac.lists(&home),
                    matches!(mounted, Err(Error::Mounted { .. })),
                    "{:?}", mounted
                );
            }
            let unmounted = home.unmount(&mac);
            prop_assert!(unmounted.is_err() || !mac.lists(&home));
            if !mac.ended.get() && !unlisted {
                prop_assert_eq!(unmounted.is_ok(), !mac.lists(&home));
            }
            let stop = mac.again();
            prop_assert!(home.unmount(&stop).is_ok());
            prop_assert!(!stop.lists(&home));
        }
    }

    #[test]
    fn mount_makes_a_missing_or_empty_point_and_removes_it_when_the_mount_fails() {
        let dir = tempfile::tempdir().unwrap();
        let refuses = Mac {
            mount_smbfs: Ends::Refuses,
            ..Mac::new()
        };
        for point in [dir.path().join("missing"), dir.path().join("my dev")] {
            let home = Home {
                point,
                share: "dev".into(),
            };
            assert!(matches!(
                home.mount(40445, &refuses),
                Err(Error::Refused { .. })
            ));
            assert!(!home.point.exists());
            fs::create_dir(&home.point).unwrap();
            assert!(matches!(
                home.mount(40445, &refuses),
                Err(Error::Refused { .. })
            ));
            assert!(!home.point.exists());
        }
    }

    #[test]
    fn unmount_removes_only_an_empty_point() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home {
            point: dir.path().join("-dev"),
            share: "dev".into(),
        };
        home.unmount(&Mac::new()).unwrap();
        fs::create_dir(&home.point).unwrap();
        home.unmount(&Mac::new()).unwrap();
        assert!(!home.point.exists());
        fs::create_dir(&home.point).unwrap();
        fs::write(home.point.join(".hidden"), "kept").unwrap();
        home.unmount(&Mac::new()).unwrap();
        assert!(home.point.join(".hidden").exists());
        assert!(matches!(
            home.mount(40445, &Mac::new()),
            Err(Error::Occupied(_))
        ));
    }

    #[test]
    fn mount_leaves_an_occupied_point_alone() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("file"), "kept").unwrap();
        let home = Home {
            point: dir.path().to_owned(),
            share: "dev".into(),
        };
        assert!(matches!(
            home.mount(40445, &Mac::new()),
            Err(Error::Occupied(_))
        ));
        assert_eq!(fs::read_to_string(dir.path().join("file")).unwrap(), "kept");
    }

    /// A forward on a loopback port to a guest that closes each connection when its client does.
    fn smb() -> Forward {
        forward::serve(Listen::Tcp("127.0.0.1:0".parse().unwrap()), || {
            let (ours, mut guest) = UnixStream::pair()?;
            thread::spawn(move || io::copy(&mut guest, &mut io::sink()));
            Ok(ours)
        })
        .unwrap()
    }

    #[test]
    fn a_tick_mounts_once_the_guest_answers_and_holds_a_refusal() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("file"), "kept").unwrap();
        let home = Home {
            point: dir.path().to_owned(),
            share: "dev".into(),
        };
        let smb = smb();
        let mut mount = Mount::default();
        mount.tick(None, true, &smb, &Mac::new());
        mount.tick(Some(home.clone()), false, &smb, &Mac::new());
        assert_eq!(mount.refused, None);
        mount.tick(Some(home.clone()), true, &smb, &Mac::new());
        let refused = mount.refused.clone().unwrap();
        assert!(refused.contains("holds files"), "{refused}");
        assert_eq!((&mount.held, mount.retry), (&None, None));
        // The same refusal next tick is the one already logged; a point that holds files is
        // tried again at once.
        mount.tick(Some(home), true, &smb, &Mac::new());
        assert_eq!(mount.refused, Some(refused));
        assert_eq!(mount.retry, None);
        assert_eq!(fs::read_to_string(dir.path().join("file")).unwrap(), "kept");
    }

    /// The listing, a spawned `/sbin/mount`, is asked only once the mount's connection is gone.
    /// This machine lists no such mount, so a held mount lasts exactly as long as the forward
    /// carries a connection.
    #[test]
    fn a_held_mount_is_there_while_its_connection_is_carried() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home {
            point: dir.path().join("dev"),
            share: "dev".into(),
        };
        assert!(!home.mounted(&Mac::new()).unwrap());
        let smb = smb();
        let mut mount = Mount {
            held: Some(home.clone()),
            ..Mount::default()
        };
        let connection = TcpStream::connect(smb.address().unwrap()).unwrap();
        let asked = Instant::now();
        while smb.carried() == 0 {
            assert!(asked.elapsed() < Duration::from_secs(5));
            thread::yield_now();
        }
        for _ in 0..3 {
            mount.tick(Some(home.clone()), true, &smb, &Mac::new());
            assert_eq!(mount.held, Some(home.clone()));
        }
        drop(connection);
        while smb.carried() != 0 {
            assert!(asked.elapsed() < Duration::from_secs(5));
            thread::yield_now();
        }
        mount.tick(Some(home.clone()), true, &smb, &Mac::new());
        assert_eq!(mount.held, None);
    }

    #[test]
    fn run_kills_a_command_at_its_limit() {
        let started = Instant::now();
        let error = run(
            {
                let mut sleep = Command::new("sleep");
                sleep.arg("10");
                sleep
            },
            Duration::from_millis(60),
            &RUNS,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "`sleep` timed out after 0.06 s");
        assert!(started.elapsed() < Duration::from_secs(2));

        let mut echo = Command::new("echo");
        echo.arg("listed");
        let output = run(echo, Duration::from_secs(5), &RUNS).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"listed\n");
    }

    #[test]
    fn run_kills_a_command_once_ended_and_starts_none_after() {
        let ended = Arc::new(AtomicBool::new(false));
        let sleep = || {
            let mut sleep = Command::new("sleep");
            sleep.arg("10");
            sleep
        };
        let ends = thread::spawn({
            let ended = ended.clone();
            move || {
                thread::sleep(Duration::from_millis(30));
                ended.store(true, Ordering::Relaxed);
            }
        });
        let started = Instant::now();
        let error = run(sleep(), Duration::from_secs(10), &ended).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(error.to_string(), "`sleep` was stopped");
        assert!(started.elapsed() < Duration::from_secs(2));
        ends.join().unwrap();

        let dir = tempfile::tempdir().unwrap();
        let mut touch = Command::new("touch");
        touch.arg(dir.path().join("file"));
        let error = run(touch, Duration::from_secs(5), &ended).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(!dir.path().join("file").exists());
        // Nor does a mount make its point.
        let home = Home {
            point: dir.path().join("dev"),
            share: "dev".into(),
        };
        let result = home.mount(40445, &Children(&ended));
        assert!(matches!(result, Err(Error::Unlisted(_))), "{result:?}");
        assert!(!home.point.exists());
    }

    /// Output larger than a pipe holds is read while the command runs.
    #[test]
    fn run_reads_more_than_a_pipe_holds() {
        let mut yes = Command::new("sh");
        yes.args([
            "-c",
            "head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2",
        ]);
        let output = run(yes, Duration::from_secs(5), &RUNS).unwrap();
        assert_eq!(
            (output.stdout.len(), output.stderr.len()),
            (300_000, 300_000)
        );
    }

    /// A child of the command that outlives it and keeps its pipes open does not hold the run
    /// past the limit.
    #[test]
    fn run_does_not_wait_for_a_pipe_left_open() {
        let mut shell = Command::new("sh");
        shell.args(["-c", "sleep 10 & echo started"]);
        let started = Instant::now();
        let output = run(shell, Duration::from_millis(300), &RUNS).unwrap();
        assert!(output.status.success());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_refused_mount_says_what_mount_smbfs_said_or_its_status() {
        let refused = |stderr: &str| Error::Refused {
            point: "/Users/dyl/dev".into(),
            status: ExitStatus::from_raw(68 << 8),
            stderr: stderr.into(),
        };
        assert_eq!(
            refused("mount_smbfs: server rejected\n  try again \n\n").to_string(),
            "mount of `/Users/dyl/dev` refused: mount_smbfs: server rejected; try again"
        );
        assert_eq!(
            refused(" \n").to_string(),
            "mount of `/Users/dyl/dev` refused: exit status: 68"
        );
    }

    /// Each command on the point that is killed at its limit names the consent it most likely
    /// waited for.
    #[test]
    fn a_timeout_on_the_point_names_the_consent_for_network_volumes() {
        assert!(CONSENT.contains("Privacy & Security > Files & Folders (Network Volumes)"));
        assert!(CONSENT.contains("Full Disk Access"));
        for error in [Error::TimedOut, Error::Dead] {
            let message = error("/Users/dyl/dev".into()).to_string();
            assert!(message.ends_with(CONSENT), "{message}");
        }
    }

    #[test]
    fn only_a_timeout_backs_off_and_longer_the_second_time() {
        let occupied = || Err(Error::Occupied("/Users/dyl/dev".into()));
        for timed_out in [Error::TimedOut, Error::Dead] {
            let timed_out = || Err(timed_out("/Users/dyl/dev".into()));
            assert_eq!(backoff(&timed_out(), false), Some(BACKOFF[0]));
            assert_eq!(backoff(&timed_out(), true), Some(BACKOFF[1]));
        }
        assert!(BACKOFF[0] < BACKOFF[1]);
        for waited in [false, true] {
            assert_eq!(backoff(&Ok(()), waited), None);
            assert_eq!(backoff(&occupied(), waited), None);
        }
    }
}
