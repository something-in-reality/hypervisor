//! The guest's home on the Mac: an SMB mount at `~/<name>` through a loopback forward.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::forward::Forward;

/// How long `mount_smbfs` may take.
const MOUNT: Duration = Duration::from_secs(10);
/// How long `mount` and `umount` may take.
const LIST: Duration = Duration::from_secs(5);

/// The waits before mounting again after a mount timed out: after the first, then after every
/// other in a row.
const BACKOFF: [Duration; 2] = [Duration::from_secs(60), Duration::from_secs(300)];

/// Why the guest's home was not mounted.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The mount point is a directory with entries, which a mount would hide.
    #[error("`{0}` holds files; the guest's home stays unmounted")]
    Occupied(PathBuf),
    /// The mount point could not be created, or `mount_smbfs` could not be run.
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
    #[error("mount of `{0}` timed out; macOS may be asking for access to network volumes")]
    TimedOut(PathBuf),
}

/// How long the next mount waits after a mount ended with `result`: after a timeout, as when
/// macOS waits for the owner to allow access to network volumes, 60 s, and 5 minutes when the
/// mount before had `waited` too. `None`, the next mount may start at once.
fn backoff(result: &Result<(), Error>, waited: bool) -> Option<Duration> {
    match (result, waited) {
        (Err(Error::TimedOut(_)), false) => Some(BACKOFF[0]),
        (Err(Error::TimedOut(_)), true) => Some(BACKOFF[1]),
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
    pub fn tick(&mut self, wanted: Option<Home>, answered: bool, smb: &Forward) {
        if wanted.is_none() {
            self.retry = None;
        }
        let waiting = self.retry.is_some_and(|next| Instant::now() < next);
        let listed = self
            .held
            .as_ref()
            .map(|home| smb.carried() > 0 || home.mounted());
        match step(wanted.is_some(), listed, answered && !waiting) {
            Step::Keep => {}
            Step::Unmount => {
                if let Some(home) = &wanted {
                    eprintln!(
                        "the guest's home at `{}` is no longer mounted",
                        home.point.display()
                    );
                }
                self.unmount();
            }
            Step::Mount => {
                if let (Some(home), Some(address)) = (wanted, smb.address()) {
                    self.mount(home, address.port());
                }
            }
        }
    }

    fn mount(&mut self, home: Home, port: u16) {
        let result = home.mount(port);
        self.retry = backoff(&result, self.retry.is_some()).map(|wait| Instant::now() + wait);
        match result {
            Ok(()) => {
                eprintln!("mounted the guest's home at `{}`", home.point.display());
                self.held = Some(home);
                self.refused = None;
            }
            Err(error) => {
                let message = crate::chain(&error);
                if self.refused.as_ref() != Some(&message) {
                    eprintln!("{message}");
                    self.refused = Some(message);
                }
            }
        }
    }

    /// Unmounts the mount this run made.
    pub fn unmount(&mut self) {
        if let Some(home) = self.held.take() {
            home.unmount();
        }
    }
}

/// The mount of the guest's home at a mount point on the Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    /// `~/<name>`
    pub point: PathBuf,
    /// The SMB share's name: the guest's name.
    pub share: String,
}

impl Home {
    /// Whether a file system is mounted at the point, by `/sbin/mount`'s listing.
    pub fn mounted(&self) -> bool {
        run(Command::new("/sbin/mount"), LIST)
            .is_ok_and(|output| listed(&String::from_utf8_lossy(&output.stdout), &self.point))
    }

    /// Mounts `//guest:@127.0.0.1:<port>/<share>` at the point with `mount_smbfs -N -o
    /// nobrowse,soft` (never asking for a password), creating the point.
    ///
    /// # Errors
    ///
    /// A point that holds files is left alone: `Error::Occupied`. A mount that takes longer
    /// than `MOUNT` is killed: `Error::TimedOut`. After every other error the empty point is
    /// removed.
    pub fn mount(&self, port: u16) -> Result<(), Error> {
        if occupied(&self.point) {
            return Err(Error::Occupied(self.point.clone()));
        }
        let failed = |source| Error::Io {
            point: self.point.clone(),
            source,
        };
        fs::create_dir_all(&self.point).map_err(failed)?;
        let error = match run(mount_smbfs(port, &self.share, &self.point), MOUNT) {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => Error::Refused {
                point: self.point.clone(),
                status: output.status,
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            },
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                Error::TimedOut(self.point.clone())
            }
            Err(error) => failed(error),
        };
        let _ = fs::remove_dir(&self.point);
        Err(error)
    }

    /// Unmounts the point, by force when a file is open, and removes the empty mount point. Also
    /// clears a mount a killed run left. `mount` and each `umount` may take 5 s.
    pub fn unmount(&self) {
        if self.mounted() {
            let unmounted =
                run(umount(&self.point, false), LIST).is_ok_and(|output| output.status.success());
            if !unmounted {
                let _ = run(umount(&self.point, true), LIST);
            }
        }
        let _ = fs::remove_dir(&self.point);
    }
}

