//! A step repeated on a thread of its own, which its owner ends without waiting for it longer
//! than it says, and which acts on nothing after its end.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

/// A thread that makes a step, again and again, until it is ended or dropped.
///
/// The ticker holds a state, which is what the steps act on. A step reaches it only through its
/// `Handle`, one act at a time, and the end takes it away: a step still running then has
/// nothing left to act on.
pub struct Ticker<T> {
    handle: Arc<Handle<T>>,
}

/// A step's access to its ticker's state.
pub struct Handle<T> {
    /// `None` while an act has the state, and after the end took it.
    state: Mutex<Option<T>>,
    /// Notified when an act returns the state, and at the end.
    changed: Condvar,
    ended: AtomicBool,
}

impl<T> Handle<T> {
    /// Acts on the state and returns what `act` does; `None`, without calling it, once the
    /// ticker is ended.
    ///
    /// The end waits for an act that is running, so an act takes a bounded time, or watches
    /// `ended` and returns when it is set.
    pub fn with<R>(&self, act: impl FnOnce(&mut T) -> R) -> Option<R> {
        let mut state = {
            let mut state = self.state.lock().unwrap();
            if self.ended.load(Ordering::Relaxed) {
                return None;
            }
            state.take()?
        };
        let result = act(&mut state);
        *self.state.lock().unwrap() = Some(state);
        self.changed.notify_all();
        Some(result)
    }

    /// Set once the ticker is ended, for an act that waits to watch.
    pub fn ended(&self) -> &AtomicBool {
        &self.ended
    }

    /// Takes the state away, waiting at most `wait` for an act that has it.
    fn end(&self, wait: Duration) -> Option<T> {
        let state = self.state.lock().unwrap();
        self.ended.store(true, Ordering::Relaxed);
        self.changed.notify_all();
        let lent = |state: &mut Option<T>| state.is_none();
        let (mut state, _) = self.changed.wait_timeout_while(state, wait, lent).unwrap();
        state.take()
    }
}

impl<T: Send + 'static> Ticker<T> {
    /// Calls `step` on a new thread: at once, and then `period` after each return.
    pub fn spawn(
        state: T,
        period: Duration,
        mut step: impl FnMut(&Handle<T>) + Send + 'static,
    ) -> Self {
        let handle = Arc::new(Handle {
            state: Mutex::new(Some(state)),
            changed: Condvar::new(),
            ended: AtomicBool::new(false),
        });
        let ticker = Ticker {
            handle: handle.clone(),
        };
        thread::spawn(move || {
            let running = |handle: &Handle<T>| !handle.ended.load(Ordering::Relaxed);
            while running(&handle) {
                step(&handle);
                let state = handle.state.lock().unwrap();
                let wait = handle
                    .changed
                    .wait_timeout_while(state, period, |_| running(&handle));
                drop(wait);
            }
        });
        ticker
    }

    /// Ends the steps and returns the state, waiting at most `wait` for an act that is running.
    /// No act begins after the end, and none is running once it returned the state.
    ///
    /// `None`: an act has not returned within `wait`. It is left to run, and is the last.
    pub fn end(self, wait: Duration) -> Option<T> {
        self.handle.end(wait)
    }
}

