//! What a row reads of a window of seconds in which the Mac shows the guest at work: its frames, what
//! the Mac spent on them and what it kept of them. And the replay's line.

use std::collections::HashMap;
use std::fmt;

use hypervisor_core::display::{Event, recording};

use crate::session::Measured;

/// CPUs the rest of the Mac may keep busy over a window for its rate to count as measured on an
/// idle Mac: the owner's own work is below it, another guest's build far above.
const LOADED: f64 = 2.0;

/// Frames of a window under which its leaks are not judged: the Mac's other programs change the count of
/// a class by as much.
const FEW: usize = 200;

pub struct Rate {
    pub frames: Frames,
    pub mac: Mac,
    /// The classes of the kernel's objects that grew with the frames, and by how many.
    pub leaks: Vec<(String, u64)>,
}

impl Rate {
    pub fn of(measured: &Measured) -> Rate {
        let frames = frames(measured.seconds, measured.hz, &measured.record);
        Rate {
            leaks: leaks(&measured.classes, frames.shown),
            mac: mac(measured),
            frames,
        }
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mac.rest > LOADED {
            write!(f, "MEASURED UNDER LOAD: ")?;
        }
        write!(f, "{}; {}", self.frames, self.mac)
    }
}

/// Durations in seconds, sorted.
#[derive(Debug, Default, PartialEq)]
pub struct Times(Vec<f64>);

impl Times {
    fn new(mut times: Vec<f64>) -> Times {
        times.sort_by(f64::total_cmp);
        Times(times)
    }

    pub fn count(&self) -> usize {
        self.0.len()
    }

    /// The shortest time that `percent` of them do not exceed, in milliseconds.
    fn at(&self, percent: usize) -> f64 {
        let rank = (self.0.len() * percent).div_ceil(100).max(1);
        self.0.get(rank - 1).map_or(0.0, |seconds| seconds * 1e3)
    }
}

impl fmt::Display for Times {
    /// The median, the 99th percentile and the longest, in milliseconds.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:.1}/{:.1}/{:.1}",
            self.at(50),
            self.at(99),
            self.at(100)
        )
    }
}

/// The frames of display 0 in a window of the presenter's recording.
#[derive(Debug, PartialEq)]
pub struct Frames {
    /// The window's length on the Mac's clock.
    pub seconds: f64,
    /// Frames shown: one a refresh at most.
    pub shown: usize,
    /// Frames the guest flushed, of which the presenter shows the newest at each refresh.
    pub flushed: usize,
    /// Refreshes between two shown frames that showed none.
    pub missed: usize,
    /// Between two shown frames.
    pub interval: Times,
    /// Inputs given to the guest; a key is two, its press and its release.
    pub inputs: usize,
    /// From input to the guest's next flush.
    pub answer: Times,
    /// From a frame's flush to the screen.
    pub screen: Times,
}

/// The frames of `record`, the lines recorded in `seconds` of a display of `hz` refreshes a second.
fn frames(seconds: f64, hz: f64, record: &str) -> Frames {
    let (mut flushes, mut shown) = (HashMap::new(), Vec::new());
    let (mut inputs, mut input) = (0, None);
    let (mut answer, mut screen) = (Vec::new(), Vec::new());
    for (time, event) in recording(record) {
        match event {
            Event::Input => {
                inputs += 1;
                input = Some(time);
            }
            Event::Flush {
                display: 0, number, ..
            } => {
                flushes.insert(number, time);
                answer.extend(input.take().map(|input| time - input));
            }
            Event::Shown {
                display: 0,
                number,
                at,
            } if at > 0.0 => {
                shown.push(at);
                screen.extend(flushes.get(&number).map(|flushed| at - flushed));
            }
            _ => {}
        }
    }
    let intervals: Vec<f64> = shown.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let refreshes = intervals
        .iter()
        .map(|interval| (interval * hz).round() as usize);
    Frames {
        seconds,
        shown: shown.len(),
        flushed: flushes.len(),
        missed: refreshes.map(|refreshes| refreshes.saturating_sub(1)).sum(),
        interval: Times::new(intervals),
        inputs,
        answer: Times::new(answer),
        screen: Times::new(screen),
    }
}

impl Frames {
    /// The keys typed.
    pub fn typed(&self) -> usize {
        self.inputs / 2
    }

    /// Whether each key typed was answered by a flush of its own, but one that the end may cut off.
    pub fn answers_keys(&self) -> bool {
        self.typed() > 0 && self.answer.count() + 1 >= self.typed()
    }
}

