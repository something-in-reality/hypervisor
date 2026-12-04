//! What a display window decides without touching macOS: the guest's mode on a Mac screen, the
//! frames between the GPU device and a presenter, and the figures of the frames presented.

use std::fmt;

pub mod offscreen;
#[cfg(test)]
mod replay;
pub mod snapshot;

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

/// A display's refreshes as its presenter knows them, by which a paced answer is timed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Clock {
    /// A Mac screen's, refreshing every `period` seconds: the presenter is told of each refresh
    /// (its display link's tick) while the screen refreshes the window, and of none while it is
    /// occluded or miniaturized.
    Screen { period: f64 },
    /// The presenter's own (offscreen): a refresh every `period` seconds from 0 on its clock.
    Own { period: f64 },
}

impl Clock {
    /// A Mac screen's clock at `hz` refreshes a second.
    pub fn screen(hz: u32) -> Self {
        Clock::Screen {
            period: 1.0 / f64::from(hz.max(1)),
        }
    }

    /// An offscreen display's own clock at `hz` refreshes a second.
    pub fn own(hz: u32) -> Self {
        Clock::Own {
            period: 1.0 / f64::from(hz.max(1)),
        }
    }

    /// When a paced answer for a frame copied at `copied` is given at the latest: at the first
    /// refresh after the copy on an own clock; one period after it on a screen's, whose tick
    /// answers sooner while the screen refreshes the window.
    pub fn deadline(&self, copied: f64) -> f64 {
        match *self {
            Clock::Screen { period } => copied + period,
            Clock::Own { period } => ((copied / period).floor() + 1.0) * period,
        }
    }
}

/// A display's frames between the GPU device, which stages them, and its presenter, which takes
/// the newest. A staged frame replaces one not yet taken; `D` is what waits for a frame to be
/// copied, such as a flush's answer.
///
/// What waits is answered once its frame or a later one is copied, or, paced, at the display's
/// first refresh after that copy: a tick of its [`Clock`], and never later than the clock's
/// [`deadline`](Clock::deadline), so a display nobody sees holds nothing longer than a refresh.
pub struct Mailbox<F, D> {
    frame: Option<(u64, F)>,
    staged: u64,
    copied: u64,
    /// When the last frame of this mailbox was copied; `None` before the first.
    copied_at: Option<f64>,
    clock: Clock,
    /// What waits for a frame: the frame's number, whether it is paced, and it.
    waiting: Vec<(u64, bool, D)>,
    /// Paced answers whose frame is copied, each with when the copy was.
    due: Vec<(f64, D)>,
}

impl<F, D> Mailbox<F, D> {
    /// A mailbox on `clock` that numbers on from `staged`, a display's frames staged so far into
    /// mailboxes before it, each of which counts as copied: what waits for one of them is
    /// answered at once.
    pub fn numbered_from(staged: u64, clock: Clock) -> Self {
        Self {
            frame: None,
            staged,
            copied: staged,
            copied_at: None,
            clock,
            waiting: Vec::new(),
            due: Vec::new(),
        }
    }

    /// The display's refreshes are now `clock`'s.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    /// Stages `frame` in place of one not yet taken and returns its number, from 1 after the
    /// number it was made with.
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

    /// Holds `done` until frame `number` or a later one is copied, and if `paced` until the
    /// display's refresh after that; returns it if it is answered already. Frame 0 is no frame
    /// and waits for nothing, nor does a frame of an earlier mailbox.
    pub fn after(&mut self, number: u64, paced: bool, done: D) -> Option<D> {
        if self.copied < number {
            self.waiting.push((number, paced, done));
            return None;
        }
        match self.copied_at {
            Some(copied) if paced && number > 0 && !self.ended() => {
                self.due.push((copied, done));
                None
            }
            _ => Some(done),
        }
    }

