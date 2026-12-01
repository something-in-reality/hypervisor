//! Memory: how guests share the Mac, and the balloon's target.

use serde::{Deserialize, Serialize};

use crate::config::{GIB, MIB};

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

/// The Mac's memory pressure, `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning,
/// 4 critical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostMemory {
    pub pressure: u32,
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

/// Decides the balloon's target, the memory the guest has, every 2 s.
///
/// The guest has `total - balloon`. It uses that less `free`, and cannot free that less
/// `available`.
///
/// - At rest the target is the limit, so the guest has all of its memory at once.
/// - Memory the guest used and then freed is still held on the Mac. Once `RECLAIM` of it has
///   built up (the peak of the guest's use since the last reclaim, less its present value), the
///   target drops to what the guest uses plus `HEADROOM` until the balloon has taken the free
///   pages, which returns them to the Mac; then it is the limit again.
/// - While the Mac is under pressure (level 2 or more) the target is what the guest cannot
///   free plus `HEADROOM`, never below `MINIMUM` and never above the limit.
#[derive(Debug, Default)]
pub struct Controller {
    /// The peak of the guest's use since the last reclaim.
    peak: u64,
    /// The target of the reclaim under way.
    reclaim: Option<u64>,
}

impl Controller {
    pub const HEADROOM: u64 = GIB;
    pub const RECLAIM: u64 = GIB;
    /// How close what the guest has comes to a reclaim's target before the reclaim ends.
    const CAUGHT_UP: u64 = 256 * MIB;

