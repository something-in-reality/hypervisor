//! `gputest`: checks of the GPU path (guest app, Mesa, Venus, virglrenderer, KosmicKrisp, Metal,
//! the device and the presenter) in a test guest on the Mac with an offscreen display, printed as
//! one table. It runs on dev and reaches the Mac with `belmont ssh laptop`.
//!
//! The guest runs a clone of a `gputest-image` ([`image`]) under a scratch app on the Mac
//! ([`session`]); see CLAUDE.md, "GPU tests".

use std::process::ExitCode;
use std::time::Instant;

use clap::Parser;
use hypervisor_core::chain;

mod image;
mod pattern;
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
    /// Gate 1, for every driver, device or presenter change: GL uploads, the scenes against
    /// llvmpipe, dEQP-VK's copies between buffers and images, and Firefox's frames compared with
    /// the pattern they draw, windowed and full screen.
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
    /// Leave the test guest up for the next run.
    #[arg(long)]
    keep: bool,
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
/// first row.
struct Row {
    check: String,
    verdict: Verdict,
    seconds: Option<f64>,
    detail: String,
}

/// The checks of gate 1, in the order they run: Firefox's windowed widths come before its full
/// screen, which is the state the last leaves.
const CHANGE: [&str; 6] = [
    "upload",
    "scenes",
    "vk-copy",
    "firefox-windowed-1365",
    "firefox-windowed-1024",
    "firefox-fullscreen",
];

/// The Firefox checks, which the acceptance runs.
const FIREFOX: [&str; 3] = [CHANGE[3], CHANGE[4], CHANGE[5]];

/// nixpkgs' Venus driver, whose WSI is without the image's fix (Mesa MR 43621).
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
            let checks: Vec<&str> = CHANGE
                .into_iter()
                .filter(|check| {
                    only.is_empty() || only.iter().any(|prefix| check.starts_with(prefix))
                })
                .collect();
            let Some(rows) = session(&target, |guest| {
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
            let Some(rows) = session(&target, |guest| {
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

fn status(success: bool) -> ExitCode {
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Places `target`'s image, brings the guest up, prepares it and runs `checks` on it, then stops
/// it unless kept, and prints the table with the times; `None` when no guest came up.
fn session(target: &Target, checks: impl FnOnce(&Guest) -> Vec<Row>) -> Option<Vec<Row>> {
    let began = Instant::now();
    let installable = target.image.clone().unwrap_or_else(|| {
        let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tree = tree.canonicalize().unwrap_or(tree);
        format!("{}#gputest-image", tree.display())
    });
    let image = image::place(&installable)
        .map_err(|error| eprintln!("gputest: image: {}", chain(&error)))
        .ok()?;
    let placed = began.elapsed().as_secs_f64();
    let up = Instant::now();
    let guest = Guest::up(&image, &target.app)
        .map_err(|error| eprintln!("gputest: {}", chain(&error)))
        .ok()?;
    let rows = match prepare(&guest) {
        Ok(()) => checks(&guest),
        Err(error) => vec![Row {
            check: "prepare".into(),
            verdict: Verdict::Error,
            seconds: None,
            detail: chain(&error),
        }],
    };
    let boot = guest.boot;
    if let Err(error) = guest.end(target.keep) {
        eprintln!("gputest: stop: {}", chain(&error));
    }
    print(&rows);
    let boot = boot.map_or("guest was up".into(), |boot| format!("boot {boot:.1} s"));
    let checks: f64 = rows.iter().filter_map(|row| row.seconds).sum();
    println!(
        "image {placed:.1} s, {boot}, checks {checks:.1} s (target 90 s), guest up to stopped {:.1} s, all {:.1} s",
        up.elapsed().as_secs_f64(),
        began.elapsed().as_secs_f64()
    );
    Some(rows)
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
                Err(error) => vec![(check.to_string(), Verdict::Error, chain(&error))],
            };
            let seconds = start.elapsed().as_secs_f64();
            parts
                .into_iter()
                .enumerate()
                .map(move |(part, (check, verdict, detail))| Row {
                    check: format!("{}{check}", variant.prefix),
                    verdict,
                    seconds: (part == 0).then_some(seconds),
                    detail,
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

/// The outcome of a check or of each of its parts: its name, verdict and detail.
type Outcome = (String, Verdict, String);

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
    let single = |(verdict, detail)| vec![(check.to_owned(), verdict, detail)];
    match check {
        "scenes" => scenes(guest, variant),
        _ => one(guest, variant, check, fresh).map(single),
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
            let device = summary(&output);
            if renderer.contains("Venus") && device.ends_with(" 0 failed") {
                return Ok((Verdict::Pass, format!("{device}; {renderer}")));
            }
            let first = output
                .lines()
                .find(|line| line.starts_with("FAIL"))
                .unwrap_or("");
            let software = summary(&upload(&["software"])?);
            Ok((
                Verdict::Fail,
                format!("{device}; {renderer}; llvmpipe: {software}; {first}"),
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
        Err(error) => return Ok(vec![("scenes".into(), Verdict::Error, error)]),
    };
    let renderers = guest.shell(variant.env, "scenes", &[])?;
    let renderers: Vec<&str> = renderers.lines().collect();
    if !matches!(renderers[..], [device, software] if device.contains("zink") && software.contains("llvmpipe"))
    {
        return Ok(vec![(
            "scenes".into(),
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
        Err(error) => return Ok(vec![("scenes".into(), Verdict::Error, error)]),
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
                return (row, Verdict::Error, "not rendered on both".into());
            };
            let Some(difference) = scenes::compare(device, software) else {
                return (
                    row,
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
                return (row, Verdict::Pass, measured);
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
            (
                row,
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

/// Prints the table.
fn print(rows: &[Row]) {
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
        println!(
            "{:width$}  {verdict:7}  {seconds:>7}  {}",
            row.check, row.detail
        );
    }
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
