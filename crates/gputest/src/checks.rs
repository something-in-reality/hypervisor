//! The checks in the guest, a row or more of the table each.

use std::time::{Duration, Instant};

use hypervisor_core::chain;

use crate::rate::Rate;
use crate::session::{self, Guest, KEY};
use crate::{Row, Verdict, displays, pattern, results};

/// The seconds of a measured window.
const WINDOW: f64 = 5.0;

/// Seconds between a workload's first frames and its window: a program's start (its fonts, its
/// shaders, its first layouts) is not its rate.
const START: Duration = Duration::from_secs(2);

/// Prepares the guest and runs `checks` on it.
pub fn run(guest: &Guest, checks: &[&str]) -> Vec<Row> {
    let timed = |check: &str| {
        let start = Instant::now();
        let error = |error: session::Error| vec![Row::new(check, Verdict::Error, chain(&error))];
        let mut rows = check_of(guest, check).unwrap_or_else(error);
        rows[0].seconds = Some(start.elapsed().as_secs_f64());
        rows
    };
    match prepare(guest) {
        Ok(()) => checks.iter().flat_map(|check| timed(check)).collect(),
        Err(error) => vec![Row::new("prepare", Verdict::Error, chain(&error))],
    }
}

/// The guest's files for the checks, and its desktop cleared.
fn prepare(guest: &Guest) -> Result<(), session::Error> {
    for (name, bytes) in [
        ("attack.sh", include_str!("../guest/attack.sh")),
        ("pattern.html", include_str!("../guest/pattern.html")),
        ("gl.toml", include_str!("../guest/gl.toml")),
        ("gl-fails.txt", include_str!("../guest/gl-fails.txt")),
        ("gl-flakes.txt", include_str!("../guest/gl-flakes.txt")),
        ("vk-copy.toml", include_str!("../guest/vk-copy.toml")),
        (
            "vk-copy-fails.txt",
            include_str!("../guest/vk-copy-fails.txt"),
        ),
    ] {
        guest.put(&format!("/tmp/gputest/{name}"), bytes.as_bytes())?;
    }
    guest.run("chmod -R a+rX /tmp/gputest", &[])?;
    guest.shell("clear", &[]).map(drop)
}

fn check_of(guest: &Guest, check: &str) -> Result<Vec<Row>, session::Error> {
    let row = match check {
        "start" => start(guest)?,
        "gl" => conformance(guest, check, 29)?,
        "vk-copy" => conformance(guest, check, 3528)?,
        "firefox-fullscreen" => picture(guest, check, None)?,
        "firefox-windowed" => picture(guest, check, Some("1365"))?,
        "scroll" => return scroll(guest),
        "keys" => keys(guest)?,
        "idle" => idle(guest)?,
        "clipboard" => clipboard(guest)?,
        "displays" => displays::check(guest),
        "disk" => disk(guest)?,
        benchmark => score(guest, benchmark)?,
    };
    Ok(vec![row])
}

/// deqp-runner's suite `guest/<check>.toml`: nothing fails but what the lists that it names allow, and no
/// more than `skipped` tests find that they can't run, as they would for an extension that the driver lost.
fn conformance(guest: &Guest, check: &str, skipped: u32) -> Result<Row, session::Error> {
    let output = guest.shell("deqp", &[check])?;
    let (summary, failures) = output.split_once('\n').unwrap_or((&output, ""));
    let unexpected = results::unexpected(failures);
    let skips = results::skipped(summary);
    let verdict = match unexpected.regressions.is_empty() && skips.is_some_and(|n| n <= skipped) {
        true => Verdict::Pass,
        false => Verdict::Fail,
    };
    let detail = format!("{}; {unexpected}; {skipped} skips known", summary.trim());
    Ok(Row::new(check, verdict, detail))
}

/// Firefox on `guest/pattern.html`, full screen or in a window that wide: the display's next frame holds
/// every pixel of the pattern. A frame that doesn't is kept.
fn picture(guest: &Guest, check: &str, width: Option<&str>) -> Result<Row, session::Error> {
    guest.shell("firefox", &[])?;
    match width {
        Some(width) => guest.shell("width", &[width])?,
        None => guest.shell("fullscreen", &[])?,
    };
    let title = guest.shell("title", &[])?;
    let Some(size) = page(&title) else {
        let detail = format!("the page is not drawn at 1:1: {}", title.trim());
        return Ok(Row::new(check, Verdict::Error, detail));
    };
    let png = guest.snapshot()?;
    let Some((rgb, width, height)) = results::rgb(&png) else {
        return Ok(Row::new(
            check,
            Verdict::Error,
            "the snapshot is no RGB PNG".into(),
        ));
    };
    let found = pattern::find(&rgb, width, height);
    if let Some(found) = found.as_ref().filter(|found| found.exact(size)) {
        let detail = format!("{}x{} exact at {:?}", size.0, size.1, found.origin);
        return Ok(Row::new(check, Verdict::Pass, detail));
    }
    let file = std::env::temp_dir().join(format!("gputest-{check}.png"));
    // A frame not written is only not kept: the row's verdict does not depend on it.
    let _ = std::fs::write(&file, png);
    let detail = format!(
        "{}x{} expected, {found:?}; {}",
        size.0,
        size.1,
        file.display()
    );
    Ok(Row::new(check, Verdict::Fail, detail))
}

