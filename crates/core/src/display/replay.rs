//! Replays recordings of a guest's flushes into the presenter's pacing under a controlled clock,
//! against a model of the Mac's display as measured on the built-in panel (2026-12-02):
//!
//! - The display refreshes every [`FAST`] seconds while a full-rate request is held or frames
//!   arrive, and every [`SLOW`] seconds under a still picture; a request takes effect at the
//!   next refresh.
//! - At a refresh the window server puts one presented drawable on the screen, the oldest; at
//!   the first refresh after a slow interval the newest, dropping the older.
//! - A drawable returns to the layer when another replaces it on the screen, or is dropped.
//!
//! The presenter is `vz::display::presenter`'s loop: with a frame staged and a drawable free it
//! takes the newest frame, and the copy takes [`COPY`] seconds.

use std::collections::VecDeque;

use super::{DRAWABLES, Event, Mailbox, Refresh, recording};

const FAST: f64 = 1.0 / 120.0;
const SLOW: f64 = 1.0 / 24.0;
const COPY: f64 = 0.0012;

/// A flushed frame and when it reached the screen, if it did.
#[derive(Clone, Copy, Debug)]
struct Frame {
    flushed: f64,
    shown: Option<f64>,
}

/// Replays `events` on a display whose first refresh is at `phase` seconds.
fn replay(events: &[(f64, Event)], phase: f64) -> Vec<Frame> {
    let mut frames = Vec::new();
    let mut mailbox = Mailbox::<usize, ()>::default();
    let mut refresh = Refresh::default();
    // Drawables presented and not yet on the screen: the frame and when its copy is done.
    let mut presented = VecDeque::<(usize, f64)>::new();
    let (mut on_screen, mut fast, mut tick) = (false, false, phase);
    let mut events = events.iter().peekable();
    loop {
        let now = match events.peek() {
            Some(&&(time, event)) if time <= tick => {
                events.next();
                match event {
                    Event::Input => {
                        refresh.touch(time);
                    }
                    Event::Flush { .. } => {
                        refresh.touch(time);
                        frames.push(Frame {
                            flushed: time,
                            shown: None,
                        });
                        mailbox.stage(frames.len() - 1);
                    }
                    Event::Drawable { .. } | Event::Shown { .. } => {}
                }
                time
            }
            None if presented.is_empty() && mailbox.frame().is_none() => return frames,
            _ => {
                let ready = presented
                    .iter()
                    .take_while(|(_, done)| *done <= tick)
                    .count();
                // After a slow interval the newest goes on the screen and the older are dropped.
                let dropped = if fast { 0 } else { ready.saturating_sub(1) };
                presented.drain(..dropped);
                let shown = (ready > 0).then(|| presented.pop_front()).flatten();
                if let Some((frame, _)) = shown {
                    frames[frame].shown = Some(tick);
                    on_screen = true;
                }
                refresh.tick(tick);
                fast = refresh.held() || shown.is_some();
                let now = tick;
                tick += if fast { FAST } else { SLOW };
                now
            }
        };
        // The presenter: the newest frame into a free drawable.
        if presented.len() + usize::from(on_screen) < DRAWABLES
            && let Some((_, frame)) = mailbox.take_if(|_| true)
        {
            presented.push_back((frame, now + COPY));
        }
    }
}

/// The recording of a terminal opening on a still screen and closing 0.7 s later; the frames of
/// the open and of the close.
fn open_close() -> (
    Vec<(f64, Event)>,
    std::ops::Range<usize>,
    std::ops::Range<usize>,
) {
    let events = recording(include_str!("open-close.rec"));
    let close = events
        .windows(2)
        .position(|pair| pair[1].0 - pair[0].0 > 0.4)
        .expect("two bursts")
        + 1;
    let frames = events.len();
    (events, 0..close, close..frames)
}

/// The display's first refresh at each of twelve phases of its slow interval.
fn phases() -> impl Iterator<Item = f64> {
    (0..12).map(|step| SLOW * f64::from(step) / 12.0)
}

/// Asserts that each of `frames` reached the screen within `refreshes` refreshes of its flush,
/// and no more than a refresh further from the frame before it than it was flushed.
#[track_caller]
fn assert_whole(frames: &[Frame], refreshes: f64) {
    let mut last: Option<(f64, f64)> = None;
    for (index, frame) in frames.iter().enumerate() {
        let shown = frame
            .shown
            .unwrap_or_else(|| panic!("frame {index} never reached the screen"));
        let waited = shown - frame.flushed;
        assert!(
            waited <= refreshes * FAST + COPY,
            "frame {index} waited {waited:.4} s"
        );
        if let Some((flushed, on_screen)) = last {
            assert!(
                shown - on_screen <= frame.flushed - flushed + FAST + 1e-9,
                "a gap before frame {index}"
            );
        }
        last = Some((frame.flushed, shown));
    }
}

#[test]
fn a_burst_while_the_full_rate_is_held_shows_every_frame() {
    let (events, _, close) = open_close();
    for phase in phases() {
        assert_whole(&replay(&events, phase)[close.clone()], 2.0);
    }
}

#[test]
fn input_before_a_burst_on_a_still_screen_shows_every_frame() {
    let (mut events, open, _) = open_close();
    // A key 60 ms before the first frame, as when the user opens the terminal.
    events.insert(0, (events[0].0 - 0.06, Event::Input));
    for phase in phases() {
        // The guest's first frames come two to a refresh, and queue behind each other.
        assert_whole(&replay(&events, phase)[open.clone()], 3.0);
    }
}

#[test]
fn a_burst_on_a_still_screen_loses_at_most_its_first_slow_interval() {
    let (events, open, _) = open_close();
    for phase in phases() {
        let frames = &replay(&events, phase)[open.clone()];
        let first = frames
            .iter()
            .position(|frame| frame.shown.is_some())
            .expect("a frame shown");
        let began = frames[0].flushed;
        assert!(frames[first].shown.unwrap() - began <= SLOW + COPY);
        // From the first frame flushed after that interval, every frame is shown, behind the
        // frames that waited with it at first.
        let fast = frames
            .iter()
            .position(|frame| frame.flushed - began > SLOW)
            .unwrap();
        assert_whole(&frames[fast..], 3.0);
    }
}
