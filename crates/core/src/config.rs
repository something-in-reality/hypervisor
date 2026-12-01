//! One guest's configuration, a TOML file, and everything derived from it.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("configuration: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("invalid name `{0}`; use lowercase letters, digits and `-`")]
    Name(String),
    #[error("invalid size `{0}`; write a number and one of B, KiB, MiB, GiB, TiB")]
    Size(String),
    #[error("path `{0}` is not absolute")]
    Relative(PathBuf),
}

/// A number of bytes, written `16GiB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Bytes(pub u64);

pub const GIB: u64 = 1 << 30;
pub const MIB: u64 = 1 << 20;

impl FromStr for Bytes {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self, Error> {
        let invalid = || Error::Size(text.to_owned());
        let digits = text.find(|c: char| !c.is_ascii_digit()).ok_or_else(invalid)?;
        let (number, unit) = text.split_at(digits);
        let unit = match unit.trim_start() {
            "B" => 1,
            "KiB" => 1 << 10,
            "MiB" => MIB,
            "GiB" => GIB,
            "TiB" => 1 << 40,
            _ => return Err(invalid()),
        };
        let number: u64 = number.parse().map_err(|_| invalid())?;
        number.checked_mul(unit).map(Bytes).ok_or_else(invalid)
    }
}

/// The largest binary unit that divides the value: `16GiB`, `512MiB`, `1000B`.
impl fmt::Display for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let units = [(1u64 << 40, "TiB"), (GIB, "GiB"), (MIB, "MiB"), (1 << 10, "KiB")];
        match units.iter().find(|(unit, _)| self.0 != 0 && self.0 % unit == 0) {
            Some((unit, name)) => write!(f, "{}{name}", self.0 / unit),
            None => write!(f, "{}B", self.0),
        }
    }
}

impl Serialize for Bytes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

/// A Mac directory the guest mounts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    pub path: PathBuf,
    #[serde(default)]
    pub read_only: bool,
}

impl Share {
    /// The share's virtiofs tag: the first 36 hex digits of the SHA-256 of its path.
    pub fn tag(&self) -> String {
        todo!()
    }
}

/// The sound streams the guest has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sound {
    #[serde(default)]
    pub output: bool,
    #[serde(default)]
    pub input: bool,
}

/// A locally administered MAC address, displayed `02:ab:cd:ef:01:23`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mac(pub [u8; 6]);

impl fmt::Display for Mac {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!()
    }
}

/// One guest, as its TOML file states it. Unknown keys are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The guest's name: lowercase letters, digits and `-`.
    pub name: String,
    /// The guest's directory; default `<home>/Library/Application Support/hypervisor/<name>`.
    pub directory: PathBuf,
    /// `disk.raw` grows to at least this size.
    pub disk_size: Option<Bytes>,
    /// The memory limit; absent, the Mac's memory less the reserve.
    pub memory: Option<Bytes>,
    pub sound: Sound,
    /// The guest user whose home is mounted at `<home>/<name>` on the Mac.
    pub home: Option<String>,
    /// TOML key `share`.
    pub shares: Vec<Share>,
}

/// The Mac's limits, as Virtualization.framework and sysctl report them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    /// Every core, `hw.ncpu`.
    pub cpus: usize,
    /// Physical memory, `hw.memsize`.
    pub memory: u64,
    /// `VZVirtualMachineConfiguration.maximumAllowedMemorySize`.
    pub maximum_guest_memory: u64,
}

/// The virtual hardware of a guest: what the machine is built from, and what a saved state
/// depends on. Two equal values restore into each other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hardware {
    pub cpus: usize,
    /// The memory ceiling, the most the balloon can give the guest.
    pub memory: u64,
    pub mac: Mac,
    pub disk: PathBuf,
    /// One virtiofs device each, under `Share::tag`.
    pub shares: Vec<Share>,
    pub sound: Sound,
}

impl Config {
    /// Parses a configuration file's text. `home` is the Mac user's home directory, which the
    /// default directory is below.
    pub fn parse(_text: &str, _home: &Path) -> Result<Config, Error> {
        todo!()
    }

    /// `02`, then the first five bytes of the SHA-256 of the name.
    pub fn mac(&self) -> Mac {
        todo!()
    }

    /// The hardware this configuration asks for on `host`: every core, the largest memory
    /// ceiling, the derived MAC, the disk, the shares and the sound streams.
    pub fn hardware(&self, _host: &Host) -> Hardware {
        todo!()
    }

    /// `<directory>/disk.raw`
    pub fn disk(&self) -> PathBuf {
        self.directory.join("disk.raw")
    }
    /// `<directory>/efi-variables`
    pub fn efi_variables(&self) -> PathBuf {
        self.directory.join("efi-variables")
    }
    /// `<directory>/machine-identifier`
    pub fn machine_identifier(&self) -> PathBuf {
        self.directory.join("machine-identifier")
    }
    /// `<directory>/machine.vzsave`, the saved machine state.
    pub fn saved_state(&self) -> PathBuf {
        self.directory.join("machine.vzsave")
    }
    /// `<directory>/machine.json`, the `plan::Saved` record beside the saved state.
    pub fn saved_record(&self) -> PathBuf {
        self.directory.join("machine.json")
    }
    /// `<directory>/console.log`
    pub fn console_log(&self) -> PathBuf {
        self.directory.join("console.log")
    }
    /// `<directory>/control.sock`
    pub fn control_socket(&self) -> PathBuf {
        self.directory.join("control.sock")
    }
    /// `<directory>/ssh.sock`, carried to the guest's sshd on vsock port 22.
    pub fn ssh_socket(&self) -> PathBuf {
        self.directory.join("ssh.sock")
    }
    /// `<home>/<name>`, where the guest's home is mounted on the Mac.
    pub fn home_mount(&self, home: &Path) -> PathBuf {
        home.join(&self.name)
    }
}

/// `<home>/Library/Application Support/hypervisor/running`, which holds one link per running
/// guest, `<name>`, to its control socket.
pub fn running(home: &Path) -> PathBuf {
    home.join("Library/Application Support/hypervisor/running")
}
