//! The test guest on the Mac, run by a scratch app in [`MAC`] with an offscreen display, or one window.
//! The Mac is reached through `locket run laptop`, where `mac/mac.sh` acts, and the guest's root shell
//! over ssh from there.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use hypervisor_core::input::{BTN_LEFT, Keyboard, Pointer};
use hypervisor_core::protocol::InputEvent;
use serde::de::DeserializeOwned;

/// The Mac's directory of the test guest, as its shell reads it.
pub const MAC: &str = "~/Library/Caches/hypervisor-scratch";

/// Seconds that a test guest runs at most, also when the session that started it is gone.
const LIMIT: &str = "300";

/// Seconds between two keys that [`Guest::keys`] types.
const KEY: f64 = 0.137;

/// The line between the parts of [`Guest::window`]'s answer.
const SPLIT: &str = "--- gputest ---\n";

/// A window of seconds on the Mac's clock, as `mac/mac.sh window` prints it.
pub struct Measured {
    pub seconds: f64,
    /// The process that runs the test guest.
    pub pid: u32,
    /// The Mac's one-minute load average at the end.
    pub load: f64,
    /// Display 0's refreshes a second.
    pub hz: f64,
    /// `ps -A -o pid=,ppid=,etime=,time=,comm=` at the start and at the end.
    pub processes: [String; 2],
    /// `ioclasscount` at the start and at the end.
    pub classes: [String; 2],
    /// The footprint of the app and of each of its descendants, a line each.
    pub memory: String,
    /// The presenters' recording.
    pub record: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("`{command}` did not start")]
    Spawn {
        command: String,
        source: std::io::Error,
    },
    #[error("`{command}` failed ({status}): {output}")]
    Failed {
        command: String,
        status: std::process::ExitStatus,
        output: String,
    },
    #[error("the Mac answered `{0}`")]
    Answer(String),
    #[error("the guest's session did not come up within {0} s")]
    NoSession(u64),
    #[error("no snapshot of the display within 5 s")]
    NoSnapshot,
    #[error("the guest that is up runs {0}: `gputest stop` first")]
    OtherGuest(String),
    #[error("another run held the Mac's lock for scratch guests")]
    Locked,
    #[error("somebody uses the Mac: a window opens once it was idle for 15 min and is unlocked")]
    Used,
    #[error("{0} is not a store path")]
    NotStorePath(String),
}

/// Runs `program` with `args`, `input` on its standard input; its output, or what it said when it
/// failed.
pub fn run(program: &str, args: &[&str], input: &[u8]) -> Result<Output, Error> {
    feed(program, args, |stdin| stdin.write_all(input))
}

/// [`run`] with what `give` writes to the program's standard input.
fn feed(
    program: &str,
    args: &[&str],
    give: impl FnOnce(&mut ChildStdin) -> io::Result<()>,
) -> Result<Output, Error> {
    let command = format!("{program} {}", args.join(" "));
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| Error::Spawn {
            command: command.clone(),
            source,
        })?;
    // A child that exits without reading its input closes the pipe; its status says why.
    let _ = child.stdin.take().map(|mut stdin| give(&mut stdin));
    let output = child.wait_with_output().map_err(|source| Error::Spawn {
        command: command.clone(),
        source,
    })?;
    if output.status.success() {
        Ok(output)
    } else {
        let said = [&output.stdout[..], &output.stderr[..]].concat();
        Err(Error::Failed {
            command,
            status: output.status,
            output: String::from_utf8_lossy(&said).trim().to_owned(),
        })
    }
}

