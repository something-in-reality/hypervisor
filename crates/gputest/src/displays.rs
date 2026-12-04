//! The `displays` check: how niri in the test guest takes the device's displays as the offscreen
//! presenter plugs them in, changes their mode and unplugs them at runtime (the control socket's
//! `display` request). A row each, in order, each with what niri showed; the rows stop at the
//! first that does not pass, as the next starts from its state.

use std::collections::BTreeMap;
use std::thread;
use std::time::{Duration, Instant};

use hypervisor_core::chain;
use hypervisor_core::display::offscreen::Mode;
use hypervisor_core::input::Pointer;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::session::Guest;
use crate::{Outcome, Verdict};

/// Display 1's mode when it is plugged in, its changed mode, and display 2's.
const FIRST: Mode = Mode {
    pixels: (1920, 1200),
    refresh: 60,
};
const CHANGED: Mode = Mode {
    pixels: (1600, 1000),
    refresh: 60,
};
const SECOND: Mode = Mode {
    pixels: (1280, 800),
    refresh: 60,
};

/// How long a row waits for niri to follow a change.
const WAIT: Duration = Duration::from_secs(10);

/// An output as `niri msg --json outputs` lists it, by connector name.
#[derive(Debug, Deserialize)]
struct Output {
    make: String,
    model: String,
    serial: Option<String>,
    physical_size: Option<(u32, u32)>,
    modes: Vec<OutputMode>,
    current_mode: Option<usize>,
    logical: Option<Logical>,
}

type Outputs = BTreeMap<String, Output>;

#[derive(Clone, Copy, Debug, Deserialize)]
struct OutputMode {
    width: u32,
    height: u32,
    /// Millihertz.
    refresh_rate: u32,
    is_preferred: bool,
}

/// An output's place in niri's layout, in logical pixels.
#[derive(Debug, Deserialize)]
struct Logical {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
}

