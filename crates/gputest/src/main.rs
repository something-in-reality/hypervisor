//! `gputest`: checks of the GPU path (guest app, Mesa, Venus, virglrenderer, KosmicKrisp, Metal,
//! the device and the presenter) in a test guest on the Mac with an offscreen display, printed as
//! one table. It runs on Linux and reaches the Mac with `locket run`.
//!
//! The guest runs a clone of a `gputest-image` ([`image`]) under a scratch app on the Mac
//! ([`session`]); see CLAUDE.md, "GPU tests".

use std::process::ExitCode;
use std::time::Instant;

use clap::Parser;
use hypervisor_core::chain;
use hypervisor_core::log;

mod checks;
mod displays;
mod image;
mod pattern;
mod rate;
mod results;
mod scenes;
mod session;

use checks::{Variant, gate, prepare};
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
    /// workloads, whose pictures are compared with llvmpipe's; the time from a key to the screen,
    /// what an idle guest costs, and the disk; then niri's outputs as displays open and close, and
    /// the pointer placed over them.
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
    /// The guest image: a flake output (default: this tree's `#gputest-image`) or an image's store path.
    #[arg(long)]
    image: Option<String>,
    /// The scratch app on the Mac that runs the guest (default: built from `--rev`).
    #[arg(long)]
    app: Option<String>,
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
    /// The commit whose app and native programs run on the Mac (default: this tree's HEAD).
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
/// first row.
struct Row {
    check: String,
    verdict: Verdict,
    seconds: Option<f64>,
    detail: String,
}

impl Row {
    fn new(check: &str, verdict: Verdict, detail: String) -> Row {
        Row {
            check: check.to_owned(),
            verdict,
            seconds: None,
            detail,
        }
    }
}

/// The checks of gate 1 on the Mac without a guest, which run before the guest starts: the
/// guest holds the Mac's lock.
const NATIVE: [&str; 2] = ["gpu-check", "replay"];

/// The checks of gate 1 in the guest, in the order they run: Firefox's windowed widths come
/// before its full screen, which is the state the last leaves; the displays come last, as they
/// restart the guest's session.
const CHANGE: [&str; 16] = [
    "start",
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
    "keys",
    "idle",
    "disk",
    "displays",
];

/// The Firefox checks, which the acceptance runs.
const FIREFOX: [&str; 3] = [CHANGE[4], CHANGE[5], CHANGE[6]];

/// nixpkgs' Venus driver, whose WSI is without the image's patch.
const STOCK_WSI: &str =
    "VK_DRIVER_FILES=/etc/mesa-stock/share/vulkan/icd.d/virtio_icd.aarch64.json";

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Stop => match session::stop() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                log!("gputest: {}", chain(&error));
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
            let Some(rows) = session(&target, &chosen(&NATIVE), |guest| {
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
            let Some(rows) = session(&target, &[], |guest| {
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
/// `checks` on it, then stops it unless kept, and prints the table with the times; `None` when no
/// guest came up.
fn session(
    target: &Target,
    native: &[&str],
    checks: impl FnOnce(&Guest) -> Vec<Row>,
) -> Option<Vec<Row>> {
    let began = Instant::now();
    let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tree = tree.canonicalize().unwrap_or(tree);
    let installable = target
        .image
        .clone()
        .unwrap_or_else(|| format!("{}#gputest-image", tree.display()));
    let failed = |error: session::Error| log!("gputest: {}", chain(&error));
    let rev = target.rev.clone().map_or_else(|| head(&tree), Ok);
    let rev = rev.map_err(failed).ok()?;
    session::send(&tree, &rev).map_err(failed).ok()?;
    let app = target.app.clone().map_or_else(session::build_app, Ok);
    let app = app.map_err(failed).ok()?;
    let image = image::place(&installable).map_err(failed).ok()?;
    let placed = began.elapsed().as_secs_f64();
    let mut rows: Vec<Row> = native.iter().map(|check| natively(check, &rev)).collect();
    let up = Instant::now();
    // Offscreen in the default mode, unless the run asks for a window or a mode of its own.
    let screen = (!target.window
        && !target
            .host_env
            .iter()
            .any(|var| var.starts_with("HYPERVISOR_TEST_SCREEN=")))
    .then(|| "HYPERVISOR_TEST_SCREEN=offscreen".to_owned());
    let host_env: Vec<String> = screen.into_iter().chain(target.host_env.clone()).collect();
    let guest = Guest::up(&image, &app, &host_env).map_err(failed).ok()?;
    rows.extend(match prepare(&guest) {
        Ok(()) => checks(&guest),
        Err(error) => vec![Row::new("prepare", Verdict::Error, chain(&error))],
    });
    let boot = guest.boot;
    if let Err(error) = guest.end(target.keep) {
        log!("gputest: stop: {}", chain(&error));
    }
    print(&rows);
    let boot = boot.map_or("guest was up".into(), |boot| format!("boot {boot:.1} s"));
    let checks: f64 = rows.iter().filter_map(|row| row.seconds).sum();
    println!(
        "image and app {placed:.1} s, {boot}, checks {checks:.1} s (target 90 s), guest up to stopped {:.1} s, all {:.1} s",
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
    let (verdict, said) = match session::native(package, 120) {
        Err(error) => (Verdict::Error, chain(&error)),
        Ok((output, false)) => (Verdict::Fail, output),
        Ok((output, true)) if check == "replay" => match rate::replay(&output) {
            Some(replay) => (Verdict::Pass, replay.to_string()),
            None => (Verdict::Error, format!("not the replay's line: {output}")),
        },
        Ok((output, true)) => {
            let last = output.lines().last().unwrap_or("no output");
            (Verdict::Pass, last.to_owned())
        }
    };
    let said: Vec<&str> = said.lines().map(str::trim).collect();
    let detail = format!("{}; at {}", said.join("; "), &rev[..rev.len().min(9)]);
    Row {
        seconds: Some(start.elapsed().as_secs_f64()),
        ..Row::new(check, verdict, detail)
    }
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
    use super::host_env;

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
}
