//! The `displays` check: niri in the test guest follows the displays as the app opens and closes them,
//! and a click lands on the display that it was made on.

use std::collections::BTreeSet;
use std::thread;
use std::time::{Duration, Instant};

use hypervisor_core::chain;
use hypervisor_core::display::offscreen::Mode;
use hypervisor_core::input::{Output, Pointer};
use serde_json::Value;

use crate::session::Guest;
use crate::{Row, Verdict};

/// How long niri has to follow a change.
const WAIT: Duration = Duration::from_secs(10);

/// Passes if every step does; then the guest is as it started, with display 0 open alone, without windows.
pub fn check(guest: &Guest) -> Row {
    let outcome = steps(guest).map_err(|error| {
        let outputs = json(guest, "outputs").unwrap_or_default();
        let log = shell(guest, "log", &[]).unwrap_or_default();
        format!("{error}; outputs: {outputs}; niri's log: {log}")
    });
    match outcome.and_then(|()| restore(guest)) {
        Ok(()) => Row::new(
            "displays",
            Verdict::Pass,
            "opened, arranged, clicked and closed".into(),
        ),
        Err(error) => Row::new("displays", Verdict::Fail, error),
    }
}

fn steps(guest: &Guest) -> Result<(), String> {
    close(guest, 0)?;
    let niri = shell(guest, "restart", &[])?;
    thread::sleep(Duration::from_secs(3));
    if shell(guest, "pid", &[])? != niri || !placed(guest)?.is_empty() {
        return Err("niri did not stay up without displays".into());
    }

    let mut names = Vec::new();
    for index in [0, 1] {
        if guest.open().map_err(|error| chain(&error))? != index {
            return Err(format!("display {index} was not the one that opened"));
        }
        names.push(
            within(&format!("display {index} an output in its mode"), || {
                Ok(output(guest, index)?.filter(|(_, output)| shows(output, Mode::DEFAULT)))
            })?
            .0,
        );
    }

    // Against their order, display 1 left of display 0.
    let width = placed(guest)?
        .iter()
        .find(|output| output.display == 0)
        .map_or(0, |zero| zero.width);
    shell(
        guest,
        "msg",
        &["output", &names[1], "position", "set", "0", "0"],
    )?;
    shell(
        guest,
        "msg",
        &[
            "output",
            &names[0],
            "position",
            "set",
            &width.to_string(),
            "0",
        ],
    )?;
    let layout = within("the app told of the new layout", || {
        let niri = placed(guest)?;
        let app = guest
            .layout()
            .map_err(|error| chain(&error))?
            .unwrap_or_default();
        let app: BTreeSet<String> = app
            .trim_start_matches("layout: ")
            .split(", ")
            .map(str::to_owned)
            .collect();
        let left = niri
            .iter()
            .any(|output| output.display == 1 && output.x == 0);
        Ok((left && niri.iter().map(described).collect::<BTreeSet<_>>() == app).then_some(niri))
    })?;

    let titles = ["zero", "one"];
    for (name, title) in names.iter().zip(titles) {
        shell(guest, "msg", &["action", "focus-monitor", name])?;
        shell(guest, "foot", &[title])?;
        shell(guest, "msg", &["action", "maximize-column"])?;
    }
    for (index, title) in titles.into_iter().enumerate() {
        guest
            .click(&Pointer::position(&layout, index, 0.5, 0.5))
            .map_err(|error| chain(&error))?;
        within(&format!("a click on display {index} in its window"), || {
            Ok((json(guest, "focused-window")?["title"] == title).then_some(()))
        })?;
    }

    close(guest, 1)?;
    within("the closed display's window on the other", || {
        let windows = json(guest, "windows")?;
        let workspaces = json(guest, "workspaces")?;
        let find = |list: &Value, key: &str, value: &Value| {
            list.as_array()?
                .iter()
                .find(|item| item[key] == *value)
                .cloned()
        };
        let on = find(&windows, "title", &"one".into())
            .and_then(|window| find(&workspaces, "id", &window["workspace_id"]))
            .map(|workspace| workspace["output"].clone());
        Ok((output(guest, 1)?.is_none() && on == Some(names[0].as_str().into())).then_some(()))
    })
}

