//! A guest's `config.toml`, and the hardware that it asks for.
//!
//! ```
//! # use hypervisor_core::config::Config;
//! let config = Config::parse("memory = \"12GiB\"\nsound = { input = true }")?;
//! assert!(config.sound.output && config.sound.input);
//! # Ok::<_, hypervisor_core::config::Error>(())
//! ```

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The memory that the Mac keeps when a file states none.
const RESERVE: u64 = 2 * GIB;

/// Why a guest's file, name or size was refused.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Not TOML, or a value of the wrong type or form.
    #[error("invalid configuration")]
    Toml(#[from] toml::de::Error),
    #[error("invalid name `{0}`; use lowercase letters, digits and `-`")]
    Name(String),
    #[error("invalid size `{0}`; write a number and one of B, KiB, MiB, GiB, TiB")]
    Size(String),
    #[error("memory {asked}: this Mac can give a guest {most} at most")]
    Memory { asked: Bytes, most: Bytes },
}

/// A number of bytes, written as a whole number and a binary unit: `16GiB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Bytes(pub u64);

const GIB: u64 = 1 << 30;

/// Largest first.
const UNITS: [(&str, u64); 5] = [
    ("TiB", 1 << 40),
    ("GiB", GIB),
    ("MiB", 1 << 20),
    ("KiB", 1 << 10),
    ("B", 1),
];

impl FromStr for Bytes {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self, Error> {
        let invalid = || Error::Size(text.to_owned());
        let digits = text
            .find(|c: char| !c.is_ascii_digit())
            .ok_or_else(invalid)?;
        let (number, unit) = text.split_at(digits);
        let (_, unit) = UNITS
            .iter()
            .find(|(name, _)| *name == unit.trim_start())
            .ok_or_else(invalid)?;
        let number: u64 = number.parse().map_err(|_| invalid())?;
        number.checked_mul(*unit).map(Bytes).ok_or_else(invalid)
    }
}

/// The largest unit that divides the value: `16GiB`, `512MiB`, `1000B`, `0B`.
impl fmt::Display for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, unit) = UNITS
            .iter()
            .find(|(_, unit)| self.0 != 0 && self.0.is_multiple_of(*unit))
            .unwrap_or(&("B", 1));
        write!(f, "{}{name}", self.0 / unit)
    }
}

impl Serialize for Bytes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// The sound streams that the guest has: the Mac's output, and its microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sound {
    /// Whether the Mac plays what the guest plays. Default: `true`.
    pub output: bool,
    /// Whether the guest hears the Mac's microphone. Default: `false`.
    pub input: bool,
}

impl Default for Sound {
    fn default() -> Sound {
        Sound {
            output: true,
            input: false,
        }
    }
}

/// A guest's `config.toml`. A key that it does not state has its default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The guest's memory; `None` is the Mac's less 2 GiB.
    pub memory: Option<Bytes>,
    /// The disk grows to at least this size at a start.
    pub disk_size: Option<Bytes>,
    /// The guest's sound streams.
    pub sound: Sound,
    /// Whether the guest has `/dev/kvm`, at the price of slower wakeups of its threads.
    pub nested_virtualization: bool,
    /// The keys of the file that mean nothing.
    #[serde(skip)]
    pub unknown: Vec<String>,
}

/// What the Mac can give a guest.
#[derive(Debug, Clone, Copy)]
pub struct Host {
    /// The number of its processors.
    pub cpus: usize,
    /// Its physical memory, in bytes.
    pub memory: u64,
    /// The memory of the largest machine that Virtualization.framework makes, in bytes.
    pub maximum_guest_memory: u64,
}

/// What a machine is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hardware {
    /// The number of its processors.
    pub cpus: usize,
    /// Its memory, in bytes.
    pub memory: u64,
    /// The address of its network device.
    pub mac: Mac,
    /// Its sound streams.
    pub sound: Sound,
    /// Whether it can run virtual machines of its own.
    pub nested_virtualization: bool,
}

/// A network address, displayed `02:ab:cd:ef:01:23`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mac(pub [u8; 6]);

impl Mac {
    /// The address of the guest `name`: `02`, then the first five bytes of the name's SHA-256.
    fn of(name: &str) -> Mac {
        let digest = Sha256::digest(name);
        let mut mac = [0x02; 6];
        mac[1..].copy_from_slice(&digest[..5]);
        Mac(mac)
    }
}

impl fmt::Display for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [first, rest @ ..] = &self.0;
        write!(f, "{first:02x}")?;
        rest.iter().try_for_each(|byte| write!(f, ":{byte:02x}"))
    }
}

impl Config {
    /// Reads the text of a guest's file. Its unknown keys are in [`unknown`](Config::unknown), and no error.
    pub fn parse(text: &str) -> Result<Config, Error> {
        let mut unknown = Vec::new();
        let file = toml::Deserializer::parse(text)?;
        let config: Config = serde_ignored::deserialize(file, |key| unknown.push(key.to_string()))?;
        Ok(Config { unknown, ..config })
    }

