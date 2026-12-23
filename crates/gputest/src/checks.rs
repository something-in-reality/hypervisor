//! The checks in the guest, a row or more of the table each.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use hypervisor_core::chain;

use crate::rate::Rate;
use crate::session::{self, Guest};
use crate::{Row, Verdict, displays, pattern, results, scenes};

/// The versions `upload` requires of the device's driver: zink's highest, which need the Mac
/// driver's transform feedback and three-component texel buffers.
const VERSIONS: [&str; 2] = ["OpenGL ES 3.2", "OpenGL 4.6"];

/// The seconds of a measured window.
const WINDOW: f64 = 5.0;

/// Seconds between a workload's first frames and its window: a program's start (its fonts, its
/// shaders, its first layouts) is not its rate.
const START: Duration = Duration::from_secs(2);

/// Runs `checks` under `variant`. Firefox starts afresh at the first Firefox check, so under the
/// variant's environment.
pub fn gate(guest: &Guest, checks: &[&str], variant: &Variant) -> Vec<Row> {
    let first_firefox = checks.iter().position(|check| check.starts_with("firefox"));
    let rows = checks.iter().enumerate().flat_map(|(index, check)| {
        let start = Instant::now();
        let mut rows = run(guest, variant, check, Some(index) == first_firefox)
            .unwrap_or_else(|error| vec![Row::new(check, Verdict::Error, chain(&error))]);
        if let Some(first) = rows.first_mut() {
            first.seconds = Some(start.elapsed().as_secs_f64());
        }
        rows
    });
    rows.map(|row| Row {
        check: format!("{}{}", variant.prefix, row.check),
        ..row
    })
    .collect()
}

/// The guest's files for the checks, and its desktop cleared.
pub fn prepare(guest: &Guest) -> Result<(), session::Error> {
    guest.put(
        "/tmp/gputest/pattern.html",
        include_bytes!("../guest/pattern.html"),
    )?;
    for (page, bytes) in [
        (
            "work.js",
            include_bytes!("../guest/pages/work.js").as_slice(),
        ),
        ("text.html", include_bytes!("../guest/pages/text.html")),
        ("heavy.html", include_bytes!("../guest/pages/heavy.html")),
        ("webgl.html", include_bytes!("../guest/pages/webgl.html")),
    ] {
        guest.put(&format!("/tmp/gputest/pages/{page}"), bytes)?;
    }
    guest.put(
        "/tmp/gputest/change.toml",
        include_bytes!("../guest/change.toml"),
    )?;
    guest.put(
        "/tmp/gputest/venus-kk-fails.txt",
        include_bytes!("../guest/venus-kk-fails.txt"),
    )?;
    guest.run("chmod -R a+rX /tmp/gputest", &[])?;
    guest.shell(&[], "clear", &[]).map(drop)
}

/// What the checks run under: the environment of every program they start in the guest, and the
/// prefix of their rows and of the frames they keep.
pub struct Variant<'a> {
    pub env: &'a [String],
    pub prefix: &'a str,
}

/// Runs `check` under `variant`; `fresh` starts Firefox anew.
fn run(
    guest: &Guest,
    variant: &Variant,
    check: &str,
    fresh: bool,
) -> Result<Vec<Row>, session::Error> {
    match check {
        "scenes" => scenes(guest, variant),
        "displays" => Ok(displays::check(guest)),
        "start" => Ok(vec![start(guest)?]),
        "keys" => Ok(vec![keys(guest, variant)?]),
        "idle" => Ok(vec![idle(guest)?]),
        "disk" => Ok(vec![disk(guest)?]),
        _ => match check.strip_prefix("rate-") {
            Some(work) => Ok(vec![rate(guest, variant, check, work)?]),
            None => one(guest, variant, check, fresh)
                .map(|(verdict, detail)| vec![Row::new(check, verdict, detail)]),
        },
    }
}

