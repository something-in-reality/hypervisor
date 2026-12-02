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

impl Running {
    /// Takes from `candidate` what `plan` changes live: the memory asked for, the home, the USB
    /// disks and the forwards. The rest stays as the machine runs it.
    pub fn apply(&mut self, candidate: &Config) {
        self.config.memory = candidate.memory;
        self.config.home = candidate.home;
        self.config.usb.clone_from(&candidate.usb);
        self.config.forwards.clone_from(&candidate.forwards);
    }

    /// The hardware the file asks for when the guest stops: `candidate`'s on `host`, or the
    /// machine's own for a file that does not read (`None`) or that is refused, neither of which
    /// asks the running guest for anything.
    pub fn asked(&self, candidate: Option<&Config>, host: &Host) -> Hardware {
        candidate
            .filter(|candidate| !plan(Some(self), candidate, host, &[]).refused())
            .map_or_else(
                || self.hardware.clone(),
                |candidate| candidate.hardware(host),
            )
    }
}

/// When a changed property takes effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// No guest runs: the configuration starts one.
    Starts,
    Live,
    /// Memory lowered below the machine's size: live, and other hardware than the machine's
    /// from then on, so the next stop powers the guest off instead of saving it.
    Lowered,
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
    /// Why no stop saves a machine built from the configuration, when none does.
    pub unsaved: Option<Unsaved>,
}

impl Plan {
    /// Whether any change is refused; the configuration is then not applied.
    pub fn refused(&self) -> bool {
        self.changes
            .iter()
            .any(|change| matches!(change.effect, Effect::Refused(_)))
    }
}

/// One line per change: `memory 14GiB -> 16GiB live`, `sound output -> output+input at restart`,
/// `name a -> b refused: <reason>`, `memory 8GiB -> 4GiB reduced: <peer> holds 12GiB`. With no
/// guest running, the one line `<name> starts` (or `memory … refused: …`). Then, for a
/// configuration whose machine no stop saves, `a stop powers off instead of saving: <why>`.
impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.changes
            .iter()
            .try_for_each(|change| writeln!(f, "{change}"))?;
        self.unsaved
            .iter()
            .try_for_each(|why| writeln!(f, "a stop powers off instead of saving: {why}"))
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
            Effect::Lowered => write!(f, "live: {UNSAVED}"),
            Effect::AtRestart => write!(f, "at restart"),
            Effect::Reduced(reason) => write!(f, "reduced: {reason}"),
            Effect::Refused(reason) => write!(f, "refused: {reason}"),
        }
    }
}

/// What memory lowered below the machine's size costs (`unsaved`).
const UNSAVED: &str = "the next stop powers off instead of saving";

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

/// Every property of a configuration but its memory, in the file's order: its key, its value as
/// a plan shows it, and when a change to it reaches a running guest.
fn properties(config: &Config) -> Vec<(&'static str, String, Effect)> {
    let Config {
        name,
        directory,
        disk_size,
        memory: _,
        sound: streams,
        home,
        nested_virtualization,
        rosetta,
        displays,
        shares,
        forwards,
        usb,
    } = config;
    let shares = shares
        .iter()
        .map(|share| path(&share.path, share.read_only));
    let usb = usb.iter().map(|usb| path(&usb.image, usb.read_only));
    let forwards = forwards.iter().map(Forward::to_string);
    let identifies = Effect::Refused("the name identifies the guest".into());
    let directory = directory.display().to_string();
    let nested = nested_virtualization.to_string();
    vec![
        ("name", name.clone(), identifies),
        ("directory", directory, Effect::AtRestart),
        ("disk_size", optional(*disk_size), Effect::AtRestart),
        ("sound", sound(*streams), Effect::AtRestart),
        ("home", home.to_string(), Effect::Live),
        ("nested_virtualization", nested, Effect::AtRestart),
        ("rosetta", rosetta.to_string(), Effect::AtRestart),
        ("displays", displays.to_string(), Effect::AtRestart),
        ("share", list(shares), Effect::AtRestart),
        ("usb", list(usb), Effect::Live),
        ("forward", list(forwards), Effect::Live),
    ]
}

/// Where memory stands among `properties`: after `disk_size`.
const MEMORY: usize = 3;

