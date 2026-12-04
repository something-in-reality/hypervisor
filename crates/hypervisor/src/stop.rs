//! A stop: from SIGTERM to the process's exit, within `LIMIT`.

use std::time::Duration;

/// How long a stop may take: launchd sends SIGKILL `ExitTimeOut` after SIGTERM, at most 60 s (it
/// lowers larger values to 60), and a SIGKILL cuts the guest's power.
pub const LIMIT: Duration = Duration::from_secs(50);
/// Of `LIMIT`, what is kept after a guest that did not power off, for its sync and the forced
/// stop.
const FORCE: Duration = Duration::from_secs(5);
/// Of `LIMIT`, what is kept after the last sync to cut the power.
const CUT: Duration = Duration::from_secs(1);

/// The guest being stopped, as `stop` drives it.
pub trait Guest {
    /// How long ago the stop began.
    fn elapsed(&self) -> Duration;
    /// Unmounts the guest's home from the Mac, which asks the guest's SMB server: the machine
    /// runs and its forward is served.
    fn unmount(&mut self);
    /// Writes the guest's dirty data to its disk through its agent, waiting at most `wait`.
    fn sync(&mut self, wait: Duration);
    /// Presses the guest's power button.
    ///
    /// # Errors
    ///
    /// Why the guest could not be asked.
    fn power_off(&mut self) -> Result<(), String>;
    /// Whether the guest has powered off, waiting at most `wait` for it.
    fn powered_off(&mut self, wait: Duration) -> bool;
    /// Cuts the machine's power.
    fn cut(&mut self);
}

/// How a stop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The guest powered off.
    PoweredOff,
    /// The machine's power was cut.
    Forced,
}

/// Stops `guest`, named `name`, within `LIMIT` of when its stop began.
///
/// The guest's home is unmounted first, while the guest answers: a home mounted on a machine that
/// no longer answers is a dead mount on the Mac. Then the guest's power button is pressed. A guest
/// that has not powered off `FORCE` before the limit, or that cannot be asked, is synced and
/// stopped by force, and that is logged with why. `answering` is whether the guest's agent
/// answered before the stop.
pub fn stop(guest: &mut impl Guest, name: &str, answering: bool) -> End {
    guest.unmount();
    eprintln!("stopping: asking the guest to power off");
    let reason = match guest.power_off() {
        Ok(()) => {
            loop {
                let wait = left(guest.elapsed(), FORCE);
                if wait.is_zero() {
                    break;
                }
                if guest.powered_off(wait) {
                    eprintln!(
                        "the guest powered off {:.1} s after the stop began",
                        guest.elapsed().as_secs_f32()
                    );
                    return End::PoweredOff;
                }
            }
            format!(
                "the guest did not power off within {:.0} s of the request{}",
                guest.elapsed().as_secs_f32(),
                if answering {
                    ""
                } else {
                    "; its agent was not answering, so it was booting, in its initrd or hung, \
                     where nothing handles the power button"
                }
            )
        }
        Err(error) => format!("the guest could not be asked to power off: {error}"),
    };
    guest.sync(left(guest.elapsed(), CUT));
    eprintln!(
        "FORCED STOP of guest `{name}`: {reason}. Its power is cut: what it had not written is lost"
    );
    guest.cut();
    End::Forced
}