/// Runs `command` with its output captured; after `limit` it is killed and the run fails with
/// `TimedOut`.
fn run(mut command: Command, limit: Duration) -> io::Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + limit;
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "`{}` timed out after {} s",
                    command.get_program().display(),
                    limit.as_secs_f32()
                ),
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output()
}

/// Whether `/sbin/mount`'s `listing` has a file system mounted at `point`.
fn listed(listing: &str, point: &Path) -> bool {
    let needle = format!(" on {} (", point.display());
    listing.lines().any(|line| line.contains(&needle))
}

/// Whether `point` is a directory that holds any entry.
fn occupied(point: &Path) -> bool {
    fs::read_dir(point).is_ok_and(|mut entries| entries.next().is_some())
}

fn mount_smbfs(port: u16, share: &str, point: &Path) -> Command {
    let mut command = Command::new("/sbin/mount_smbfs");
    command
        .args(["-N", "-o", "nobrowse,soft"])
        .arg(format!("//guest:@127.0.0.1:{port}/{share}"))
        .arg(point);
    command
}

fn umount(point: &Path, force: bool) -> Command {
    let mut command = Command::new("/sbin/umount");
    if force {
        command.arg("-f");
    }
    command.arg(point);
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
    use std::ffi::OsStr;
    use std::net::TcpStream;
    use std::os::unix::net::UnixStream;

    use super::*;
    use crate::forward::{self, Listen};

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
    fn umount_forces_on_request() {
        let point = Path::new("/Users/dyl/dev");
        assert_eq!(umount(point, false).get_program(), "/sbin/umount");
        assert_eq!(arguments(&umount(point, false)), ["/Users/dyl/dev"]);
        assert_eq!(arguments(&umount(point, true)), ["-f", "/Users/dyl/dev"]);
    }

    #[test]
    fn occupied_points() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!occupied(&dir.path().join("missing")));
        assert!(!occupied(dir.path()));
        fs::write(dir.path().join("file"), "").unwrap();
        assert!(occupied(dir.path()));
    }

    #[test]
    fn mount_leaves_an_occupied_point_alone() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("file"), "kept").unwrap();
        let home = Home {
            point: dir.path().to_owned(),
            share: "dev".into(),
        };
        assert!(matches!(home.mount(40445), Err(Error::Occupied(_))));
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
        mount.tick(None, true, &smb);
        mount.tick(Some(home.clone()), false, &smb);
        assert_eq!(mount.refused, None);
        mount.tick(Some(home.clone()), true, &smb);
        let refused = mount.refused.clone().unwrap();
        assert!(refused.contains("holds files"), "{refused}");
        assert_eq!((&mount.held, mount.retry), (&None, None));
        // The same refusal next tick is the one already logged; a point that holds files is
        // tried again at once.
        mount.tick(Some(home), true, &smb);
        assert_eq!(mount.refused, Some(refused));
        assert_eq!(mount.retry, None);
        mount.unmount();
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
        assert!(!home.mounted());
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
            mount.tick(Some(home.clone()), true, &smb);
            assert_eq!(mount.held, Some(home.clone()));
        }
        drop(connection);
        while smb.carried() != 0 {
            assert!(asked.elapsed() < Duration::from_secs(5));
            thread::yield_now();
        }
        mount.tick(Some(home.clone()), true, &smb);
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
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "`sleep` timed out after 0.06 s");
        assert!(started.elapsed() < Duration::from_secs(2));

        let mut echo = Command::new("echo");
        echo.arg("listed");
        let output = run(echo, Duration::from_secs(5)).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"listed\n");
    }

    #[test]
    fn a_refused_mount_says_what_mount_smbfs_said_or_its_status() {
        use std::os::unix::process::ExitStatusExt;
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

    #[test]
    fn only_a_timeout_backs_off_and_longer_the_second_time() {
        let timed_out = || Err(Error::TimedOut("/Users/dyl/dev".into()));
        let occupied = || Err(Error::Occupied("/Users/dyl/dev".into()));
        assert_eq!(backoff(&timed_out(), false), Some(BACKOFF[0]));
        assert_eq!(backoff(&timed_out(), true), Some(BACKOFF[1]));
        assert!(BACKOFF[0] < BACKOFF[1]);
        for waited in [false, true] {
            assert_eq!(backoff(&Ok(()), waited), None);
            assert_eq!(backoff(&occupied(), waited), None);
        }
    }
}
