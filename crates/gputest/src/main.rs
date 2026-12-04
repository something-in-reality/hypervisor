//! `gputest`: checks of the GPU path (guest app, Mesa, Venus, virglrenderer, KosmicKrisp, Metal,
//! the device and the presenter) in a test guest on the Mac with an offscreen display, printed as
//! one table. It runs on dev and reaches the Mac and `build` with `locket ssh`.
//!
//! The guest runs a clone of a `gputest-image` ([`image`]) under a scratch app on the Mac
//! ([`session`]); see CLAUDE.md, "GPU tests".

use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::Parser;
use hypervisor_core::chain;

mod displays;
mod image;
mod pattern;
mod rate;
mod results;
mod scenes;
mod session;

use session::Guest;

#[derive(Parser)]
#[command(about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Gate 1, for every driver, device or presenter change: the driver's native checks on the
    /// Mac, GL uploads, the scenes against llvmpipe, dEQP-VK's copies between buffers and
    /// images, Firefox's frames compared with the pattern they draw, windowed and full screen,
    /// and the speed: the driver's replay of Firefox's frames and the frames presented of five
    /// workloads, whose pictures are compared with llvmpipe's; then niri's outputs as displays
    /// open and close, and the pointer placed over them. A speed is printed only when every check passed in the
    /// same run.
    Change {
        /// Only the checks whose names begin with one of these.
        #[arg(long)]
        only: Vec<String>,
        /// `VAR=value` for every program the checks start in the guest: a driver variant, such
        /// as `VK_DRIVER_FILES=/etc/mesa-stock/share/vulkan/icd.d/virtio_icd.aarch64.json`.
        #[arg(long)]
        env: Vec<String>,
        #[command(flatten)]
        target: Target,
    },
    /// The gate's own acceptance, in one boot: the Firefox checks with nixpkgs' stock Venus
    /// driver, whose WSI presents a full-screen window through a prime blit niri reads at another
    /// row pitch, where `firefox-fullscreen` must fail, then with the image's, where every check
    /// must pass.
    Accept {
        #[command(flatten)]
        target: Target,
    },
    /// Stop the test guest.
    Stop,
}

/// What runs the checks.
#[derive(clap::Args)]
struct Target {
    /// The guest image: a flake output (default: this tree's `#gputest-image`) or an image's
    /// store path on `build`.
    #[arg(long)]
    image: Option<String>,
    /// The scratch app on the Mac that runs the guest.
    #[arg(long, default_value = "/tmp/gt/Hypervisor.app")]
    app: String,
    /// `VAR=value` for the hypervisor on the Mac and the render server it starts: a variant of
    /// the Mac's driver, such as `VK_DRIVER_FILES=<another KosmicKrisp's ICD file>`.
    #[arg(long, value_parser = host_env)]
    host_env: Vec<String>,
    /// Leave the test guest up for the next run.
    #[arg(long)]
    keep: bool,
    /// Open display 0 in a window of the scratch app, on the screen macOS places it, instead of
    /// offscreen: the rates are then the screen's pacing, the window server's composition in it.
    /// `--host-env HYPERVISOR_TEST_SCREEN=offscreen:<width>x<height>@<hz>` is another offscreen
    /// mode.
    #[arg(long)]
    window: bool,
    /// The commit whose native programs run on the Mac, on a branch of dev's repository
    /// (default: this tree's HEAD).
    #[arg(long)]
    rev: Option<String>,
}

/// A check's outcome.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Pass,
    Fail,
    /// The check could not run.
    Error,
}

/// A row of the table: a check, or one of its parts (a scene), with the check's seconds on its
/// first row, and the speed it measured.
struct Row {
    check: String,
    verdict: Verdict,
    seconds: Option<f64>,
    detail: String,
    speed: Option<String>,
}

/// The checks of gate 1 on the Mac without a guest, which run before the guest starts: the
/// guest holds the Mac's lock.
const NATIVE: [&str; 2] = ["gpu-check", "replay"];

/// The checks of gate 1 in the guest, in the order they run: Firefox's windowed widths come
/// before its full screen, which is the state the last leaves; the displays come last, as they
/// restart the guest's session.
const CHANGE: [&str; 12] = [
    "upload",
    "scenes",
    "vk-copy",
    "firefox-windowed-1365",
    "firefox-windowed-1024",
    "firefox-fullscreen",
    "rate-text-script",
    "rate-text-wheel",
    "rate-webgl",
    "rate-heavy",
    "rate-terminal",
    "displays",
];