/// Runs `check`, a check of one row.
fn one(
    guest: &Guest,
    variant: &Variant,
    check: &str,
    fresh: bool,
) -> Result<(Verdict, String), session::Error> {
    let shell = |action: &str, args: &[&str]| guest.shell(variant.env, action, args);
    match check {
        "upload" => {
            // The test's output, also when it found failures.
            let upload = |args: &[&str]| {
                shell("upload", args).or_else(|error| match error {
                    session::Error::Failed { output, .. } => Ok(output),
                    error => Err(error),
                })
            };
            let output = upload(&[])?;
            let summary = |output: &str| {
                output
                    .lines()
                    .rfind(|line| line.ends_with("failed"))
                    .unwrap_or("no summary")
                    .to_owned()
            };
            let renderer = output
                .lines()
                .find_map(|line| line.strip_prefix("renderer: "))
                .unwrap_or("no renderer");
            let versions = output
                .lines()
                .find_map(|line| line.strip_prefix("versions: "))
                .unwrap_or("no versions");
            let device = summary(&output);
            if renderer.contains("Venus")
                && VERSIONS.iter().all(|version| versions.contains(version))
                && device.ends_with(" 0 failed")
            {
                return Ok((Verdict::Pass, format!("{device}; {versions}; {renderer}")));
            }
            let first = output
                .lines()
                .find(|line| line.starts_with("FAIL"))
                .unwrap_or("");
            let software = summary(&upload(&["software"])?);
            Ok((
                Verdict::Fail,
                format!("{device}; {versions}; {renderer}; llvmpipe: {software}; {first}"),
            ))
        }
        "vk-copy" => {
            let output = shell("deqp", &["change"])?;
            let (summary, failures) = output.split_once('\n').unwrap_or((&output, ""));
            let unexpected = results::unexpected(failures);
            let verdict = if unexpected.regressions.is_empty() {
                Verdict::Pass
            } else {
                Verdict::Fail
            };
            Ok((verdict, format!("{}; {unexpected}", summary.trim())))
        }
        firefox => {
            // A fresh check starts Firefox, the others reuse it.
            if fresh || !shell("title", &[])?.starts_with("pattern") {
                shell("clear", &[])?;
                shell("firefox", &[])?;
            }
            match firefox.rsplit('-').next() {
                Some("fullscreen") => shell("fullscreen", &[])?,
                Some(width) => shell("width", &[width])?,
                None => String::new(),
            };
            let title = shell("title", &[])?;
            let Some(size) = page(&title) else {
                return Ok((
                    Verdict::Error,
                    format!("the page is not drawn at 1:1: {}", title.trim()),
                ));
            };
            let png = guest.snapshot()?;
            let file = keep(variant, &format!("{firefox}.png"), &png);
            let Some((rgb, width, height)) = results::rgb(&png) else {
                return Ok((Verdict::Error, "the snapshot is no RGB PNG".into()));
            };
            let found = pattern::find(&rgb, width, height);
            Ok(match found {
                Some(found) if found.exact(size) => (
                    Verdict::Pass,
                    format!("page {}x{} exact at {:?}", size.0, size.1, found.origin),
                ),
                Some(found) => (
                    Verdict::Fail,
                    format!(
                        "page {}x{}: pattern found {}x{} at {:?}, {} pixels wrong, first at {:?}; {}",
                        size.0,
                        size.1,
                        found.size.0,
                        found.size.1,
                        found.origin,
                        found.wrong,
                        found.first_wrong,
                        file.display()
                    ),
                ),
                None => (Verdict::Fail, format!("no pattern; {}", file.display())),
            })
        }
    }
}

/// The scenes on the device against llvmpipe, a row each, under `guest/scenes.list`.
fn scenes(guest: &Guest, variant: &Variant) -> Result<Vec<Row>, session::Error> {
    let bounds = match scenes::manifest(include_str!("../guest/scenes.list")) {
        Ok(bounds) => bounds,
        Err(error) => return Ok(vec![Row::new("scenes", Verdict::Error, error)]),
    };
    let renderers = guest.shell(variant.env, "scenes", &[])?;
    let renderers: Vec<&str> = renderers.lines().collect();
    if !matches!(renderers[..], [device, software] if device.contains("zink") && software.contains("llvmpipe"))
    {
        return Ok(vec![Row::new(
            "scenes",
            Verdict::Error,
            format!("not zink and llvmpipe: {}", renderers.join("; ")),
        )]);
    }
    let bytes = guest.bytes(
        "cd /tmp/gputest/scenes && for f in device/*.pam llvmpipe/*.pam; do echo $f; cat $f; done",
        b"",
    )?;
    let files = match scenes::files(&bytes) {
        Ok(files) => files,
        Err(error) => return Ok(vec![Row::new("scenes", Verdict::Error, error)]),
    };
    let find = |driver: &str, scene: &str| {
        let name = format!("{driver}/{scene}.pam");
        files
            .iter()
            .find(|(file, _)| *file == name)
            .map(|(_, image)| image)
    };
    Ok(bounds
        .into_iter()
        .map(|(scene, bound)| {
            let row = format!("scene-{scene}");
            let (Some(device), Some(software)) = (find("device", &scene), find("llvmpipe", &scene))
            else {
                return Row::new(&row, Verdict::Error, "not rendered on both".into());
            };
            let (alike, detail) = alike(variant, &row, device, software, bound);
            let verdict = if alike { Verdict::Pass } else { Verdict::Fail };
            Row::new(&row, verdict, detail)
        })
        .collect())
}