/// Runs `action` of `mac/mac.sh` on the Mac with `args`, none of which has a single quote; its standard
/// output.
fn mac(action: &str, args: &[&str]) -> Result<Vec<u8>, Error> {
    let args: String = args.iter().map(|arg| format!(" '{arg}'")).collect();
    let shell =
        format!(r#"mkdir -p {MAC} && cd {MAC} && sh -c "$(cat)" mac.sh {action}{args} </dev/null"#);
    let script = include_bytes!("../mac/mac.sh");
    match run("locket", &["run", "laptop", &shell], script) {
        Ok(output) => Ok(output.stdout),
        Err(Error::Failed { status, .. }) if status.code() == Some(75) => Err(Error::Locked),
        Err(Error::Failed { status, .. }) if status.code() == Some(69) => Err(Error::Used),
        Err(error) => Err(error),
    }
}

/// [`mac`]'s output as a line of text.
fn line(action: &str, args: &[&str]) -> Result<String, Error> {
    let output = mac(action, args)?;
    Ok(String::from_utf8_lossy(&output).trim().to_owned())
}

/// The answer of the guest's process to a request on its control socket.
fn ask<T: DeserializeOwned>(action: &str, args: &[&str]) -> Result<T, Error> {
    let answer = line(action, args)?;
    let read: Option<Result<T, String>> = serde_json::from_str(&answer).ok();
    read.and_then(Result::ok).ok_or(Error::Answer(answer))
}

/// Sends the commit `rev` of the repository at `tree` to the Mac, as the `source` that its programs are
/// built from.
pub fn send(tree: &Path, rev: &str) -> Result<(), Error> {
    let archive = run("git", &["-C", &tree.to_string_lossy(), "archive", rev], b"")?;
    let unpack = format!(
        "mkdir -p {MAC} && cd {MAC} && rm -rf source && mkdir source && tar xf - -C source"
    );
    run("locket", &["run", "laptop", &unpack], &archive.stdout).map(drop)
}

/// Builds the scratch app on the Mac from its `source`; its path there.
pub fn build_app() -> Result<String, Error> {
    line("app", &[])
}

/// Runs the flake output `package` of the Mac's `source` there, for at most `limit` seconds; its standard
/// output, and whether it exited with 0.
pub fn native(package: &str, limit: u64) -> Result<(String, bool), Error> {
    match line("native", &[package, &limit.to_string()]) {
        Ok(output) => Ok((output, true)),
        Err(Error::Failed { output, .. }) => Ok((output, false)),
        Err(error) => Err(error),
    }
}

/// Stops the test guest, if it is up, and removes it.
pub fn stop() -> Result<(), Error> {
    mac("stop", &[]).map(drop)
}

/// The test guest, up.
pub struct Guest {
    /// The ssh configuration that reaches it.
    config: PathBuf,
    /// Seconds from the start to the guest's session, when this session started it.
    pub boot: Option<f64>,
}

impl Guest {
    /// The test guest that runs the Mac's `image` with the Mac's `app` under `env` (`VAR=value` each):
    /// the one that is up, or a new one.
    pub fn up(image: &str, app: &str, env: &[String]) -> Result<Guest, Error> {
        let config = std::env::temp_dir().join("gputest-ssh");
        std::fs::write(&config, include_str!("../mac/ssh_config")).map_err(|source| {
            Error::Spawn {
                command: format!("write {}", config.display()),
                source,
            }
        })?;
        let began = Instant::now();
        let mut args = vec![LIMIT, image, app];
        args.extend(env.iter().map(String::as_str));
        let answer = line("start", &args)?;
        if let Some(other) = answer.strip_prefix("other ") {
            return Err(Error::OtherGuest(other.to_owned()));
        }
        let mut guest = Guest { config, boot: None };
        let limit = 60;
        while guest.shell(&[], "ready", &[]).is_err() {
            if began.elapsed() > Duration::from_secs(limit) {
                return Err(Error::NoSession(limit));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        guest.boot = (answer == "started").then(|| began.elapsed().as_secs_f64());
        Ok(guest)
    }

    /// Runs `command` in the guest's root shell, `input` on its standard input; its standard
    /// output.
    pub fn run(&self, command: &str, input: &[u8]) -> Result<String, Error> {
        Ok(String::from_utf8_lossy(&self.bytes(command, input)?).into_owned())
    }

    /// [`Guest::run`]'s standard output as it is.
    pub fn bytes(&self, command: &str, input: &[u8]) -> Result<Vec<u8>, Error> {
        let config = self.config.to_string_lossy();
        Ok(run("ssh", &["-F", &config, "gputest", command], input)?.stdout)
    }

    /// Writes `bytes` to `path` in the guest.
    pub fn put(&self, path: &str, bytes: &[u8]) -> Result<(), Error> {
        self.run(
            &format!("mkdir -p \"$(dirname {path})\" && cat > {path}"),
            bytes,
        )
        .map(drop)
    }

    /// Runs `guest/guest.sh` with `action` and `args`, `env` (`VAR=value` each) the environment
    /// of every program it starts.
    pub fn shell(&self, env: &[String], action: &str, args: &[&str]) -> Result<String, Error> {
        let command = format!(
            "GPUTEST_ENV='{}' sh -s -- {action} {}",
            env.join(" "),
            args.join(" ")
        );
        self.run(&command, include_bytes!("../guest/guest.sh"))
    }

    /// The next frame that the display shows, as a PNG file's bytes.
    pub fn snapshot(&self) -> Result<Vec<u8>, Error> {
        let png = mac("snapshot", &[])?;
        match png.is_empty() {
            true => Err(Error::NoSnapshot),
            false => Ok(png),
        }
    }

    /// What the Mac shows and spends over `seconds` of its clock.
    pub fn window(&self, seconds: f64) -> Result<Measured, Error> {
        let output = mac("window", &[&seconds.to_string()])?;
        let output = String::from_utf8_lossy(&output);
        let measured = output.split_once('\n').and_then(|(head, rest)| {
            let mut head = head.split_whitespace();
            let mut number = || head.next()?.parse::<f64>().ok();
            let (start, end) = (number()?, number()?);
            let mut parts = rest.splitn(6, SPLIT).map(str::to_owned);
            let mut part = || parts.next();
            let (ps, classes, ps_after, classes_after) = (part()?, part()?, part()?, part()?);
            Some(Measured {
                seconds: end - start,
                pid: number()? as u32,
                load: number()?,
                hz: number()?,
                processes: [ps, ps_after],
                classes: [classes, classes_after],
                memory: part()?,
                record: part()?,
            })
        });
        measured.ok_or_else(|| Error::Answer(output.lines().next().unwrap_or_default().to_owned()))
    }

    /// Turns the guest's wheel down a quarter of a detent at each refresh of a 120 Hz display, for
    /// `seconds`, with the pointer in the middle of display 0.
    pub fn wheel(&self, seconds: f64) -> Result<(), Error> {
        const RATE: f64 = 120.0;
        let mut pointer = Pointer::default();
        let turns = (0..(seconds * RATE) as usize).map(|_| pointer.wheel(0.0, -0.25));
        let place = Pointer::position(&[], 0, 0.5, 0.5).to_vec();
        self.input(1.0 / RATE, [place].into_iter().chain(turns))
    }

    /// Types the letter A each [`KEY`] seconds, for `seconds`.
    pub fn keys(&self, seconds: f64) -> Result<(), Error> {
        /// The Mac's code of the key.
        const A: u16 = 0;
        let mut keyboard = Keyboard::default();
        let mut key = |down| keyboard.key(A, down, 0).unwrap_or_default();
        let keys = (seconds / KEY) as usize;
        let ticks: Vec<_> = (0..keys).flat_map(|_| [key(true), key(false)]).collect();
        self.input(KEY / 2.0, ticks)
    }

    /// Clicks the left button with the pointer at `position` (`Pointer::position`'s events).
    pub fn click(&self, position: &[InputEvent]) -> Result<(), Error> {
        let button = |down| Pointer::button(BTN_LEFT, down).to_vec();
        self.input(0.1, [position.to_vec(), button(true), button(false)])
    }

    /// Gives the app `ticks` for the guest's devices, one each `period` seconds. They are timed here, as
    /// macOS wakes a script up to 150 ms late.
    fn input(
        &self,
        period: f64,
        ticks: impl IntoIterator<Item = Vec<InputEvent>>,
    ) -> Result<(), Error> {
        let shell = format!("exec /usr/bin/nc -U {MAC}/home/gputest/control.sock");
        feed("locket", &["run", "laptop", &shell], |app| {
            app.write_all(b"\"input\"\n")?;
            let mut due = Instant::now();
            for tick in ticks {
                thread::sleep(due.saturating_duration_since(Instant::now()));
                let events: Vec<u8> = tick.iter().flat_map(InputEvent::encode).collect();
                app.write_all(&events)?;
                due += Duration::from_secs_f64(period);
            }
            Ok(())
        })
        .map(drop)
    }

    /// Opens a display; its number.
    pub fn open(&self) -> Result<usize, Error> {
        ask("open", &[])
    }

    pub fn close(&self, index: usize) -> Result<(), Error> {
        ask("close", &[&index.to_string()])
    }

    /// The last layout of the guest's outputs that the app logged, `layout: display 0 at …`; none before
    /// the guest's session reported one.
    pub fn layout(&self) -> Result<Option<String>, Error> {
        let line = line("layout", &[])?;
        Ok((!line.is_empty()).then_some(line))
    }

    /// Stops the guest, unless it is to be kept for the next run.
    pub fn end(self, keep: bool) -> Result<(), Error> {
        if keep { Ok(()) } else { stop() }
    }
}