impl fmt::Display for Frames {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rate = |frames: usize| frames as f64 / self.seconds;
        write!(
            f,
            "{:.1} frames/s of {:.1}, {} refreshes missed; ms 50/99/100 %: interval {}, flush to screen {}",
            rate(self.shown),
            rate(self.flushed),
            self.missed,
            self.interval,
            self.screen,
        )?;
        match self.answer.count() {
            0 => Ok(()),
            inputs => write!(f, ", input to flush {} of {inputs}", self.answer),
        }
    }
}

/// The classes of the kernel's objects (`ioclasscount`, before and after) that grew with the frames: by
/// three for every four of them, or more.
fn leaks([before, after]: &[String; 2], frames: usize) -> Vec<(String, u64)> {
    let counts = |listing: &str| -> HashMap<String, u64> {
        let count = |line: &str| {
            let (class, count) = line.split_once(" = ")?;
            Some((class.to_owned(), count.trim().parse().ok()?))
        };
        listing.lines().filter_map(count).collect()
    };
    let before = counts(before);
    let mut leaks: Vec<(String, u64)> = counts(after)
        .into_iter()
        .filter_map(|(class, count)| {
            let grown = count.saturating_sub(*before.get(&class)?);
            (frames >= FEW && grown >= frames as u64 * 3 / 4).then_some((class, grown))
        })
        .collect();
    leaks.sort();
    leaks
}

/// What the Mac ran over a window: its one-minute load average, the CPUs that each part kept busy, and
/// the app's memory.
#[derive(Debug, PartialEq)]
pub struct Mac {
    pub load: f64,
    /// The app and its descendants, the render server and its workers.
    pub app: f64,
    /// The process of Virtualization.framework that runs the machine.
    pub machine: f64,
    /// Every other process.
    pub rest: f64,
    /// The footprint of the app and its descendants, in MB.
    pub memory: f64,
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
    let process = |line: &str| {
        let mut fields = line.split_whitespace();
        let pid = fields.next()?.parse().ok()?;
        let process = Process {
            parent: fields.next()?.parse().ok()?,
            elapsed: seconds(fields.next()?)?,
            cpu: seconds(fields.next()?)?,
            command: fields.collect::<Vec<_>>().join(" "),
        };
        Some((pid, process))
    };
    listing.lines().filter_map(process).collect()
}

/// A footprint as `footprint` prints it, `146 MB`, in MB.
fn megabytes(text: &str) -> Option<f64> {
    let (number, unit) = text.trim().split_once(' ')?;
    let number: f64 = number.parse().ok()?;
    match unit {
        "KB" => Some(number / 1024.0),
        "MB" => Some(number),
        "GB" => Some(number * 1024.0),
        _ => None,
    }
}

/// The Mac over the window `measured`. The machine's process is no child of the app's: launchd starts it,
/// and it is the one that started since the app did. A process in one listing only is left out.
fn mac(measured: &Measured) -> Mac {
    let [before, after] = measured.processes.each_ref().map(|list| processes(list));
    let started = after
        .get(&measured.pid)
        .map_or(0.0, |process| process.elapsed);
    let descends = |mut pid: u32| {
        while pid > 1 && pid != measured.pid {
            pid = after.get(&pid).map_or(0, |process| process.parent);
        }
        pid == measured.pid
    };
    let (mut app, mut machine, mut rest) = (0.0, 0.0, 0.0);
    for (&pid, process) in &after {
        let Some(earlier) = before.get(&pid) else {
            continue;
        };
        let part = if descends(pid) {
            &mut app
        } else if process
            .command
            .ends_with("com.apple.Virtualization.VirtualMachine")
            && process.elapsed <= started
        {
            &mut machine
        } else {
            &mut rest
        };
        *part += (process.cpu - earlier.cpu).max(0.0) / measured.seconds;
    }
    Mac {
        load: measured.load,
        app,
        machine,
        rest,
        memory: measured.memory.lines().filter_map(megabytes).sum(),
    }
}

