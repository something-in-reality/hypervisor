//! Memory: how guests share the Mac, and the balloon's target.

use serde::{Deserialize, Serialize};

use crate::config::GIB;

/// The memory the Mac keeps for itself.
pub const RESERVE: u64 = 2 * GIB;
/// The least a guest runs with.
pub const MINIMUM: u64 = 2 * GIB;

/// Another running guest and the limit it runs at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub name: String,
    pub memory: u64,
}

/// A guest's effective limit: the least of its configured `limit`, the memory ceiling, and the
/// Mac's memory less the reserve and the other running guests' effective limits. May be below
/// `MINIMUM`, which refuses a start.
pub fn effective(_limit: Option<u64>, _ceiling: u64, _host_memory: u64, _peers: &[Peer]) -> u64 {
    todo!()
}

/// The Mac's memory pressure, `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning,
/// 4 critical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostMemory {
    pub pressure: u32,
}

/// The guest's `/proc/meminfo`, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestMemory {
    /// `MemTotal`: the ceiling less what the balloon holds.
    pub total: u64,
    /// `MemFree`
    pub free: u64,
    /// `MemAvailable`
    pub available: u64,
}

/// Decides the balloon's target, the memory the guest has, every 2 s.
///
/// - At rest the target is the limit, so the guest has all of its memory at once.
/// - Memory the guest used and then freed is still held on the Mac. Once `RECLAIM` of it has
///   built up (the peak of `total - free` since the last reclaim, less its present value), the
///   target drops to what the guest uses plus `HEADROOM` until the balloon has taken the free
///   pages, which returns them to the Mac; then it is the limit again.
/// - While the Mac is under pressure (level 2 or more) the target is what the guest cannot
///   free (`total - available`) plus `HEADROOM`, never below `MINIMUM` and never above the limit.
#[derive(Debug, Default)]
pub struct Controller {
    _private: (),
}

impl Controller {
    pub const HEADROOM: u64 = GIB;
    pub const RECLAIM: u64 = GIB;

    /// The target for this tick.
    pub fn target(&mut self, _host: HostMemory, _guest: GuestMemory, _limit: u64) -> u64 {
        todo!()
    }
}
