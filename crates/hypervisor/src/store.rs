//! The guests of `~/.hypervisor`. A guest is a directory there that holds a `config.toml`.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::PathBuf;
use std::time::SystemTime;

use hypervisor_core::config::{self, Config};

use crate::{Error, file};

#[cfg(target_os = "macos")]
use vz::test_home;

#[cfg(not(target_os = "macos"))]
fn test_home() -> Option<PathBuf> {
    None
}

/// The guests of this user.
#[derive(Clone)]
pub struct Store {
    /// `$HYPERVISOR_HOME`, or `~/.hypervisor`, or a test build's own.
    pub directory: PathBuf,
    /// The user's home directory, or a test build's own.
    pub home: PathBuf,
}

impl Store {
    /// Opens the store, and makes its directory if there is none.
    pub fn open() -> Result<Store, Error> {
        let test = test_home();
        let home = (test.clone().or_else(std::env::home_dir)).ok_or(Error::Home)?;
        let directory = std::env::var_os("HYPERVISOR_HOME")
            .filter(|directory| !directory.is_empty())
            .map(PathBuf::from)
            .or(test)
            .unwrap_or_else(|| home.join(".hypervisor"));
        fs::create_dir_all(&directory).map_err(file(&directory))?;
        Ok(Store { directory, home })
    }

    #[cfg(test)]
    pub fn at(directory: &std::path::Path) -> Store {
        Store {
            directory: directory.to_owned(),
            home: "/Users/a".into(),
        }
    }

    /// Every guest, by name.
    pub fn guests(&self) -> Vec<Guest> {
        let entries = fs::read_dir(&self.directory).into_iter().flatten();
        let names = entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
        let mut guests: Vec<Guest> = names.filter_map(|name| self.guest(&name).ok()).collect();
        guests.sort_by(|a, b| a.name.cmp(&b.name));
        guests
    }

    /// The guest `name`.
    pub fn guest(&self, name: &str) -> Result<Guest, Error> {
        config::name(name)?;
        let guest = Guest {
            name: name.to_owned(),
            directory: self.directory.join(name),
        };
        match guest.config().exists() {
            true => Ok(guest),
            false => Err(Error::Undefined(name.to_owned())),
        }
    }

    /// The guest that ran last, or the first by name if none has.
    pub fn last(&self) -> Option<Guest> {
        let ran = |guest: &Guest| {
            fs::metadata(guest.log())
                .and_then(|log| log.modified())
                .ok()
        };
        let guests = self.guests().into_iter().rev();
        guests.max_by_key(|guest| ran(guest).unwrap_or(SystemTime::UNIX_EPOCH))
    }
}

/// The most bytes that a log keeps.
const LOG: u64 = 64 << 20;

/// A guest's files.
#[derive(Clone, Debug)]
pub struct Guest {
    pub name: String,
    directory: PathBuf,
}

impl Guest {
    pub fn config(&self) -> PathBuf {
        self.directory.join("config.toml")
    }

    pub fn disk(&self) -> PathBuf {
        self.directory.join("disk.raw")
    }

    pub fn socket(&self) -> PathBuf {
        self.directory.join("control.sock")
    }

    /// What the guest's process says.
    pub fn log(&self) -> PathBuf {
        self.directory.join("hypervisor.log")
    }

    pub fn console_log(&self) -> PathBuf {
        self.directory.join("console.log")
    }

    pub fn efi_variables(&self) -> PathBuf {
        self.directory.join("efi-variables")
    }

    pub fn machine_identifier(&self) -> PathBuf {
        self.directory.join("machine-identifier")
    }

    /// Reads the guest's file.
    pub fn read(&self) -> Result<Config, Error> {
        let path = self.config();
        let text = fs::read_to_string(&path).map_err(file(&path))?;
        Ok(Config::parse(&text)?)
    }

    /// Empties each log that has grown past [`LOG`]: the guest writes one of them, and what it does wrong the other.
    /// Whoever writes a log has it open to append, so the next write is at the start of the emptied file.
    pub fn bound_logs(&self) -> io::Result<()> {
        for log in [self.log(), self.console_log()] {
            if fs::metadata(&log)?.len() > LOG {
                File::options().write(true).open(&log)?.set_len(0)?;
            }
        }
        Ok(())
    }

    /// Makes this process the guest's one for as long as it keeps what this returns; `None` while it is another's.
    pub fn claim(&self) -> Result<Option<File>, Error> {
        let directory = File::open(&self.directory).map_err(file(&self.directory))?;
        match directory.try_lock() {
            Ok(()) => Ok(Some(directory)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(file(&self.directory)(error)),
        }
    }

    /// Whether the guest's file was written after `time`.
    pub fn changed_since(&self, time: SystemTime) -> io::Result<bool> {
        Ok(fs::metadata(self.config())?.modified()? > time)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_guest_is_a_directory_with_a_file() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::at(directory.path());
        assert!(store.last().is_none());
        for (entry, defined) in [
            ("vm", true),
            ("dev", true),
            ("empty", false),
            ("Bad", true),
            ("identity.pem", false),
        ] {
            fs::create_dir(directory.path().join(entry)).unwrap();
            if defined {
                fs::write(directory.path().join(entry).join("config.toml"), "").unwrap();
            }
        }
        let names: Vec<_> = store.guests().into_iter().map(|guest| guest.name).collect();
        assert_eq!(names, ["dev", "vm"]);
        assert!(matches!(store.guest("empty"), Err(Error::Undefined(_))));
        assert!(matches!(store.guest("../vm"), Err(Error::Config(_))));

        assert_eq!(store.last().unwrap().name, "dev");
        let vm = store.guest("vm").unwrap();
        fs::write(vm.log(), "").unwrap();
        assert_eq!(store.last().unwrap().name, "vm");

        let claim = vm.claim().unwrap();
        assert!(claim.is_some() && vm.claim().unwrap().is_none());
        drop(claim);
        assert!(vm.claim().unwrap().is_some());

        let console = File::create(vm.console_log()).unwrap();
        for (length, kept) in [(LOG, LOG), (LOG + 1, 0)] {
            console.set_len(length).unwrap();
            vm.bound_logs().unwrap();
            assert_eq!(console.metadata().unwrap().len(), kept);
        }

        let written = fs::metadata(vm.config()).unwrap().modified().unwrap();
        assert!(!vm.changed_since(written).unwrap());
        assert!(vm.changed_since(written - Duration::from_secs(1)).unwrap());
    }
}