#[derive(Debug, Deserialize)]
struct Window {
    title: Option<String>,
    workspace_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct Workspace {
    id: u64,
    output: Option<String>,
}

/// A row's verdict and what was observed, or why it could not run.
type Row = Result<(Verdict, String), String>;

/// What runs a row.
type Step = fn(&Guest) -> Row;

/// The rows, run in order until one does not pass, then the guest's display 0 plugged in again
/// with the default mode and its windows closed.
pub fn check(guest: &Guest) -> Vec<Outcome> {
    let rows: [(&str, Step); 6] = [
        ("displays-start-off", start_off),
        ("displays-plugged", plugged),
        ("displays-mode", mode),
        ("displays-second", second),
        ("displays-pointer", pointer),
        ("displays-unplugged", unplugged),
    ];
    let mut outcomes = Vec::new();
    for (row, run) in rows {
        let (verdict, detail) = run(guest).unwrap_or_else(|error| (Verdict::Error, error));
        outcomes.push(Outcome::new(row, verdict, detail));
        if verdict != Verdict::Pass {
            break;
        }
    }
    if let Err(error) = restore(guest) {
        outcomes.push(Outcome::new("displays-restore", Verdict::Error, error));
    }
    outcomes
}

/// niri started with every display off stays up, with no output.
fn start_off(guest: &Guest) -> Row {
    set(guest, 0, None)?;
    let pid = shell(guest, "restart", &[])?;
    thread::sleep(Duration::from_secs(3));
    let now = shell(guest, "pid", &[])?;
    if now != pid {
        let log = shell(guest, "log", &[])?;
        return Ok((
            Verdict::Fail,
            format!("niri {pid} started with every display off; 3 s later niri is {now}: {log}"),
        ));
    }
    let outputs: Outputs = msg(guest, "outputs")?;
    Ok((
        verdict(outputs.is_empty()),
        format!(
            "niri {pid} started with every display off and is up 3 s later; outputs: {}",
            listed(&outputs)
        ),
    ))
}

/// Display 1 plugged in becomes an output with its EDID's identity and mode.
fn plugged(guest: &Guest) -> Row {
    set(guest, 1, Some(FIRST))?;
    let laid = until(|| {
        let outputs: Outputs = msg(guest, "outputs")?;
        Ok(outputs
            .values()
            .any(|output| output.logical.is_some())
            .then_some(outputs))
    })?;
    let Some((outputs, seconds)) = laid else {
        let outputs: Outputs = msg(guest, "outputs")?;
        return Ok((
            Verdict::Fail,
            format!(
                "no output in the layout {} s after display 1 was plugged in; outputs: {}; niri's log: {}",
                WAIT.as_secs(),
                listed(&outputs),
                shell(guest, "log", &[])?
            ),
        ));
    };
    let pass = outputs.len() == 1
        && display(&outputs, 1).is_some_and(|(_, output)| output.is(1) && output.shows(FIRST));
    Ok((
        verdict(pass),
        format!("after {seconds:.1} s: {}", listed(&outputs)),
    ))
}

/// Display 1's changed mode is niri's without `niri msg output … mode`. Where it is not, the
/// connector's modes in sysfs and an unplug and plug-in again with that mode say where it stops
/// and what would make niri follow.
fn mode(guest: &Guest) -> Row {
    set(guest, 1, Some(CHANGED))?;
    let shows = || {
        let outputs: Outputs = msg(guest, "outputs")?;
        Ok(display(&outputs, 1)
            .filter(|(_, output)| output.shows(CHANGED))
            .map(|(name, output)| describe(name, output)))
    };
    if let Some((described, seconds)) = until(shows)? {
        return Ok((
            Verdict::Pass,
            format!("followed after {seconds:.1} s: {described}"),
        ));
    }
    let outputs: Outputs = msg(guest, "outputs")?;
    let (stays, connector) = match display(&outputs, 1) {
        Some((name, output)) => (
            describe(name, output),
            run(guest, &format!("cat /sys/class/drm/card*-{name}/modes"))?.replace('\n', " "),
        ),
        None => ("no output of display 1".into(), "unknown".into()),
    };
    set(guest, 1, None)?;
    let gone = until(|| {
        let outputs: Outputs = msg(guest, "outputs")?;
        Ok(display(&outputs, 1).is_none().then_some(()))
    })?;
    set(guest, 1, Some(CHANGED))?;
    let replugged = match (gone, until(shows)?) {
        (None, _) => format!("unplugged, its output stays {} s", WAIT.as_secs()),
        (Some(_), Some((described, seconds))) => format!(
            "unplugged and plugged in again with it, it is followed after {seconds:.1} s: {described}"
        ),
        (Some(_), None) => {
            "unplugged and plugged in again with it, it is not followed either".into()
        }
    };
    Ok((
        Verdict::Fail,
        format!(
            "{CHANGED:?} not followed in {} s: {stays}; the connector's modes in sysfs: {connector}; {replugged}",
            WAIT.as_secs()
        ),
    ))
}

/// Display 2 plugged in becomes a second output beside display 1's.
fn second(guest: &Guest) -> Row {
    set(guest, 2, Some(SECOND))?;
    let laid = until(|| {
        let outputs: Outputs = msg(guest, "outputs")?;
        let laid = outputs.values().filter(|output| output.logical.is_some());
        Ok((laid.count() == 2).then_some(outputs))
    })?;
    let Some((outputs, seconds)) = laid else {
        let outputs: Outputs = msg(guest, "outputs")?;
        return Ok((
            Verdict::Fail,
            format!(
                "not two outputs in the layout {} s after display 2 was plugged in: {}",
                WAIT.as_secs(),
                listed(&outputs)
            ),
        ));
    };
    let pass = display(&outputs, 1).is_some_and(|(_, output)| output.is(1))
        && display(&outputs, 2).is_some_and(|(_, output)| output.is(2) && output.shows(SECOND));
    Ok((
        verdict(pass),
        format!("after {seconds:.1} s: {}", listed(&outputs)),
    ))
}

/// With a maximized window on each output, a click halfway down at a quarter and at three
/// quarters of the absolute pointer's horizontal axis: the windows they focus say whether niri
/// maps the pointer over the whole layout or onto one output.
fn pointer(guest: &Guest) -> Row {
    let outputs: Outputs = msg(guest, "outputs")?;
    let (Some((one, _)), Some((two, _))) = (display(&outputs, 1), display(&outputs, 2)) else {
        return Err(format!("not displays 1 and 2: {}", listed(&outputs)));
    };
    for (output, title) in [(one, "one"), (two, "two")] {
        shell(guest, "msg", &["action", "focus-monitor", output])?;
        shell(guest, "foot", &[title])?;
        shell(guest, "msg", &["action", "maximize-column"])?;
    }
    let mut focused = Vec::new();
    for index in [0, 1] {
        // The axes' quarter and three quarters: the middle of the first or second of two halves.
        let position = Pointer::position(&[(1, 1), (1, 1)], index, 0.5, 0.5);
        guest.click(&position).map_err(|error| chain(&error))?;
        let window: Option<Window> = msg(guest, "focused-window")?;
        focused.push(window.and_then(|window| window.title).unwrap_or_default());
    }
    // Where the clicks fall if the axes span the layout's bounding box.
    let titles = |name: Option<&str>| match name {
        Some(name) if name == one => "one",
        Some(name) if name == two => "two",
        _ => "no window",
    };
    let whole = [0.25, 0.75].map(|x| titles(under(&outputs, x, 0.5)));
    let mapped = if focused == whole {
        Some("over the whole layout")
    } else if focused[0] == focused[1] {
        Some("onto one output")
    } else {
        None
    };
    Ok((
        verdict(mapped.is_some()),
        format!(
            "a click at 1/4 of the axis focused `{}`, at 3/4 `{}`; over the whole layout they fall on `{}` and `{}`: niri maps the absolute pointer {}; {}",
            focused[0],
            focused[1],
            whole[0],
            whole[1],
            mapped.unwrap_or("neither over the whole layout nor onto one output"),
            listed(&outputs)
        ),
    ))
}

/// Display 2 unplugged, its window moves to display 1's output.
fn unplugged(guest: &Guest) -> Row {
    let outputs: Outputs = msg(guest, "outputs")?;
    let (Some((one, _)), Some((two, _))) = (display(&outputs, 1), display(&outputs, 2)) else {
        return Err(format!("not displays 1 and 2: {}", listed(&outputs)));
    };
    let was = window_output(guest, "two")?;
    set(guest, 2, None)?;
    let moved = until(|| {
        let outputs: Outputs = msg(guest, "outputs")?;
        let on = window_output(guest, "two")?;
        Ok((display(&outputs, 2).is_none() && on.as_deref() == Some(one.as_str())).then_some(()))
    })?;
    let detail = |now: Option<String>| {
        format!(
            "window `two` was on {} ({two} is display 2's output), and once display 2 is unplugged it is on {}",
            was.as_deref().unwrap_or("no output"),
            now.as_deref().unwrap_or("no output")
        )
    };
    Ok(match moved {
        Some(((), seconds)) => (
            Verdict::Pass,
            format!("{} after {seconds:.1} s", detail(Some(one.clone()))),
        ),
        None => (
            Verdict::Fail,
            format!(
                "{} {} s later",
                detail(window_output(guest, "two")?),
                WAIT.as_secs()
            ),
        ),
    })
}

/// Displays 1 and 2 unplugged, display 0 plugged in with the default mode, and no windows, as
/// the guest started.
fn restore(guest: &Guest) -> Result<(), String> {
    set(guest, 1, None)?;
    set(guest, 2, None)?;
    set(guest, 0, Some(Mode::DEFAULT))?;
    until(|| {
        let outputs: Outputs = msg(guest, "outputs")?;
        Ok(display(&outputs, 0).map(|_| ()))
    })?
    .ok_or("display 0 is no output")?;
    shell(guest, "clear", &[]).map(drop)
}

impl Output {
    fn current(&self) -> Option<OutputMode> {
        self.modes.get(self.current_mode?).copied()
    }