/// The rate of the workload `work` (`guest/pages/<work>.html`, or `terminal`): its still picture
/// drawn on the CPU, then the frames the display presents in a window of [`WINDOW`] seconds once
/// it animates on the device, then its still picture on the device, compared with the first under
/// its bound in `guest/rates.list`. Growing objects are no fault of `heavy`: the drivers' caches fill
/// for longer than its window lasts.
fn rate(guest: &Guest, variant: &Variant, check: &str, work: &str) -> Result<Row, session::Error> {
    let shell = |args: &[&str]| guest.shell(variant.env, "work", args);
    let error = |why: &str| Ok(Row::new(check, Verdict::Error, why.into()));
    let bounds = scenes::manifest(include_str!("../guest/rates.list")).unwrap_or_default();
    let Some((_, bound)) = bounds.into_iter().find(|(name, _)| name == work) else {
        return error("no bound in rates.list");
    };
    let still = |args: &[&str]| -> Result<Option<scenes::Image>, session::Error> {
        shell(args)?;
        Ok(results::rgb(&guest.snapshot()?).map(scenes::Image::opaque))
    };
    let software = still(&[work, "still", "software"])?;
    shell(&[work])?;
    let mut rate = during(guest, |seconds| match work.ends_with("-wheel") {
        true => guest.wheel(seconds),
        false => Ok(()),
    })?;
    if work == "heavy" {
        rate.leaks.clear();
    }
    let (Some(device), Some(software)) = (still(&[work, "still"])?, software) else {
        return error("a snapshot is no RGB PNG");
    };
    let (alike, picture) = alike(variant, check, &device, &software, bound);
    Ok(measured(check, alike, &rate, &picture))
}

/// What the display presents and the Mac spends in [`WINDOW`] seconds, which begin [`START`] after
/// `input`, given the seconds that it is to last.
fn during(
    guest: &Guest,
    input: impl Fn(f64) -> Result<(), session::Error> + Sync,
) -> Result<Rate, session::Error> {
    std::thread::scope(|scope| {
        let given = scope.spawn(|| input(START.as_secs_f64() + WINDOW));
        std::thread::sleep(START);
        let measured = guest.window(WINDOW)?;
        given.join().expect("the input's thread does not panic")?;
        Ok(Rate::of(&measured))
    })
}

/// The row of a measured `rate`, which passes if `well` and if no class of the kernel's objects grew
/// with the frames.
fn measured(check: &str, well: bool, rate: &Rate, detail: &str) -> Row {
    let leaks: String = rate
        .leaks
        .iter()
        .map(|(class, grown)| format!("; LEAK: {grown} {class}"))
        .collect();
    let verdict = match well && leaks.is_empty() {
        true => Verdict::Pass,
        false => Verdict::Fail,
    };
    Row::new(check, verdict, format!("{rate}{leaks}; {detail}"))
}

/// The guest's start: how long it took, and that no unit of the system or of the session failed in it.
fn start(guest: &Guest) -> Result<Row, session::Error> {
    let failed = guest.shell(&[], "failed", &[])?;
    let failed: Vec<&str> = failed.lines().map(str::trim).collect();
    let took = match guest.boot {
        Some(seconds) => format!("{seconds:.1} s to the session"),
        None => "the guest was up".into(),
    };
    Ok(match failed.is_empty() {
        true => Row::new("start", Verdict::Pass, format!("{took}, no unit failed")),
        false => Row::new(
            "start",
            Verdict::Fail,
            format!("{took}; failed: {}", failed.join("; ")),
        ),
    })
}

