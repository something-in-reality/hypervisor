//! The one reconciliation: what a configuration changes against the running guest.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::config::{Config, Hardware, Host};
use crate::memory::Peer;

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
        self.changes.iter().any(|change| matches!(change.effect, Effect::Refused(_)))
    }

    /// Whether any change waits for a restart.
    pub fn restart(&self) -> bool {
        self.changes.iter().any(|change| change.effect == Effect::AtRestart)
    }
}

/// One line per change: `memory 14GiB -> 16GiB live`, `sound output -> output+input at restart`,
/// `name a -> b refused: <reason>`, `memory 8GiB -> 4GiB reduced: <peer> holds 12GiB`. With no
/// guest running, the one line `<name> starts` (or `memory … refused: …`).
impl fmt::Display for Plan {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!()
    }
}

/// Plans `candidate` against the running guest, or against none.
///
/// Rules (EVIDENCE.md §A): `name` refused; `memory` live, reduced when the peers leave less,
/// refused at a start that leaves less than `memory::MINIMUM`; `home` live; `directory`,
/// `disk_size`, `sound` and `share` at restart.
pub fn plan(_running: Option<&Running>, _candidate: &Config, _host: &Host, _peers: &[Peer]) -> Plan {
    todo!()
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
