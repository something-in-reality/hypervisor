//! The `displays` check: how niri in the test guest takes the device's displays as the control
//! socket's `display` request opens and closes them offscreen, and where the pointer lands on
//! outputs niri arranges against their order. A row each, in order, each with what niri showed;
//! the rows stop at the first that does not pass, as the next starts from its state.

use std::collections::BTreeMap;
use std::thread;
use std::time::{Duration, Instant};

use hypervisor_core::chain;
use hypervisor_core::display::offscreen::Mode;
use hypervisor_core::input::{Output as Placed, Pointer};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::session::Guest;
use crate::{Outcome, Verdict};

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

/// The rows, run in order until one does not pass, then the guest as it started: display 0 open
/// alone, without windows.
pub fn check(guest: &Guest) -> Vec<Outcome> {
    let rows: [(&str, Step); 5] = [
        ("displays-start-off", start_off),
        ("displays-open", opened),
        ("displays-second", second),
        ("displays-pointer", pointer),
        ("displays-closed", closed),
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
    close(guest, 0)?;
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

/// The display `open` opens, the lowest that is off, becomes an output with its EDID's identity
/// and the offscreen mode.
fn opened(guest: &Guest) -> Row {
    let index = open(guest)?;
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
                "no output in the layout {} s after display {index} opened; outputs: {}; niri's log: {}",
                WAIT.as_secs(),
                listed(&outputs),
                shell(guest, "log", &[])?
            ),
        ));
    };
    let pass = index == 0
        && outputs.len() == 1
        && display(&outputs, 0)
            .is_some_and(|(_, output)| output.is(0) && output.shows(Mode::DEFAULT));
    Ok((
        verdict(pass),
        format!(
            "display {index} opened; after {seconds:.1} s: {}",
            listed(&outputs)
        ),
    ))
}

/// A second display opened is a second output beside the first.
fn second(guest: &Guest) -> Row {
    let index = open(guest)?;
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
                "not two outputs in the layout {} s after display {index} opened: {}",
                WAIT.as_secs(),
                listed(&outputs)
            ),
        ));
    };
    let pass = index == 1
        && display(&outputs, 0).is_some_and(|(_, output)| output.is(0))
        && display(&outputs, 1).is_some_and(|(_, output)| output.is(1));
    Ok((
        verdict(pass),
        format!(
            "display {index} opened; after {seconds:.1} s: {}",
            listed(&outputs)
        ),
    ))
}

/// With display 1's output put left of display 0's, against their order, and a maximized window
/// on each: once the hypervisor has logged the layout the guest's session reports, a click at the
/// middle of each display, placed by that layout, focuses the window on that display's output.
fn pointer(guest: &Guest) -> Row {
    let outputs: Outputs = msg(guest, "outputs")?;
    let (Some((zero, first)), Some((one, second))) = (display(&outputs, 0), display(&outputs, 1))
    else {
        return Err(format!("not displays 0 and 1: {}", listed(&outputs)));
    };
    let (Some(first), Some(_)) = (&first.logical, &second.logical) else {
        return Err(format!("not both in the layout: {}", listed(&outputs)));
    };
    let width = first.width;
    shell(guest, "msg", &["output", one, "position", "set", "0", "0"])?;
    shell(
        guest,
        "msg",
        &["output", zero, "position", "set", &width.to_string(), "0"],
    )?;
    let arranged = until(|| {
        let outputs: Outputs = msg(guest, "outputs")?;
        let left = |index| {
            display(&outputs, index)
                .and_then(|(_, output)| output.logical.as_ref())
                .map(|logical| logical.x)
        };
        Ok((left(1) == Some(0) && left(0) == Some(width as i32)).then_some(outputs))
    })?;
    let Some((outputs, _)) = arranged else {
        let outputs: Outputs = msg(guest, "outputs")?;
        return Err(format!(
            "niri did not arrange display 1 left of 0: {}",
            listed(&outputs)
        ));
    };
    let expected = placed(&outputs);
    let reported = until(|| {
        Ok(guest
            .layout()
            .map_err(|error| chain(&error))?
            .and_then(|line| parse_layout(&line))
            .filter(|layout| same(layout, &expected)))
    })?;
    let Some((layout, seconds)) = reported else {
        let last = guest.layout().map_err(|error| chain(&error))?;
        return Ok((
            Verdict::Fail,
            format!(
                "the hypervisor's layout is not niri's {} s after the arrangement: it logged {}; niri: {}",
                WAIT.as_secs(),
                last.as_deref().unwrap_or("no layout"),
                listed(&outputs)
            ),
        ));
    };
    for (output, title) in [(zero, "zero"), (one, "one")] {
        shell(guest, "msg", &["action", "focus-monitor", output])?;
        shell(guest, "foot", &[title])?;
        shell(guest, "msg", &["action", "maximize-column"])?;
    }
    let mut focused = Vec::new();
    for index in [0, 1] {
        let position = Pointer::position(&layout, index, 0.5, 0.5);
        guest.click(&position).map_err(|error| chain(&error))?;
        let window: Option<Window> = msg(guest, "focused-window")?;
        focused.push(window.and_then(|window| window.title).unwrap_or_default());
    }
    Ok((
        verdict(focused == ["zero", "one"]),
        format!(
            "the layout reported {seconds:.1} s after niri's arrangement: {}; a click at the middle of display 0 focused `{}`, of display 1 `{}`; {}",
            described(&layout),
            focused[0],
            focused[1],
            listed(&outputs)
        ),
    ))
}