impl fmt::Display for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "CPUs: app {:.2}, machine {:.2}, rest {:.1}, load {:.1}; app {:.0} MB",
            self.app, self.machine, self.rest, self.load, self.memory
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
    fn the_frames_of_display_0_are_counted_and_timed() {
        let record = "\
10.000000 flush 0 7 3600 2338
10.001000 shown 0 7 10.008333
10.002000 flush 1 3 800 600
10.003000 input
10.009000 flush 0 8 3600 2338
10.010000 flush 0 9 3600 2338
10.011000 shown 0 9 10.016667
10.012000 shown 1 3 10.016667
10.030000 drawable 0 0.000100
10.031000 shown 0 10 10.041667
10.032000 shown 0 11 0.000000
";
        let frames = frames(0.5, 120.0, record);
        // The intervals are 8.3 ms and 25 ms, in which two refreshes showed nothing.
        assert_eq!(
            frames.to_string(),
            "6.0 frames/s of 6.0, 2 refreshes missed; ms 50/99/100 %: interval 8.3/25.0/25.0, \
             flush to screen 6.7/8.3/8.3, input to flush 6.0/6.0/6.0 of 1"
        );
        let empty = super::frames(4.0, 120.0, "");
        assert_eq!(
            (empty.shown, empty.missed, empty.interval.at(100)),
            (0, 0, 0.0)
        );
    }

    #[test]
    fn every_key_typed_needs_a_flush_of_its_own() {
        // Four keys, each pressed and released, of which the first `answered` get a flush.
        let answers = |answered: u32| {
            let key = |key| {
                let flush = match key < answered {
                    true => format!("{key}.004 flush 0 {key} 80 60\n"),
                    false => String::new(),
                };
                format!("{key}.000 input\n{flush}{key}.070 input\n")
            };
            frames(4.0, 60.0, &(0..4).map(key).collect::<String>()).answers_keys()
        };
        assert_eq!([4, 3, 2, 0].map(answers), [true, true, false, false]);
        assert!(!frames(4.0, 60.0, "").answers_keys());
    }

    #[test]
    fn the_99th_percentile_leaves_out_the_longest_hundredth() {
        let times = Times::new((1..=200).rev().map(f64::from).collect());
        assert_eq!(
            [50, 99, 100].map(|share| times.at(share)),
            [100e3, 198e3, 200e3]
        );
    }

    #[test]
    fn a_class_that_grows_with_the_frames_is_a_leak() {
        let before = "IOSurface = 90\nIOSurfaceSharedEvent = 10\nIOTimer = 5\n";
        let after = "IOSurface = 95\nIOSurfaceSharedEvent = 310\nIOTimer = 1\n";
        let found = |frames| leaks(&[before.into(), after.into()], frames);
        assert_eq!(found(400), [("IOSurfaceSharedEvent".to_owned(), 300)]);
        assert_eq!(found(402), []);
        assert_eq!(found(FEW - 1), []);
    }

    #[test]
    fn the_macs_work_is_split_between_the_app_the_machine_and_the_rest() {
        const MACHINE: &str = "/V.framework/com.apple.Virtualization.VirtualMachine";
        let before = format!(
            "\
    1     0 2-01:00:00   10:00.00 /sbin/launchd
  100     1    01:00:00 2603:24.38 {MACHINE}
  500     1       00:30    0:01.00 /scratch/Hypervisor Scratch.app/Contents/MacOS/hypervisor
  501   500       00:29    0:02.00 /nix/store/x-virglrenderer/libexec/virgl_render_server
  502   501       00:20    0:03.00 /nix/store/x-virglrenderer/libexec/virgl_render_server
  503     1       00:29    0:10.00 {MACHINE}
"
        );
        let after = format!(
            "\
    1     0 2-01:00:05   10:00.50 /sbin/launchd
  100     1    01:00:05 2603:34.38 {MACHINE}
  500     1       00:35    0:01.50 /scratch/Hypervisor Scratch.app/Contents/MacOS/hypervisor
  501   500       00:34    0:03.00 /nix/store/x-virglrenderer/libexec/virgl_render_server
  502   501       00:25    0:04.50 /nix/store/x-virglrenderer/libexec/virgl_render_server
  503     1       00:34    0:22.00 {MACHINE}
  700     1       00:01    0:00.90 /bin/ps
"
        );
        let measured = Measured {
            seconds: 5.0,
            pid: 500,
            load: 4.31,
            hz: 120.0,
            processes: [before, after],
            classes: Default::default(),
            memory: "146 MB\n2 GB\n512 KB\n".into(),
            record: String::new(),
        };
        // The app: 0.5 + 1.0 + 1.5 s; the machine: 12 s; the rest: 0.5 + 10 s.
        assert_eq!(
            mac(&measured).to_string(),
            "CPUs: app 0.60, machine 2.40, rest 2.1, load 4.3; app 2194 MB"
        );
        assert!(
            Rate::of(&measured)
                .to_string()
                .starts_with("MEASURED UNDER LOAD: 0.0 frames/s")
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
