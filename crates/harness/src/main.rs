//! `hypervisor-test`: runs acceptance checks against a scratch guest.
//!
//! A run clones the scratch image into `/tmp/hypervisor-test/<run>/guest`, starts the guest with
//! `checks/lib.sh`'s `start`, runs `checks/<ID>.sh` scripts against it, stops it and prints a table
//! of the results, also written to `<run>/results.json`.

use std::collections::hash_map::RandomState;
use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, File};
use std::hash::BuildHasher;
use std::io::{self, BufRead, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use clap::{Parser, Subcommand};
use serde::Serialize;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The variables every script gets.
type Env = [(&'static str, OsString)];

/// The least free memory, in percent, at which a scratch guest starts (SPEC rule 3).
const MINIMUM_FREE: u32 = 25;

/// The scratch guest's name: its host name, its home's SMB share and its mount point
/// `<run>/home/scratch`.
const NAME: &str = "scratch";

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Runs checks against a scratch guest: the named ones in order (a name is a file name such as
    /// `10-R1.1`, its requirement part `R1.1`, or a checkpoint `C1`), or every A check.
    Run(Run),
}

#[derive(clap::Args)]
struct Run {
    /// The `hypervisor` binary under test.
    #[arg(long, env = "HV")]
    hypervisor: PathBuf,
    /// The scratch disk image; default `.scratch/disk.raw`.
    #[arg(long)]
    image: Option<PathBuf>,
    /// The directory of check scripts; default `checks`.
    #[arg(long)]
    checks: Option<PathBuf>,
    /// Keeps the run directory.
    #[arg(long)]
    keep: bool,
    /// Skips the checks that need the owner.
    #[arg(long)]
    unattended: bool,
    /// The checks to run; default every A check.
    names: Vec<String>,
}

/// A check script and its header.
struct Check {
    path: PathBuf,
    /// The file name without `.sh`, such as `10-R1.1`.
    id: String,
    requirement: String,
    /// `A` (automatic) or `O` (the owner's).
    needs: String,
    threshold: String,
    checkpoint: String,
}

#[derive(Serialize)]
struct Outcome {
    check: String,
    requirement: String,
    checkpoint: String,
    result: &'static str,
    measured: String,
    threshold: String,
    log: String,
}

fn main() -> ExitCode {
    let Commands::Run(run) = Cli::parse().command;
    match execute(run) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("hypervisor-test: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Runs the checks; true when none failed.
fn execute(args: Run) -> Result<bool> {
    let repository = std::env::current_dir()?;
    let image = existing(
        args.image
            .unwrap_or_else(|| repository.join(".scratch/disk.raw")),
    )?;
    let checks_dir = existing(args.checks.unwrap_or_else(|| repository.join("checks")))?;
    let hypervisor = existing(args.hypervisor)?;
    let all = read_checks(&checks_dir)?;
    let checks = select(&all, &args.names)?;

    let free = free_memory()?;
    if free < MINIMUM_FREE {
        return Err(format!("free memory {free}% is below {MINIMUM_FREE}%").into());
    }

    let id = format!("{:06x}", RandomState::new().hash_one(0u8) & 0xff_ffff);
    let run = Path::new("/tmp/hypervisor-test").join(&id);
    fs::create_dir_all(run.parent().expect("a parent"))?;
    fs::create_dir(&run)?;
    // The path the mount table shows (`/private/tmp/…`).
    let run = fs::canonicalize(&run)?;
    // The HOME every hypervisor command runs with: scratch guests register and mount there.
    fs::create_dir(run.join("home"))?;
    let env = [
        ("HV", hypervisor.into_os_string()),
        ("CFG", run.join("scratch.toml").into()),
        ("DIR", run.join("guest").into()),
        ("RUN", run.clone().into()),
        ("HV_HOME", run.join("home").into()),
        ("NAME", NAME.into()),
        (
            "GUEST",
            format!("ssh -F {} scratch", run.join("ssh_config").display()).into(),
        ),
        ("IMAGE", image.into()),
        ("REPO", repository.into()),
    ];
    let library = checks_dir.join("lib.sh");
    let lifecycle = |script: &str| -> Result<bool> {
        Ok(Command::new("/bin/bash")
            .args(["-c", &format!(". \"$0\" && {script}")])
            .arg(&library)
            .envs(env.clone())
            .current_dir(&run)
            .stdin(Stdio::null())
            .process_group(0)
            .status()?
            .success())
    };

    // SIGINT, SIGTERM and SIGHUP end the run after the current check; the guest is stopped.
    let interrupted = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register(signal, Arc::clone(&interrupted))?;
    }

    eprintln!("run {}: starting the guest", run.display());
    let started = lifecycle("create && start")?;
    let outcomes = if started {
        run_checks(
            &checks,
            args.unattended,
            &env,
            &run,
            &interrupted,
            &lifecycle,
        )
    } else {
        Ok(Vec::new())
    };
    let stopped = lifecycle("stop")?;
    let outcomes = outcomes?;

    fs::write(
        run.join("results.json"),
        serde_json::to_string_pretty(&outcomes)?,
    )?;
    print_table(&outcomes);

    let passed = started
        && stopped
        && !interrupted.load(Ordering::Relaxed)
        && outcomes.iter().all(|o| o.result != "fail");
    if !started {
        eprintln!(
            "the guest did not start: {}",
            run.join("hypervisor.log").display()
        );
    }
    if !stopped {
        eprintln!(
            "the guest did not stop: {}",
            run.join("hypervisor.log").display()
        );
    }
    if args.keep || !passed {
        eprintln!("run directory: {}", run.display());
    } else {
        fs::remove_dir_all(&run)?;
    }
    Ok(passed)
}

/// Runs the checks in order until one is interrupted, starting the guest again before an A check
/// when it no longer runs.
fn run_checks(
    checks: &[&Check],
    unattended: bool,
    env: &Env,
    run: &Path,
    interrupted: &AtomicBool,
    lifecycle: &dyn Fn(&str) -> Result<bool>,
) -> Result<Vec<Outcome>> {
    let mut outcomes = Vec::new();
    for check in checks {
        if interrupted.load(Ordering::Relaxed) {
            break;
        }
        eprint!("{:<12} ", check.id);
        let outcome = if check.needs == "O" {
            owner(check, unattended, env, run)?
        } else if !lifecycle("running || start")? {
            outcome(check, "fail", "the guest did not start".into(), "-".into())
        } else {
            automatic(check, env, run)?
        };
        eprintln!("{} {}", outcome.result, outcome.measured);
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

/// Runs an A check with its output in `<run>/<id>.log`.
fn automatic(check: &Check, env: &Env, run: &Path) -> Result<Outcome> {
    let log = run.join(format!("{}.log", check.id));
    let file = File::create(&log)?;
    let status = Command::new("/bin/bash")
        .arg(&check.path)
        .envs(env.iter().cloned())
        .current_dir(run)
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file)
        .status()?;
    let text = fs::read_to_string(&log)?;
    let measured = text
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("measured: "))
        .unwrap_or("")
        .to_owned();
    let result = if status.success() { "pass" } else { "fail" };
    Ok(outcome(check, result, measured, log.display().to_string()))
}

/// Runs an O check: the script prints the owner's instructions, then the owner answers `y`, `n`
/// or a note. Unattended, it is left waiting.
fn owner(check: &Check, unattended: bool, env: &Env, run: &Path) -> Result<Outcome> {
    if unattended {
        return Ok(outcome(check, "waiting", String::new(), "-".into()));
    }
    eprintln!(
        "\n{} ({}): {}",
        check.id, check.requirement, check.threshold
    );
    Command::new("/bin/bash")
        .arg(&check.path)
        .envs(env.iter().cloned())
        .current_dir(run)
        .status()?;
    eprint!("{}: y, n or a note: ", check.id);
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    let (result, measured) = match answer.trim() {
        "y" => ("pass", String::new()),
        "n" => ("fail", String::new()),
        note => ("note", note.to_owned()),
    };
    Ok(outcome(check, result, measured, "-".into()))
}

fn outcome(check: &Check, result: &'static str, measured: String, log: String) -> Outcome {
    Outcome {
        check: check.id.clone(),
        requirement: check.requirement.clone(),
        checkpoint: check.checkpoint.clone(),
        result,
        measured,
        threshold: check.threshold.clone(),
        log,
    }
}

/// Reads every `*.sh` in `dir` but `lib.sh`, in file name order.
fn read_checks(dir: &Path) -> Result<Vec<Check>> {
    let mut paths = fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.retain(|p| p.extension().is_some_and(|e| e == "sh") && !p.ends_with("lib.sh"));
    paths.sort();
    paths.into_iter().map(read_check).collect()
}

/// Parses a script's header, the comment lines `# <key>: <value>` after the shebang.
fn read_check(path: PathBuf) -> Result<Check> {
    let text = fs::read_to_string(&path)?;
    let header = |key: &str| -> Result<String> {
        text.lines()
            .skip(1)
            .map_while(|line| line.strip_prefix("# "))
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(": "))
            .map(str::to_owned)
            .ok_or_else(|| format!("`{}` has no `{key}` header", path.display()).into())
    };
    Ok(Check {
        id: path
            .file_stem()
            .expect("a file name")
            .to_string_lossy()
            .into_owned(),
        requirement: header("requirement")?,
        needs: header("needs")?,
        threshold: header("threshold")?,
        checkpoint: header("checkpoint")?,
        path,
    })
}

/// The checks the names select, in the order given; with no names, every A check.
fn select<'a>(checks: &'a [Check], names: &[String]) -> Result<Vec<&'a Check>> {
    if names.is_empty() {
        return Ok(checks.iter().filter(|c| c.needs == "A").collect());
    }
    let mut selected: Vec<&Check> = Vec::new();
    for name in names {
        let matching: Vec<&Check> = checks
            .iter()
            .filter(|c| {
                c.id == *name
                    || c.id.split_once('-').is_some_and(|(_, r)| r == name)
                    || c.checkpoint == *name
            })
            .collect();
        if matching.is_empty() {
            return Err(format!("no check `{name}`").into());
        }
        for check in matching {
            if !selected.iter().any(|s| s.id == check.id) {
                selected.push(check);
            }
        }
    }
    Ok(selected)
}

/// The Mac's free memory in percent, from `memory_pressure`.
fn free_memory() -> Result<u32> {
    let output = Command::new("/usr/bin/memory_pressure")
        .output()
        .map_err(|e| format!("`/usr/bin/memory_pressure`: {e}"))?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            line.strip_prefix("System-wide memory free percentage: ")?
                .strip_suffix('%')?
                .parse()
                .ok()
        })
        .ok_or_else(|| "`memory_pressure` printed no free memory percentage".into())
}

fn existing(path: PathBuf) -> Result<PathBuf> {
    fs::canonicalize(&path).map_err(|e| format!("`{}`: {e}", path.display()).into())
}

fn print_table(outcomes: &[Outcome]) {
    let header = [
        "check",
        "requirement",
        "result",
        "measured",
        "threshold",
        "log",
    ];
    let rows: Vec<[&str; 6]> = outcomes
        .iter()
        .map(|o| {
            [
                &*o.check,
                &*o.requirement,
                o.result,
                &*o.measured,
                &*o.threshold,
                &*o.log,
            ]
        })
        .collect();
    let mut widths = header.map(str::len);
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len());
        }
    }
    for row in std::iter::once(&header).chain(&rows) {
        let line: Vec<String> = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        println!("{}", line.join("  ").trim_end());
    }
}