impl<T> Drop for Ticker<T> {
    fn drop(&mut self) {
        drop(self.handle.end(Duration::ZERO));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::Instant;

    use proptest::prelude::*;

    use super::*;

    /// What a loaded machine may add to a wait.
    const SLACK: Duration = Duration::from_secs(2);

    #[test]
    fn the_state_comes_back_after_the_steps() {
        let (stepped, steps) = mpsc::channel();
        let ticker = Ticker::spawn(0u32, Duration::from_millis(1), move |handle| {
            handle.with(|count| *count += 1);
            let _ = stepped.send(());
        });
        for _ in 0..3 {
            steps.recv_timeout(SLACK).unwrap();
        }
        let count = ticker.end(SLACK).unwrap();
        assert!(count >= 3, "{count}");
        // The thread ends, and its step's sender with it.
        while steps.recv_timeout(SLACK).is_ok() {}
        assert_eq!(
            steps.recv_timeout(SLACK),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn the_first_step_is_made_at_once_and_the_next_a_period_later() {
        let (stepped, steps) = mpsc::channel();
        let ticker = Ticker::spawn((), Duration::from_secs(3600), move |_| {
            let _ = stepped.send(());
        });
        steps.recv_timeout(SLACK).unwrap();
        assert_eq!(
            steps.recv_timeout(Duration::from_millis(30)),
            Err(RecvTimeoutError::Timeout)
        );
        // The end does not wait for the period.
        assert_eq!(ticker.end(SLACK), Some(()));
        assert_eq!(
            steps.recv_timeout(SLACK),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    /// The hang this module is for: a step blocked in the kernel for good, outside an act.
    #[test]
    fn a_step_that_never_returns_does_not_hold_the_end() {
        let (_held, blocks) = mpsc::channel::<()>();
        let (stepped, steps) = mpsc::channel();
        let ticker = Ticker::spawn(0u32, Duration::from_millis(1), move |handle| {
            let _ = stepped.send(());
            let _ = blocks.recv();
            handle.with(|count| *count += 1);
        });
        steps.recv_timeout(SLACK).unwrap();
        let asked = Instant::now();
        assert_eq!(ticker.end(Duration::ZERO), Some(0));
        assert!(asked.elapsed() < SLACK);
    }

    #[test]
    fn an_act_that_never_returns_holds_the_end_for_its_wait_and_keeps_the_state() {
        let (_held, blocks) = mpsc::channel::<()>();
        let (stepped, steps) = mpsc::channel();
        let ticker = Ticker::spawn((), Duration::from_millis(1), move |handle| {
            handle.with(|()| {
                let _ = stepped.send(());
                let _ = blocks.recv();
            });
        });
        steps.recv_timeout(SLACK).unwrap();
        let asked = Instant::now();
        assert_eq!(ticker.end(Duration::from_millis(20)), None);
        assert!(asked.elapsed() >= Duration::from_millis(20));
        assert!(asked.elapsed() < SLACK);
    }

    #[test]
    fn an_act_that_outlasts_the_end_is_the_last() {
        let (release, blocks) = mpsc::channel::<()>();
        let (acted, acts) = mpsc::channel();
        let ticker = Ticker::spawn((), Duration::ZERO, move |handle| {
            handle.with(|()| {
                let _ = acted.send(());
                let _ = blocks.recv();
            });
        });
        acts.recv_timeout(SLACK).unwrap();
        assert_eq!(ticker.end(Duration::ZERO), None);
        drop(release);
        assert_eq!(
            acts.recv_timeout(SLACK),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn an_act_that_watches_the_end_returns_at_it() {
        let (acted, acts) = mpsc::channel();
        let ticker = Ticker::spawn(0u32, Duration::from_millis(1), move |handle| {
            handle.with(|count| {
                *count += 1;
                let _ = acted.send(());
                while !handle.ended().load(Ordering::Relaxed) {
                    thread::yield_now();
                }
            });
        });
        acts.recv_timeout(SLACK).unwrap();
        assert_eq!(ticker.end(SLACK), Some(1));
    }

    #[test]
    fn a_dropped_ticker_ends() {
        let (stepped, steps) = mpsc::channel();
        let ticker = Ticker::spawn((), Duration::from_millis(1), move |handle| {
            handle.with(|()| ());
            let _ = stepped.send(());
        });
        steps.recv_timeout(SLACK).unwrap();
        drop(ticker);
        while steps.recv_timeout(SLACK).is_ok() {}
        assert_eq!(
            steps.recv_timeout(SLACK),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]

        /// Whatever a step does outside its acts and however long an act takes, the end
        /// returns within its wait; an act that takes less gives the state back; and once the
        /// end has returned no act begins, nor, with the state returned, is one still running.
        #[test]
        fn nothing_acts_after_the_end(
            idles in prop_oneof![Just(0u64), 1u64..10, Just(u64::MAX)],
            acts in prop_oneof![Just(0u64), 1u64..10, Just(u64::MAX)],
            period in 0u64..3,
            after in 0u64..10,
            wait in 0u64..20,
        ) {
            // Effects, as the world outside the state sees them: acts begun and acts returned.
            let effects = Arc::new((AtomicU32::new(0), AtomicU32::new(0)));
            let (_held, blocks) = mpsc::channel::<()>();
            let seen = effects.clone();
            let ticker = Ticker::spawn(0u32, Duration::from_millis(period), move |handle| {
                let _ = blocks.recv_timeout(Duration::from_millis(idles));
                handle.with(|count| {
                    seen.0.fetch_add(1, Ordering::SeqCst);
                    let _ = blocks.recv_timeout(Duration::from_millis(acts));
                    *count += 1;
                    seen.1.fetch_add(1, Ordering::SeqCst);
                });
            });
            thread::sleep(Duration::from_millis(after));
            let wait = Duration::from_millis(if acts == u64::MAX { wait } else { wait + 2000 });
            let asked = Instant::now();
            let state = ticker.end(wait);
            let waited = asked.elapsed();
            let (begun, returned) = (effects.0.load(Ordering::SeqCst), effects.1.load(Ordering::SeqCst));
            prop_assert!(waited < wait + SLACK);
            match state {
                Some(count) => prop_assert_eq!((begun, returned), (count, count)),
                None => {
                    prop_assert_eq!(acts, u64::MAX);
                    prop_assert_eq!(begun, returned + 1);
                }
            }
            thread::sleep(Duration::from_millis(15));
            prop_assert_eq!(effects.0.load(Ordering::SeqCst), begun);
            prop_assert_eq!(effects.1.load(Ordering::SeqCst), returned);
        }
    }
}
