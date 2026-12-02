//! The one reconciliation: what a configuration changes against the running guest.

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{Bytes, Config, Forward, Hardware, Host, Sound};
use crate::memory::{self, Peer};

/// A running guest, as its hypervisor answers on the control socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
    /// The configuration last applied.
    pub config: Config,
    /// The hardware the machine was started with.
    pub hardware: Hardware,
    /// The effective memory limit, `memory::effective`.
    pub memory: u64,
}

/// When a changed property takes effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// No guest runs: the configuration starts one.
    Starts,
    Live,
    AtRestart,
    /// Applied live below what was asked, with the reason: `<peer> holds 12GiB`.
    Reduced(String),
    Refused(String),
}

/// One changed property: `<property> <old> -> <new> <effect>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub property: String,
    pub old: String,
    pub new: String,
    pub effect: Effect,
}

/// What a configuration does to the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub changes: Vec<Change>,
    /// The effective memory limit under the configuration.
    pub memory: u64,
}

impl Plan {
    /// Whether any change is refused; the configuration is then not applied.
    pub fn refused(&self) -> bool {
        self.changes
            .iter()
            .any(|change| matches!(change.effect, Effect::Refused(_)))
    }

    /// Whether any change waits for a restart.
    pub fn restart(&self) -> bool {
        self.changes
            .iter()
            .any(|change| change.effect == Effect::AtRestart)
    }
}

/// One line per change: `memory 14GiB -> 16GiB live`, `sound output -> output+input at restart`,
/// `name a -> b refused: <reason>`, `memory 8GiB -> 4GiB reduced: <peer> holds 12GiB`. With no
/// guest running, the one line `<name> starts` (or `memory … refused: …`).
impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.changes
            .iter()
            .try_for_each(|change| writeln!(f, "{change}"))
    }
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Change {
            property,
            old,
            new,
            effect,
        } = self;
        match effect {
            Effect::Starts => write!(f, "{new} {effect}"),
            _ => write!(f, "{property} {old} -> {new} {effect}"),
        }
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Effect::Starts => write!(f, "starts"),
            Effect::Live => write!(f, "live"),
            Effect::AtRestart => write!(f, "at restart"),
            Effect::Reduced(reason) => write!(f, "reduced: {reason}"),
            Effect::Refused(reason) => write!(f, "refused: {reason}"),
        }
    }
}

/// A value as the configuration writes it; `none` when absent.
fn optional(value: Option<impl fmt::Display>) -> String {
    value.map_or_else(|| "none".into(), |value| value.to_string())
}

fn sound(sound: Sound) -> String {
    match (sound.output, sound.input) {
        (false, false) => "off",
        (true, false) => "output",
        (false, true) => "input",
        (true, true) => "output+input",
    }
    .into()
}

/// The values joined by `,`; `none` when there are none.
fn list(values: impl Iterator<Item = String>) -> String {
    let values: Vec<String> = values.collect();
    optional((!values.is_empty()).then(|| values.join(",")))
}

/// A path, followed by `:ro` when it is read-only.
fn path(path: &Path, read_only: bool) -> String {
    let suffix = if read_only { ":ro" } else { "" };
    format!("{}{suffix}", path.display())
}