    /// Ends the mailbox: the staged frame is dropped, every frame counts as copied, and what
    /// waited is returned. What waits after this is answered at once, and nothing is taken.
    pub fn end(&mut self) -> Vec<D> {
        self.frame = None;
        self.copied = u64::MAX;
        let waiting = std::mem::take(&mut self.waiting).into_iter();
        let due = std::mem::take(&mut self.due).into_iter();
        waiting
            .map(|(_, _, done)| done)
            .chain(due.map(|(_, done)| done))
            .collect()
    }

    /// Whether the mailbox is ended.
    pub fn ended(&self) -> bool {
        self.copied == u64::MAX
    }

    /// Frame `number` was copied, or dropped, at `at`: returns what waited for it or an earlier
    /// frame unpaced; what waited paced is due from then.
    pub fn copied(&mut self, number: u64, at: f64) -> Vec<D> {
        if self.ended() {
            return Vec::new();
        }
        self.copied = self.copied.max(number);
        self.copied_at = Some(self.copied_at.map_or(at, |last| last.max(at)));
        let mut ready = Vec::new();
        for (waits, paced, done) in std::mem::take(&mut self.waiting) {
            match (waits <= self.copied, paced) {
                (false, _) => self.waiting.push((waits, paced, done)),
                (true, false) => ready.push(done),
                (true, true) => self.due.push((at, done)),
            }
        }
        ready
    }

    /// The display refreshed at `now`: returns the paced answers whose frame was copied by then.
    pub fn tick(&mut self, now: f64) -> Vec<D> {
        self.answer(|copied, _| copied <= now)
    }

    /// Returns the paced answers whose deadline is `now` or before.
    pub fn expired(&mut self, now: f64) -> Vec<D> {
        self.answer(|copied, clock| clock.deadline(copied) <= now)
    }

    /// The earliest deadline of a paced answer.
    pub fn deadline(&self) -> Option<f64> {
        self.due
            .iter()
            .map(|(copied, _)| self.clock.deadline(*copied))
            .min_by(f64::total_cmp)
    }

    /// Returns the paced answers whose copy time and the clock answer `now`.
    fn answer(&mut self, now: impl Fn(f64, &Clock) -> bool) -> Vec<D> {
        let (ready, due) = std::mem::take(&mut self.due)
            .into_iter()
            .partition(|(copied, _)| now(*copied, &self.clock));
        self.due = due;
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

/// How long a window of frames runs before its [`Report`], unless [`Frames::every`] says.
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
    /// The seconds a window runs before its report, if not [`WINDOW`].
    every: Option<f64>,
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

impl Report {
    /// The window as a few short lines, for a readout over the picture.
    pub fn readout(&self) -> String {
        let rate = f64::from(self.frames) / self.seconds;
        let mut text = format!(
            "{rate:.0} frames/s  {:.1} ms a frame, longest {:.0} ms\nflush to screen {} ms  GPU queue {} ms",
            1e3 / rate.max(1e-9),
            self.longest * 1e3,
            self.screen,
            self.queued,
        );
        if self.key.count() > 0 {
            text += &format!("\nkey to flush {} ms", self.key);
        }
        text
    }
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
    /// Frames whose windows report every `seconds`.
    pub fn every(seconds: f64) -> Self {
        Self {
            every: Some(seconds),
            ..Self::default()
        }
    }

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
        (seconds >= self.every.unwrap_or(WINDOW)).then(|| Report {
            frames: self.window.screen.count() - 1,
            seconds,
            ..std::mem::take(&mut self.window)
        })
    }
}

/// The size in points of the Mac cursor that shows a guest pointer image of `side` pixels, where
/// the guest's `mode` is `pixels` wide over a view `points` wide: each of the image's pixels
/// covers what a pixel of the guest's frame covers, so the pointer is the size the guest drew it.
pub fn cursor_points(side: u32, pixels: u32, points: f64) -> f64 {
    f64::from(side) * points / f64::from(pixels.max(1))
}

/// The width and height of what is not clear in a square B8G8R8A8 image of `side` pixels.
pub fn drawn(pixels: &[u8], side: usize) -> (usize, usize) {
    let opaque = |x: usize, y: usize| pixels.get((y * side + x) * 4 + 3).is_some_and(|&a| a != 0);
    let span = |used: &dyn Fn(usize) -> bool| {
        let first = (0..side).find(|&at| used(at));
        let last = (0..side).rfind(|&at| used(at));
        first.zip(last).map_or(0, |(first, last)| last - first + 1)
    };
    (
        span(&|x| (0..side).any(|y| opaque(x, y))),
        span(&|y| (0..side).any(|x| opaque(x, y))),
    )
}

/// The drawables of a display's layer: one on the screen, one the window server holds until its
/// next refresh, and one to fill.
///
/// After a still picture macOS returns the drawable it last showed only at the display's next
/// refresh, which an adaptive panel delays up to its slowest interval; with two drawables the
/// first frames of a burst wait for it.
pub const DRAWABLES: usize = 3;

/// A display's request for its full refresh rate, held from the guest's first input or flush
/// after a quiet time until [`QUIET`](Self::QUIET) seconds pass without either.
///
/// An adaptive panel slows down under a still picture, and the first frames after it wait for
/// its slow refresh; the request holds the panel at its full rate while the guest is in use.
#[derive(Default)]
pub struct Refresh {
    /// When the guest was last active, in seconds.
    active: f64,
    held: bool,
}

impl Refresh {
    /// How long the request outlives the guest's last input or flush, in seconds.
    pub const QUIET: f64 = 1.0;