    /// The target for this tick.
    pub fn target(&mut self, host: HostMemory, guest: GuestMemory, limit: u64) -> u64 {
        let clamp = |target: u64| target.clamp(MINIMUM.min(limit), limit);
        let has = guest.total.saturating_sub(guest.balloon);
        let used = has.saturating_sub(guest.free);
        if host.pressure >= 2 {
            self.reclaim = None;
            self.peak = used;
            return clamp(has.saturating_sub(guest.available) + Self::HEADROOM);
        }
        self.peak = self.peak.max(used);
        match self.reclaim {
            Some(target) if has > target + Self::CAUGHT_UP && used <= target => target,
            Some(_) => {
                self.reclaim = None;
                self.peak = used;
                limit
            }
            None if self.peak - used >= Self::RECLAIM => {
                let target = (used + Self::HEADROOM).min(limit);
                self.reclaim = Some(target);
                target
            }
            None => limit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: u64 = 16 * GIB;
    const NORMAL: HostMemory = HostMemory { pressure: 1 };
    const WARNING: HostMemory = HostMemory { pressure: 2 };

    fn peer(name: &str, memory: u64) -> Peer {
        Peer {
            name: name.into(),
            memory,
        }
    }

    /// A guest that has `has` under an 18 GiB ceiling, uses `used` of it and could free all but
    /// `fixed`.
    fn guest(has: u64, used: u64, fixed: u64) -> GuestMemory {
        let total = 18 * GIB;
        GuestMemory {
            total,
            free: has - used,
            available: has - fixed,
            balloon: total - has,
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
    fn rest_gives_the_limit() {
        let mut controller = Controller::default();
        for _ in 0..3 {
            assert_eq!(
                controller.target(NORMAL, guest(LIMIT, 3 * GIB, GIB), LIMIT),
                LIMIT
            );
        }
    }

    #[test]
    fn freed_memory_is_reclaimed_once() {
        let mut controller = Controller::default();
        let mut tick = |guest| controller.target(NORMAL, guest, LIMIT);
        assert_eq!(tick(guest(LIMIT, 2 * GIB, GIB)), LIMIT);
        assert_eq!(tick(guest(LIMIT, 12 * GIB, GIB)), LIMIT);
        // The use falls back: the target drops to use + HEADROOM.
        assert_eq!(tick(guest(LIMIT, 2 * GIB, GIB)), 3 * GIB);
        // Held while the balloon inflates.
        assert_eq!(tick(guest(10 * GIB, 2 * GIB, GIB)), 3 * GIB);
        assert_eq!(tick(guest(3 * GIB + 512 * MIB, 2 * GIB, GIB)), 3 * GIB);
        // Caught up: the limit again.
        assert_eq!(tick(guest(3 * GIB + 128 * MIB, 2 * GIB, GIB)), LIMIT);
        // The balloon deflates with the use flat: no second reclaim.
        for total in [8 * GIB, LIMIT, LIMIT, LIMIT] {
            assert_eq!(tick(guest(total, 2 * GIB, GIB)), LIMIT);
        }
    }

    #[test]
    fn reclaim_goes_below_the_minimum() {
        let mut controller = Controller::default();
        let limit = 2 * GIB;
        let mut tick = |guest| controller.target(NORMAL, guest, limit);
        assert_eq!(tick(guest(limit, 3 * GIB / 2, GIB / 4)), limit);
        assert_eq!(tick(guest(limit, GIB / 2, GIB / 4)), 3 * GIB / 2);
    }

    #[test]
    fn reclaim_ends_when_use_rises() {
        let mut controller = Controller::default();
        let mut tick = |guest| controller.target(NORMAL, guest, LIMIT);
        tick(guest(LIMIT, 12 * GIB, GIB));
        assert_eq!(tick(guest(LIMIT, 2 * GIB, GIB)), 3 * GIB);
        assert_eq!(tick(guest(LIMIT, 4 * GIB, GIB)), LIMIT);
        assert_eq!(tick(guest(LIMIT, 4 * GIB, GIB)), LIMIT);
    }

    #[test]
    fn pressure_gives_what_the_guest_cannot_free() {
        let mut controller = Controller::default();
        assert_eq!(
            controller.target(WARNING, guest(LIMIT, 10 * GIB, 8 * GIB), LIMIT),
            9 * GIB
        );
        assert_eq!(
            controller.target(HostMemory { pressure: 4 }, guest(LIMIT, 10 * GIB, 0), LIMIT),
            MINIMUM
        );
        assert_eq!(
            controller.target(WARNING, guest(LIMIT, LIMIT, LIMIT), LIMIT),
            LIMIT
        );
    }

    #[test]
    fn pressure_back_at_normal_gives_the_limit() {
        let mut controller = Controller::default();
        assert_eq!(
            controller.target(WARNING, guest(LIMIT, 10 * GIB, 8 * GIB), LIMIT),
            9 * GIB
        );
        assert_eq!(
            controller.target(WARNING, guest(9 * GIB, 8 * GIB, 8 * GIB), LIMIT),
            9 * GIB
        );
        assert_eq!(
            controller.target(NORMAL, guest(9 * GIB, 8 * GIB, 8 * GIB), LIMIT),
            LIMIT
        );
        assert_eq!(
            controller.target(NORMAL, guest(LIMIT, 8 * GIB, 8 * GIB), LIMIT),
            LIMIT
        );
    }

    #[test]
    fn pressure_takes_precedence_over_reclaim() {
        let mut controller = Controller::default();
        controller.target(NORMAL, guest(LIMIT, 12 * GIB, GIB), LIMIT);
        assert_eq!(
            controller.target(NORMAL, guest(LIMIT, 4 * GIB, GIB), LIMIT),
            5 * GIB
        );
        assert_eq!(
            controller.target(WARNING, guest(LIMIT, 4 * GIB, 3 * GIB), LIMIT),
            4 * GIB
        );
        assert_eq!(
            controller.target(NORMAL, guest(4 * GIB, 4 * GIB, 3 * GIB), LIMIT),
            LIMIT
        );
    }

    #[test]
    fn target_stays_within_the_limit() {
        let mut controller = Controller::default();
        let small = GIB;
        assert_eq!(
            controller.target(WARNING, guest(small, small / 2, 0), small),
            small
        );
        assert_eq!(
            controller.target(NORMAL, guest(small, small / 2, 0), small),
            small
        );
    }
}
