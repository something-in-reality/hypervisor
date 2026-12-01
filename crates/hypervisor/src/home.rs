//! The guest's home on the Mac: an SMB mount at `~/<name>` through a loopback forward.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("`{0}` holds files; the guest's home stays unmounted")]
    Occupied(PathBuf),
    #[error("mount of `{point}`: {message}")]
    Mount { point: PathBuf, message: String },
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
        Command::new("/sbin/mount")
            .output()
            .is_ok_and(|output| listed(&String::from_utf8_lossy(&output.stdout), &self.point))
    }

    /// Mounts `//guest:@127.0.0.1:<port>/<share>` at the point with `mount_smbfs -o nobrowse,soft`,
    /// creating the point. A point that holds files is left alone: `Error::Occupied`.
    pub fn mount(&self, port: u16) -> Result<(), Error> {
        if occupied(&self.point) {
            return Err(Error::Occupied(self.point.clone()));
        }
        let failed = |message: String| Error::Mount {
            point: self.point.clone(),
            message,
        };
        fs::create_dir_all(&self.point).map_err(|error| failed(error.to_string()))?;
        let message = match mount_smbfs(port, &self.share, &self.point).output() {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => match one_line(&String::from_utf8_lossy(&output.stderr)) {
                line if line.is_empty() => output.status.to_string(),
                line => line,
            },
            Err(error) => error.to_string(),
        };
        let _ = fs::remove_dir(&self.point);
        Err(failed(message))
    }

    /// Unmounts the point, by force when a file is open, and removes the empty mount point. Also
    /// clears a mount a killed run left.
    pub fn unmount(&self) {
        if self.mounted() {
            let unmounted = umount(&self.point, false)
                .status()
                .is_ok_and(|status| status.success());
            if !unmounted {
                let _ = umount(&self.point, true).status();
            }
        }
        let _ = fs::remove_dir(&self.point);
    }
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
        .args(["-o", "nobrowse,soft"])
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
    fn one_line_joins_stderr() {
        assert_eq!(
            one_line("mount_smbfs: server rejected\n  try again \n\n"),
            "mount_smbfs: server rejected; try again"
        );
    }
}