    /// The guest took input or flushed a frame at `now`; whether the request begins.
    pub fn touch(&mut self, now: f64) -> bool {
        self.active = now;
        !std::mem::replace(&mut self.held, true)
    }

    /// Whether the request is held.
    pub fn held(&self) -> bool {
        self.held
    }

    /// The display refreshed at `now`; whether the request ends.
    pub fn tick(&mut self, now: f64) -> bool {
        let ends = self.held && now - self.active >= Self::QUIET;
        self.held &= !ends;
        ends
    }
}

/// What a display's presenter saw, as a recording holds it: one event a line, `<seconds> <event>
/// <display> …`, the seconds on the presenter's clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// The guest took input.
    Input,
    /// The guest flushed frame `number` of `width` by `height` pixels.
    Flush {
        display: usize,
        number: u64,
        width: u32,
        height: u32,
    },
    /// The presenter waited `waited` seconds for a drawable.
    Drawable { display: usize, waited: f64 },
    /// Frame `number` reached the screen at `at`.
    Shown {
        display: usize,
        number: u64,
        at: f64,
    },
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Event::Input => write!(f, "input"),
            Event::Flush {
                display,
                number,
                width,
                height,
            } => write!(f, "flush {display} {number} {width} {height}"),
            Event::Drawable { display, waited } => write!(f, "drawable {display} {waited:.6}"),
            Event::Shown {
                display,
                number,
                at,
            } => write!(f, "shown {display} {number} {at:.6}"),
        }
    }
}