/// How fast the path is: a benchmark's own score, at the length that its published scores have.
fn score(guest: &Guest, check: &str) -> Result<Row, session::Error> {
    const GLMARK2: &[&str] = &["glmark2-es2-wayland", "--off-screen", "-s", "1920x1080"];
    const VKMARK: &[&str] = &["vkmark", "-s", "1920x1080", "-p", "mailbox"];
    let score = match check {
        "glmark2" => results::score(&guest.shell("benchmark", GLMARK2)?),
        "vkmark" => results::score(&guest.shell("benchmark", VKMARK)?),
        _ => results::motionmark(&guest.shell("motionmark", &[])?),
    };
    Ok(match score {
        Some(score) => Row::new(check, Verdict::Pass, score),
        None => Row::new(check, Verdict::Fail, "it gave no score".into()),
    })
}

/// The clipboard both ways: a text, a picture's bytes and a file arrive as they were; of a folder nothing
/// does, and nothing of a file on the Mac that a guest names without having been given it.
fn clipboard(guest: &Guest) -> Result<Row, session::Error> {
    let arrives = |sent: &str, pasted: &dyn Fn() -> Result<String, session::Error>| {
        let began = Instant::now();
        loop {
            let got = pasted()?;
            let same = got.trim_end() == sent.trim_end();
            if same || began.elapsed() > Duration::from_secs(5) {
                return Ok((!same).then(|| format!("{sent:?} arrived as {got:?}")));
            }
        }
    };
    let mut wrong = Vec::new();
    for kind in ["text", "picture", "file"] {
        let sent = session::pasteboard(&["copy", kind])?;
        wrong.extend(arrives(&sent, &|| guest.shell("paste", &[kind]))?);
        let sent = guest.shell("copy", &[kind])?;
        wrong.extend(arrives(&sent, &|| session::pasteboard(&["paste", kind]))?);
    }
    let (path, secret) = session::secret()?;
    let stolen = guest.shell("attack", &[&path])?;
    if stolen.contains(&secret) || !stolen.contains("unavailable") {
        wrong.push(format!(
            "a guest that asked for a file of the Mac's got {stolen:?}"
        ));
    }
    Ok(match wrong.is_empty() {
        true => Row::new(
            "clipboard",
            Verdict::Pass,
            "text, picture and file both ways; the attack got nothing".into(),
        ),
        false => Row::new("clipboard", Verdict::Fail, wrong.join("; ")),
    })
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

/// The guest's start: how long it took, that no unit of the system or of the session failed in it, and that
/// programs get zink's highest versions of OpenGL on the Mac's GPU, which need all of the drivers' features.
fn start(guest: &Guest) -> Result<Row, session::Error> {
    const OPENGL: [&str; 3] = [
        "core profile renderer: zink Vulkan 1.4(Virtio-GPU Venus",
        "core profile version: 4.6",
        "ES profile version: OpenGL ES 3.2",
    ];
    let took = match guest.boot {
        Some(seconds) => format!("{seconds:.1} s to the session"),
        None => "the guest was up".into(),
    };
    let failed = guest.shell("failed", &[])?;
    let opengl = guest.shell("opengl", &[])?;
    let missing: Vec<_> = OPENGL
        .into_iter()
        .filter(|line| !opengl.contains(line))
        .collect();
    Ok(match failed.trim().is_empty() && missing.is_empty() {
        true => Row::new("start", Verdict::Pass, took),
        false => {
            let detail = format!("{took}; failed units: {failed:?}; not so: {missing:?}; {opengl}");
            Row::new("start", Verdict::Fail, detail)
        }
    })
}

/// How a browser's page scrolls by the wheel, in three windows of [`WINDOW`] seconds: down, up and down, as
/// the page ends before a third one down does.
fn scroll(guest: &Guest) -> Result<Vec<Row>, session::Error> {
    guest.shell("scroll", &[])?;
    let rates = [-1.0, 1.0, -1.0].map(|way| during(guest, |seconds| guest.wheel(seconds, way)));
    let rates = Rate::repeated(rates.into_iter().collect::<Result<_, _>>()?);
    let rows = rates
        .into_iter()
        .map(|rate| {
            let shown = rate.frames.shown;
            let cpu = (rate.mac.app + rate.mac.machine) * rate.frames.seconds * 1e3;
            let detail = format!(
                "{:.1} % of refreshes without a new frame, CPU {:.1} ms a frame",
                rate.frames.dropped * 100.0,
                cpu / shown as f64
            );
            measured("scroll", shown > 0, &rate, &detail)
        })
        .collect();
    Ok(rows)
}

/// The time from a key to the frame that shows it: letters typed into a terminal, each answered before the next is
/// due.
fn keys(guest: &Guest) -> Result<Row, session::Error> {
    guest.shell("typed", &[])?;
    let rate = during(guest, |seconds| guest.keys(seconds))?;
    let wait = rate.frames.longest_wait();
    let detail = match wait {
        Some(wait) => format!(
            "{} keys, answered after {:.0} ms at most",
            rate.frames.inputs,
            wait * 1e3
        ),
        None => "no key arrived".to_owned(),
    };
    Ok(measured(
        "keys",
        wait.is_some_and(|wait| wait < KEY),
        &rate,
        &detail,
    ))
}

/// What the Mac spends on a guest that does nothing.
fn idle(guest: &Guest) -> Result<Row, session::Error> {
    guest.shell("clear", &[])?;
    let rate = during(guest, |_| Ok(()))?;
    Ok(measured("idle", true, &rate, "no windows"))
}

/// The guest's disk, by fio.
fn disk(guest: &Guest) -> Result<Row, session::Error> {
    let output = guest.shell("disk", &[])?;
    Ok(match results::disk(&output) {
        Some(speeds) => Row::new("disk", Verdict::Pass, speeds),
        None => Row::new(
            "disk",
            Verdict::Error,
            format!("not fio's answer: {output}"),
        ),
    })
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
