//! The guest's home on the Mac: an SMB mount at `~/<name>` through a loopback forward.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// How long `mount_smbfs` may take.
const MOUNT: Duration = Duration::from_secs(10);
/// How long `mount` and `umount` may take.
const LIST: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("`{0}` holds files; the guest's home stays unmounted")]
    Occupied(PathBuf),
    #[error("mount of `{point}`: {message}")]
    Mount { point: PathBuf, message: String },
    #[error("mount of `{0}` timed out; macOS may be asking for access to network volumes")]
    TimedOut(PathBuf),
}

/// What a tick does with the guest's home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Keep,
    Mount,
    /// Unmount the mount this run made: the configuration no longer wants it, or the Mac no
    /// longer lists it, and the next tick mounts it again.
    Unmount,
}

/// The tick's step, from whether the configuration wants the home, whether this run holds a
/// mount (`Some`) and whether the Mac lists it, and whether a mount may start now.
pub fn step(wanted: bool, held: Option<bool>, ready: bool) -> Step {
    match (wanted, held) {
        (false, Some(_)) | (true, Some(false)) => Step::Unmount,
        (true, None) if ready => Step::Mount,
        _ => Step::Keep,
    }
}

/// The mount of the guest's home at a mount point on the Mac.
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
    /// nobrowse,soft` (never asking for a password), creating the point. A point that holds files
    /// is left alone: `Error::Occupied`. A mount that takes longer than 10 s is killed:
    /// `Error::TimedOut`.
    pub fn mount(&self, port: u16) -> Result<(), Error> {
        if occupied(&self.point) {
            return Err(Error::Occupied(self.point.clone()));
        }
        let failed = |message: String| Error::Mount {
            point: self.point.clone(),
            message,
        };
        fs::create_dir_all(&self.point).map_err(|error| failed(error.to_string()))?;
        let error = match run(mount_smbfs(port, &self.share, &self.point), MOUNT) {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => failed(match one_line(&String::from_utf8_lossy(&output.stderr)) {
                line if line.is_empty() => output.status.to_string(),
                line => line,
            }),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                Error::TimedOut(self.point.clone())
            }
            Err(error) => failed(error.to_string()),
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

/// The non-empty lines of `text`, trimmed and joined with `; `.
fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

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

    #[test]
    fn run_kills_a_command_at_its_limit() {
        let started = Instant::now();
        let error = run(
            {
                let mut sleep = Command::new("sleep");
                sleep.arg("10");
                sleep
            },
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "`sleep` timed out after 0.2 s");
        assert!(started.elapsed() < Duration::from_secs(2));

        let mut echo = Command::new("echo");
        echo.arg("listed");
        let output = run(echo, Duration::from_secs(5)).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"listed\n");
    }

    #[test]
    fn one_line_joins_stderr() {
        assert_eq!(
            one_line("mount_smbfs: server rejected\n  try again \n\n"),
            "mount_smbfs: server rejected; try again"
        );
    }
}