/// The Firefox checks, which the acceptance runs.
const FIREFOX: [&str; 3] = [CHANGE[3], CHANGE[4], CHANGE[5]];

/// The versions `upload` requires of the device's driver: zink's highest, which need the Mac
/// driver's transform feedback and three-component texel buffers.
const VERSIONS: [&str; 2] = ["OpenGL ES 3.2", "OpenGL 4.6"];

/// The seconds of a rate's window of presented frames.
const WINDOW: f64 = 5.0;

/// Seconds between a workload's first frames and its window: a program's start (its fonts, its
/// shaders, its first layouts) is not its rate.
const START: Duration = Duration::from_secs(2);

/// nixpkgs' Venus driver, whose WSI is without the image's patch.
const STOCK_WSI: &str =
    "VK_DRIVER_FILES=/etc/mesa-stock/share/vulkan/icd.d/virtio_icd.aarch64.json";

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Stop => match session::stop() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("gputest: {}", chain(&error));
                ExitCode::FAILURE
            }
        },
        Command::Change { only, env, target } => {
            let chosen = |checks: &[&'static str]| -> Vec<&'static str> {
                checks
                    .iter()
                    .copied()
                    .filter(|check| {
                        only.is_empty() || only.iter().any(|prefix| check.starts_with(prefix))
                    })
                    .collect()
            };
            let checks = chosen(&CHANGE);
            let Some(rows) = session(&target, &chosen(&NATIVE), only.is_empty(), |guest| {
                gate(
                    guest,
                    &checks,
                    &Variant {
                        env: &env,
                        prefix: "",
                    },
                )
            }) else {
                return ExitCode::FAILURE;
            };
            status(rows.iter().all(|row| row.verdict == Verdict::Pass))
        }
        Command::Accept { target } => {
            let Some(rows) = session(&target, &[], false, |guest| {
                let stock = [STOCK_WSI.to_owned()];
                let stock = gate(
                    guest,
                    &FIREFOX,
                    &Variant {
                        env: &stock,
                        prefix: "stock-wsi/",
                    },
                );
                let image = gate(
                    guest,
                    &FIREFOX,
                    &Variant {
                        env: &[],
                        prefix: "",
                    },
                );
                [stock, image].into_iter().flatten().collect()
            }) else {
                return ExitCode::FAILURE;
            };
            let verdict = |check: &str| {
                rows.iter()
                    .find(|row| row.check == check)
                    .map(|row| row.verdict)
            };
            let without = verdict("stock-wsi/firefox-fullscreen") == Some(Verdict::Fail);
            let with = FIREFOX
                .iter()
                .all(|check| verdict(check) == Some(Verdict::Pass));
            println!(
                "acceptance: {} without the WSI fix, {} with it: {}",
                if without { "fails" } else { "does not fail" },
                if with { "passes" } else { "does not pass" },
                if without && with {
                    "holds"
                } else {
                    "DOES NOT HOLD"
                },
            );
            status(without && with)
        }
    }
}

/// A `--host-env` value: `VAR=value` of characters the Mac's shell takes as they are within
/// single quotes, on one line.
fn host_env(value: &str) -> Result<String, String> {
    let named = value
        .split_once('=')
        .is_some_and(|(name, _)| !name.is_empty());
    if named && !value.contains(['\'', '\n']) {
        Ok(value.to_owned())
    } else {
        Err("not VAR=value on one line without a single quote".into())
    }
}

