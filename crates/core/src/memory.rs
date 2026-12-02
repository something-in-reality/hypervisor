//! Memory: how guests share the Mac.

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
pub fn effective(limit: Option<u64>, ceiling: u64, host_memory: u64, peers: &[Peer]) -> u64 {
    let held: u64 = peers.iter().map(|peer| peer.memory).sum();
    let free = host_memory.saturating_sub(RESERVE).saturating_sub(held);
    limit.unwrap_or(ceiling).min(ceiling).min(free)
}

/// A running guest's limit: its effective limit, and never less than `MINIMUM`, which a guest
/// keeps whatever its peers hold.
pub fn running(limit: Option<u64>, ceiling: u64, host_memory: u64, peers: &[Peer]) -> u64 {
    effective(limit, ceiling, host_memory, peers).max(MINIMUM)
}

/// The guest's `/proc/meminfo`, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestMemory {
    /// `MemTotal`: the ceiling less the kernel's own reservation. The balloon does not lower it.
    pub total: u64,
    /// `MemFree`
    pub free: u64,
    /// `MemAvailable`
    pub available: u64,
    /// `Balloon`: what the balloon holds, which is neither free nor the guest's use.
    #[serde(default)]
    pub balloon: u64,
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::strategy;

    fn peer(name: &str, memory: u64) -> Peer {
        Peer {
            name: name.into(),
            memory,
        }
    }

    #[test]
    fn effective_is_the_least() {
        let ceiling = 18 * GIB;
        let host = 24 * GIB;
        assert_eq!(effective(None, ceiling, host, &[]), 18 * GIB);
        assert_eq!(effective(Some(8 * GIB), ceiling, host, &[]), 8 * GIB);
        assert_eq!(effective(Some(32 * GIB), ceiling, host, &[]), 18 * GIB);
        assert_eq!(effective(None, ceiling, 16 * GIB, &[]), 14 * GIB);
        assert_eq!(
            effective(Some(8 * GIB), ceiling, 18 * GIB, &[peer("first", 12 * GIB)]),
            4 * GIB
        );
        let peers = [peer("a", 12 * GIB), peer("b", 12 * GIB)];
        assert_eq!(effective(Some(8 * GIB), ceiling, host, &peers), 0);
    }

    #[test]
    fn a_running_guest_keeps_the_minimum() {
        let (ceiling, host) = (18 * GIB, 24 * GIB);
        assert_eq!(running(Some(8 * GIB), ceiling, host, &[]), 8 * GIB);
        let peers = [peer("a", 12 * GIB), peer("b", 9 * GIB)];
        assert_eq!(effective(Some(8 * GIB), ceiling, host, &peers), GIB);
        assert_eq!(running(Some(8 * GIB), ceiling, host, &peers), MINIMUM);
        assert_eq!(running(Some(GIB), ceiling, host, &[]), MINIMUM);
    }

    proptest! {
        #[test]
        fn effective_is_within_every_bound(
            limit in proptest::option::of(0..=64 * GIB),
            ceiling in 0..=64 * GIB,
            host in 0..=64 * GIB,
            peers in strategy::peers(),
        ) {
            let memory = effective(limit, ceiling, host, &peers);
            let held: u64 = peers.iter().map(|peer| peer.memory).sum();
            prop_assert!(memory <= ceiling && memory <= limit.unwrap_or(ceiling));
            // The guests' limits and the reserve fit in the Mac.
            prop_assert!(memory + held + RESERVE <= host.max(held + RESERVE));
            // Fewer peers never lower it.
            prop_assert!(memory <= effective(limit, ceiling, host, &peers[..peers.len() / 2]));
            let running = running(limit, ceiling, host, &peers);
            prop_assert_eq!(running, memory.max(MINIMUM));
        }
    }
}