/// Parses a recording: each line's time and event. A line that is no event is skipped.
pub fn recording(text: &str) -> Vec<(f64, Event)> {
    fn line(line: &str) -> Option<(f64, Event)> {
        let mut words = line.split_whitespace();
        let time = words.next()?.parse().ok()?;
        let kind = words.next()?;
        let mut number = || words.next()?.parse::<f64>().ok();
        let event = match kind {
            "input" => Event::Input,
            "flush" => Event::Flush {
                display: number()? as usize,
                number: number()? as u64,
                width: number()? as u32,
                height: number()? as u32,
            },
            "drawable" => Event::Drawable {
                display: number()? as usize,
                waited: number()?,
            },
            "shown" => Event::Shown {
                display: number()? as usize,
                number: number()? as u64,
                at: number()?,
            },
            _ => return None,
        };
        Some((time, event))
    }
    text.lines().filter_map(line).collect()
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

    const SCREEN: Clock = Clock::Screen { period: 0.01 };

    fn mailbox<F>() -> Mailbox<F, u32> {
        Mailbox::numbered_from(0, SCREEN)
    }

    #[test]
    fn a_staged_frame_replaces_one_not_taken() {
        let mut mailbox = mailbox::<&str>();
        assert_eq!(mailbox.stage("a"), 1);
        assert_eq!(mailbox.stage("b"), 2);
        assert_eq!(mailbox.frame(), Some(&"b"));
        assert_eq!(mailbox.take_if(|_| true), Some((2, "b")));
        assert_eq!(mailbox.take_if(|_| true), None);
        assert_eq!(mailbox.staged(), 2);
    }

    #[test]
    fn a_frame_not_wanted_stays() {
        let mut mailbox = mailbox::<u32>();
        mailbox.stage(7);
        assert_eq!(mailbox.take_if(|&frame| frame == 8), None);
        assert_eq!(mailbox.take_if(|&frame| frame == 7), Some((1, 7)));
    }

    #[test]
    fn what_waits_runs_once_its_frame_or_a_later_one_is_copied() {
        let mut mailbox = mailbox::<()>();
        for _ in 0..3 {
            mailbox.stage(());
        }
        assert_eq!(mailbox.after(1, false, 10), None);
        assert_eq!(mailbox.after(2, false, 20), None);
        assert_eq!(mailbox.after(3, false, 30), None);
        assert_eq!(mailbox.copied(2, 1.0), [10, 20]);
        // Frame 2 is copied already; frame 0 is no frame and waits for nothing.
        assert_eq!(mailbox.after(2, false, 21), Some(21));
        assert_eq!(mailbox.after(0, true, 1), Some(1));
        // A late report of an earlier frame releases nothing more.
        assert!(mailbox.copied(1, 1.001).is_empty());
        assert_eq!(mailbox.copied(3, 1.002), [30]);
    }

    #[test]
    fn a_paced_answer_waits_for_the_first_tick_after_its_copy() {
        let mut mailbox = mailbox::<()>();
        mailbox.stage(());
        assert_eq!(mailbox.after(1, true, 10), None);
        assert!(mailbox.tick(0.5).is_empty(), "not copied yet");
        assert!(mailbox.copied(1, 1.0).is_empty());
        assert!((mailbox.deadline().unwrap() - 1.01).abs() < 1e-9);
        assert!(mailbox.tick(0.999).is_empty(), "a tick before the copy");
        assert_eq!(mailbox.tick(1.004), [10]);
        assert_eq!(mailbox.deadline(), None);
        // An answer asked for after its frame's copy is paced from the copy.
        assert_eq!(mailbox.after(1, true, 11), None);
        assert_eq!(mailbox.tick(1.006), [11]);
    }

    #[test]
    fn a_paced_answer_is_given_at_its_deadline_without_a_tick() {
        let mut mailbox = mailbox::<()>();
        mailbox.stage(());
        mailbox.after(1, true, 10);
        mailbox.copied(1, 1.0);
        assert!(mailbox.expired(1.009).is_empty());
        assert_eq!(mailbox.expired(1.01), [10]);
    }

    #[test]
    fn an_own_clock_answers_at_its_refresh_after_the_copy() {
        let mut mailbox = Mailbox::<(), u32>::numbered_from(0, Clock::own(100));
        mailbox.stage(());
        mailbox.after(1, true, 10);
        mailbox.copied(1, 1.0137);
        assert!((mailbox.deadline().unwrap() - 1.02).abs() < 1e-9);
        assert!(mailbox.expired(1.0199).is_empty());
        assert_eq!(mailbox.expired(1.02), [10]);
        // The clock follows the display's mode.
        mailbox.set_clock(Clock::screen(50));
        mailbox.stage(());
        mailbox.after(2, true, 20);
        mailbox.copied(2, 2.0);
        assert!((mailbox.deadline().unwrap() - 2.02).abs() < 1e-9);
    }

    #[test]
    fn an_ended_mailbox_answers_everything_and_the_next_numbers_on() {
        let mut first = mailbox::<()>();
        first.stage(());
        first.stage(());
        assert_eq!(first.after(1, true, 10), None);
        assert_eq!(first.after(2, false, 20), None);
        first.copied(1, 1.0);
        assert_eq!(first.end(), [20, 10]);
        assert!(first.ended() && first.frame().is_none());
        assert_eq!(first.after(1, true, 11), Some(11));
        assert!(first.copied(2, 1.1).is_empty() && first.ended());
        // A frame staged into the ended mailbox's display numbers on in the next one, and an
        // answer for a frame of the ended one is given at once there, paced or not.
        let mut next = Mailbox::<(), u32>::numbered_from(first.staged(), SCREEN);
        assert!(!next.ended());
        assert_eq!(next.after(1, true, 12), Some(12));
        assert_eq!(next.stage(()), 3);
        assert_eq!(next.after(3, false, 30), None);
        assert_eq!(next.copied(3, 2.0), [30]);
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
    fn the_cursor_covers_the_guest_pixels_it_was_drawn_in() {
        // The built-in panel's scaled mode: 3600 guest pixels over 1800 points.
        assert_eq!(cursor_points(64, 3600, 1800.0), 32.0);
        // An external panel at its native 2560 pixels over 2560 points.
        assert_eq!(cursor_points(64, 2560, 2560.0), 64.0);
        // A window two thirds of the built-in panel.
        assert_eq!(cursor_points(64, 2400, 1200.0), 32.0);
    }

    #[test]
    fn what_is_drawn_in_a_pointer_image() {
        let mut image = vec![0u8; 8 * 8 * 4];
        for (x, y) in [(1, 2), (3, 2), (2, 6)] {
            image[(y * 8 + x) * 4 + 3] = 255;
        }
        assert_eq!(drawn(&image, 8), (3, 5));
        assert_eq!(drawn(&[0; 8 * 8 * 4], 8), (0, 0));
    }

    #[test]
    fn a_readout_is_a_few_short_lines() {
        let mut frames = Frames::every(1.0);
        frames.pressed(0.99);
        let report = (0..=121)
            .find_map(|frame| {
                let time = 1.0 + f64::from(frame) / 120.0;
                frames.flushed(time);
                frames.presented(time, time + 0.009)
            })
            .expect("a report after a second");
        assert_eq!(
            report.readout(),
            "120 frames/s  8.3 ms a frame, longest 8 ms\n\
             flush to screen 9.0/9.0 ms  GPU queue 0.0/0.0 ms\n\
             key to flush 10.0/10.0 ms"
        );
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

    #[test]
    fn the_refresh_request_is_held_from_activity_until_a_quiet_second() {
        let mut refresh = Refresh::default();
        assert!(!refresh.tick(5.0));
        assert!(refresh.touch(10.0));
        assert!(!refresh.touch(10.5));
        assert!(!refresh.tick(11.4));
        assert!(refresh.tick(11.5));
        assert!(!refresh.tick(11.6));
        assert!(refresh.touch(12.0));
    }

    #[test]
    fn a_recording_reads_back() {
        let events = [
            (0.5, Event::Input),
            (
                0.516,
                Event::Flush {
                    display: 0,
                    number: 7,
                    width: 3600,
                    height: 2338,
                },
            ),
            (
                0.517,
                Event::Drawable {
                    display: 0,
                    waited: 0.0125,
                },
            ),
            (
                0.526,
                Event::Shown {
                    display: 1,
                    number: 7,
                    at: 0.525,
                },
            ),
        ];
        let text: String = events
            .iter()
            .map(|(time, event)| format!("{time:.6} {event}\n"))
            .collect();
        assert_eq!(recording(&format!("# a comment\n{text}")), events);
    }
}
