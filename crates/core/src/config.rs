//! One guest's definition, `config.toml` in its directory, and everything derived from it.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::memory::RESERVE;

/// Why a file's text is not a configuration.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Not TOML, an unknown key, or a value of the wrong type or form.
    #[error("invalid configuration")]
    Toml(#[from] toml::de::Error),
    #[error("invalid name `{0}`; use lowercase letters, digits and `-`")]
    Name(String),
    #[error("invalid label `{0}`; a key is letters, digits and `.`, `_`, `/`, `-`")]
    Label(String),
    #[error("invalid size `{0}`; write a number and one of B, KiB, MiB, GiB, TiB")]
    Size(String),
    #[error("path `{0}` is not absolute")]
    Relative(PathBuf),
}

/// A number of bytes, written as a whole number and a binary unit: `16GiB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Bytes(pub u64);

pub const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

/// The binary units a size is written in, largest first.
const UNITS: [(&str, u64); 5] = [
    ("TiB", 1 << 40),
    ("GiB", GIB),
    ("MiB", MIB),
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

/// The largest binary unit that divides the value: `16GiB`, `512MiB`, `1000B`, `0B`.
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
        hex(&Sha256::digest(self.path.as_os_str().as_encoded_bytes())[..18])
    }
}

/// A disk image the guest has as a USB mass storage device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usb {
    pub image: PathBuf,
    #[serde(default)]
    pub read_only: bool,
}

/// A listener on the Mac whose connections are carried to a guest vsock port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forward {
    /// The guest's vsock port.
    pub guest: u32,
    /// The Mac's TCP address, `<address>:<port>`.
    pub listen: SocketAddr,
}

/// `<listen>=vsock:<guest>`
impl fmt::Display for Forward {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}=vsock:{}", self.listen, self.guest)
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

impl Sound {
    fn is_off(&self) -> bool {
        !self.output && !self.input
    }
}

/// A locally administered MAC address, displayed `02:ab:cd:ef:01:23`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mac(pub [u8; 6]);

impl fmt::Display for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [first, rest @ ..] = &self.0;
        write!(f, "{first:02x}")?;
        rest.iter().try_for_each(|byte| write!(f, ":{byte:02x}"))
    }
}

/// Lowercase hexadecimal, two digits per byte.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The TOML form of `Config`: everything but the name and the directory, which are the file's
/// place. A key at its default is not written.
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(skip_serializing_if = "Option::is_none")]
    memory: Option<Bytes>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_size: Option<Bytes>,
    #[serde(default, skip_serializing_if = "is_false")]
    home: bool,
    #[serde(default, skip_serializing_if = "Sound::is_off")]
    sound: Sound,
    #[serde(default, skip_serializing_if = "is_false")]
    nested_virtualization: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    rosetta: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    share: Vec<Share>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    forward: Vec<Forward>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    usb: Vec<Usb>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    labels: BTreeMap<String, String>,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// One guest, as its definition states it. Unknown keys are refused.
///
/// The serde form is the record a running hypervisor answers with (`plan::Running`), not the
/// file's: a key added after the first release has a default, so an older hypervisor's record
/// still reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The guest's name: lowercase letters, digits and `-`.
    pub name: String,
    /// The guest's directory, `<root>/<name>`, which holds its definition and its disk.
    pub directory: PathBuf,
    /// `disk.raw` grows to at least this size.
    pub disk_size: Option<Bytes>,
    /// The guest's memory; absent, the Mac's memory less the reserve.
    pub memory: Option<Bytes>,
    pub sound: Sound,
    /// Whether the guest's home is mounted at `<home>/<name>` on the Mac.
    pub home: bool,
    /// Whether the guest has `/dev/kvm`.
    pub nested_virtualization: bool,
    /// Whether the guest runs x86-64 binaries through Rosetta.
    #[serde(default)]
    pub rosetta: bool,
    /// TOML key `share`.
    pub shares: Vec<Share>,
    /// TOML key `forward`.
    #[serde(default)]
    pub forwards: Vec<Forward>,
    /// TOML key `usb`, attached in this order.
    #[serde(default)]
    pub usb: Vec<Usb>,
    /// Whatever the guest's owner records of it (who made it, what for); the hypervisor only
    /// keeps them and lists them.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