/// Display 0 open alone at niri's own place, and no windows, whatever the steps left.
fn restore(guest: &Guest) -> Result<(), String> {
    // Closed already, unless a step failed.
    let _ = guest.close(1);
    if output(guest, 0)?.is_none() {
        guest.open().map_err(|error| chain(&error))?;
    }
    let (name, _) = within("display 0 an output", || output(guest, 0))?;
    shell(guest, "msg", &["output", &name, "position", "auto"])?;
    shell(guest, "clear", &[]).map(drop)
}

/// The name of display `index`'s output, which has its number as its serial, and what niri says of it.
fn output(guest: &Guest, index: usize) -> Result<Option<(String, Value)>, String> {
    let outputs = json(guest, "outputs")?;
    let mut outputs = outputs.as_object().into_iter().flatten();
    let found = outputs.find(|(_, output)| output["serial"] == *index.to_string());
    Ok(found.map(|(name, output)| (name.clone(), output.clone())))
}

/// Whether `output` is in niri's layout with `mode`, its refresh rate to the hertz.
fn shows(output: &Value, mode: Mode) -> bool {
    let Some(current) = output["current_mode"].as_u64() else {
        return false;
    };
    let current = &output["modes"][current as usize];
    !output["logical"].is_null()
        && current["width"] == mode.pixels.0
        && current["height"] == mode.pixels.1
        && current["refresh_rate"]
            .as_u64()
            .map(|rate| (rate + 500) / 1000)
            == Some(mode.refresh.into())
}

/// The displays in niri's layout.
fn placed(guest: &Guest) -> Result<Vec<Output>, String> {
    let outputs = json(guest, "outputs")?;
    let place = |output: &Value| {
        let logical = &output["logical"];
        Some(Output {
            display: output["serial"].as_str()?.parse().ok()?,
            x: logical["x"].as_i64()? as i32,
            y: logical["y"].as_i64()? as i32,
            width: logical["width"].as_u64()? as u32,
            height: logical["height"].as_u64()? as u32,
        })
    };
    let outputs = outputs.as_object().into_iter().flatten();
    Ok(outputs.filter_map(|(_, output)| place(output)).collect())
}

/// As the app logs an output of the layout.
fn described(output: &Output) -> String {
    let Output {
        display,
        x,
        y,
        width,
        height,
    } = output;
    format!("display {display} at {x},{y} {width}x{height}")
}

fn close(guest: &Guest, index: usize) -> Result<(), String> {
    guest
        .close(index)
        .map_err(|error| format!("close display {index}: {}", chain(&error)))
}

/// `guest/guest.sh`'s `action`, its output trimmed.
fn shell(guest: &Guest, action: &str, args: &[&str]) -> Result<String, String> {
    let output = guest.shell(action, args).map_err(|error| chain(&error))?;
    Ok(output.trim().to_owned())
}

/// `niri msg --json <what>`.
fn json(guest: &Guest, what: &str) -> Result<Value, String> {
    let text = shell(guest, "msg", &["--json", what])?;
    serde_json::from_str(&text)
        .map_err(|error| format!("`niri msg --json {what}`: {error}: {text}"))
}

/// What `poll` gives once it gives something, asked every quarter second for up to [`WAIT`].
fn within<T>(what: &str, mut poll: impl FnMut() -> Result<Option<T>, String>) -> Result<T, String> {
    let start = Instant::now();
    loop {
        if let Some(value) = poll()? {
            return Ok(value);
        }
        if start.elapsed() > WAIT {
            return Err(format!("not within {} s: {what}", WAIT.as_secs()));
        }
        thread::sleep(Duration::from_millis(250));
    }
}