/// Plans `candidate` against the running guest, or against none.
///
/// With no guest running the plan is the start, refused when the peers leave the guest less than
/// `memory::MINIMUM`. Against a running guest each property that differs is one change: what the
/// machine is built from (`Hardware`, the directory, the disk's size) takes effect at restart,
/// what the hypervisor holds beside the machine (the home's mount, forwards, USB disks) live, and
/// the name, which identifies the guest, never.
///
/// Memory is live up to the running machine's size and at restart above it. A limit the peers
/// leave less than is `Reduced` to what they leave, and never below `memory::MINIMUM`, which is
/// what the hypervisor's tick applies (`memory::running`).
///
/// Changes are ordered refused, then live, then at restart, each in configuration order.
pub fn plan(running: Option<&Running>, candidate: &Config, host: &Host, peers: &[Peer]) -> Plan {
    let limit = candidate.memory.map(|Bytes(bytes)| bytes);
    let ceiling = candidate.hardware(host).memory;
    let effective = |peers| memory::effective(limit, ceiling, host.memory, peers);
    let memory = effective(peers);
    // The peer holding the most memory.
    let holder = peers
        .iter()
        .max_by_key(|peer| peer.memory)
        .filter(|peer| peer.memory > 0)
        .map(|peer| format!("{} holds {}", peer.name, Bytes(peer.memory)));
    let reduced = (limit.is_some() && memory < effective(&[]))
        .then(|| holder.clone())
        .flatten();
    let change = |property: &str, old: String, new: String, effect| Change {
        property: property.into(),
        old,
        new,
        effect,
    };
    let Some(running) = running else {
        let asked = optional(candidate.memory);
        let new = Bytes(memory).to_string();
        let changes = if memory < memory::MINIMUM {
            let minimum = format!("below the minimum {}", Bytes(memory::MINIMUM));
            let reason = holder.map_or(minimum.clone(), |holder| format!("{minimum}, {holder}"));
            vec![change("memory", asked, new, Effect::Refused(reason))]
        } else {
            let starts = change(
                "name",
                "none".into(),
                candidate.name.clone(),
                Effect::Starts,
            );
            let reduced =
                reduced.map(|reason| change("memory", asked, new, Effect::Reduced(reason)));
            std::iter::once(starts).chain(reduced).collect()
        };
        return Plan { changes, memory };
    };
    let (was, is) = (&running.config, candidate);
    let machine = running.hardware.memory;
    // A running guest keeps at least the minimum, as the tick applies it.
    let limit_among = |peers: &[Peer]| memory::running(limit, ceiling, host.memory, peers);
    let memory = limit_among(peers);
    let reduced = (limit.is_some() && memory < limit_among(&[]))
        .then_some(holder)
        .flatten();
    // Old value, new value and effect. A guest the peers reduce shows what it asks for against
    // what it gets, for as long as it is reduced.
    let memory_row = match reduced {
        _ if ceiling > machine => (Bytes(running.memory), Bytes(ceiling), Effect::AtRestart),
        Some(reason) => (Bytes(ceiling), Bytes(memory), Effect::Reduced(reason)),
        None => (Bytes(running.memory), Bytes(memory), Effect::Live),
    };
    let rows = [
        (
            "name",
            was.name.clone(),
            is.name.clone(),
            Effect::Refused("the name identifies the guest".into()),
        ),
        (
            "directory",
            was.directory.display().to_string(),
            is.directory.display().to_string(),
            Effect::AtRestart,
        ),
        (
            "disk_size",
            optional(was.disk_size),
            optional(is.disk_size),
            Effect::AtRestart,
        ),
        (
            "memory",
            memory_row.0.to_string(),
            memory_row.1.to_string(),
            memory_row.2,
        ),
        (
            "sound",
            sound(was.sound),
            sound(is.sound),
            Effect::AtRestart,
        ),
        (
            "home",
            was.home.to_string(),
            is.home.to_string(),
            Effect::Live,
        ),
        (
            "nested_virtualization",
            was.nested_virtualization.to_string(),
            is.nested_virtualization.to_string(),
            Effect::AtRestart,
        ),
        (
            "rosetta",
            was.rosetta.to_string(),
            is.rosetta.to_string(),
            Effect::AtRestart,
        ),
        (
            "displays",
            was.displays.to_string(),
            is.displays.to_string(),
            Effect::AtRestart,
        ),
        (
            "renderer",
            was.renderer.to_string(),
            is.renderer.to_string(),
            Effect::AtRestart,
        ),
        (
            "share",
            list(
                was.shares
                    .iter()
                    .map(|share| path(&share.path, share.read_only)),
            ),
            list(
                is.shares
                    .iter()
                    .map(|share| path(&share.path, share.read_only)),
            ),
            Effect::AtRestart,
        ),
        (
            "usb",
            list(was.usb.iter().map(|usb| path(&usb.image, usb.read_only))),
            list(is.usb.iter().map(|usb| path(&usb.image, usb.read_only))),
            Effect::Live,
        ),
        (
            "forward",
            list(was.forwards.iter().map(Forward::to_string)),
            list(is.forwards.iter().map(Forward::to_string)),
            Effect::Live,
        ),
    ];
    let mut changes: Vec<_> = rows
        .into_iter()
        .filter(|(_, old, new, _)| old != new)
        .map(|(property, old, new, effect)| change(property, old, new, effect))
        .collect();
    changes.sort_by_key(|change| match change.effect {
        Effect::Refused(_) | Effect::Starts => 0,
        Effect::Live | Effect::Reduced(_) => 1,
        Effect::AtRestart => 2,
    });
    Plan {
        changes,
        memory: memory.min(machine),
    }
}