/// The Mac's limits, as Virtualization.framework and sysctl report them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    /// Every core, `hw.ncpu`; the Mac keeps two of them.
    pub cpus: usize,
    /// Physical memory, `hw.memsize`; the Mac keeps `memory::RESERVE` of it.
    pub memory: u64,
    /// `VZVirtualMachineConfiguration.maximumAllowedMemorySize`, the largest machine.
    pub maximum_guest_memory: u64,
    /// `VZGenericPlatformConfiguration.isNestedVirtualizationSupported`: guests can run KVM.
    pub nested_virtualization: bool,
    /// `VZLinuxRosettaDirectoryShare.availability` is `installed`.
    #[serde(default)]
    pub rosetta: bool,
}

/// The virtual hardware of a guest: what the machine is built from at its start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hardware {
    pub cpus: usize,
    /// The machine's memory, fixed at start; the balloon only takes memory away from it.
    pub memory: u64,
    /// The NAT network device's address.
    pub mac: Mac,
    pub disk: PathBuf,
    /// One virtiofs device each, under `Share::tag`.
    pub shares: Vec<Share>,
    pub sound: Sound,
    /// Whether the guest has `/dev/kvm`: asked for, and supported by the Mac.
    pub nested_virtualization: bool,
    /// Whether the guest has Rosetta as the virtiofs device `ROSETTA_TAG`: asked for, and
    /// installed on the Mac.
    #[serde(default)]
    pub rosetta: bool,
}

/// The virtiofs tag of the Rosetta runtime's share, which the guest module mounts.
pub const ROSETTA_TAG: &str = "rosetta";

impl Config {
    /// The guest `name` of `directory`, from its definition's text.
    pub fn parse(name: &str, directory: &Path, text: &str) -> Result<Config, Error> {
        let file: File = toml::from_str(text)?;
        let config = Config {
            name: name.to_owned(),
            directory: directory.to_owned(),
            disk_size: file.disk_size,
            memory: file.memory,
            sound: file.sound,
            home: file.home,
            nested_virtualization: file.nested_virtualization,
            rosetta: file.rosetta,
            shares: file.share,
            forwards: file.forward,
            usb: file.usb,
            labels: file.labels,
        };
        config.check()?;
        Ok(config)
    }

    /// Checks what the file's types do not: the name, that each path is absolute, and the
    /// labels' keys.
    pub fn check(&self) -> Result<(), Error> {
        name(&self.name)?;
        if let Some(path) = std::iter::once(&self.directory)
            .chain(self.shares.iter().map(|share| &share.path))
            .chain(self.usb.iter().map(|usb| &usb.image))
            .find(|path| !path.is_absolute())
        {
            return Err(Error::Relative(path.clone()));
        }
        let key = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-');
        match self
            .labels
            .keys()
            .find(|label| label.is_empty() || !label.chars().all(key))
        {
            Some(label) => Err(Error::Label(label.clone())),
            None => Ok(()),
        }
    }

    /// The definition's text, which `parse` reads back as this configuration.
    pub fn to_toml(&self) -> String {
        let file = File {
            memory: self.memory,
            disk_size: self.disk_size,
            home: self.home,
            sound: self.sound,
            nested_virtualization: self.nested_virtualization,
            rosetta: self.rosetta,
            share: self.shares.clone(),
            forward: self.forwards.clone(),
            usb: self.usb.clone(),
            labels: self.labels.clone(),
        };
        toml::to_string(&file).expect("a definition writes as TOML")
    }

    /// `02`, then the first five bytes of the SHA-256 of the name.
    pub fn mac(&self) -> Mac {
        let digest = Sha256::digest(&self.name);
        let mut mac = [0x02; 6];
        mac[1..].copy_from_slice(&digest[..5]);
        Mac(mac)
    }

    /// The hardware this configuration asks for on `host`: the Mac's cores less two (at least
    /// one), the configured memory (absent, the Mac's memory less the reserve) up to the largest
    /// machine, the derived MAC, the disk, the shares, the sound streams, and nested
    /// virtualization and Rosetta where the Mac has them.
    pub fn hardware(&self, host: &Host) -> Hardware {
        let memory = self
            .memory
            .map_or(host.memory.saturating_sub(RESERVE), |Bytes(bytes)| bytes);
        Hardware {
            cpus: host.cpus.saturating_sub(2).max(1),
            memory: memory.min(host.maximum_guest_memory),
            mac: self.mac(),
            disk: self.disk(),
            shares: self.shares.clone(),
            sound: self.sound,
            nested_virtualization: self.nested_virtualization && host.nested_virtualization,
            rosetta: self.rosetta && host.rosetta,
        }
    }

