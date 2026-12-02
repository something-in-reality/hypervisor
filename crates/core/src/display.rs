//! What a display window decides without touching macOS: the guest's mode on a Mac screen, the
//! frames between the GPU device and a presenter, and the figures of the frames presented.

use std::fmt;

/// The guest's mode on a Mac screen, in pixels: the grid that reaches the panel resampled at most
/// once.
///
/// Where the screen's `backing` store is a whole multiple of the panel's `native` mode, macOS
/// scales it down exactly and the mode is the panel's own. In a scaled mode macOS resamples the
/// backing store to the panel, as it does every app's picture, and the mode is the backing
/// store's.
pub fn mode(backing: (u32, u32), native: Option<(u32, u32)>) -> (u32, u32) {
    native
        .filter(|&(width, height)| {
            width > 0
                && height > 0
                && backing.0.is_multiple_of(width)
                && backing.1.is_multiple_of(height)
        })
        .unwrap_or(backing)
}

/// A display's frames between the GPU device, which stages them, and its presenter, which takes
/// the newest. A staged frame replaces one not yet taken; `D` is what waits for a frame to be
/// copied, such as a flush's answer.
pub struct Mailbox<F, D> {
    frame: Option<(u64, F)>,
    staged: u64,
    copied: u64,
    waiting: Vec<(u64, D)>,
}

impl<F, D> Default for Mailbox<F, D> {
    fn default() -> Self {
        Self {
            frame: None,
            staged: 0,
            copied: 0,
            waiting: Vec::new(),
        }
    }
}

impl<F, D> Mailbox<F, D> {
    /// Stages `frame` in place of one not yet taken and returns its number, from 1.
    pub fn stage(&mut self, frame: F) -> u64 {
        self.staged += 1;
        self.frame = Some((self.staged, frame));
        self.staged
    }

    /// The number of frames staged so far.
    pub fn staged(&self) -> u64 {
        self.staged
    }

    /// The staged frame.
    pub fn frame(&self) -> Option<&F> {
        self.frame.as_ref().map(|(_, frame)| frame)
    }

    /// Takes the staged frame and its number, if `wanted` holds for it.
    pub fn take_if(&mut self, wanted: impl FnOnce(&F) -> bool) -> Option<(u64, F)> {
        self.frame.take_if(|(_, frame)| wanted(frame))
    }

    /// Holds `done` until frame `number` or a later one is copied; returns it if one already is.
    pub fn after(&mut self, number: u64, done: D) -> Option<D> {
        if self.copied >= number {
            return Some(done);
        }
        self.waiting.push((number, done));
        None
    }

    /// Frame `number` is copied, or dropped: returns what waited for it or an earlier frame.
    pub fn copied(&mut self, number: u64) -> Vec<D> {
        self.copied = self.copied.max(number);
        let (ready, waiting) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|(waits, _)| *waits <= self.copied);
        self.waiting = waiting;
        ready.into_iter().map(|(_, done)| done).collect()
    }
}

/// The count, sum and maximum of a duration's samples, in seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Samples {
    count: u32,
    sum: f64,
    max: f64,
}

impl Samples {
    /// Adds a sample.
    pub fn add(&mut self, seconds: f64) {
        self.count += 1;
        self.sum += seconds;
        self.max = self.max.max(seconds);
    }

    /// The number of samples.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// The mean in milliseconds, 0 without samples.
    pub fn mean(&self) -> f64 {
        self.sum / f64::from(self.count.max(1)) * 1e3
    }

    /// The maximum in milliseconds.
    pub fn max(&self) -> f64 {
        self.max * 1e3
    }
}

impl fmt::Display for Samples {
    /// `mean/max` in milliseconds.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.1}/{:.1}", self.mean(), self.max())
    }
}

/// How long a window of frames ran before its [`Report`].
const WINDOW: f64 = 5.0;

/// A pause between flushes after which a frame stands alone: macOS reports a frame as presented
/// only when the next one is, so a frame that a pause follows has no time on the screen.
const PAUSE: f64 = 0.1;

/// A display's frames from their flush to the screen, on one clock in seconds.
#[derive(Default)]
pub struct Frames {
    /// When the last frame was flushed.
    flushed: f64,
    /// When the last key went down that no frame was flushed since.
    pressed: Option<f64>,
    /// When the window began and when its last frame was presented.
    since: f64,
    last: f64,
    window: Report,
    /// Frames whose drawable was never shown.
    unshown: u64,
    /// Frames counted as presented.
    counted: u64,
}