/// The time from a key to the frame that shows it: letters typed into a terminal.
fn keys(guest: &Guest, variant: &Variant) -> Result<Row, session::Error> {
    guest.shell(variant.env, "work", &["typed"])?;
    let rate = during(guest, |seconds| guest.keys(seconds))?;
    // The window holds a key's press every `session::KEY` seconds, and may cut one at either end.
    let least = (WINDOW / session::KEY) as usize - 1;
    let answers = rate.frames.answer.count();
    let detail = format!("{answers} keys answered of at least {least}");
    Ok(measured("keys", answers >= least, &rate, &detail))
}

/// What the Mac spends on a guest that does nothing.
fn idle(guest: &Guest) -> Result<Row, session::Error> {
    guest.shell(&[], "clear", &[])?;
    let rate = during(guest, |_| Ok(()))?;
    Ok(measured("idle", true, &rate, "no windows"))
}

/// The guest's disk, by fio.
fn disk(guest: &Guest) -> Result<Row, session::Error> {
    let output = guest.shell(&[], "disk", &[])?;
    Ok(match results::disk(&output) {
        Some(speeds) => Row::new("disk", Verdict::Pass, speeds),
        None => Row::new(
            "disk",
            Verdict::Error,
            format!("not fio's answer: {output}"),
        ),
    })
}

/// Whether the device's picture differs from the CPU's by no more than `bound`, and what differs. Both
/// are kept if it does.
fn alike(
    variant: &Variant,
    name: &str,
    device: &scenes::Image,
    software: &scenes::Image,
    bound: scenes::Bound,
) -> (bool, String) {
    let Some(difference) = scenes::compare(device, software) else {
        let detail = format!(
            "{}x{} on the device, {}x{} on the CPU",
            device.width, device.height, software.width, software.height
        );
        return (false, detail);
    };
    let detail = format!(
        "largest difference from the CPU's picture {} in {} pixels, {bound}",
        difference.largest, difference.pixels
    );
    if bound.holds(&difference) {
        return (true, detail);
    }
    let diff = scenes::diff(device, software);
    for (what, image) in [("cpu", software), ("diff", &diff), ("device", device)] {
        keep(variant, &format!("{name}-{what}.png"), &scenes::png(image));
    }
    let first = difference.first.unwrap_or_default();
    let kept = frames(variant).join(format!("{name}-device.png"));
    let kept = kept.display();
    (false, format!("{detail}; first at {first:?}; {kept}"))
}

/// The directory of the frames kept for looking at.
fn frames(variant: &Variant) -> PathBuf {
    std::env::temp_dir()
        .join("gputest-frames")
        .join(variant.prefix)
}

/// Writes `bytes` to `name` among `variant`'s [`frames`]; its path.
fn keep(variant: &Variant, name: &str, bytes: &[u8]) -> PathBuf {
    let directory = frames(variant);
    let file = directory.join(name);
    // A frame not written is only not kept: the row's verdict does not depend on it.
    let _ = std::fs::create_dir_all(&directory).and_then(|()| std::fs::write(&file, bytes));
    file
}

/// The page's canvas size from its title, `pattern <width>x<height> at <ratio>`, when it is
/// drawn one canvas pixel to a device pixel.
fn page(title: &str) -> Option<(u32, u32)> {
    let rest = title.trim().strip_prefix("pattern ")?;
    let (size, ratio) = rest.split_once(" at ")?;
    let ratio = ratio.split_whitespace().next()?;
    let (width, height) = size.split_once('x')?;
    (ratio == "1").then_some((width.parse().ok()?, height.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::page;

    #[test]
    fn a_page_counts_only_at_one_canvas_pixel_to_a_device_pixel() {
        assert_eq!(page("pattern 1365x2290 at 1"), Some((1365, 2290)));
        assert_eq!(
            page("pattern 3600x2338 at 1 — Mozilla Firefox\n"),
            Some((3600, 2338))
        );
        assert_eq!(page("pattern 1800x1169 at 2"), None);
        assert_eq!(page("Mozilla Firefox"), None);
    }
}