/// What a saved machine state depends on, written beside it. The state restores only into equal
/// hardware and an untouched disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub hardware: Hardware,
    pub disk: Stamp,
}

/// A file's identity and last change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub inode: u64,
    pub size: u64,
    pub modified_ns: i128,
}

impl Stamp {
    pub fn of(metadata: &std::fs::Metadata) -> Stamp {
        use std::os::unix::fs::MetadataExt;
        Stamp {
            inode: metadata.ino(),
            size: metadata.size(),
            modified_ns: i128::from(metadata.mtime()) * 1_000_000_000
                + i128::from(metadata.mtime_nsec()),
        }
    }
}

impl Saved {
    /// Whether the state restores into a machine built from `hardware` whose disk is at `disk`;
    /// `None`, a disk that cannot be read, restores nothing.
    pub fn restores(&self, hardware: &Hardware, disk: Option<Stamp>) -> bool {
        self.hardware == *hardware && Some(self.disk) == disk
    }
}

/// Why a stop powers the guest off instead of saving its machine state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsaved {
    /// The file asks for other hardware than the machine runs on, so the next start builds a
    /// machine the state does not restore into.
    HardwareChanges,
    /// Virtualization.framework restores a machine with nested virtualization into a guest that
    /// does not run.
    NestedVirtualization,
}

impl fmt::Display for Unsaved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Unsaved::HardwareChanges => "its hardware changes at restart",
            Unsaved::NestedVirtualization => {
                "a machine with nested virtualization cannot be restored"
            }
        })
    }
}