/// A window of presented frames; times are `mean/max` in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Report {
    /// Frames presented after the window's first, and the seconds they took.
    pub frames: u32,
    pub seconds: f64,
    /// The longest interval between two frames on the screen, in seconds.
    pub longest: f64,
    /// From a key going down to the next flush.
    pub key: Samples,
    /// From a frame's flush to the presenter holding a drawable for it.
    pub drawable: Samples,
    /// From the copy's commit to the GPU starting it.
    pub queued: Samples,
    /// The GPU's time for the copy.
    pub copy: Samples,
    /// From a frame's flush to the screen.
    pub screen: Samples,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} frames presented in {:.1} s ({:.1}/s), longest interval {:.1} ms; ms mean/max: \
             flush to drawable {}, GPU queue {}, copy {}, flush to screen {}",
            self.frames,
            self.seconds,
            f64::from(self.frames) / self.seconds,
            self.longest * 1e3,
            self.drawable,
            self.queued,
            self.copy,
            self.screen,
        )?;
        if self.key.count() > 0 {
            write!(
                f,
                ", key to flush {} over {} keys",
                self.key,
                self.key.count()
            )?;
        }
        Ok(())
    }
}

impl Frames {
    /// A key went down at `now`: the next frame flushed is its answer.
    pub fn pressed(&mut self, now: f64) {
        self.pressed = Some(now);
    }

    /// A frame was flushed at `now`; returns the pause it ends, in seconds, if one of a second or
    /// more.
    pub fn flushed(&mut self, now: f64) -> Option<f64> {
        let idle = (self.flushed != 0.0 && now - self.flushed >= 1.0).then_some(now - self.flushed);
        self.flushed = now;
        if let Some(pressed) = self.pressed.take() {
            self.window.key.add(now - pressed);
        }
        idle
    }

    /// The presenter held a drawable at `now` for a frame flushed at `flushed`.
    pub fn drawable(&mut self, flushed: f64, now: f64) {
        self.window.drawable.add(now - flushed);
    }

    /// The GPU copied a frame committed at `committed` from `start` to `end`.
    pub fn copied(&mut self, committed: f64, start: f64, end: f64) {
        self.window.queued.add((start - committed).max(0.0));
        self.window.copy.add(end - start);
    }

    /// A frame's drawable was dropped unshown; returns the count so far when it is a power of
    /// two.
    pub fn unshown(&mut self) -> Option<u64> {
        self.unshown += 1;
        self.unshown.is_power_of_two().then_some(self.unshown)
    }

    /// The number of frames counted as presented so far.
    pub fn counted(&self) -> u64 {
        self.counted
    }