fn status(success: bool) -> ExitCode {
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Places `target`'s image, runs the `native` checks, brings the guest up, prepares it and runs
/// `checks` on it, then stops it unless kept, and prints the table with the times, its speeds
/// only when `complete` (every check of the gate ran) and every row passed; `None` when no guest
/// came up.
fn session(
    target: &Target,
    native: &[&str],
    complete: bool,
    checks: impl FnOnce(&Guest) -> Vec<Row>,
) -> Option<Vec<Row>> {
    let began = Instant::now();
    let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tree = tree.canonicalize().unwrap_or(tree);
    let installable = target
        .image
        .clone()
        .unwrap_or_else(|| format!("{}#gputest-image", tree.display()));
    let image = image::place(&installable)
        .map_err(|error| eprintln!("gputest: image: {}", chain(&error)))
        .ok()?;
    let placed = began.elapsed().as_secs_f64();
    let mut rows = match native {
        [] => Vec::new(),
        _ => match target.rev.clone().map_or_else(|| head(&tree), Ok) {
            Ok(rev) => native.iter().map(|check| natively(check, &rev)).collect(),
            Err(error) => vec![Row {
                check: "native".into(),
                verdict: Verdict::Error,
                seconds: None,
                detail: chain(&error),
                speed: None,
            }],
        },
    };
    let up = Instant::now();
    // Offscreen in the default mode, unless the run asks for a window or a mode of its own.
    let screen = (!target.window
        && !target
            .host_env
            .iter()
            .any(|var| var.starts_with("HYPERVISOR_TEST_SCREEN=")))
    .then(|| "HYPERVISOR_TEST_SCREEN=offscreen".to_owned());
    let host_env: Vec<String> = screen.into_iter().chain(target.host_env.clone()).collect();
    let guest = Guest::up(&image, &target.app, &host_env)
        .map_err(|error| eprintln!("gputest: {}", chain(&error)))
        .ok()?;
    rows.extend(match prepare(&guest) {
        Ok(()) => checks(&guest),
        Err(error) => vec![Row {
            check: "prepare".into(),
            verdict: Verdict::Error,
            seconds: None,
            detail: chain(&error),
            speed: None,
        }],
    });
    let boot = guest.boot;
    if let Err(error) = guest.end(target.keep) {
        eprintln!("gputest: stop: {}", chain(&error));
    }
    let withheld = if !complete {
        Some("not every check ran")
    } else if rows.iter().any(|row| row.verdict != Verdict::Pass) {
        Some("a check did not pass")
    } else {
        None
    };
    print(&rows, withheld);
    let boot = boot.map_or("guest was up".into(), |boot| format!("boot {boot:.1} s"));
    let checks: f64 = rows.iter().filter_map(|row| row.seconds).sum();
    println!(
        "image {placed:.1} s, {boot}, checks {checks:.1} s (target 90 s), guest up to stopped {:.1} s, all {:.1} s",
        up.elapsed().as_secs_f64(),
        began.elapsed().as_secs_f64()
    );
    Some(rows)
}

/// The commit `tree` has checked out.
fn head(tree: &std::path::Path) -> Result<String, session::Error> {
    let tree = tree.to_string_lossy();
    let output = session::run("git", &["-C", &tree, "rev-parse", "HEAD"], b"")?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Runs the native check `check` of the commit `rev` on the Mac: `gpu-check`, which passes when
/// it exits 0, or `replay`, which passes when it replays frames with their passes timed and
/// measures the GPU's milliseconds a frame.
fn natively(check: &str, rev: &str) -> Row {
    let start = Instant::now();
    let package = if check == "replay" {
        "gpu-replay"
    } else {
        check
    };
    let at = &rev[..rev.len().min(9)];
    let (verdict, detail, speed) = match session::native(rev, package, 120) {
        Err(error) => (Verdict::Error, chain(&error), None),
        Ok((output, exited)) => {
            let lines: Vec<&str> = output.lines().map(str::trim).collect();
            let said = if lines.is_empty() {
                "no output".to_owned()
            } else {
                lines.join("; ")
            };
            match (check, exited) {
                ("replay", true) => match rate::replay(&output) {
                    Some(replay) => (
                        Verdict::Pass,
                        format!("{} frames replayed at {at}", replay.frames),
                        Some(replay.to_string()),
                    ),
                    None => (
                        Verdict::Error,
                        format!("not the replay's line: {said}"),
                        None,
                    ),
                },
                (_, true) => (
                    Verdict::Pass,
                    format!("{}; at {at}", lines.last().unwrap_or(&"no output")),
                    None,
                ),
                (_, false) => (Verdict::Fail, format!("{said}; at {at}"), None),
            }
        }
    };
    Row {
        check: check.to_owned(),
        verdict,
        seconds: Some(start.elapsed().as_secs_f64()),
        detail,
        speed,
    }
}

/// Runs `checks` under `variant`. Firefox starts afresh at the first Firefox check, so under the
/// variant's environment.
fn gate(guest: &Guest, checks: &[&str], variant: &Variant) -> Vec<Row> {
    let first_firefox = checks.iter().position(|check| check.starts_with("firefox"));
    checks
        .iter()
        .enumerate()
        .flat_map(|(index, check)| {
            let start = Instant::now();
            let parts = match run(guest, variant, check, Some(index) == first_firefox) {
                Ok(parts) => parts,
                Err(error) => vec![Outcome::new(check, Verdict::Error, chain(&error))],
            };
            let seconds = start.elapsed().as_secs_f64();
            parts
                .into_iter()
                .enumerate()
                .map(move |(part, outcome)| Row {
                    check: format!("{}{}", variant.prefix, outcome.check),
                    verdict: outcome.verdict,
                    seconds: (part == 0).then_some(seconds),
                    detail: outcome.detail,
                    speed: outcome.speed,
                })
        })
        .collect()
}

/// The guest's files for the checks, and its desktop cleared.
fn prepare(guest: &Guest) -> Result<(), session::Error> {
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

/// The outcome of a check or of each of its parts: its name, verdict, detail and the speed it
/// measured.
struct Outcome {
    check: String,
    verdict: Verdict,
    detail: String,
    speed: Option<String>,
}

impl Outcome {
    fn new(check: &str, verdict: Verdict, detail: String) -> Outcome {
        Outcome {
            check: check.to_owned(),
            verdict,
            detail,
            speed: None,
        }
    }
}

/// What the checks run under: the environment of every program they start in the guest, and the
/// prefix of their rows and of the frames they keep.
struct Variant<'a> {
    env: &'a [String],
    prefix: &'a str,
}

/// Runs `check` under `variant`; `fresh` starts Firefox anew.
fn run(
    guest: &Guest,
    variant: &Variant,
    check: &str,
    fresh: bool,
) -> Result<Vec<Outcome>, session::Error> {
    match check {
        "scenes" => scenes(guest, variant),
        "displays" => Ok(displays::check(guest)),
        _ => match check.strip_prefix("rate-") {
            Some(work) => Ok(vec![rate(guest, variant, check, work)?]),
            None => one(guest, variant, check, fresh)
                .map(|(verdict, detail)| vec![Outcome::new(check, verdict, detail)]),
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
fn scenes(guest: &Guest, variant: &Variant) -> Result<Vec<Outcome>, session::Error> {
    let bounds = match scenes::manifest(include_str!("../guest/scenes.list")) {
        Ok(bounds) => bounds,
        Err(error) => return Ok(vec![Outcome::new("scenes", Verdict::Error, error)]),
    };
    let renderers = guest.shell(variant.env, "scenes", &[])?;
    let renderers: Vec<&str> = renderers.lines().collect();
    if !matches!(renderers[..], [device, software] if device.contains("zink") && software.contains("llvmpipe"))
    {
        return Ok(vec![Outcome::new(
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
        Err(error) => return Ok(vec![Outcome::new("scenes", Verdict::Error, error)]),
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
                return Outcome::new(&row, Verdict::Error, "not rendered on both".into());
            };
            let Some(difference) = scenes::compare(device, software) else {
                return Outcome::new(
                    &row,
                    Verdict::Fail,
                    format!(
                        "{}x{} on the device, {}x{} on llvmpipe",
                        device.width, device.height, software.width, software.height
                    ),
                );
            };
            let measured = format!(
                "largest difference {} in {} pixels, {bound}",
                difference.largest, difference.pixels
            );
            if bound.holds(&difference) {
                return Outcome::new(&row, Verdict::Pass, measured);
            }
            let device_file = keep(
                variant,
                &format!("scene-{scene}-device.png"),
                &scenes::png(device),
            );
            keep(
                variant,
                &format!("scene-{scene}-llvmpipe.png"),
                &scenes::png(software),
            );
            keep(
                variant,
                &format!("scene-{scene}-diff.png"),
                &scenes::png(&scenes::diff(device, software)),
            );
            Outcome::new(
                &row,
                Verdict::Fail,
                format!(
                    "{measured}; first at {:?}; {}",
                    difference.first.unwrap_or_default(),
                    device_file.display()
                ),
            )
        })
        .collect())
}

/// The rate of the workload `work` (`guest/pages/<work>.html`, or `terminal`): its still picture
/// drawn on the CPU, then the frames the display presents in a window of [`WINDOW`] seconds once
/// it animates on the device, then its still picture on the device, compared with the first under
/// its bound in `guest/rates.list`.
fn rate(
    guest: &Guest,
    variant: &Variant,
    check: &str,
    work: &str,
) -> Result<Outcome, session::Error> {
    let shell = |args: &[&str]| guest.shell(variant.env, "work", args);
    let bound = scenes::manifest(include_str!("../guest/rates.list")).map(|bounds| {
        bounds
            .into_iter()
            .find_map(|(name, bound)| (name == work).then_some(bound))
    });
    let Ok(Some(bound)) = bound else {
        return Ok(Outcome::new(
            check,
            Verdict::Error,
            "no bound in rates.list".into(),
        ));
    };
    let still = |args: &[&str]| -> Result<Option<scenes::Image>, session::Error> {
        shell(args)?;
        let png = guest.snapshot()?;
        Ok(
            results::rgb(&png).map(|(rgb, width, height)| scenes::Image {
                width,
                height,
                rgba: rgb
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|&[red, green, blue]| [red, green, blue, 255])
                    .collect(),
            }),
        )
    };
    let software = still(&[work, "still", "software"])?;
    shell(&[work])?;
    if work.ends_with("-wheel") {
        guest.wheel((START + Duration::from_secs(2)).as_secs_f64() + WINDOW)?;
    }
    std::thread::sleep(START);
    let measured = guest.window(WINDOW)?;
    let window = rate::window(measured.seconds, &measured.record);
    let mac = rate::mac(
        measured.seconds,
        measured.pid,
        measured.load,
        &measured.before,
        &measured.after,
    );
    let (Some(device), Some(software)) = (still(&[work, "still"])?, software) else {
        return Ok(Outcome::new(
            check,
            Verdict::Error,
            "a snapshot is no RGB PNG".into(),
        ));
    };
    let Some(difference) = scenes::compare(&device, &software) else {
        return Ok(Outcome::new(
            check,
            Verdict::Fail,
            format!(
                "{}x{} on the device, {}x{} on the CPU",
                device.width, device.height, software.width, software.height
            ),
        ));
    };
    let measured = format!(
        "still against the CPU's: largest difference {} in {} pixels, {bound}",
        difference.largest, difference.pixels
    );
    let (verdict, detail) = if bound.holds(&difference) {
        (Verdict::Pass, measured)
    } else {
        let file = keep(
            variant,
            &format!("{check}-device.png"),
            &scenes::png(&device),
        );
        keep(
            variant,
            &format!("{check}-cpu.png"),
            &scenes::png(&software),
        );
        keep(
            variant,
            &format!("{check}-diff.png"),
            &scenes::png(&scenes::diff(&device, &software)),
        );
        (
            Verdict::Fail,
            format!(
                "{measured}; first at {:?}; {}",
                difference.first.unwrap_or_default(),
                file.display()
            ),
        )
    };
    Ok(Outcome {
        check: check.to_owned(),
        verdict,
        detail,
        speed: Some(if mac.loaded() {
            format!(
                "measured under load, the rest of the Mac above {} CPUs: {window}; {mac}",
                rate::LOADED
            )
        } else {
            format!("{window}; {mac}")
        }),
    })
}

/// Writes `bytes` to `name` under `variant`'s prefix in `$TMPDIR/gputest-frames`, kept for
/// looking at; its path.
fn keep(variant: &Variant, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let file = std::env::temp_dir()
        .join("gputest-frames")
        .join(format!("{}{name}", variant.prefix));
    let Some(directory) = file.parent() else {
        return file;
    };
    // A frame not written is only not kept: the row's verdict does not depend on it.
    let _ = std::fs::create_dir_all(directory).and_then(|()| std::fs::write(&file, bytes));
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

/// Prints the table, with the rows' speeds unless they are `withheld` for a reason.
fn print(rows: &[Row], withheld: Option<&str>) {
    let width = rows
        .iter()
        .map(|row| row.check.len())
        .max()
        .unwrap_or(5)
        .max(5);
    println!("{:width$}  verdict  seconds  detail", "check");
    for row in rows {
        let verdict = match row.verdict {
            Verdict::Pass => "pass",
            Verdict::Fail => "FAIL",
            Verdict::Error => "ERROR",
        };
        let seconds = row
            .seconds
            .map_or(String::new(), |seconds| format!("{seconds:.1}"));
        let detail = match (&row.speed, withheld) {
            (Some(speed), None) => format!("{speed}; {}", row.detail),
            (Some(_), Some(why)) => format!("speed withheld, {why}; {}", row.detail),
            (None, _) => row.detail.clone(),
        };
        println!("{:width$}  {verdict:7}  {seconds:>7}  {detail}", row.check);
    }
}

#[cfg(test)]
mod tests {
    use super::{host_env, page};

    #[test]
    fn a_host_variable_is_named_and_quotable() {
        assert_eq!(
            host_env("VK_DRIVER_FILES=/nix/store/x/icd.json"),
            Ok("VK_DRIVER_FILES=/nix/store/x/icd.json".into())
        );
        assert!(host_env("VK_DRIVER_FILES").is_err());
        assert!(host_env("=value").is_err());
        assert!(host_env("A=it's").is_err());
    }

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