    /// `<directory>/config.toml`, the definition.
    pub fn definition(&self) -> PathBuf {
        self.directory.join(DEFINITION)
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
    /// `<directory>/console.log`
    pub fn console_log(&self) -> PathBuf {
        self.directory.join("console.log")
    }
    /// `<directory>/control.sock`
    pub fn control_socket(&self) -> PathBuf {
        socket(&self.directory)
    }
    /// `<directory>/hypervisor.log`, where the guest's launchd agent logs.
    pub fn log(&self) -> PathBuf {
        self.directory.join("hypervisor.log")
    }
    /// `<home>/<name>`, where the guest's home is mounted on the Mac.
    pub fn home_mount(&self, home: &Path) -> PathBuf {
        home.join(&self.name)
    }
}

/// Checks a guest's name: lowercase letters, digits and `-`.
pub fn name(name: &str) -> Result<(), Error> {
    let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if name.is_empty() || !name.chars().all(valid) {
        return Err(Error::Name(name.to_owned()));
    }
    Ok(())
}

/// The file name of a guest's definition in its directory.
pub const DEFINITION: &str = "config.toml";

/// The variable that names the hypervisor's directory in place of `<home>/.hypervisor`.
pub const ROOT_VARIABLE: &str = "HYPERVISOR_HOME";

/// The hypervisor's directory: `HYPERVISOR_HOME` when set (`root`), else `<home>/.hypervisor`. It
/// holds a directory per guest, `<name>/`, and the signing identity, `identity.pem`: no entry of
/// the hypervisor's own is a valid guest name.
pub fn root(home: &Path, root: Option<PathBuf>) -> PathBuf {
    root.unwrap_or_else(|| home.join(".hypervisor"))
}

/// The control socket of the guest whose directory is `directory`.
pub fn socket(directory: &Path) -> PathBuf {
    directory.join("control.sock")
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use proptest::prelude::*;

    use super::*;
    use crate::strategy;

    /// The guest `dev` of `/h/dev`, from `text`.
    fn parse(text: &str) -> Result<Config, Error> {
        Config::parse("dev", Path::new("/h/dev"), text)
    }

    #[test]
    fn minimal() {
        let config = parse("").unwrap();
        assert_eq!(
            config,
            Config {
                name: "dev".into(),
                directory: "/h/dev".into(),
                disk_size: None,
                memory: None,
                sound: Sound::default(),
                home: false,
                nested_virtualization: false,
                rosetta: false,
                shares: vec![],
                forwards: vec![],
                usb: vec![],
                labels: BTreeMap::new(),
            }
        );
        assert_eq!(config.to_toml(), "");
        assert_eq!(config.definition(), Path::new("/h/dev/config.toml"));
    }

    #[test]
    fn full() {
        let config = parse(
            r#"
            disk_size = "200GiB"
            memory = "16GiB"
            sound = { output = true }
            home = true

            [[share]]
            path = "/Users/dyl/Downloads"

            [[share]]
            path = "/Users/dyl/code"
            read_only = true

            [labels]
            owner = "locket"
            "locket.dev/id" = "a1"
            "#,
        )
        .unwrap();
        assert_eq!(config.directory, Path::new("/h/dev"));
        assert_eq!(
            config.labels,
            BTreeMap::from([
                ("locket.dev/id".to_owned(), "a1".to_owned()),
                ("owner".to_owned(), "locket".to_owned())
            ])
        );
        assert_eq!(config.disk_size, Some(Bytes(200 * GIB)));
        assert_eq!(config.memory, Some(Bytes(16 * GIB)));
        assert_eq!(
            config.sound,
            Sound {
                output: true,
                input: false
            }
        );
        assert!(config.home);
        assert_eq!(
            config.shares,
            [
                Share {
                    path: "/Users/dyl/Downloads".into(),
                    read_only: false
                },
                Share {
                    path: "/Users/dyl/code".into(),
                    read_only: true
                },
            ]
        );
    }

    #[test]
    fn unknown_keys_are_refused() {
        for text in [
            "camera = true",
            "sound = { output = true, video = true }",
            "[[share]]\npath = \"/a\"\ntag = \"x\"",
            "shares = []",
            // The name and the directory are the file's place.
            "name = \"dev\"",
            "directory = \"/h/dev\"",
        ] {
            assert!(matches!(parse(text), Err(Error::Toml(_))), "{text}");
        }
    }

    #[test]
    fn name_is_validated() {
        for name in ["", "Dev", "dev_1", "dev.1", "dév", "a b", "identity.pem"] {
            assert!(
                matches!(Config::parse(name, Path::new("/h/x"), ""), Err(Error::Name(n)) if n == name),
                "{name}"
            );
        }
        assert!(Config::parse("dev-2", Path::new("/h/dev-2"), "").is_ok());
    }

    #[test]
    fn label_keys_are_validated() {
        for key in ["\"\"", "\"a b\"", "\"é\"", "\"a=b\""] {
            let text = format!("[labels]\n{key} = \"x\"");
            assert!(matches!(parse(&text), Err(Error::Label(_))), "{key}");
        }
        assert!(matches!(parse("[labels]\na = 1"), Err(Error::Toml(_))));
    }

    #[test]
    fn relative_paths_are_refused() {
        assert!(matches!(
            Config::parse("dev", Path::new("vm/dev"), ""),
            Err(Error::Relative(path)) if path == Path::new("vm/dev")
        ));
        assert!(matches!(
            parse("[[share]]\npath = \"code\""),
            Err(Error::Relative(path)) if path == Path::new("code")
        ));
    }

    #[test]
    fn invalid_size_is_refused() {
        let error = parse("memory = \"16GB\"").unwrap_err();
        let cause = std::error::Error::source(&error).unwrap().to_string();
        assert!(cause.contains("invalid size `16GB`"), "{cause}");
    }

    #[test]
    fn sizes_parse_and_display() {
        for (text, bytes) in [
            ("0B", 0),
            ("1000B", 1000),
            ("1KiB", 1 << 10),
            ("512MiB", 512 * MIB),
            ("16GiB", 16 * GIB),
            ("2TiB", 2 << 40),
        ] {
            assert_eq!(text.parse::<Bytes>().unwrap(), Bytes(bytes), "{text}");
            assert_eq!(Bytes(bytes).to_string(), text);
        }
        // The largest unit that divides the value.
        assert_eq!(Bytes(1024 * GIB).to_string(), "1TiB");
        assert_eq!(Bytes(1536 * MIB).to_string(), "1536MiB");
        // Spaces before the unit are allowed.
        assert_eq!("16 GiB".parse::<Bytes>().unwrap(), Bytes(16 * GIB));
        for text in [
            "",
            "16",
            "GiB",
            "16GB",
            "16gib",
            "-1GiB",
            "1.5GiB",
            "16GiB ",
            "99999999999TiB",
        ] {
            assert!(
                matches!(text.parse::<Bytes>(), Err(Error::Size(size)) if size == text),
                "{text}"
            );
        }
    }

    #[test]
    fn json_round_trip() {
        let config = parse(
            "memory = \"16GiB\"\nhome = true\nsound = { input = true }\n\
             [[share]]\npath = \"/Users/dyl/code\"\nread_only = true",
        )
        .unwrap();
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&json).unwrap(), config);
    }

    /// `printf %s dev | sha256sum` gives `ef260e9aa3c673af…`.
    #[test]
    fn mac_is_derived_from_the_name() {
        let config = parse("").unwrap();
        assert_eq!(config.mac(), Mac([0x02, 0xef, 0x26, 0x0e, 0x9a, 0xa3]));
        assert_eq!(config.mac().to_string(), "02:ef:26:0e:9a:a3");
    }

    /// `printf %s /Users/dyl/code | sha256sum` gives `eff54f52738ef6db9227488a6db8af4ffa98e66a…`.
    #[test]
    fn tag_is_derived_from_the_path() {
        let share = Share {
            path: "/Users/dyl/code".into(),
            read_only: false,
        };
        assert_eq!(share.tag(), "eff54f52738ef6db9227488a6db8af4ffa98");
    }

    #[test]
    fn hardware() {
        let config = parse(
            "memory = \"8GiB\"\nsound = { output = true }\n\
             [[share]]\npath = \"/b\"\n[[share]]\npath = \"/a\"",
        )
        .unwrap();
        let host = Host {
            cpus: 12,
            memory: 24 * GIB,
            maximum_guest_memory: 18 * GIB,
            nested_virtualization: true,
            rosetta: true,
        };
        assert_eq!(
            config.hardware(&host),
            Hardware {
                cpus: 10,
                memory: 8 * GIB,
                mac: config.mac(),
                disk: "/h/dev/disk.raw".into(),
                shares: config.shares.clone(),
                sound: Sound {
                    output: true,
                    input: false
                },
                nested_virtualization: false,
                rosetta: false,
            }
        );
    }
    /// A record from a hypervisor that had the `displays` key still reads.
    #[test]
    fn a_record_with_displays_reads() {
        let record = r#"{"cpus":1,"memory":1,"mac":[2,1,2,3,4,5],"disk":"/d","shares":[],
            "sound":{"output":false,"input":false},"nested_virtualization":false,"displays":1}"#;
        let hardware: Hardware = serde_json::from_str(record).unwrap();
        assert_eq!(hardware.cpus, 1);
        // The file has no such key.
        assert!(parse("displays = 1").is_err());
    }

    #[test]
    fn hardware_memory_and_cpus() {
        let host = |cpus| Host {
            cpus,
            memory: 24 * GIB,
            maximum_guest_memory: 18 * GIB,
            nested_virtualization: true,
            rosetta: true,
        };
        let hardware = |text: &str, cpus| {
            let config = parse(text).unwrap();
            let hardware = config.hardware(&host(cpus));
            (hardware.cpus, hardware.memory)
        };
        assert_eq!(hardware("", 12), (10, 18 * GIB));
        assert_eq!(hardware("memory = \"32GiB\"", 2), (1, 18 * GIB));
        assert_eq!(hardware("memory = \"2GiB\"", 1), (1, 2 * GIB));
        let small = Host {
            memory: 16 * GIB,
            ..host(8)
        };
        let config = parse("").unwrap();
        assert_eq!(config.hardware(&small).memory, 14 * GIB);
    }

    #[test]
    fn home_is_a_boolean() {
        assert!(!parse("").unwrap().home);
        assert!(parse("home = true").unwrap().home);
        assert!(matches!(parse("home = \"dyl\""), Err(Error::Toml(_))));
    }

    #[test]
    fn rosetta_where_the_mac_has_it() {
        let config = parse("rosetta = true").unwrap();
        assert!(config.rosetta);
        let host = |rosetta| Host {
            cpus: 8,
            memory: 16 * GIB,
            maximum_guest_memory: 16 * GIB,
            nested_virtualization: false,
            rosetta,
        };
        assert!(config.hardware(&host(true)).rosetta);
        assert!(!config.hardware(&host(false)).rosetta);
        assert!(!parse("").unwrap().hardware(&host(true)).rosetta);
    }

    /// A record written before a key existed reads with the key's default.
    #[test]
    fn json_without_later_keys() {
        let mut json = serde_json::to_value(parse("").unwrap()).unwrap();
        json.as_object_mut().unwrap().remove("rosetta");
        assert!(!serde_json::from_value::<Config>(json).unwrap().rosetta);
    }

    #[test]
    fn forwards() {
        let config = parse(
            "[[forward]]\nguest = 80\nlisten = \"127.0.0.1:8080\"\n\
             [[forward]]\nguest = 22\nlisten = \"[::1]:2222\"",
        )
        .unwrap();
        let shown: Vec<_> = config.forwards.iter().map(Forward::to_string).collect();
        assert_eq!(shown, ["127.0.0.1:8080=vsock:80", "[::1]:2222=vsock:22"]);
        for text in [
            "[[forward]]\nguest = 80\nlisten = \"8080\"",
            "[[forward]]\nguest = 80",
            "[[forward]]\nguest = 80\nlisten = \"127.0.0.1:80\"\nunix = true",
        ] {
            assert!(matches!(parse(text), Err(Error::Toml(_))), "{text}");
        }
    }

    #[test]
    fn usb() {
        let config = parse("[[usb]]\nimage = \"/Users/dyl/extra.img\"\nread_only = true").unwrap();
        assert_eq!(
            config.usb,
            [Usb {
                image: "/Users/dyl/extra.img".into(),
                read_only: true
            }]
        );
        assert!(matches!(
            parse("[[usb]]\nimage = \"extra.img\""),
            Err(Error::Relative(path)) if path == Path::new("extra.img")
        ));
    }

    /// An error's message and its source's, as the binary prints them.
    fn messages(error: &Error) -> (String, Option<String>) {
        (error.to_string(), error.source().map(ToString::to_string))
    }

    #[test]
    fn errors_name_the_value_and_carry_the_cause() {
        let error = parse("memroy = \"1GiB\"").unwrap_err();
        let (message, cause) = messages(&error);
        assert_eq!(message, "invalid configuration");
        let cause = cause.unwrap();
        assert!(
            cause.contains("line 1") && cause.contains("unknown field `memroy`"),
            "{cause}"
        );
        let error = parse("memory = 12GiB").unwrap_err();
        assert!(messages(&error).1.unwrap().contains("line 1"));
        let error = Config::parse("Dev", Path::new("/h/Dev"), "").unwrap_err();
        assert_eq!(
            messages(&error),
            (
                "invalid name `Dev`; use lowercase letters, digits and `-`".to_owned(),
                None
            )
        );
        let error = Config::parse("dev", Path::new("vm"), "").unwrap_err();
        assert_eq!(
            messages(&error),
            ("path `vm` is not absolute".to_owned(), None)
        );
        assert_eq!(
            "1.5GiB".parse::<Bytes>().unwrap_err().to_string(),
            "invalid size `1.5GiB`; write a number and one of B, KiB, MiB, GiB, TiB"
        );
    }

    #[test]
    fn wrong_types_are_refused() {
        for text in [
            "memory = 16",
            "disk_size = \"\"",
            "sound = true",
            "nested_virtualization = \"yes\"",
            "share = \"/a\"",
            "[[share]]\nread_only = true",
            "[[usb]]\nread_only = true",
            "[[forward]]\nguest = \"ssh\"\nlisten = \"127.0.0.1:22\"",
            "[[forward]]\nguest = 4294967296\nlisten = \"127.0.0.1:22\"",
            "memory = \"1GiB\"\nmemory = \"2GiB\"",
        ] {
            assert!(matches!(parse(text), Err(Error::Toml(_))), "{text}");
        }
    }

    proptest! {
        #[test]
        fn a_size_parses_as_displayed(bytes: u64) {
            let text = Bytes(bytes).to_string();
            prop_assert_eq!(text.parse::<Bytes>().unwrap(), Bytes(bytes));
            // No larger unit divides it.
            let unit = UNITS.iter().position(|(name, _)| text.ends_with(name)).unwrap();
            prop_assert!(bytes == 0 || UNITS[..unit].iter().all(|(_, larger)| bytes % larger != 0));
        }

        #[test]
        fn a_size_is_digits_and_a_unit(text in "[0-9]{0,22} ?(B|KiB|MiB|GiB|TiB|kB|GB|)") {
            match text.parse::<Bytes>() {
                Ok(bytes) => prop_assert_eq!(bytes.to_string().parse::<Bytes>().unwrap(), bytes),
                Err(error) => prop_assert!(matches!(error, Error::Size(size) if size == text)),
            }
        }

        #[test]
        fn a_name_is_lowercase_letters_digits_and_hyphens(name in "[a-zA-Z0-9_. -]{0,6}") {
            let valid = !name.is_empty()
                && name.chars().all(|c| matches!(c, 'a'..='z' | '0'..='9' | '-'));
            match Config::parse(&name, Path::new("/h/x"), "") {
                Ok(config) => prop_assert!(valid && config.name == name),
                Err(error) => {
                    prop_assert!(!valid && matches!(error, Error::Name(refused) if refused == name))
                }
            }
        }

        #[test]
        fn a_configuration_parses_from_its_file(config in strategy::config()) {
            let text = config.to_toml();
            prop_assert_eq!(Config::parse(&config.name, &config.directory, &text).unwrap(), config);
        }

        #[test]
        fn records_read_as_written(config in strategy::config(), host in strategy::host()) {
            let json = serde_json::to_string(&config).unwrap();
            prop_assert_eq!(&serde_json::from_str::<Config>(&json).unwrap(), &config);
            let hardware = config.hardware(&host);
            let json = serde_json::to_string(&hardware).unwrap();
            prop_assert_eq!(serde_json::from_str::<Hardware>(&json).unwrap(), hardware);
        }

        #[test]
        fn hardware_fits_the_mac(config in strategy::config(), host in strategy::host()) {
            let hardware = config.hardware(&host);
            prop_assert!((1..=host.cpus).contains(&hardware.cpus));
            prop_assert!(hardware.memory <= host.maximum_guest_memory);
            prop_assert!(config.memory.is_none_or(|Bytes(asked)| hardware.memory <= asked));
            prop_assert!(!hardware.nested_virtualization || host.nested_virtualization);
            prop_assert!(!hardware.rosetta || host.rosetta);
            // Locally administered and unicast.
            prop_assert_eq!(hardware.mac.0[0], 0x02);
            prop_assert_eq!(hardware.disk.parent(), Some(config.directory.as_path()));
        }
    }
}
