//! The guest's home on the Mac: an SMB mount at `~/<name>` through a loopback forward.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("`{0}` holds files; the guest's home stays unmounted")]
    Occupied(PathBuf),
    #[error("mount of `{point}`: {message}")]
    Mount { point: PathBuf, message: String },
}

/// The mount of a guest user's home at a mount point on the Mac.
pub struct Home {
    /// `~/<name>`
    pub point: PathBuf,
    /// The guest user, and the SMB share's name.
    pub user: String,
}

impl Home {
    /// Whether a file system is mounted at the point, by `/sbin/mount`'s listing.
    pub fn mounted(&self) -> bool {
        todo!()
    }

    /// Mounts `//guest:@127.0.0.1:<port>/<user>` at the point with `mount_smbfs -o nobrowse,soft`,
    /// creating the point. A point that holds files is left alone: `Error::Occupied`.
    pub fn mount(&self, _port: u16) -> Result<(), Error> {
        todo!()
    }

    /// Unmounts the point, by force when a file is open, and removes the empty mount point. Also
    /// clears a mount a killed run left.
    pub fn unmount(&self) {
        todo!()
    }
}
