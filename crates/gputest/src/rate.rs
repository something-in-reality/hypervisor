//! What a rate row reads: the frames the presenter showed in a window of its recording, and the
//! replay's line.

use std::fmt;

use hypervisor_core::display::{Event, recording};

/// The frames of display 0 in a window of the presenter's recording.
#[derive(Debug, PartialEq)]
pub struct Window {
    /// The window's length on the Mac's clock.
    pub seconds: f64,
    /// Frames presented: one a refresh at most.
    pub shown: usize,
    /// Frames the guest flushed, of which the presenter shows the newest at each refresh.
    pub flushed: usize,
    /// The longest time between two presented frames, in seconds.
    pub longest: Option<f64>,
}

/// The window of `seconds` whose recorded lines are `record`.
pub fn window(seconds: f64, record: &str) -> Window {
    let events = recording(record);
    let shown: Vec<f64> = events
        .iter()
        .filter_map(|(_, event)| match *event {
            Event::Shown { display: 0, at, .. } => Some(at),
            _ => None,
        })
        .collect();
    Window {
        seconds,
        shown: shown.len(),
        flushed: events
            .iter()
            .filter(|(_, event)| matches!(event, Event::Flush { display: 0, .. }))
            .count(),
        longest: shown
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .max_by(f64::total_cmp),
    }
}

impl fmt::Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rate = |frames: usize| frames as f64 / self.seconds;
        write!(
            f,
            "{:.1} frames/s presented of {:.1}/s flushed",
            rate(self.shown),
            rate(self.flushed)
        )?;
        if let Some(longest) = self.longest {
            write!(f, ", longest gap {:.1} ms", longest * 1000.0)?;
        }
        write!(f, ", over {:.1} s", self.seconds)
    }
}

/// `gpu-replay`'s line: `N frames: P passes, GPU X ms in passes + Y ms before passes, a frame;
/// wall W ms a frame`.
#[derive(Debug, PartialEq)]
pub struct Replay {
    pub frames: u32,
    pub passes: f64,
    /// GPU milliseconds a frame in render passes, and before them.
    pub inside: f64,
    pub before: f64,
    /// Wall milliseconds a frame of the fastest run.
    pub wall: f64,
}

pub fn replay(line: &str) -> Option<Replay> {
    let (frames, rest) = line.trim().split_once(" frames: ")?;
    let (passes, rest) = rest.split_once(" passes, GPU ")?;
    let (inside, rest) = rest.split_once(" ms in passes + ")?;
    let (before, rest) = rest.split_once(" ms before passes, a frame; wall ")?;
    let wall = rest.strip_suffix(" ms a frame")?;
    Some(Replay {
        frames: frames.parse().ok()?,
        passes: passes.parse().ok()?,
        inside: inside.parse().ok()?,
        before: before.parse().ok()?,
        wall: wall.parse().ok()?,
    })
}

impl fmt::Display for Replay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "GPU {:.1} ms a frame ({:.1} in {:.0} passes + {:.1} before), wall {:.1} ms a frame, {} frames",
            self.inside + self.before,
            self.inside,
            self.passes,
            self.before,
            self.wall,
            self.frames
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_counts_display_0s_frames_and_its_longest_gap() {
        let record = "\
10.000000 flush 0 7 3600 2338
10.001000 shown 0 7 10.008333
10.002000 flush 1 3 800 600
10.009000 flush 0 8 3600 2338
10.010000 flush 0 9 3600 2338
10.011000 shown 0 9 10.016667
10.012000 shown 1 3 10.016667
10.030000 drawable 0 0.000100
10.031000 shown 0 10 10.041667
";
        let window = window(0.5, record);
        assert_eq!(window.shown, 3);
        assert_eq!(window.flushed, 3);
        assert!((window.longest.unwrap() - 0.025).abs() < 1e-9);
        assert_eq!(
            window.to_string(),
            "6.0 frames/s presented of 6.0/s flushed, longest gap 25.0 ms, over 0.5 s"
        );
        let empty = super::window(4.0, "");
        assert_eq!((empty.shown, empty.longest), (0, None));
    }

    #[test]
    fn the_replays_line_is_read() {
        let line = "32 frames: 41 passes, GPU 6.2 ms in passes + 0.8 ms before passes, a frame; wall 9.5 ms a frame\n";
        assert_eq!(
            replay(line),
            Some(Replay {
                frames: 32,
                passes: 41.0,
                inside: 6.2,
                before: 0.8,
                wall: 9.5
            })
        );
        assert_eq!(replay("no frames"), None);
    }
}
