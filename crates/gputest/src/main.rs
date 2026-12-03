//! `gputest`: checks of the GPU path (guest app, Mesa, Venus, virglrenderer, KosmicKrisp, Metal,
//! the device and the presenter) in a test guest on the Mac with an offscreen display, printed as
//! one table. It runs on dev and reaches the Mac with `belmont ssh laptop`.
//!
//! The Mac's directory [`session::MAC`] holds the scratch app built from this tree and the test
//! guest's image (`nix/gputest.nix`); see CLAUDE.md, "GPU tests".

use std::process::ExitCode;
use std::time::Instant;

use clap::Parser;
use hypervisor_core::chain;

mod pattern;
mod results;
mod session;

use session::Guest;

#[derive(Parser)]
#[command(about)]
struct Cli {
    #[command(subcommand)]
    gate: Gate,
}

#[derive(clap::Subcommand)]
enum Gate {
    /// Gate 1, for every driver, device or presenter change: GL uploads, dEQP-VK's copies between
    /// buffers and images, and Firefox's frames compared with the pattern they draw, windowed and
    /// full screen.
    Change {
        /// Only the checks whose names begin with one of these.
        #[arg(long)]
        only: Vec<String>,
        /// `VAR=value` for every program the checks start in the guest: a driver variant, such
        /// as `VK_DRIVER_FILES=/etc/mesa-stock/share/vulkan/icd.d/virtio_icd.aarch64.json`.
        #[arg(long)]
        env: Vec<String>,
        /// Leave the test guest up for the next run.
        #[arg(long)]
        keep: bool,
    },
    /// Stop the test guest.
    Stop,
}

/// A check's outcome.
enum Verdict {
    Pass,
    Fail,
    /// The check could not run.
    Error,
}

struct Row {
    check: String,
    verdict: Verdict,
    seconds: f64,
    detail: String,
}

/// The checks of gate 1, in the order they run: Firefox's windowed widths come before its full
/// screen, which is the state the last leaves.
const CHANGE: [&str; 5] = [
    "upload",
    "vk-copy",
    "firefox-windowed-1365",
    "firefox-windowed-1024",
    "firefox-fullscreen",
];

fn main() -> ExitCode {
    let cli = Cli::parse();
    let (only, env, keep) = match cli.gate {
        Gate::Stop => {
            return match Guest::up(&[]).and_then(|guest| guest.end(true)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("gputest: {}", chain(&error));
                    ExitCode::FAILURE
                }
            };
        }
        Gate::Change { only, env, keep } => (only, env, keep),
    };
    let began = Instant::now();
    let guest = match Guest::up(&env) {
        Ok(guest) => guest,
        Err(error) => {
            eprintln!("gputest: {}", chain(&error));
            return ExitCode::FAILURE;
        }
    };
    let selected: Vec<&str> = CHANGE
        .into_iter()
        .filter(|check| only.is_empty() || only.iter().any(|prefix| check.starts_with(prefix)))
        .collect();
    let rows = match prepare(&guest) {
        Ok(()) => selected
            .iter()
            .map(|check| {
                let start = Instant::now();
                let (verdict, detail) = match run(&guest, check) {
                    Ok(outcome) => outcome,
                    Err(error) => (Verdict::Error, chain(&error)),
                };
                Row {
                    check: check.to_string(),
                    verdict,
                    seconds: start.elapsed().as_secs_f64(),
                    detail,
                }
            })
            .collect(),
        Err(error) => vec![Row {
            check: "prepare".into(),
            verdict: Verdict::Error,
            seconds: 0.0,
            detail: chain(&error),
        }],
    };
    let boot = guest.boot;
    if let Err(error) = guest.end(!keep) {
        eprintln!("gputest: stop: {}", chain(&error));
    }
    print(&rows, boot, began.elapsed().as_secs_f64())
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
    guest.shell("clear", &[]).map(drop)
}

/// Runs `check`.
fn run(guest: &Guest, check: &str) -> Result<(Verdict, String), session::Error> {
    let shell = |action: &str, args: &[&str]| guest.shell(action, args);
    match check {
        "upload" => {
            let output = shell("upload", &[]).or_else(|error| match error {
                session::Error::Failed { output, .. } => Ok(output),
                error => Err(error),
            })?;
            let renderer = output
                .lines()
                .find_map(|line| line.strip_prefix("renderer: "))
                .unwrap_or("no renderer");
            let summary = output
                .lines()
                .rfind(|line| line.ends_with("failed"))
                .unwrap_or("no summary");
            let pass = renderer.contains("Venus") && summary.ends_with(" 0 failed");
            let first = output
                .lines()
                .find(|line| line.starts_with("FAIL"))
                .unwrap_or("");
            Ok((
                if pass { Verdict::Pass } else { Verdict::Fail },
                format!("{summary}; {renderer} {first}").trim().to_owned(),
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
            // The first Firefox check starts it, the others reuse it.
            if firefox == CHANGE[2] || !shell("title", &[])?.starts_with("pattern") {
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
            let directory = std::env::temp_dir().join("gputest-frames");
            let _ = std::fs::create_dir_all(&directory);
            let file = directory.join(format!("{firefox}.png"));
            // The frame is kept for looking at; a frame not written is only not kept.
            let _ = std::fs::write(&file, &png);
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

/// The page's canvas size from its title, `pattern <width>x<height> at <ratio>`, when it is
/// drawn one canvas pixel to a device pixel.
fn page(title: &str) -> Option<(u32, u32)> {
    let rest = title.trim().strip_prefix("pattern ")?;
    let (size, ratio) = rest.split_once(" at ")?;
    let ratio = ratio.split_whitespace().next()?;
    let (width, height) = size.split_once('x')?;
    (ratio == "1").then_some((width.parse().ok()?, height.parse().ok()?))
}

/// Prints the table and returns the run's status: failure when any check did not pass.
fn print(rows: &[Row], boot: Option<f64>, total: f64) -> ExitCode {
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
        println!(
            "{:width$}  {verdict:7}  {:7.1}  {}",
            row.check, row.seconds, row.detail
        );
    }
    let boot = boot.map_or("guest was up".into(), |boot| format!("boot {boot:.1} s"));
    println!("{boot}, total {total:.1} s");
    if rows.iter().all(|row| matches!(row.verdict, Verdict::Pass)) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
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