    /// A frame flushed at `flushed` was presented at `time`; returns the window's report once it
    /// has run 5 s. A frame that a pause followed is not counted.
    pub fn presented(&mut self, flushed: f64, time: f64) -> Option<Report> {
        if self.flushed - flushed >= PAUSE && time >= self.flushed {
            return None;
        }
        if self.window.screen.count() == 0 {
            self.since = time;
        } else {
            self.window.longest = self.window.longest.max(time - self.last);
        }
        self.last = time;
        self.counted += 1;
        self.window.screen.add(time - flushed);
        let seconds = time - self.since;
        (seconds >= WINDOW).then(|| Report {
            frames: self.window.screen.count() - 1,
            seconds,
            ..std::mem::take(&mut self.window)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_is_native_where_the_backing_store_is_a_whole_multiple() {
        // An external 2560x1440 panel at 2x.
        assert_eq!(mode((5120, 2880), Some((2560, 1440))), (2560, 1440));
        assert_eq!(mode((2560, 1440), Some((2560, 1440))), (2560, 1440));
    }

    #[test]
    fn mode_is_the_backing_store_in_a_scaled_mode() {
        // The built-in 3024x1964 panel at "more space".
        assert_eq!(mode((3600, 2338), Some((3024, 1964))), (3600, 2338));
        assert_eq!(mode((3600, 2338), None), (3600, 2338));
        assert_eq!(mode((3600, 2338), Some((0, 0))), (3600, 2338));
    }

    #[test]
    fn a_staged_frame_replaces_one_not_taken() {
        let mut mailbox = Mailbox::<&str, ()>::default();
        assert_eq!(mailbox.stage("a"), 1);
        assert_eq!(mailbox.stage("b"), 2);
        assert_eq!(mailbox.frame(), Some(&"b"));
        assert_eq!(mailbox.take_if(|_| true), Some((2, "b")));
        assert_eq!(mailbox.take_if(|_| true), None);
        assert_eq!(mailbox.staged(), 2);
    }

    #[test]
    fn a_frame_not_wanted_stays() {
        let mut mailbox = Mailbox::<u32, ()>::default();
        mailbox.stage(7);
        assert_eq!(mailbox.take_if(|&frame| frame == 8), None);
        assert_eq!(mailbox.take_if(|&frame| frame == 7), Some((1, 7)));
    }

    #[test]
    fn what_waits_runs_once_its_frame_or_a_later_one_is_copied() {
        let mut mailbox = Mailbox::<(), u32>::default();
        for _ in 0..3 {
            mailbox.stage(());
        }
        assert_eq!(mailbox.after(1, 10), None);
        assert_eq!(mailbox.after(2, 20), None);
        assert_eq!(mailbox.after(3, 30), None);
        assert_eq!(mailbox.copied(2), [10, 20]);
        // Frame 2 is copied already; frame 0 is no frame and waits for nothing.
        assert_eq!(mailbox.after(2, 21), Some(21));
        assert_eq!(mailbox.after(0, 1), Some(1));
        // A late report of an earlier frame releases nothing more.
        assert!(mailbox.copied(1).is_empty());
        assert_eq!(mailbox.copied(3), [30]);
    }

    #[test]
    fn a_window_reports_after_five_seconds() {
        let mut frames = Frames::default();
        let mut report = None;
        // 100 frames/s for 5 s, each on the screen 10 ms after its flush, one interval of 35 ms.
        let mut time = 1.0;
        for frame in 0..=501 {
            time += if frame == 250 { 0.035 } else { 0.01 };
            frames.flushed(time);
            frames.drawable(time, time + 0.001);
            frames.copied(time + 0.001, time + 0.003, time + 0.004);
            report = report.or(frames.presented(time, time + 0.01));
        }
        let report = report.expect("a report");
        assert_eq!(report.frames, 498);
        assert!((report.seconds - 5.005).abs() < 1e-6);
        assert!((report.longest - 0.035).abs() < 1e-9);
        assert!((report.screen.mean() - 10.0).abs() < 1e-6);
        assert!((report.drawable.mean() - 1.0).abs() < 1e-6);
        assert!((report.queued.max() - 2.0).abs() < 1e-6);
        assert!((report.copy.mean() - 1.0).abs() < 1e-6);
        assert_eq!(report.key.count(), 0);
    }

    #[test]
    fn a_key_is_answered_by_the_next_flush() {
        let mut frames = Frames::default();
        frames.flushed(1.0);
        frames.pressed(1.5);
        frames.pressed(1.6);
        assert_eq!(frames.flushed(1.616), None);
        frames.flushed(1.7);
        assert_eq!(frames.window.key.count(), 1);
        assert!((frames.window.key.max() - 16.0).abs() < 1e-6);
    }

    #[test]
    fn a_flush_reports_the_pause_it_ends() {
        let mut frames = Frames::default();
        assert_eq!(frames.flushed(10.0), None);
        assert_eq!(frames.flushed(10.5), None);
        assert_eq!(frames.flushed(12.0), Some(1.5));
    }

    #[test]
    fn a_frame_that_a_pause_followed_is_not_counted() {
        let mut frames = Frames::default();
        frames.flushed(1.0);
        // The next flush comes 2 s later, and macOS reports the first frame only then.
        frames.flushed(3.0);
        assert_eq!(frames.presented(1.0, 3.005), None);
        assert_eq!(frames.counted(), 0);
        frames.presented(3.0, 3.01);
        assert_eq!(frames.counted(), 1);
    }

    #[test]
    fn unshown_frames_are_reported_at_powers_of_two() {
        let mut frames = Frames::default();
        let reported: Vec<_> = (0..9).filter_map(|_| frames.unshown()).collect();
        assert_eq!(reported, [1, 2, 4, 8]);
    }
}