/// Whether a stop saves the machine running on `running` when the file asks for `asked`: `None`
/// saves it.
pub fn unsaved(running: &Hardware, asked: &Hardware) -> Option<Unsaved> {
    if asked != running {
        Some(Unsaved::HardwareChanges)
    } else if running.nested_virtualization {
        Some(Unsaved::NestedVirtualization)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::GIB;

    const HOST: Host = Host {
        cpus: 8,
        memory: 18 * GIB,
        maximum_guest_memory: 16 * GIB,
        nested_virtualization: true,
        rosetta: true,
    };

    fn config(text: &str) -> Config {
        Config::parse(&format!("name = \"dev\"\n{text}"), Path::new("/Users/dyl")).unwrap()
    }

    fn running(text: &str, memory: u64) -> Running {
        let config = config(text);
        Running {
            hardware: config.hardware(&HOST),
            config,
            memory: memory * GIB,
        }
    }

    fn peer(name: &str, memory: u64) -> Peer {
        Peer {
            name: name.into(),
            memory: memory * GIB,
        }
    }

    /// The plan of `candidate` against a guest running `was` at `memory` GiB, without peers.
    fn change(was: &str, memory: u64, candidate: &str) -> Plan {
        plan(Some(&running(was, memory)), &config(candidate), &HOST, &[])
    }

    #[test]
    fn start() {
        let plan = plan(None, &config(""), &HOST, &[]);
        assert_eq!(plan.to_string(), "dev starts\n");
        assert_eq!(plan.memory, 16 * GIB);
        assert!(!plan.refused() && !plan.restart());
        assert_eq!(
            super::plan(None, &config("memory = \"8GiB\""), &HOST, &[]).memory,
            8 * GIB
        );
    }

    #[test]
    fn start_reduced() {
        let plan = plan(
            None,
            &config("memory = \"8GiB\""),
            &HOST,
            &[peer("first", 12)],
        );
        assert_eq!(
            plan.to_string(),
            "dev starts\nmemory 8GiB -> 4GiB reduced: first holds 12GiB\n"
        );
        assert_eq!(plan.memory, 4 * GIB);
        assert!(!plan.refused());
    }

    #[test]
    fn start_asking_nothing_takes_what_is_left() {
        let plan = plan(None, &config(""), &HOST, &[peer("first", 12)]);
        assert_eq!(plan.to_string(), "dev starts\n");
        assert_eq!(plan.memory, 4 * GIB);
    }

    #[test]
    fn start_below_the_minimum_is_refused() {
        let peers = [peer("second", 3), peer("first", 12)];
        let plan = plan(None, &config("memory = \"8GiB\""), &HOST, &peers);
        assert_eq!(
            plan.to_string(),
            "memory 8GiB -> 1GiB refused: below the minimum 2GiB, first holds 12GiB\n"
        );
        assert!(plan.refused());
        assert_eq!(plan.memory, GIB);
        let small = Host {
            memory: 3 * GIB,
            ..HOST
        };
        let plan = super::plan(None, &config(""), &small, &[]);
        assert_eq!(
            plan.to_string(),
            "memory none -> 1GiB refused: below the minimum 2GiB\n"
        );
    }

    #[test]
    fn unchanged() {
        let text = "memory = \"8GiB\"\nhome = true\n[[share]]\npath = \"/Users/dyl/code\"";
        let plan = change(text, 8, text);
        assert_eq!(plan.changes, []);
        assert_eq!(plan.to_string(), "");
        assert_eq!(plan.memory, 8 * GIB);
    }

    #[test]
    fn name_is_refused() {
        let was = running("directory = \"/vm\"", 16);
        let work = Config {
            name: "work".into(),
            ..was.config.clone()
        };
        let plan = plan(Some(&was), &work, &HOST, &[]);
        assert_eq!(
            plan.to_string(),
            "name dev -> work refused: the name identifies the guest\n"
        );
        assert!(plan.refused());
    }

    #[test]
    fn memory_is_live() {
        let plan = change("memory = \"16GiB\"", 16, "memory = \"14GiB\"");
        assert_eq!(plan.to_string(), "memory 16GiB -> 14GiB live\n");
        assert_eq!(plan.memory, 14 * GIB);
        assert!(!plan.restart());
        // A guest running reduced grows back once its peer stops.
        let plan = change("memory = \"8GiB\"", 4, "memory = \"8GiB\"");
        assert_eq!(plan.to_string(), "memory 4GiB -> 8GiB live\n");
    }

    #[test]
    fn memory_above_the_machine_is_at_restart() {
        let plan = change("memory = \"14GiB\"", 14, "memory = \"16GiB\"\nhome = true");
        assert_eq!(
            plan.to_string(),
            "home false -> true live\nmemory 14GiB -> 16GiB at restart\n"
        );
        assert_eq!(plan.memory, 14 * GIB);
        assert!(plan.restart() && !plan.refused());
        // A machine running reduced keeps its size until the restart.
        let plan = change("memory = \"8GiB\"", 4, "memory = \"12GiB\"");
        assert_eq!(plan.to_string(), "memory 4GiB -> 12GiB at restart\n");
        assert_eq!(plan.memory, 8 * GIB);
    }

    #[test]
    fn memory_is_reduced_by_peers() {
        let was = running("memory = \"8GiB\"", 8);
        let plan = plan(
            Some(&was),
            &config("memory = \"8GiB\""),
            &HOST,
            &[peer("first", 12)],
        );
        assert_eq!(
            plan.to_string(),
            "memory 8GiB -> 4GiB reduced: first holds 12GiB\n"
        );
        assert_eq!(plan.memory, 4 * GIB);
        assert!(!plan.refused());
        // Running at the reduced limit: the reduction still shows.
        let was = running("memory = \"8GiB\"", 4);
        let plan = super::plan(
            Some(&was),
            &config("memory = \"8GiB\""),
            &HOST,
            &[peer("first", 12)],
        );
        assert_eq!(
            plan.to_string(),
            "memory 8GiB -> 4GiB reduced: first holds 12GiB\n"
        );
    }

    #[test]
    fn a_running_guest_is_reduced_to_the_minimum_at_least() {
        let was = running("memory = \"8GiB\"", 8);
        let peers = [peer("first", 15)];
        let plan = plan(Some(&was), &config("memory = \"8GiB\""), &HOST, &peers);
        assert_eq!(
            plan.to_string(),
            "memory 8GiB -> 2GiB reduced: first holds 15GiB\n"
        );
        assert_eq!(plan.memory, 2 * GIB);
        assert!(!plan.refused());
        // Running at the minimum already: the reduction still shows, and nothing is refused.
        let was = running("memory = \"8GiB\"", 2);
        let plan = super::plan(Some(&was), &config("memory = \"8GiB\""), &HOST, &peers);
        assert_eq!(
            plan.to_string(),
            "memory 8GiB -> 2GiB reduced: first holds 15GiB\n"
        );
    }

    #[test]
    fn home_is_live() {
        assert_eq!(
            change("", 16, "home = true").to_string(),
            "home false -> true live\n"
        );
        assert_eq!(
            change("home = true", 16, "").to_string(),
            "home true -> false live\n"
        );
    }

    #[test]
    fn directory_is_at_restart() {
        let plan = change("directory = \"/a\"", 16, "directory = \"/b\"");
        assert_eq!(plan.to_string(), "directory /a -> /b at restart\n");
        assert!(plan.restart());
    }

    #[test]
    fn disk_size_is_at_restart() {
        let plan = change("", 16, "disk_size = \"200GiB\"");
        assert_eq!(plan.to_string(), "disk_size none -> 200GiB at restart\n");
        let plan = change("disk_size = \"100GiB\"", 16, "disk_size = \"200GiB\"");
        assert_eq!(plan.to_string(), "disk_size 100GiB -> 200GiB at restart\n");
    }

    #[test]
    fn sound_is_at_restart() {
        let plan = change(
            "sound = { output = true }",
            16,
            "sound = { output = true, input = true }",
        );
        assert_eq!(
            plan.to_string(),
            "sound output -> output+input at restart\n"
        );
        let plan = change("", 16, "sound = { input = true }");
        assert_eq!(plan.to_string(), "sound off -> input at restart\n");
    }

    #[test]
    fn usb_is_live() {
        let usb = "[[usb]]\nimage = \"/Users/dyl/extra.img\"\nread_only = true";
        let plan = change("", 16, usb);
        assert_eq!(
            plan.to_string(),
            "usb none -> /Users/dyl/extra.img:ro live\n"
        );
        assert!(!plan.restart());
    }

    #[test]
    fn forward_is_live() {
        let forward = "[[forward]]\nguest = 80\nlisten = \"127.0.0.1:8080\"";
        let plan = change("", 16, forward);
        assert_eq!(
            plan.to_string(),
            "forward none -> 127.0.0.1:8080=vsock:80 live\n"
        );
        assert!(!plan.restart());
        let plan = change(forward, 16, "");
        assert_eq!(
            plan.to_string(),
            "forward 127.0.0.1:8080=vsock:80 -> none live\n"
        );
    }

    #[test]
    fn rosetta_is_at_restart() {
        let plan = change("", 16, "rosetta = true");
        assert_eq!(plan.to_string(), "rosetta false -> true at restart\n");
        assert!(plan.restart());
    }

    #[test]
    fn share_is_at_restart() {
        let shares = "[[share]]\npath = \"/Users/dyl/code\"\nread_only = true\n\
                      [[share]]\npath = \"/Users/dyl/Downloads\"";
        let plan = change("", 16, shares);
        assert_eq!(
            plan.to_string(),
            "share none -> /Users/dyl/code:ro,/Users/dyl/Downloads at restart\n"
        );
        assert!(plan.restart());
        let plan = change(shares, 16, "");
        assert_eq!(
            plan.to_string(),
            "share /Users/dyl/code:ro,/Users/dyl/Downloads -> none at restart\n"
        );
    }

    /// The example of every effect, with `home` for the share.
    #[test]
    fn memory_home_and_sound() {
        let plan = change(
            "memory = \"16GiB\"",
            16,
            "memory = \"14GiB\"\nhome = true\nsound = { output = true }",
        );
        assert_eq!(
            plan.to_string(),
            "memory 16GiB -> 14GiB live\nhome false -> true live\nsound off -> output at restart\n"
        );
        let effects: Vec<_> = plan
            .changes
            .iter()
            .map(|change| change.effect.to_string())
            .collect();
        assert_eq!(effects, ["live", "live", "at restart"]);
        assert!(!plan.refused() && plan.restart());
    }

    #[test]
    fn a_saved_state_restores_into_equal_hardware_and_an_untouched_disk() {
        let hardware = config("memory = \"8GiB\"").hardware(&HOST);
        let disk = Stamp {
            inode: 7,
            size: 4096,
            modified_ns: 1,
        };
        let saved = Saved {
            hardware: hardware.clone(),
            disk,
        };
        assert!(saved.restores(&hardware, Some(disk)));
        assert!(!saved.restores(&hardware, None));
        let written = Stamp {
            modified_ns: 2,
            ..disk
        };
        assert!(!saved.restores(&hardware, Some(written)));
        let larger = config("memory = \"12GiB\"").hardware(&HOST);
        assert!(!saved.restores(&larger, Some(disk)));
    }

    #[test]
    fn a_stop_saves_unchanged_hardware_without_nested_virtualization() {
        let plain = config("").hardware(&HOST);
        assert_eq!(unsaved(&plain, &plain), None);
        let sound = config("sound = { output = true }").hardware(&HOST);
        assert_eq!(unsaved(&plain, &sound), Some(Unsaved::HardwareChanges));
        let nested = config("nested_virtualization = true").hardware(&HOST);
        assert!(nested.nested_virtualization);
        assert_eq!(
            unsaved(&nested, &nested),
            Some(Unsaved::NestedVirtualization)
        );
        // Changed hardware is the reason given first.
        assert_eq!(unsaved(&nested, &plain), Some(Unsaved::HardwareChanges));
    }

    #[test]
    fn stamp() {
        let path =
            std::env::temp_dir().join(format!("hypervisor-core-stamp-{}", std::process::id()));
        std::fs::write(&path, b"disk").unwrap();
        let before = Stamp::of(&std::fs::metadata(&path).unwrap());
        assert_eq!(before.size, 4);
        assert!(before.inode != 0 && before.modified_ns > 0);
        std::fs::write(&path, b"disk grown").unwrap();
        let after = Stamp::of(&std::fs::metadata(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        assert_eq!((after.inode, after.size), (before.inode, 10));
        assert_ne!(after, before);
    }
}