    /// The hardware of the guest `name` on `host`: all but two of the Mac's cores.
    pub fn hardware(&self, name: &str, host: &Host) -> Result<Hardware, Error> {
        let most = Bytes(host.maximum_guest_memory);
        let default = Bytes(host.memory.saturating_sub(RESERVE)).min(most);
        let asked = self.memory.unwrap_or(default);
        if asked > most {
            return Err(Error::Memory { asked, most });
        }
        Ok(Hardware {
            cpus: host.cpus.saturating_sub(2).max(1),
            memory: asked.0,
            mac: Mac::of(name),
            sound: self.sound,
            nested_virtualization: self.nested_virtualization,
        })
    }
}

/// Checks a guest's name, which is its directory's: lowercase letters, digits and `-`.
pub fn name(name: &str) -> Result<(), Error> {
    let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if name.is_empty() || !name.chars().all(valid) {
        return Err(Error::Name(name.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use proptest::prelude::*;

    use super::*;

    const HOST: Host = Host {
        cpus: 12,
        memory: 24 * GIB,
        maximum_guest_memory: 23 * GIB,
    };

    #[test]
    fn a_file_reads_and_its_unknown_keys_are_named() {
        let config = Config::parse(
            r#"
memory = "12GiB"
disk_size = "250GiB"
nested_virtualization = true
home = true

[sound]
output = false
input = true
video = true

[labels]
a = "b"
"#,
        )
        .unwrap();
        let expected = Config {
            memory: Some(Bytes(12 * GIB)),
            disk_size: Some(Bytes(250 * GIB)),
            sound: Sound {
                output: false,
                input: true,
            },
            nested_virtualization: true,
            unknown: vec!["home".into(), "labels".into(), "sound.video".into()],
        };
        let mut unknown = config.unknown.clone();
        unknown.sort();
        assert_eq!(Config { unknown, ..config }, expected);
    }

    #[test]
    fn a_guest_has_the_microphone_only_if_its_file_says_so() {
        let sound = |text| Config::parse(text).unwrap().sound;
        for text in ["", "[sound]", "sound = { output = true }"] {
            assert!(sound(text).output && !sound(text).input, "{text}");
        }
        assert!(sound("sound = { input = true }").input);
    }

    #[test]
    fn a_wrong_file_is_refused() {
        for text in ["sound = true", "memory = 16", "memory = \"16GB\""] {
            assert!(matches!(Config::parse(text), Err(Error::Toml(_))), "{text}");
        }
    }

    #[test]
    fn an_error_names_the_line_and_the_value() {
        let error = Config::parse("\nmemory = \"1GB\"").unwrap_err();
        let cause = error.source().unwrap().to_string();
        assert!(
            cause.contains("line 2") && cause.contains("`1GB`"),
            "{cause}"
        );
    }

    #[test]
    fn hardware_is_what_the_mac_has() {
        let hardware = |text: &str, host: &Host| Config::parse(text).unwrap().hardware("dev", host);
        let small = Host {
            cpus: 2,
            memory: 16 * GIB,
            ..HOST
        };
        let default = hardware("", &HOST).unwrap();
        assert_eq!((default.cpus, default.memory), (10, 22 * GIB));
        let default = hardware("", &small).unwrap();
        assert_eq!((default.cpus, default.memory), (1, 14 * GIB));
        assert_eq!(
            hardware("memory = \"32GiB\"", &HOST)
                .unwrap_err()
                .to_string(),
            "memory 32GiB: this Mac can give a guest 23GiB at most"
        );
    }

    /// `printf %s dev | sha256sum` is `ef260e9aa3c673af…`.
    #[test]
    fn an_address_is_derived_from_the_name() {
        assert_eq!(Mac::of("dev").to_string(), "02:ef:26:0e:9a:a3");
    }

    #[test]
    fn sizes() {
        for text in ["0B", "1000B", "1KiB", "512MiB", "1536MiB", "16GiB", "1TiB"] {
            assert_eq!(text.parse::<Bytes>().unwrap().to_string(), text);
        }
        assert_eq!("16 GiB".parse::<Bytes>().unwrap(), Bytes(16 * GIB));
        for text in ["", "16", "GiB", "16GB", "-1GiB", "1.5GiB", "99999999999TiB"] {
            assert!(text.parse::<Bytes>().is_err(), "{text}");
        }
    }

    proptest! {
        #[test]
        fn a_size_parses_as_displayed(bytes: u64) {
            prop_assert_eq!(Bytes(bytes).to_string().parse::<Bytes>().unwrap(), Bytes(bytes));
        }

        #[test]
        fn a_name_is_lowercase_letters_digits_and_hyphens(text in "[a-zA-Z0-9_. -]{0,6}") {
            let valid = !text.is_empty()
                && text.chars().all(|c| matches!(c, 'a'..='z' | '0'..='9' | '-'));
            prop_assert_eq!(name(&text).is_ok(), valid);
        }
    }
}
