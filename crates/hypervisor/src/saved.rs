//! A stopped guest's machine state on disk: `machine.vzsave` and, beside it, the record of what
//! the state depends on (`plan::Saved`). A state is restored once.

use std::fs;
use std::io;

use hypervisor_core::config::{Config, Hardware};
use hypervisor_core::plan::{Saved, Stamp};

/// Whether the guest's saved state restores into a machine built from `hardware`: the state is
/// there, and its record names this hardware and the disk as it is now.
pub fn restorable(config: &Config, hardware: &Hardware) -> bool {
    // A record that is missing or does not read as one means there is no state to restore.
    let saved: Option<Saved> = fs::read(config.saved_record())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    saved.is_some_and(|saved| saved.restores(hardware, Stamp::of(&hardware.disk)))
        && config.saved_state().exists()
}

/// Removes the state and its record.
pub fn discard(config: &Config) {
    // Missing is as good as removed.
    let _ = fs::remove_file(config.saved_record());
    let _ = fs::remove_file(config.saved_state());
}

/// Writes the record of a state just saved from a machine built from `hardware`, whose disk is
/// no longer written.
pub fn record(config: &Config, hardware: &Hardware) -> io::Result<()> {
    let saved = Saved {
        hardware: hardware.clone(),
        disk: Stamp::of(&hardware.disk).ok_or(io::ErrorKind::NotFound)?,
    };
    fs::write(config.saved_record(), serde_json::to_vec(&saved)?)
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use hypervisor_core::config::{GIB, Host};

    use super::*;

    const HOST: Host = Host {
        cpus: 8,
        memory: 18 * GIB,
        maximum_guest_memory: 16 * GIB,
        nested_virtualization: true,
        rosetta: true,
    };

    /// A guest in `directory` with a disk, whose file adds `text`.
    fn guest(directory: &Path, text: &str) -> (Config, Hardware) {
        let text = format!("name = \"dev\"\ndirectory = {directory:?}\n{text}");
        let config = Config::parse(&text, Path::new("/Users/dyl")).unwrap();
        if !config.disk().exists() {
            fs::write(config.disk(), b"disk").unwrap();
        }
        let hardware = config.hardware(&HOST);
        (config, hardware)
    }

    /// What a stop leaves: the state and its record.
    fn save(config: &Config, hardware: &Hardware) {
        fs::write(config.saved_state(), b"state").unwrap();
        record(config, hardware).unwrap();
    }

    #[test]
    fn a_saved_state_is_restorable_until_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let (config, hardware) = guest(dir.path(), "");
        assert!(!restorable(&config, &hardware));
        save(&config, &hardware);
        assert!(restorable(&config, &hardware));
        // Looking does not consume it.
        assert!(restorable(&config, &hardware));
        discard(&config);
        assert!(!config.saved_state().exists() && !config.saved_record().exists());
        assert!(!restorable(&config, &hardware));
        // Nothing to remove is not an error.
        discard(&config);
    }

    #[test]
    fn other_hardware_does_not_restore() {
        let dir = tempfile::tempdir().unwrap();
        let (config, hardware) = guest(dir.path(), "");
        save(&config, &hardware);
        let (louder, other) = guest(dir.path(), "sound = { output = true }");
        assert!(!restorable(&louder, &other));
        assert!(restorable(&config, &hardware));
    }

    #[test]
    fn a_disk_touched_since_does_not_restore() {
        let dir = tempfile::tempdir().unwrap();
        let (config, hardware) = guest(dir.path(), "");
        save(&config, &hardware);
        // Written in place: the same inode and size, a later modification time.
        let later = SystemTime::now() + Duration::from_secs(5);
        let disk = File::options().write(true).open(config.disk()).unwrap();
        disk.set_modified(later).unwrap();
        assert!(!restorable(&config, &hardware));

        save(&config, &hardware);
        assert!(restorable(&config, &hardware));
        disk.set_len(8).unwrap();
        assert!(!restorable(&config, &hardware));

        save(&config, &hardware);
        // Replaced by a copy: another inode.
        let copy = dir.path().join("copy");
        fs::copy(config.disk(), &copy).unwrap();
        fs::rename(&copy, config.disk()).unwrap();
        assert!(!restorable(&config, &hardware));
    }

    #[test]
    fn a_state_without_a_readable_record_or_a_record_without_a_state_does_not_restore() {
        let dir = tempfile::tempdir().unwrap();
        let (config, hardware) = guest(dir.path(), "");
        save(&config, &hardware);
        fs::write(config.saved_record(), b"{\"hardware\":").unwrap();
        assert!(!restorable(&config, &hardware));
        fs::remove_file(config.saved_record()).unwrap();
        assert!(!restorable(&config, &hardware));
        save(&config, &hardware);
        fs::remove_file(config.saved_state()).unwrap();
        assert!(!restorable(&config, &hardware));
    }

    #[test]
    fn a_state_whose_disk_is_gone_has_no_record() {
        let dir = tempfile::tempdir().unwrap();
        let (config, hardware) = guest(dir.path(), "");
        fs::remove_file(config.disk()).unwrap();
        let error = record(&config, &hardware).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!config.saved_record().exists());
    }

    /// A record written before displays existed reads, as headless hardware.
    #[test]
    fn a_record_of_an_earlier_release_restores() {
        let dir = tempfile::tempdir().unwrap();
        let (config, hardware) = guest(dir.path(), "");
        save(&config, &hardware);
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(config.saved_record()).unwrap()).unwrap();
        let fields = record["hardware"].as_object_mut().unwrap();
        fields.remove("displays").unwrap();
        fields.remove("rosetta").unwrap();
        fs::write(config.saved_record(), record.to_string()).unwrap();
        assert!(restorable(&config, &hardware));
    }
}