/// Plans `candidate` against the running guest, or against none.
///
/// A configuration that asks for less memory than `memory::MINIMUM` is refused. With no guest
/// running the plan is the start, refused too when the peers leave the guest less than that. Against a running guest each property that differs is one change: what the
/// machine is built from (`Hardware`, the directory, the disk's size) takes effect at restart,
/// what the hypervisor holds beside the machine (the home's mount, forwards, USB disks) live, and
/// the name, which identifies the guest, never.
///
/// Memory is live up to the running machine's size and at restart above it. Below the machine's
/// size it is `Lowered`, shown against the machine's size for as long as the file asks for less:
/// the file then asks for other hardware, which a stop does not save (`unsaved`). A limit the
/// peers leave less than is `Reduced` to what they leave, and never below `memory::MINIMUM`,
/// which is what the hypervisor's tick applies (`memory::running`).
///
/// Changes are ordered refused, then live, then at restart, each in configuration order.
pub fn plan(running: Option<&Running>, candidate: &Config, host: &Host, peers: &[Peer]) -> Plan {
    let limit = candidate.memory.map(|Bytes(bytes)| bytes);
    let asked = candidate.hardware(host);
    let ceiling = asked.memory;
    let unsaved = unsaved(&asked, &asked);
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
    let minimum = format!("below the minimum {}", Bytes(memory::MINIMUM));
    // The file itself asks for less than a guest runs with.
    let below = limit.is_some_and(|limit| limit < memory::MINIMUM);
    let Some(running) = running else {
        let old = optional(candidate.memory);
        let new = Bytes(memory).to_string();
        let changes = if memory < memory::MINIMUM {
            let reason = match holder {
                Some(holder) if !below => format!("{minimum}, {holder}"),
                _ => minimum,
            };
            vec![change("memory", old, new, Effect::Refused(reason))]
        } else {
            let starts = change(
                "name",
                "none".into(),
                candidate.name.clone(),
                Effect::Starts,
            );
            let reduced = reduced.map(|reason| change("memory", old, new, Effect::Reduced(reason)));
            std::iter::once(starts).chain(reduced).collect()
        };
        return Plan {
            changes,
            memory,
            unsaved,
        };
    };
    let machine = running.hardware.memory;
    // A running guest keeps at least the minimum, as the tick applies it.
    let limit_among = |peers: &[Peer]| memory::running(limit, ceiling, host.memory, peers);
    let memory = limit_among(peers);
    let reduced = (limit.is_some() && memory < limit_among(&[]))
        .then_some(holder)
        .flatten();
    // A guest the peers reduce shows what it asks for against what it gets, for as long as it
    // is reduced.
    let (old, new, effect) = match reduced {
        _ if below => (running.memory, ceiling, Effect::Refused(minimum)),
        _ if ceiling > machine => (running.memory, ceiling, Effect::AtRestart),
        Some(reason) if ceiling < machine => {
            let reason = format!("{reason}; {UNSAVED}");
            (ceiling, memory, Effect::Reduced(reason))
        }
        Some(reason) => (ceiling, memory, Effect::Reduced(reason)),
        None if ceiling < machine => (machine, memory, Effect::Lowered),
        None => (running.memory, memory, Effect::Live),
    };
    let (old, new) = (Bytes(old).to_string(), Bytes(new).to_string());
    let mut changes: Vec<Change> = properties(&running.config)
        .into_iter()
        .zip(properties(candidate))
        .map(|((property, old, effect), (_, new, _))| change(property, old, new, effect))
        .collect();
    changes.insert(MEMORY, change("memory", old, new, effect));
    changes.retain(|change| change.old != change.new);
    changes.sort_by_key(|change| match change.effect {
        Effect::Refused(_) | Effect::Starts => 0,
        Effect::Live | Effect::Lowered | Effect::Reduced(_) => 1,
        Effect::AtRestart => 2,
    });
    Plan {
        changes,
        memory: memory.min(machine),
        unsaved,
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
    /// The stamp of the file at `path`; `None` when it cannot be read.
    pub fn of(path: &Path) -> Option<Stamp> {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path).ok()?;
        Some(Stamp {
            inode: metadata.ino(),
            size: metadata.size(),
            modified_ns: i128::from(metadata.mtime()) * 1_000_000_000
                + i128::from(metadata.mtime_nsec()),
        })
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
    /// Virtualization.framework does not save a machine with the display's device: "Unsupported
    /// custom virtio device in configuration".
    Displays,
}

impl fmt::Display for Unsaved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Unsaved::HardwareChanges => "its hardware changes at restart",
            Unsaved::NestedVirtualization => {
                "a machine with nested virtualization cannot be restored"
            }
            Unsaved::Displays => "a machine with a display cannot be saved",
        })
    }
}

