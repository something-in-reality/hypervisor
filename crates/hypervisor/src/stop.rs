//! A stop: from SIGTERM to the process's exit, within `LIMIT`.

use std::time::Duration;

use hypervisor_core::plan::Unsaved;

/// How long a stop may take: launchd sends SIGKILL `ExitTimeOut` after SIGTERM, at most 60 s (it
/// lowers larger values to 60), and a SIGKILL cuts the guest's power.
pub const LIMIT: Duration = Duration::from_secs(50);
/// Of `LIMIT`, what is kept for the save after the sync.
pub const SAVE: Duration = Duration::from_secs(15);
/// Of `LIMIT`, what is kept after a save that did not finish, to log it and exit.
const EXIT: Duration = Duration::from_secs(1);
/// Of `LIMIT`, what is kept after a guest that did not power off, for its sync and the forced
/// stop.
const FORCE: Duration = Duration::from_secs(5);
/// Of `LIMIT`, what is kept after the last sync to cut the power.
const CUT: Duration = Duration::from_secs(1);
/// How long the agent has to write the guest's dirty data before a save.
const SYNC: Duration = Duration::from_secs(30);

/// The guest being stopped, as `stop` drives it.
pub trait Guest {
    /// How long ago the stop began.
    fn elapsed(&self) -> Duration;
    /// Unmounts the guest's home from the Mac, which asks the guest's SMB server: the machine
    /// runs and its forward is served.
    fn unmount(&mut self);
    /// Writes the guest's dirty data to its disk through its agent, waiting at most `wait`.
    fn sync(&mut self, wait: Duration);
    /// Saves the machine's state, waiting at most `limit`, and stops the saved machine.
    fn save(&mut self, limit: Duration) -> Result<(), Save>;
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

/// Why a machine's state was not saved; each carries the cause as the log shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Save {
    /// The save failed and the machine runs on.
    Failed(String),
    /// The save had not finished by its limit. The machine is paused and the framework is still
    /// saving it: it can neither be asked to power off nor synced again, and the process's exit
    /// ends it.
    Unfinished(String),
}

/// How a stop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The machine's state is saved; the next start restores it.
    Saved,
    /// The guest powered off.
    PoweredOff,
    /// The machine's power was cut, or is cut by the process's exit.
    Forced,
}

