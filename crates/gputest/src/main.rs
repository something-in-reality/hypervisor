//! `gputest`: tests of Hypervisor from the guest's programs to the Mac's screen, in a test guest on the Mac,
//! printed as a table. It runs on Linux and reaches the Mac with `locket run`; see CLAUDE.md, "Tests in a
//! guest".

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
    /// The test after a change, a minute: the guest is up with OpenGL on the Mac's GPU, a picture arrives
    /// exactly, and a page scrolls as it does on `main`.
    Change(Target),
    /// The test before a merge, some minutes: that, the drivers' conformance and their native checks,
    /// Firefox in a window, typing, an idle guest, and displays that come and go.
    Merge(Target),
    /// glmark2, vkmark and MotionMark at the length that their published scores have, and the disk: 15 minutes.
    Benchmark(Target),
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
    /// Run only this check, or these.
    #[arg(long)]
    only: Vec<String>,
    /// Leave the test guest up for the next run.
    #[arg(long)]
    keep: bool,
    /// Open display 0 in a window of the scratch app, on the screen macOS places it, instead of
    /// offscreen: the rates are then the screen's pacing, the window server's composition in it.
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

/// A row of the table: a check, or one of its windows, with the check's seconds on its first row.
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

/// The checks of each command, in the order they run. Firefox's window comes before its full screen, and the
/// clipboard, whose attack ends the session's agent, and the displays, which restart the session, last.
const CHANGE: [&str; 3] = ["start", "firefox-fullscreen", "scroll"];
const MERGE: [&str; 11] = [
    "gpu-check",
    "start",
    "gl",
    "vk-copy",
    "firefox-windowed",
    "firefox-fullscreen",
    "scroll",
    "keys",
    "idle",
    "clipboard",
    "displays",
];
const BENCHMARK: [&str; 4] = ["glmark2", "vkmark", "motionmark", "disk"];

fn main() -> ExitCode {
    let passed = match Cli::parse().command {
        Command::Stop => session::stop()
            .inspect_err(|error| log!("gputest: {}", chain(error)))
            .is_ok(),
        Command::Change(target) => session(&target, &CHANGE),
        Command::Merge(target) => session(&target, &MERGE),
        Command::Benchmark(target) => session(&target, &BENCHMARK),
    };
    match passed {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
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

/// Runs `checks` for `target`, prints their table, and returns whether all passed. The guest is stopped
/// unless it is to be kept.
fn session(target: &Target, checks: &[&str]) -> bool {
    let began = Instant::now();
    let checks = checks.iter().copied();
    let chosen =
        |check: &&str| target.only.is_empty() || target.only.iter().any(|only| only == check);
    let rows = rows(target, &checks.filter(chosen).collect::<Vec<_>>()).unwrap_or_else(|error| {
        log!("gputest: {}", chain(&error));
        Vec::new()
    });
    print(&rows);
    println!("{:.1} s in all", began.elapsed().as_secs_f64());
    !rows.is_empty() && rows.iter().all(|row| row.verdict == Verdict::Pass)
}

fn rows(target: &Target, checks: &[&str]) -> Result<Vec<Row>, session::Error> {
    let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tree = tree.canonicalize().unwrap_or(tree);
    let of_tree = || format!("{}#gputest-image", tree.display());
    let rev = target.rev.clone().map_or_else(|| head(&tree), Ok)?;
    session::send(&tree, &rev)?;
    let app = target.app.clone().map_or_else(session::build_app, Ok)?;
    let image = image::place(&target.image.clone().unwrap_or_else(of_tree))?;
    let (native, checks): (Vec<_>, Vec<_>) =
        checks.iter().partition(|check| **check == "gpu-check");
    let mut rows: Vec<Row> = native.into_iter().map(natively).collect();
    let mut env = target.host_env.clone();
    if !target.window {
        env.push("HYPERVISOR_TEST_SCREEN=offscreen".into());
    }
    let guest = Guest::up(&image, &app, &env)?;
    rows.extend(checks::run(&guest, &checks));
    if !target.keep {
        session::stop()?;
    }
    Ok(rows)
}

/// The commit `tree` has checked out.
fn head(tree: &std::path::Path) -> Result<String, session::Error> {
    let tree = tree.to_string_lossy();
    let output = session::run("git", &["-C", &tree, "rev-parse", "HEAD"], b"")?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Runs the flake output `check` on the Mac without a guest, which passes when it exits with 0.
fn natively(check: &str) -> Row {
    let start = Instant::now();
    let (verdict, detail) = match session::native(check, 120) {
        Err(error) => (Verdict::Error, chain(&error)),
        Ok((output, false)) => (Verdict::Fail, output),
        Ok((output, true)) => (
            Verdict::Pass,
            output.lines().last().unwrap_or_default().to_owned(),
        ),
    };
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