/// Whether a stop saves the machine running on `running` when the file asks for `asked`: `None`
/// saves it. Of several reasons the first of `Unsaved` is given.
pub fn unsaved(running: &Hardware, asked: &Hardware) -> Option<Unsaved> {
    if asked != running {
        Some(Unsaved::HardwareChanges)
    } else if running.nested_virtualization {
        Some(Unsaved::NestedVirtualization)
    } else if running.displays > 0 {
        Some(Unsaved::Displays)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use proptest::prelude::*;

    use super::*;
    use crate::config::GIB;
    use crate::strategy;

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
        assert!(!plan.refused());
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
        // A guest the peers reduced is given more, up to what it asks for.
        let plan = change("memory = \"16GiB\"", 12, "memory = \"16GiB\"");
        assert_eq!(plan.to_string(), "memory 12GiB -> 16GiB live\n");
        assert_eq!(plan.memory, 16 * GIB);
        // A guest running reduced grows back once its peer stops.
        let plan = change("memory = \"8GiB\"", 4, "memory = \"8GiB\"");
        assert_eq!(plan.to_string(), "memory 4GiB -> 8GiB live\n");
    }

    #[test]
    fn memory_below_the_machine_is_live_and_costs_the_save() {
        let plan = change("memory = \"16GiB\"", 16, "memory = \"14GiB\"");
        assert_eq!(
            plan.to_string(),
            "memory 16GiB -> 14GiB live: the next stop powers off instead of saving\n"
        );
        assert_eq!(plan.memory, 14 * GIB);
        assert!(!plan.refused());
        // Applied, and for as long as the file asks for less than the machine has.
        let mut running = running("memory = \"16GiB\"", 16);
        let lower = config("memory = \"14GiB\"");
        running.apply(&lower);
        running.memory = 14 * GIB;
        let later = super::plan(Some(&running), &lower, &HOST, &[]);
        assert_eq!(later.to_string(), plan.to_string());
        assert_eq!(
            unsaved(&running.hardware, &lower.hardware(&HOST)),
            Some(Unsaved::HardwareChanges)
        );
        // Back at the machine's size nothing is left of it.
        let plan = super::plan(Some(&running), &config("memory = \"16GiB\""), &HOST, &[]);
        assert_eq!(plan.to_string(), "memory 14GiB -> 16GiB live\n");
        // Lowered and reduced by a peer below that: both are said.
        let plan = super::plan(Some(&running), &lower, &HOST, &[peer("first", 12)]);
        assert_eq!(
            plan.to_string(),
            "memory 14GiB -> 4GiB reduced: first holds 12GiB; \
             the next stop powers off instead of saving\n"
        );
    }

    #[test]
    fn memory_below_the_minimum_is_refused() {
        // A running guest keeps what it has: a refused file is not applied.
        let plan = change("memory = \"8GiB\"", 8, "memory = \"1GiB\"\nhome = true");
        assert_eq!(
            plan.to_string(),
            "memory 8GiB -> 1GiB refused: below the minimum 2GiB\nhome false -> true live\n"
        );
        assert!(plan.refused());
        // The minimum itself is asked for freely.
        let plan = change("memory = \"8GiB\"", 8, "memory = \"2GiB\"");
        assert!(!plan.refused());
        assert_eq!(plan.memory, 2 * GIB);
        // A start says the same, and does not name a peer for what the file asks.
        let low = config("memory = \"1GiB\"");
        let plan = super::plan(None, &low, &HOST, &[peer("first", 12)]);
        assert_eq!(
            plan.to_string(),
            "memory 1GiB -> 1GiB refused: below the minimum 2GiB\n"
        );
        assert!(plan.refused());
    }

    #[test]
    fn a_stop_asks_what_an_applied_file_asks() {
        let running = running("memory = \"8GiB\"", 8);
        let asked = |text: &str| running.asked(Some(&config(text)), &HOST);
        assert_eq!(asked("memory = \"8GiB\""), running.hardware);
        assert_eq!(asked("memory = \"4GiB\"").memory, 4 * GIB);
        assert!(
            asked("memory = \"8GiB\"\nsound = { output = true }")
                .sound
                .output
        );
        // A file that does not read, or is refused, leaves the machine's hardware to be saved.
        assert_eq!(running.asked(None, &HOST), running.hardware);
        assert_eq!(asked("memory = \"1GiB\""), running.hardware);
        let renamed = Config {
            name: "work".into(),
            ..running.config.clone()
        };
        assert_eq!(running.asked(Some(&renamed), &HOST), running.hardware);
        assert_eq!(
            unsaved(&running.hardware, &asked("memory = \"1GiB\"")),
            None
        );
    }

    #[test]
    fn memory_above_the_machine_is_at_restart() {
        let plan = change("memory = \"14GiB\"", 14, "memory = \"16GiB\"\nhome = true");
        assert_eq!(
            plan.to_string(),
            "home false -> true live\nmemory 14GiB -> 16GiB at restart\n"
        );
        assert_eq!(plan.memory, 14 * GIB);
        assert!(!plan.refused());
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
    }

    #[test]
    fn forward_is_live() {
        let forward = "[[forward]]\nguest = 80\nlisten = \"127.0.0.1:8080\"";
        let plan = change("", 16, forward);
        assert_eq!(
            plan.to_string(),
            "forward none -> 127.0.0.1:8080=vsock:80 live\n"
        );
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
            "memory 16GiB -> 14GiB live: the next stop powers off instead of saving\n\
             home false -> true live\nsound off -> output at restart\n"
        );
        let effects: Vec<_> = plan
            .changes
            .iter()
            .map(|change| change.effect.to_string())
            .collect();
        assert_eq!(effects[1..], ["live", "at restart"]);
        assert!(!plan.refused());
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
        let displays = config("displays = 1").hardware(&HOST);
        assert_eq!(unsaved(&displays, &displays), Some(Unsaved::Displays));
        // Changed hardware is the reason given first.
        assert_eq!(unsaved(&nested, &plain), Some(Unsaved::HardwareChanges));
        assert_eq!(unsaved(&displays, &plain), Some(Unsaved::HardwareChanges));
    }

    #[test]
    fn a_plan_says_why_no_stop_saves_the_machine() {
        let line =
            "a stop powers off instead of saving: a machine with a display cannot be saved\n";
        let displays = config("displays = 1");
        let start = plan(None, &displays, &HOST, &[]);
        assert_eq!(start.unsaved, Some(Unsaved::Displays));
        assert_eq!(start.to_string(), format!("dev starts\n{line}"));
        // It is said of the file, changed or not, and of the machine the file asks for.
        let running = settled(displays.clone(), &HOST).unwrap();
        assert_eq!(
            plan(Some(&running), &displays, &HOST, &[]).to_string(),
            line
        );
        let headless = plan(Some(&running), &config(""), &HOST, &[]);
        assert_eq!(headless.to_string(), "displays 1 -> 0 at restart\n");
        let nested = plan(None, &config("nested_virtualization = true"), &HOST, &[]);
        assert_eq!(
            nested.to_string(),
            "dev starts\na stop powers off instead of saving: a machine with nested \
             virtualization cannot be restored\n"
        );
        assert_eq!(plan(None, &config(""), &HOST, &[]).unsaved, None);
    }

    #[test]
    fn stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.raw");
        assert_eq!(Stamp::of(&path), None);
        std::fs::write(&path, b"disk").unwrap();
        let before = Stamp::of(&path).unwrap();
        assert_eq!(before.size, 4);
        assert!(before.inode != 0 && before.modified_ns > 0);
        std::fs::write(&path, b"disk grown").unwrap();
        let after = Stamp::of(&path).unwrap();
        assert_eq!((after.inode, after.size), (before.inode, 10));
        assert_ne!(after, before);
    }

    /// A guest running `config` on `host` at the limit it has without peers; `None` for a
    /// configuration whose start is refused.
    fn settled(config: Config, host: &Host) -> Option<Running> {
        let start = plan(None, &config, host, &[]);
        (!start.refused()).then(|| Running {
            hardware: config.hardware(host),
            config,
            memory: start.memory,
        })
    }

    /// Two configurations of one guest.
    fn two() -> impl Strategy<Value = (Config, Config)> {
        strategy::name().prop_flat_map(|name| {
            (
                strategy::config_named(Just(name.clone())),
                strategy::config_named(Just(name)),
            )
        })
    }

    fn rank(effect: &Effect) -> u8 {
        match effect {
            Effect::Refused(_) | Effect::Starts => 0,
            Effect::Live | Effect::Lowered | Effect::Reduced(_) => 1,
            Effect::AtRestart => 2,
        }
    }

    proptest! {
        #[test]
        fn a_running_guest_s_own_file_changes_nothing(
            config in strategy::config(),
            host in strategy::host(),
        ) {
            let Some(running) = settled(config.clone(), &host) else {
                return Ok(());
            };
            let plan = plan(Some(&running), &config, &host, &[]);
            prop_assert_eq!(plan.changes, []);
            prop_assert_eq!(plan.memory, running.memory);
        }

        #[test]
        fn changes_are_ordered_and_one_per_property(
            (was, is) in two(),
            host in strategy::host(),
            peers in strategy::peers(),
        ) {
            let Some(running) = settled(was, &host) else {
                return Ok(());
            };
            let plan = plan(Some(&running), &is, &host, &peers);
            prop_assert!(plan.changes.is_sorted_by_key(|change| rank(&change.effect)));
            let mut properties: Vec<_> = plan.changes.iter().map(|c| &c.property).collect();
            properties.sort();
            prop_assert!(properties.windows(2).all(|pair| pair[0] != pair[1]));
            // One guest's files differ in nothing that is refused but memory below the minimum.
            let below = is.memory.is_some_and(|Bytes(asked)| asked < memory::MINIMUM);
            prop_assert_eq!(plan.refused(), below);
            prop_assert!(plan.memory >= memory::MINIMUM);
        }

        /// `Running::apply` takes exactly what the plan calls live: afterwards the plan is the
        /// same but for those lines. Memory's line compares the limit the tick sets.
        #[test]
        fn apply_takes_what_the_plan_calls_live(
            (was, is) in two(),
            host in strategy::host(),
            peers in strategy::peers(),
        ) {
            let Some(mut running) = settled(was, &host) else {
                return Ok(());
            };
            let hardware = running.hardware.clone();
            let before = plan(Some(&running), &is, &host, &peers);
            running.apply(&is);
            let after = plan(Some(&running), &is, &host, &peers);
            let left: Vec<Change> = before
                .changes
                .into_iter()
                .filter(|change| change.effect != Effect::Live || change.property == "memory")
                .collect();
            prop_assert_eq!(after.changes, left);
            prop_assert_eq!(running.hardware, hardware);
        }

        /// A stop that does not save for changed hardware was planned: a line at restart, a
        /// line that says what memory below the machine's size costs, or a refusal.
        #[test]
        fn hardware_a_stop_would_not_save_shows_in_the_plan(
            (was, is) in two(),
            host in strategy::host(),
        ) {
            let Some(running) = settled(was, &host) else {
                return Ok(());
            };
            let asked = is.hardware(&host);
            let plan = plan(Some(&running), &is, &host, &[]);
            let said = plan.changes.iter().any(|change| match &change.effect {
                Effect::AtRestart | Effect::Lowered | Effect::Refused(_) => true,
                Effect::Reduced(reason) => reason.ends_with(UNSAVED),
                Effect::Live | Effect::Starts => false,
            });
            if unsaved(&running.hardware, &asked) == Some(Unsaved::HardwareChanges) {
                prop_assert!(said, "{plan}");
            }
            let lowered = asked.memory < running.hardware.memory && !plan.refused();
            prop_assert_eq!(plan.to_string().contains(UNSAVED), lowered, "{}", plan);
            if plan.changes.is_empty() {
                prop_assert_eq!(&asked, &running.hardware);
            }
        }

        #[test]
        fn a_start_is_refused_exactly_below_the_minimum(
            config in strategy::config(),
            host in strategy::host(),
            peers in strategy::peers(),
        ) {
            let plan = plan(None, &config, &host, &peers);
            prop_assert_eq!(plan.refused(), plan.memory < memory::MINIMUM);
            prop_assert!(plan.memory <= config.hardware(&host).memory);
            let starts = format!("{} starts\n", config.name);
            prop_assert!(plan.refused() || plan.to_string().starts_with(&starts));
        }

        #[test]
        fn a_state_restores_into_its_own_hardware_and_disk_alone(
            (was, is) in two(),
            host in strategy::host(),
            stamps: [(u64, u64, i64); 2],
        ) {
            let [disk, other] = stamps.map(|(inode, size, modified)| Stamp {
                inode,
                size,
                modified_ns: modified.into(),
            });
            let (was, is) = (was.hardware(&host), is.hardware(&host));
            let saved = Saved { hardware: was.clone(), disk };
            prop_assert!(saved.restores(&was, Some(disk)));
            prop_assert!(!saved.restores(&was, None));
            prop_assert_eq!(saved.restores(&is, Some(disk)), is == was);
            prop_assert_eq!(saved.restores(&was, Some(other)), other == disk);
            // What a stop saves, the next start of the same file restores.
            let saveable = !was.nested_virtualization && was.displays == 0;
            prop_assert_eq!(unsaved(&was, &is).is_none(), is == was && saveable);
            let json = serde_json::to_string(&saved).unwrap();
            prop_assert_eq!(serde_json::from_str::<Saved>(&json).unwrap(), saved);
        }
    }
}
