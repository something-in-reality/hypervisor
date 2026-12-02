//! A step repeated on a thread of its own, which its owner ends without waiting for it longer
//! than it says.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

/// A thread that calls a step on its state, again and again, until it is ended or dropped.
pub struct Ticker<T> {
    end: Sender<()>,
    /// The state, sent once the steps have ended.
    state: Receiver<T>,
}

impl<T: Send + 'static> Ticker<T> {
    /// Calls `step` on `state` on a new thread: at once, and then `period` after each return.
    pub fn spawn(
        mut state: T,
        period: Duration,
        mut step: impl FnMut(&mut T) + Send + 'static,
    ) -> Self {
        let (end, ended) = mpsc::channel();
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            loop {
                step(&mut state);
                if !matches!(ended.recv_timeout(period), Err(RecvTimeoutError::Timeout)) {
                    break;
                }
            }
            let _ = sender.send(state);
        });
        Ticker {
            end,
            state: receiver,
        }
    }

    /// Ends the steps and returns the state, waiting at most `wait` for a step that is running.
    ///
    /// `None`: a step has not returned. Its thread is left to it and ends when the step does.
    pub fn end(self, wait: Duration) -> Option<T> {
        drop(self.end);
        self.state.recv_timeout(wait).ok()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use proptest::prelude::*;

    use super::*;

    /// What a loaded machine may add to a wait.
    const SLACK: Duration = Duration::from_secs(2);

    #[test]
    fn the_state_comes_back_after_the_steps() {
        let (stepped, steps) = mpsc::channel();
        let ticker = Ticker::spawn(0u32, Duration::from_millis(1), move |count| {
            *count += 1;
            let _ = stepped.send(());
        });
        for _ in 0..3 {
            steps.recv_timeout(SLACK).unwrap();
        }
        let count = ticker.end(SLACK).unwrap();
        assert!(count >= 3, "{count}");
        // The thread has gone, and its step's sender with it.
        assert_eq!(steps.try_iter().count(), (count - 3) as usize);
        assert_eq!(
            steps.recv_timeout(SLACK),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn the_first_step_is_made_at_once_and_the_next_a_period_later() {
        let (stepped, steps) = mpsc::channel();
        let ticker = Ticker::spawn((), Duration::from_secs(3600), move |()| {
            let _ = stepped.send(());
        });
        steps.recv_timeout(SLACK).unwrap();
        assert_eq!(
            steps.recv_timeout(Duration::from_millis(30)),
            Err(RecvTimeoutError::Timeout)
        );
        let asked = Instant::now();
        assert_eq!(ticker.end(SLACK), Some(()));
        assert!(asked.elapsed() < SLACK);
    }

    /// The hang this module is for: a step blocked in the kernel for good.
    #[test]
    fn a_step_that_never_returns_does_not_hold_the_end() {
        let (_held, blocks) = mpsc::channel::<()>();
        let (stepped, steps) = mpsc::channel();
        let ticker = Ticker::spawn(blocks, Duration::from_millis(1), move |blocks| {
            let _ = stepped.send(());
            let _ = blocks.recv();
        });
        steps.recv_timeout(SLACK).unwrap();
        let asked = Instant::now();
        assert!(ticker.end(Duration::from_millis(20)).is_none());
        assert!(asked.elapsed() < SLACK);
        assert_eq!(steps.try_iter().count(), 0);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]

        /// However long a step takes and whenever the end comes, the end returns within its
        /// wait, and with the state only when the steps have ended.
        #[test]
        fn an_end_returns_within_its_wait(
            takes in prop_oneof![Just(0u64), 1u64..30, Just(u64::MAX)],
            period in 0u64..5,
            after in 0u64..10,
            wait in 0u64..30,
        ) {
            let (_held, blocks) = mpsc::channel::<()>();
            let (stepped, steps) = mpsc::channel();
            let ticker = Ticker::spawn(0u32, Duration::from_millis(period), move |count| {
                *count += 1;
                let _ = stepped.send(*count);
                let _ = blocks.recv_timeout(Duration::from_millis(takes));
            });
            thread::sleep(Duration::from_millis(after));
            let asked = Instant::now();
            let state = ticker.end(Duration::from_millis(wait));
            prop_assert!(asked.elapsed() < Duration::from_millis(wait) + SLACK);
            let _ = steps.try_iter().count();
            if let Some(count) = state {
                prop_assert!(takes != u64::MAX);
                prop_assert!(count >= 1);
            }
            // The thread makes at most the step its period had already begun, and ends.
            if takes != u64::MAX {
                let mut later = 0;
                loop {
                    match steps.recv_timeout(SLACK) {
                        Ok(_) => later += 1,
                        Err(error) => break prop_assert_eq!(error, RecvTimeoutError::Disconnected),
                    }
                }
                prop_assert!(later <= usize::from(state.is_none()), "{later}");
            }
        }
    }
}