/// What is left of `LIMIT` after `elapsed`, keeping `reserve`.
fn left(elapsed: Duration, reserve: Duration) -> Duration {
    LIMIT.saturating_sub(elapsed + reserve)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Call {
        Unmount,
        Sync(Duration),
        PowerOff,
        PoweredOff(Duration),
        Cut,
    }

    /// A guest on a clock of its own, which each call moves on.
    #[derive(Debug, Clone)]
    struct Script {
        /// The time since the stop began; at first, what the end of the ticks took.
        clock: Duration,
        /// How long the unmount takes.
        unmount: Duration,
        /// Whether the machine runs and has not been asked to stop: the guest's SMB server
        /// answers the Mac.
        answers: bool,
        /// How long a sync takes when it is given that long.
        sync: Duration,
        power_off: Result<(), String>,
        /// How long after the request the guest has powered off.
        powers_off: Option<Duration>,
        asked: Option<Duration>,
        calls: Vec<(Duration, Call)>,
    }

    impl Script {
        /// A guest whose calls all succeed at once.
        fn new() -> Script {
            Script {
                clock: Duration::ZERO,
                unmount: Duration::ZERO,
                answers: true,
                sync: Duration::ZERO,
                power_off: Ok(()),
                powers_off: Some(Duration::ZERO),
                asked: None,
                calls: Vec::new(),
            }
        }

        fn call(&mut self, call: Call) {
            self.calls.push((self.clock, call));
        }

        fn calls(&self) -> Vec<Call> {
            self.calls.iter().map(|(_, call)| *call).collect()
        }
    }

    impl Guest for Script {
        fn elapsed(&self) -> Duration {
            self.clock
        }
        /// An unmount of a guest that no longer answers leaves a dead mount.
        fn unmount(&mut self) {
            assert!(self.answers, "{:?}", self.calls);
            self.call(Call::Unmount);
            self.clock += self.unmount;
        }
        fn sync(&mut self, wait: Duration) {
            self.call(Call::Sync(wait));
            self.clock += self.sync.min(wait);
        }
        fn power_off(&mut self) -> Result<(), String> {
            self.answers = false;
            self.call(Call::PowerOff);
            self.asked = Some(self.clock);
            self.power_off.clone()
        }
        fn powered_off(&mut self, wait: Duration) -> bool {
            self.call(Call::PoweredOff(wait));
            let off = self.powers_off.map(|after| self.asked.unwrap() + after);
            match off {
                Some(off) if off <= self.clock + wait => {
                    self.clock = self.clock.max(off);
                    true
                }
                _ => {
                    self.clock += wait;
                    false
                }
            }
        }
        fn cut(&mut self) {
            self.answers = false;
            self.call(Call::Cut);
        }
    }

    fn run(mut guest: Script) -> (End, Script) {
        let end = stop(&mut guest, "dev", true);
        (end, guest)
    }

    #[test]
    fn a_guest_is_unmounted_and_powered_off() {
        let guest = Script {
            powers_off: Some(seconds(8)),
            ..Script::new()
        };
        let (end, guest) = run(guest);
        assert_eq!(end, End::PoweredOff);
        assert_eq!(
            guest.calls(),
            [Call::Unmount, Call::PowerOff, Call::PoweredOff(seconds(45))]
        );
        assert_eq!(guest.clock, seconds(8));
    }

    #[test]
    fn a_guest_that_does_not_power_off_is_synced_and_cut() {
        let guest = Script {
            powers_off: None,
            sync: seconds(60),
            ..Script::new()
        };
        let (end, guest) = run(guest);
        assert_eq!(end, End::Forced);
        assert_eq!(
            guest.calls(),
            [
                Call::Unmount,
                Call::PowerOff,
                Call::PoweredOff(seconds(45)),
                Call::Sync(seconds(4)),
                Call::Cut
            ]
        );
        assert_eq!(guest.clock, seconds(49));
    }

    #[test]
    fn a_guest_that_cannot_be_asked_is_synced_and_cut_at_once() {
        let guest = Script {
            power_off: Err("request stop: the machine is paused".into()),
            ..Script::new()
        };
        let (end, guest) = run(guest);
        assert_eq!(end, End::Forced);
        assert_eq!(
            guest.calls(),
            [
                Call::Unmount,
                Call::PowerOff,
                Call::Sync(seconds(49)),
                Call::Cut
            ]
        );
    }

    fn script() -> impl Strategy<Value = Script> {
        let millis = |range| proptest::strategy::Strategy::prop_map(range, Duration::from_millis);
        let power_off = prop_oneof![3 => Just(Ok(())), 1 => Just(Err("paused".to_owned()))];
        (
            (millis(0u64..70_000), millis(0u64..70_000)),
            millis(0u64..70_000),
            power_off,
            proptest::option::of(millis(0u64..70_000)),
        )
            .prop_map(|((clock, unmount), sync, power_off, powers_off)| Script {
                clock,
                unmount,
                sync,
                power_off,
                powers_off,
                ..Script::new()
            })
    }

    proptest! {
        /// However long the unmount, the sync and the guest take, the stop is over by the limit,
        /// or was past it once the home was unmounted.
        #[test]
        fn a_stop_ends_within_the_limit(guest in script()) {
            let unmounted = guest.clock + guest.unmount;
            let (_, guest) = run(guest);
            prop_assert!(guest.clock <= LIMIT.max(unmounted), "{:?}", guest.calls);
        }

        /// The home is unmounted once, first, while the guest answers: before the guest is asked
        /// to power off or cut (`Script::unmount` fails a later one).
        #[test]
        fn the_home_is_unmounted_while_the_guest_answers(guest in script()) {
            let (_, guest) = run(guest);
            let calls = guest.calls();
            prop_assert_eq!(calls[0], Call::Unmount);
            prop_assert_eq!(calls.iter().filter(|call| **call == Call::Unmount).count(), 1);
        }

        /// A machine is cut only after a sync.
        #[test]
        fn a_sync_comes_before_a_cut(guest in script()) {
            let (end, guest) = run(guest);
            let calls = guest.calls();
            for (at, call) in calls.iter().enumerate() {
                if *call == Call::Cut {
                    prop_assert!(matches!(calls[at - 1], Call::Sync(_)), "{calls:?}");
                }
            }
            match end {
                End::PoweredOff => prop_assert!(matches!(calls.last(), Some(Call::PoweredOff(_)))),
                End::Forced => prop_assert_eq!(calls.last(), Some(&Call::Cut)),
            }
        }

        /// The guest has until `FORCE` before the limit to power off, and one that does in
        /// time is never cut.
        #[test]
        fn a_guest_that_powers_off_in_time_is_not_cut(guest in script()) {
            let (end, guest) = run(guest);
            let asked = guest.asked.filter(|_| guest.power_off.is_ok());
            let off = asked.zip(guest.powers_off).map(|(asked, after)| asked + after);
            let in_time = off.is_some_and(|off| off <= LIMIT - FORCE && asked.unwrap() < LIMIT - FORCE);
            if asked.is_some() {
                prop_assert_eq!(end == End::PoweredOff, in_time, "{:?}", guest.calls);
            }
        }
    }
}