/// Display 1 closed, its window moves to display 0's output.
fn closed(guest: &Guest) -> Row {
    let outputs: Outputs = msg(guest, "outputs")?;
    let (Some((zero, _)), Some((one, _))) = (display(&outputs, 0), display(&outputs, 1)) else {
        return Err(format!("not displays 0 and 1: {}", listed(&outputs)));
    };
    let was = window_output(guest, "one")?;
    close(guest, 1)?;
    let moved = until(|| {
        let outputs: Outputs = msg(guest, "outputs")?;
        let on = window_output(guest, "one")?;
        Ok((display(&outputs, 1).is_none() && on.as_deref() == Some(zero.as_str())).then_some(()))
    })?;
    let detail = |now: Option<String>| {
        format!(
            "window `one` was on {} ({one} is display 1's output), and once display 1 is closed it is on {}",
            was.as_deref().unwrap_or("no output"),
            now.as_deref().unwrap_or("no output")
        )
    };
    Ok(match moved {
        Some(((), seconds)) => (
            Verdict::Pass,
            format!("{} after {seconds:.1} s", detail(Some(zero.clone()))),
        ),
        None => (
            Verdict::Fail,
            format!(
                "{} {} s later",
                detail(window_output(guest, "one")?),
                WAIT.as_secs()
            ),
        ),
    })
}

/// Every display but 0 closed, display 0 open at niri's own place, and no windows, as the guest
/// started.
fn restore(guest: &Guest) -> Result<(), String> {
    let _ = guest.close(1);
    let outputs: Outputs = msg(guest, "outputs")?;
    if display(&outputs, 0).is_none() {
        open(guest)?;
    }
    let output = until(|| {
        let outputs: Outputs = msg(guest, "outputs")?;
        Ok(display(&outputs, 0).map(|(name, _)| name.clone()))
    })?
    .ok_or("display 0 is no output")?
    .0;
    shell(guest, "msg", &["output", &output, "position", "auto"])?;
    shell(guest, "clear", &[]).map(drop)
}

/// The layout niri has: each display's output in the layout, by its serial number.
fn placed(outputs: &Outputs) -> Vec<Placed> {
    outputs
        .values()
        .filter_map(|output| {
            let logical = output.logical.as_ref()?;
            Some(Placed {
                display: output.serial.as_deref()?.parse().ok()?,
                x: logical.x,
                y: logical.y,
                width: logical.width,
                height: logical.height,
            })
        })
        .collect()
}

/// Whether two layouts place the same displays alike, in any order.
fn same(a: &[Placed], b: &[Placed]) -> bool {
    let sorted = |layout: &[Placed]| {
        let mut layout = layout.to_vec();
        layout.sort_by_key(|output| output.display);
        layout
    };
    sorted(a) == sorted(b)
}

/// The layout in the hypervisor's line `layout: display 0 at 0,0 1512x982, display 1 at …`.
fn parse_layout(line: &str) -> Option<Vec<Placed>> {
    let list = line.strip_prefix("layout: ")?;
    if list.is_empty() {
        return Some(Vec::new());
    }
    list.split(", ")
        .map(|one| {
            let rest = one.strip_prefix("display ")?;
            let (display, rest) = rest.split_once(" at ")?;
            let (place, size) = rest.split_once(' ')?;
            let (x, y) = place.split_once(',')?;
            let (width, height) = size.split_once('x')?;
            Some(Placed {
                display: display.parse().ok()?,
                x: x.parse().ok()?,
                y: y.parse().ok()?,
                width: width.parse().ok()?,
                height: height.parse().ok()?,
            })
        })
        .collect()
}

fn described(layout: &[Placed]) -> String {
    let placed: Vec<String> = layout
        .iter()
        .map(|output| {
            format!(
                "display {} at {},{} {}x{}",
                output.display, output.x, output.y, output.width, output.height
            )
        })
        .collect();
    placed.join(", ")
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

/// Opens the lowest display that is off; its index.
fn open(guest: &Guest) -> Result<usize, String> {
    guest
        .open()
        .map_err(|error| format!("open: {}", chain(&error)))
}

/// Closes display `index`.
fn close(guest: &Guest, index: usize) -> Result<(), String> {
    guest
        .close(index)
        .map_err(|error| format!("close display {index}: {}", chain(&error)))
}

/// `guest/guest.sh`'s `action`, its output trimmed.
fn shell(guest: &Guest, action: &str, args: &[&str]) -> Result<String, String> {
    guest
        .shell(&[], action, args)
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
        let shown = Mode {
            pixels: (1920, 1200),
            refresh: 60,
        };
        assert!(first.is(1) && first.shows(shown) && !first.shows(Mode::DEFAULT));
        assert!(!first.is(2));
        assert_eq!(display(&outputs, 0).map(|(name, _)| name), None);
        assert_eq!(
            describe(name, first),
            "Virtual-2 \"HVZ gputest 1\" serial 1, 1920x1200@59.999 preferred of [1920x1200@59.999 preferred], 190x120 mm, at 0,0 960x600 scale 2"
        );
    }

    #[test]
    fn niri_s_layout_reads_as_the_hypervisor_logs_it() {
        let outputs: Outputs = serde_json::from_str(OUTPUTS).unwrap();
        let niri = placed(&outputs);
        let logged =
            parse_layout("layout: display 2 at 960,0 640x400, display 1 at 0,0 960x600").unwrap();
        assert!(same(&niri, &logged));
        assert_eq!(
            described(&niri),
            "display 1 at 0,0 960x600, display 2 at 960,0 640x400"
        );
        assert!(!same(&niri, &logged[..1]));
        assert_eq!(parse_layout("layout: "), Some(Vec::new()));
        assert_eq!(parse_layout("layout: display one at 0,0 1x1"), None);
    }
}
