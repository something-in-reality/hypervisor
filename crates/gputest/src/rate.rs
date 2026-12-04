//! What a rate row reads: the frames the presenter showed in a window of its recording, what
//! else the Mac ran over it, and the replay's line.

use std::collections::HashMap;
use std::fmt;

use hypervisor_core::display::offscreen::Mode;
use hypervisor_core::display::{Event, recording};

/// CPUs the rest of the Mac may keep busy over a window for its rate to count as measured on an
/// idle Mac: the owner's own work is below it, another guest's build far above.
pub const LOADED: f64 = 2.0;

/// The frames of display 0 in a window of the presenter's recording.
#[derive(Debug, PartialEq)]
pub struct Window {
    /// The window's length on the Mac's clock.
    pub seconds: f64,
    /// Frames presented: one a refresh at most.
    pub shown: usize,
    /// Frames the guest flushed, of which the presenter shows the newest at each refresh.
    pub flushed: usize,
    /// Refreshes between two presented frames that presented none.
    pub missed: usize,
    /// The 99th percentile and the longest of the times between two presented frames, in
    /// seconds.
    pub p99: Option<f64>,
    pub longest: Option<f64>,
}

/// The window of `seconds` whose recorded lines are `record`, on the offscreen display's refresh.
pub fn window(seconds: f64, record: &str) -> Window {
    let period = 1.0 / f64::from(Mode::DEFAULT.refresh);
    let events = recording(record);
    let shown: Vec<f64> = events
        .iter()
        .filter_map(|(_, event)| match *event {
            Event::Shown { display: 0, at, .. } if at > 0.0 => Some(at),
            _ => None,
        })
        .collect();
    let mut intervals: Vec<f64> = shown.windows(2).map(|pair| pair[1] - pair[0]).collect();
    intervals.sort_by(f64::total_cmp);
    let missed = intervals
        .iter()
        .map(|interval| ((interval / period).round() as usize).saturating_sub(1))
        .sum();
    let p99 = intervals.len().checked_sub(1).map(|last| {
        intervals[(intervals.len() * 99)
            .div_ceil(100)
            .saturating_sub(1)
            .min(last)]
    });
    Window {
        seconds,
        shown: shown.len(),
        flushed: events
            .iter()
            .filter(|(_, event)| matches!(event, Event::Flush { display: 0, .. }))
            .count(),
        missed,
        p99,
        longest: intervals.last().copied(),
    }
}

impl fmt::Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rate = |frames: usize| frames as f64 / self.seconds;
        write!(
            f,
            "{:.1} frames/s presented of {:.1}/s flushed, {} refreshes missed",
            rate(self.shown),
            rate(self.flushed),
            self.missed
        )?;
        if let (Some(p99), Some(longest)) = (self.p99, self.longest) {
            write!(
                f,
                ", interval p99 {:.1} ms (longest {:.1})",
                p99 * 1000.0,
                longest * 1000.0
            )?;
        }
        write!(f, ", over {:.1} s", self.seconds)
    }
}

/// What the Mac ran over a window: its load average, and the CPUs the test guest and the rest of
/// the Mac kept busy, from two listings of its processes (`ps -A -o pid=,ppid=,etime=,time=,comm=`)
/// `seconds` apart.
#[derive(Debug, PartialEq)]
pub struct Mac {
    /// The one-minute load average at the window's end.
    pub load: f64,
    /// The test guest's hypervisor, its descendants (the render server and its workers) and its
    /// virtual machine's process.
    pub guest: f64,
    /// Every other process.
    pub rest: f64,
}

/// A process of a listing: its parent, seconds since its start, and CPU seconds used.
struct Process {
    parent: u32,
    elapsed: f64,
    cpu: f64,
    command: String,
}

/// `[[dd-]hh:]mm:ss[.ss]` in seconds.
fn seconds(text: &str) -> Option<f64> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<f64>().ok()?, clock),
        None => (0.0, text),
    };
    clock
        .split(':')
        .try_fold(0.0, |total, part| {
            Some(total * 60.0 + part.parse::<f64>().ok()?)
        })
        .map(|clock| days * 86400.0 + clock)
}

fn processes(listing: &str) -> HashMap<u32, Process> {
    listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok()?;
            let elapsed = seconds(fields.next()?)?;
            let cpu = seconds(fields.next()?)?;
            let command = fields.collect::<Vec<_>>().join(" ");
            Some((
                pid,
                Process {
                    parent,
                    elapsed,
                    cpu,
                    command,
                },
            ))
        })
        .collect()
}

/// The Mac over a window of `seconds` between the listings `before` and `after`, with the test
/// guest's hypervisor `guest` and the load average `load`. The guest's virtual machine runs in a
/// process of Virtualization.framework that launchd starts, no child of the hypervisor: it is
/// the one started since the hypervisor. A process in one listing only is left out.
pub fn mac(seconds: f64, guest: u32, load: f64, before: &str, after: &str) -> Mac {
    let (before, after) = (processes(before), processes(after));
    let started = after.get(&guest).map_or(0.0, |process| process.elapsed);
    let ours = |mut pid: u32| {
        let process = &after[&pid];
        if process
            .command
            .ends_with("com.apple.Virtualization.VirtualMachine")
            && process.elapsed <= started
        {
            return true;
        }
        while pid > 1 {
            if pid == guest {
                return true;
            }
            pid = after.get(&pid).map_or(0, |process| process.parent);
        }
        false
    };
    let (mut ours_cpu, mut rest_cpu) = (0.0, 0.0);
    for (&pid, process) in &after {
        let Some(earlier) = before.get(&pid) else {
            continue;
        };
        let used = (process.cpu - earlier.cpu).max(0.0);
        if ours(pid) {
            ours_cpu += used;
        } else {
            rest_cpu += used;
        }
    }
    Mac {
        load,
        guest: ours_cpu / seconds,
        rest: rest_cpu / seconds,
    }
}

