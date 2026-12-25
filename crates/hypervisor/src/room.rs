//! The space that a guest's disk image, a sparse file, has left to grow into on the Mac's disk. A write
//! that finds none fails in the guest, whose file system then takes no more.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use hypervisor_core::config::Bytes;
use rustix::fs::statvfs;

/// The free space under which a guest is paused: more than it writes between two looks.
const LEAST: u64 = 4 << 30;
/// The free space from which it goes on.
pub const ENOUGH: Bytes = Bytes(5 << 30);

/// Whether the disk image at `path` has room for what the guest writes until the next look; `paused`
/// says whether it is paused for want of it.
pub fn enough(path: &Path, paused: bool) -> io::Result<bool> {
    let image = fs::metadata(path)?;
    let volume = statvfs(path)?;
    // `st_blocks` counts in units of 512 bytes everywhere.
    let holes = image.len().saturating_sub(image.blocks() * 512);
    Ok(suffices(volume.f_bavail * volume.f_frsize, holes, paused))
}

/// The bytes that a file at `path` can take without a guest being paused for it.
pub fn beside(path: &Path) -> u64 {
    let free = statvfs(path).map_or(0, |volume| volume.f_bavail * volume.f_frsize);
    free.saturating_sub(ENOUGH.0)
}

/// Whether `free` bytes suffice an image that has `holes` bytes left to fill.
fn suffices(free: u64, holes: u64, paused: bool) -> bool {
    let least = if paused { ENOUGH.0 } else { LEAST };
    free >= least.min(holes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn a_guest_pauses_before_the_disk_is_full_and_goes_on_with_some_space_more() {
        let holes = 100 * GIB;
        assert!(suffices(LEAST, holes, false));
        assert!(!suffices(LEAST - 1, holes, false));
        assert!(!suffices(LEAST, holes, true));
        assert!(suffices(ENOUGH.0, holes, true));
    }

    #[test]
    fn an_image_needs_no_more_than_its_holes() {
        assert!(suffices(GIB, GIB, false));
        assert!(suffices(0, 0, true));
        assert!(!suffices(GIB - 1, GIB, true));
    }

    #[test]
    fn a_whole_file_needs_no_room() {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), [1; 1 << 16]).unwrap();
        file.as_file().sync_all().unwrap();
        assert!(enough(file.path(), true).unwrap());
        assert!(enough(Path::new("/missing"), false).is_err());
    }
}