/// Stops `guest`, named `name`, within `LIMIT` of when its stop began.
///
/// The guest's home is unmounted first, while the guest answers: a save pauses the machine, and
/// a home mounted on a machine that no longer answers is a dead mount on the Mac. The machine's
/// state is saved after a sync, unless `unsaved` says why not; then, or when the
/// save fails, the guest is asked to power off. A guest that has not powered off `FORCE` before
/// the limit, that cannot be asked, or whose save has not finished `EXIT` before the limit, is
/// stopped by force, after a sync where the machine still runs, and that is logged with why.
/// `answering` is whether the guest's agent answered before the stop.
pub fn stop(guest: &mut impl Guest, name: &str, unsaved: Option<Unsaved>, answering: bool) -> End {
    guest.unmount();
    if unsaved.is_none() {
        guest.sync(left(guest.elapsed(), SAVE).min(SYNC));
        match guest.save(left(guest.elapsed(), EXIT)) {
            Ok(()) => {
                eprintln!(
                    "saved the machine state after {:.1} s",
                    guest.elapsed().as_secs_f32()
                );
                return End::Saved;
            }
            Err(Save::Unfinished(error)) => {
                eprintln!(
                    "FORCED STOP of guest `{name}`: its machine state was not saved within \
                     {:.0} s of the stop ({error}). Its power is cut: what it wrote after the \
                     sync is lost",
                    guest.elapsed().as_secs_f32()
                );
                return End::Forced;
            }
            Err(Save::Failed(error)) => eprintln!("machine state not saved: {error}"),
        }
    }
    eprintln!(
        "stopping: asking the guest to power off ({})",
        unsaved.map_or_else(
            || "its state was not saved".to_owned(),
            |why| why.to_string()
        )
    );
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
        Save(Duration),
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
        /// How a save ends, and after how long when it is given that long.
        save: (Result<(), Save>, Duration),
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
                save: (Ok(()), Duration::ZERO),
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
        fn save(&mut self, limit: Duration) -> Result<(), Save> {
            self.answers = false;
            self.call(Call::Save(limit));
            let (result, takes) = self.save.clone();
            if takes >= limit || matches!(result, Err(Save::Unfinished(_))) {
                self.clock += limit;
                return Err(Save::Unfinished("save: not finished in time".into()));
            }
            self.clock += takes;
            result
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

    fn run(mut guest: Script, unsaved: Option<Unsaved>) -> (End, Script) {
        let end = stop(&mut guest, "dev", unsaved, true);
        (end, guest)
    }

    #[test]
    fn a_guest_is_synced_and_saved() {
        let (end, guest) = run(Script::new(), None);
        assert_eq!(end, End::Saved);
        assert_eq!(
            guest.calls(),
            [
                Call::Unmount,
                Call::Sync(seconds(30)),
                Call::Save(seconds(49))
            ]
        );
    }

    #[test]
    fn a_slow_unmount_and_sync_leave_the_save_the_rest() {
        let guest = Script {
            clock: seconds(4),
            unmount: seconds(6),
            sync: seconds(60),
            ..Script::new()
        };
        let (end, guest) = run(guest, None);
        assert_eq!(end, End::Saved);
        assert_eq!(
            guest.calls(),
            [
                Call::Unmount,
                Call::Sync(seconds(25)),
                Call::Save(seconds(14))
            ]
        );
    }

    #[test]
    fn changed_hardware_is_powered_off_without_a_save() {
        for why in [
            Unsaved::HardwareChanges,
            Unsaved::NestedVirtualization,
            Unsaved::Displays,
        ] {
            let guest = Script {
                powers_off: Some(seconds(8)),
                ..Script::new()
            };
            let (end, guest) = run(guest, Some(why));
            assert_eq!(end, End::PoweredOff);
            assert_eq!(
                guest.calls(),
                [Call::Unmount, Call::PowerOff, Call::PoweredOff(seconds(45))]
            );
            assert_eq!(guest.clock, seconds(8));
        }
    }

    #[test]
    fn a_failed_save_falls_back_to_the_power_button() {
        let guest = Script {
            save: (Err(Save::Failed("save: no space".into())), seconds(2)),
            ..Script::new()
        };
        let (end, guest) = run(guest, None);
        assert_eq!(end, End::PoweredOff);
        assert_eq!(
            guest.calls(),
            [
                Call::Unmount,
                Call::Sync(seconds(30)),
                Call::Save(seconds(49)),
                Call::PowerOff,
                Call::PoweredOff(seconds(43))
            ]
        );
    }

    #[test]
    fn an_unfinished_save_ends_the_stop_with_the_machine_left_alone() {
        let guest = Script {
            save: (Ok(()), seconds(120)),
            ..Script::new()
        };
        let (end, guest) = run(guest, None);
        assert_eq!(end, End::Forced);
        assert_eq!(
            guest.calls(),
            [
                Call::Unmount,
                Call::Sync(seconds(30)),
                Call::Save(seconds(49))
            ]
        );
        assert_eq!(guest.clock, seconds(49));
    }

    #[test]
    fn a_guest_that_does_not_power_off_is_synced_and_cut() {
        let guest = Script {
            powers_off: None,
            sync: seconds(60),
            ..Script::new()
        };
        let (end, guest) = run(guest, Some(Unsaved::HardwareChanges));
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
        let (end, guest) = run(guest, Some(Unsaved::NestedVirtualization));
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
        let save = prop_oneof![
            Just(Ok(())),
            Just(Err(Save::Failed("failed".into()))),
            Just(Err(Save::Unfinished("unfinished".into()))),
        ];
        let power_off = prop_oneof![3 => Just(Ok(())), 1 => Just(Err("paused".to_owned()))];
        (
            (millis(0u64..70_000), millis(0u64..70_000)),
            millis(0u64..70_000),
            (save, millis(0u64..70_000)),
            power_off,
            proptest::option::of(millis(0u64..70_000)),
        )
            .prop_map(
                |((clock, unmount), sync, save, power_off, powers_off)| Script {
                    clock,
                    unmount,
                    sync,
                    save,
                    power_off,
                    powers_off,
                    ..Script::new()
                },
            )
    }

    fn unsaved() -> impl Strategy<Value = Option<Unsaved>> {
        prop_oneof![
            Just(None),
            Just(Some(Unsaved::HardwareChanges)),
            Just(Some(Unsaved::NestedVirtualization)),
            Just(Some(Unsaved::Displays)),
        ]
    }

    proptest! {
        /// However long the unmount, the sync, the save and the guest take, the stop is over
        /// by the limit, or was past it once the home was unmounted.
        #[test]
        fn a_stop_ends_within_the_limit(guest in script(), unsaved in unsaved()) {
            let unmounted = guest.clock + guest.unmount;
            let (_, guest) = run(guest, unsaved);
            prop_assert!(guest.clock <= LIMIT.max(unmounted), "{:?}", guest.calls);
        }

        /// The home is unmounted once, first, while the guest answers: before the machine is
        /// saved, asked to power off or cut (`Script::unmount` fails a later one).
        #[test]
        fn the_home_is_unmounted_while_the_guest_answers(guest in script(), unsaved in unsaved()) {
            let (_, guest) = run(guest, unsaved);
            let calls = guest.calls();
            prop_assert_eq!(calls[0], Call::Unmount);
            prop_assert_eq!(calls.iter().filter(|call| **call == Call::Unmount).count(), 1);
        }

        /// A machine is saved or cut only after a sync, and nothing touches a machine whose
        /// save is unfinished.
        #[test]
        fn a_sync_comes_before_a_save_and_a_cut(guest in script(), unsaved in unsaved()) {
            let (end, guest) = run(guest, unsaved);
            let calls = guest.calls();
            for (at, call) in calls.iter().enumerate() {
                if matches!(call, Call::Save(_) | Call::Cut) {
                    prop_assert!(matches!(calls[at - 1], Call::Sync(_)), "{calls:?}");
                }
            }
            let saves = calls.iter().filter(|call| matches!(call, Call::Save(_))).count();
            prop_assert_eq!(saves, usize::from(unsaved.is_none()));
            match end {
                End::Saved => prop_assert!(matches!(calls.last(), Some(Call::Save(_)))),
                End::PoweredOff => prop_assert!(matches!(calls.last(), Some(Call::PoweredOff(_)))),
                End::Forced => prop_assert!(matches!(calls.last(), Some(Call::Save(_) | Call::Cut))),
            }
            prop_assert!(unsaved.is_none() || end != End::Saved);
        }

        /// The guest has until `FORCE` before the limit to power off, and one that does in
        /// time is never cut.
        #[test]
        fn a_guest_that_powers_off_in_time_is_not_cut(guest in script(), unsaved in unsaved()) {
            let (end, guest) = run(guest, unsaved);
            let asked = guest.asked.filter(|_| guest.power_off.is_ok());
            let off = asked.zip(guest.powers_off).map(|(asked, after)| asked + after);
            let in_time = off.is_some_and(|off| off <= LIMIT - FORCE && asked.unwrap() < LIMIT - FORCE);
            if asked.is_some() {
                prop_assert_eq!(end == End::PoweredOff, in_time, "{:?}", guest.calls);
            }
        }
    }
}
