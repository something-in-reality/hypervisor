//! The hypervisor's directory, `~/.hypervisor` (`config::root`): a directory per guest, `<name>/`,
//! with its definition, disk and the rest of its files. A guest is defined when its directory holds
//! `config.toml`, and runs when its control socket answers.

use std::path::{Path, PathBuf};

use hypervisor_core::config::{self, Config};
use hypervisor_core::memory::Peer;
use hypervisor_core::plan::Running;

use crate::{Error, control, file};

/// The user's hypervisor: its directory and the user's home.
#[derive(Clone)]
pub struct Store {
    /// `$HYPERVISOR_HOME`, else `<home>/.hypervisor`.
    pub root: PathBuf,
    /// The user's home, where a guest's home is mounted.
    pub home: PathBuf,
}

impl Store {
    /// The store of the user this process runs as.
    pub fn open() -> Result<Store, Error> {
        let home = std::env::home_dir().ok_or(Error::Home)?;
        let root = std::env::var_os(config::ROOT_VARIABLE)
            .filter(|root| !root.is_empty())
            .map(PathBuf::from);
        Ok(Store {
            root: config::root(&home, root),
            home,
        })
    }

    /// The directory of the guest `name`.
    pub fn directory(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// The control socket of the guest `name`.
    pub fn socket(&self, name: &str) -> PathBuf {
        config::socket(&self.directory(name))
    }

    /// Whether the guest `name` is defined.
    pub fn defines(&self, name: &str) -> bool {
        self.directory(name).join(config::DEFINITION).exists()
    }

    /// The definition of the guest `name`.
    pub fn read(&self, name: &str) -> Result<Config, Error> {
        config::name(name)?;
        let directory = self.directory(name);
        let path = directory.join(config::DEFINITION);
        let text = std::fs::read_to_string(&path).map_err(file(&path))?;
        Ok(Config::parse(name, &directory, &text)?)
    }

    /// The defined guests, by name, sorted: each directory with a valid guest name that holds a
    /// definition.
    pub fn guests(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| config::name(name).is_ok() && self.defines(name))
            .collect();
        names.sort();
        names
    }

    /// The running guest `name`, as its hypervisor answers; `None` when it does not run.
    pub fn running(&self, name: &str) -> Option<Running> {
        control::state(&self.socket(name))
    }

    /// Every running guest but `name`, with the memory it holds.
    pub fn peers(&self, name: &str) -> Vec<Peer> {
        self.guests()
            .into_iter()
            .filter(|peer| peer != name)
            .filter_map(|peer| {
                let running = self.running(&peer)?;
                Some(Peer {
                    name: peer,
                    memory: running.memory,
                })
            })
            .collect()
    }
}

/// Writes `text` to `path` through a file beside it renamed over it, so a reader sees the old
/// text or the new.
pub fn replace(path: &Path, text: &str) -> Result<(), Error> {
    let part = path.with_extension("part");
    std::fs::write(&part, text)
        .and_then(|()| std::fs::rename(&part, path))
        .map_err(file(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(root: &Path) -> Store {
        Store {
            root: root.to_owned(),
            home: "/Users/dyl".into(),
        }
    }

    #[test]
    fn a_guest_is_a_directory_with_its_definition() {
        let dir = tempfile::tempdir().unwrap();
        let store = at(dir.path());
        for (entry, definition) in [
            ("vm", true),
            ("dev", true),
            ("empty", false),
            ("Bad", true),
            ("identity.pem", false),
        ] {
            std::fs::create_dir(dir.path().join(entry)).unwrap();
            if definition {
                std::fs::write(dir.path().join(entry).join("config.toml"), "").unwrap();
            }
        }
        std::fs::write(dir.path().join("loose.toml"), "").unwrap();
        assert_eq!(store.guests(), ["dev", "vm"]);
        assert!(store.defines("vm") && !store.defines("empty"));
        let vm = store.read("vm").unwrap();
        assert_eq!(vm.directory, dir.path().join("vm"));
        assert_eq!(vm.control_socket(), store.socket("vm"));
        assert!(matches!(store.read("empty"), Err(Error::File { .. })));
        assert!(matches!(store.read("../vm"), Err(Error::Config(_))));
        assert_eq!(store.peers("vm"), []);
        assert!(store.running("vm").is_none());
        assert_eq!(at(&dir.path().join("none")).guests(), Vec::<String>::new());
    }

    #[test]
    fn a_replaced_file_has_the_new_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        replace(&path, "memory = \"8GiB\"\n").unwrap();
        replace(&path, "memory = \"4GiB\"\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "memory = \"4GiB\"\n"
        );
        assert!(!dir.path().join("config.part").exists());
    }
}