impl Mac {
    /// Whether the rest of the Mac kept more than [`LOADED`] CPUs busy.
    pub fn loaded(&self) -> bool {
        self.rest > LOADED
    }
}

impl fmt::Display for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Mac load {:.1}, CPUs busy: the guest {:.1}, the rest {:.1}",
            self.load, self.guest, self.rest
        )
    }
}

/// `gpu-replay`'s line: `N frames: P passes, GPU X ms a frame; wall W ms a frame`.
#[derive(Debug, PartialEq)]
pub struct Replay {
    /// The frames of the untimed runs.
    pub frames: u32,
    /// Render passes a frame, and the GPU milliseconds a frame from the first's start to the
    /// last's end, of the timed run.
    pub passes: f64,
    pub gpu: f64,
    /// Wall milliseconds a frame of the fastest untimed run.
    pub wall: f64,
}

pub fn replay(line: &str) -> Option<Replay> {
    let (frames, rest) = line.trim().split_once(" frames: ")?;
    let (passes, rest) = rest.split_once(" passes, GPU ")?;
    let (gpu, rest) = rest.split_once(" ms a frame; wall ")?;
    let wall = rest.strip_suffix(" ms a frame")?;
    Some(Replay {
        frames: frames.parse().ok()?,
        passes: passes.parse().ok()?,
        gpu: gpu.parse().ok()?,
        wall: wall.parse().ok()?,
    })
}

impl fmt::Display for Replay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:.0} passes in GPU {:.1} ms a frame, wall {:.1} ms a frame, {} frames",
            self.passes, self.gpu, self.wall, self.frames
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_counts_display_0s_frames_and_its_missed_refreshes() {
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
10.032000 shown 0 11 0.000000
";
        let window = window(0.5, record);
        assert_eq!(window.shown, 3);
        assert_eq!(window.flushed, 3);
        // 8.3 ms, then 25 ms: two refreshes presented nothing.
        assert_eq!(window.missed, 2);
        assert!((window.longest.unwrap() - 0.025).abs() < 1e-9);
        assert_eq!(window.p99, window.longest);
        assert_eq!(
            window.to_string(),
            "6.0 frames/s presented of 6.0/s flushed, 2 refreshes missed, interval p99 25.0 ms \
             (longest 25.0), over 0.5 s"
        );
        let empty = super::window(4.0, "");
        assert_eq!((empty.shown, empty.missed, empty.longest), (0, 0, None));
    }

    #[test]
    fn the_99th_percentile_leaves_out_the_longest_hundredth() {
        let mut record = String::new();
        for frame in 1..=201 {
            // Every 100th interval is two refreshes.
            let at = 1.0 + f64::from(frame) / 120.0 + f64::from(frame / 100) / 120.0;
            record.push_str(&format!("{at:.6} shown 0 {frame} {at:.6}\n"));
        }
        let window = window(2.0, &record);
        assert_eq!(window.missed, 2);
        assert!((window.p99.unwrap() - 1.0 / 120.0).abs() < 1e-5);
        assert!((window.longest.unwrap() - 2.0 / 120.0).abs() < 1e-5);
    }

    #[test]
    fn the_mac_is_split_between_the_guest_and_the_rest() {
        let before = "\
    1     0 2-01:00:00   10:00.00 /sbin/launchd
  100     1    01:00:00 2603:24.38 /System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine
  500     1       00:30    0:01.00 /tmp/gt/virgl/Hypervisor.app/Contents/MacOS/hypervisor
  501   500       00:29    0:02.00 /nix/store/x-virglrenderer/libexec/virgl_render_server
  502   501       00:20    0:03.00 /nix/store/x-virglrenderer/libexec/virgl_render_server
  503     1       00:29    0:10.00 /System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine
  600     1       10:00    0:05.00 /Applications/Nix Apps/Firefox.app/Contents/MacOS/firefox
";
        let after = "\
    1     0 2-01:00:05   10:00.50 /sbin/launchd
  100     1    01:00:05 2603:34.38 /System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine
  500     1       00:35    0:01.50 /tmp/gt/virgl/Hypervisor.app/Contents/MacOS/hypervisor
  501   500       00:34    0:03.00 /nix/store/x-virglrenderer/libexec/virgl_render_server
  502   501       00:25    0:04.50 /nix/store/x-virglrenderer/libexec/virgl_render_server
  503     1       00:34    0:22.00 /System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine
  600     1       10:05    0:06.00 /Applications/Nix Apps/Firefox.app/Contents/MacOS/firefox
  700     1       00:01    0:00.90 /bin/ps
";
        let mac = mac(5.0, 500, 4.31, before, after);
        // The guest: 0.5 + 1.0 + 1.5 + 12 s; the rest: 0.5 + 10 + 1 s.
        assert!((mac.guest - 3.0).abs() < 1e-9, "{mac:?}");
        assert!((mac.rest - 2.3).abs() < 1e-9, "{mac:?}");
        assert!(mac.loaded());
        assert_eq!(
            mac.to_string(),
            "Mac load 4.3, CPUs busy: the guest 3.0, the rest 2.3"
        );
        assert_eq!(seconds("1-02:03:04.5"), Some(93784.5));
        assert_eq!(seconds("x"), None);
    }

    #[test]
    fn the_replays_line_is_read() {
        let line = "32 frames: 41 passes, GPU 7.0 ms a frame; wall 9.5 ms a frame\n";
        assert_eq!(
            replay(line),
            Some(Replay {
                frames: 32,
                passes: 41.0,
                gpu: 7.0,
                wall: 9.5
            })
        );
        assert_eq!(replay("no frames"), None);
    }
}