    /// Whether its current mode is `mode`, its refresh rate to the hertz.
    fn shows(&self, mode: Mode) -> bool {
        self.current().is_some_and(|current| {
            (current.width, current.height) == mode.pixels
                && (current.refresh_rate + 500) / 1000 == mode.refresh
        })
    }

    /// Whether it has display `index`'s identity: the name `gputest <index>` (the test guest's
    /// name) and the serial number `<index>`.
    fn is(&self, index: usize) -> bool {
        self.model == format!("gputest {index}") && self.serial == Some(index.to_string())
    }
}

/// The output of display `index`, by its serial number.
fn display(outputs: &Outputs, index: usize) -> Option<(&String, &Output)> {
    let serial = index.to_string();
    outputs
        .iter()
        .find(|(_, output)| output.serial.as_deref() == Some(&serial))
}

/// The output under the point `x`, `y` of the layout's bounding box, each from 0 to 1.
fn under(outputs: &Outputs, x: f64, y: f64) -> Option<&str> {
    let rects: Vec<(&str, &Logical)> = outputs
        .iter()
        .filter_map(|(name, output)| Some((name.as_str(), output.logical.as_ref()?)))
        .collect();
    let left = rects.iter().map(|(_, l)| f64::from(l.x)).reduce(f64::min)?;
    let top = rects.iter().map(|(_, l)| f64::from(l.y)).reduce(f64::min)?;
    let right = rects
        .iter()
        .map(|(_, l)| f64::from(l.x) + f64::from(l.width))
        .reduce(f64::max)?;
    let bottom = rects
        .iter()
        .map(|(_, l)| f64::from(l.y) + f64::from(l.height))
        .reduce(f64::max)?;
    let (px, py) = (left + x * (right - left), top + y * (bottom - top));
    rects
        .into_iter()
        .find(|(_, l)| {
            (f64::from(l.x)..f64::from(l.x) + f64::from(l.width)).contains(&px)
                && (f64::from(l.y)..f64::from(l.y) + f64::from(l.height)).contains(&py)
        })
        .map(|(name, _)| name)
}

/// The output of the workspace that holds the window titled `title`.
fn window_output(guest: &Guest, title: &str) -> Result<Option<String>, String> {
    let windows: Vec<Window> = msg(guest, "windows")?;
    let workspaces: Vec<Workspace> = msg(guest, "workspaces")?;
    Ok(windows
        .iter()
        .find(|window| window.title.as_deref() == Some(title))
        .and_then(|window| window.workspace_id)
        .and_then(|id| workspaces.iter().find(|workspace| workspace.id == id))
        .and_then(|workspace| workspace.output.clone()))
}

fn describe(name: &str, output: &Output) -> String {
    let mode = |mode: &OutputMode| {
        format!(
            "{}x{}@{:.3}{}",
            mode.width,
            mode.height,
            f64::from(mode.refresh_rate) / 1000.0,
            if mode.is_preferred { " preferred" } else { "" }
        )
    };
    let modes: Vec<String> = output.modes.iter().map(mode).collect();
    format!(
        "{name} \"{} {}\" serial {}, {} of [{}], {}, {}",
        output.make,
        output.model,
        output.serial.as_deref().unwrap_or("none"),
        output
            .current()
            .map_or("no mode".into(), |current| mode(&current)),
        modes.join(", "),
        output
            .physical_size
            .map_or("no size".into(), |(w, h)| format!("{w}x{h} mm")),
        output
            .logical
            .as_ref()
            .map_or("not in the layout".into(), |l| format!(
                "at {},{} {}x{} scale {}",
                l.x, l.y, l.width, l.height, l.scale
            )),
    )
}

fn listed(outputs: &Outputs) -> String {
    if outputs.is_empty() {
        return "none".into();
    }
    let described: Vec<String> = outputs
        .iter()
        .map(|(name, output)| describe(name, output))
        .collect();
    described.join("; ")
}

fn verdict(pass: bool) -> Verdict {
    if pass { Verdict::Pass } else { Verdict::Fail }
}

/// Plugs display `index` in with `mode`, changes its mode, or with `None` unplugs it.
fn set(guest: &Guest, index: usize, mode: Option<Mode>) -> Result<(), String> {
    guest
        .display(index, mode)
        .map_err(|error| format!("display {index}: {}", chain(&error)))
}

/// `guest/guest.sh`'s `action`, its output trimmed.
fn shell(guest: &Guest, action: &str, args: &[&str]) -> Result<String, String> {
    guest
        .shell(&[], action, args)
        .map(|output| output.trim().to_owned())
        .map_err(|error| chain(&error))
}

fn run(guest: &Guest, command: &str) -> Result<String, String> {
    guest
        .run(command, b"")
        .map(|output| output.trim().to_owned())
        .map_err(|error| chain(&error))
}

/// `niri msg --json <what>`, read as a `T`.
fn msg<T: DeserializeOwned>(guest: &Guest, what: &str) -> Result<T, String> {
    let text = shell(guest, "msg", &["--json", what])?;
    serde_json::from_str(&text)
        .map_err(|error| format!("`niri msg --json {what}`: {error}: {text}"))
}

/// Asks `poll` every quarter second for up to `WAIT` until it gives a value: the value and the
/// seconds it took, or `None`.
fn until<T>(
    mut poll: impl FnMut() -> Result<Option<T>, String>,
) -> Result<Option<(T, f64)>, String> {
    let start = Instant::now();
    loop {
        if let Some(value) = poll()? {
            return Ok(Some((value, start.elapsed().as_secs_f64())));
        }
        if start.elapsed() > WAIT {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two outputs as niri 25 lists them, side by side.
    const OUTPUTS: &str = r#"{
        "Virtual-2": {"name":"Virtual-2","make":"HVZ","model":"gputest 1","serial":"1",
            "physical_size":[190,120],
            "modes":[{"width":1920,"height":1200,"refresh_rate":59999,"is_preferred":true}],
            "current_mode":0,"vrr_supported":false,"vrr_enabled":false,
            "logical":{"x":0,"y":0,"width":960,"height":600,"scale":2.0,"transform":"Normal"}},
        "Virtual-3": {"name":"Virtual-3","make":"HVZ","model":"gputest 2","serial":"2",
            "physical_size":[120,80],
            "modes":[{"width":1280,"height":800,"refresh_rate":59999,"is_preferred":true}],
            "current_mode":0,"vrr_supported":false,"vrr_enabled":false,
            "logical":{"x":960,"y":0,"width":640,"height":400,"scale":2.0,"transform":"Normal"}}
    }"#;

    #[test]
    fn outputs_are_read_as_niri_lists_them() {
        let outputs: Outputs = serde_json::from_str(OUTPUTS).unwrap();
        let (name, first) = display(&outputs, 1).unwrap();
        assert_eq!(name, "Virtual-2");
        assert!(first.is(1) && first.shows(FIRST) && !first.shows(CHANGED));
        assert!(!first.is(2));
        assert_eq!(display(&outputs, 0).map(|(name, _)| name), None);
        assert_eq!(
            describe(name, first),
            "Virtual-2 \"HVZ gputest 1\" serial 1, 1920x1200@59.999 preferred of [1920x1200@59.999 preferred], 190x120 mm, at 0,0 960x600 scale 2"
        );
    }

    #[test]
    fn a_point_of_the_layout_falls_on_the_output_under_it() {
        let outputs: Outputs = serde_json::from_str(OUTPUTS).unwrap();
        // The bounding box is 1600x600: a quarter is 400 on the first, three quarters 1200 on the
        // second, and 1200 halfway down is below the second's 400 lines.
        assert_eq!(under(&outputs, 0.25, 0.5), Some("Virtual-2"));
        assert_eq!(under(&outputs, 0.75, 0.25), Some("Virtual-3"));
        assert_eq!(under(&outputs, 0.75, 0.9), None);
        assert_eq!(under(&Outputs::new(), 0.5, 0.5), None);
    }
}
