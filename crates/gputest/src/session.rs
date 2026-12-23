//! The test guest on the Mac, run by a scratch app in [`MAC`] with an offscreen display, or one window.
//! The Mac is reached through `locket run laptop`, where `mac/mac.sh` acts, and the guest's root shell
//! over ssh from there.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use hypervisor_core::input::{BTN_LEFT, Pointer};
use hypervisor_core::protocol::InputEvent;
use serde::de::DeserializeOwned;

/// The Mac's directory of the test guest, as its shell reads it.
pub const MAC: &str = "~/Library/Caches/hypervisor-scratch";

/// Seconds that a test guest runs at most, also when the session that started it is gone.
const LIMIT: &str = "300";

/// The line between the parts of [`Guest::window`]'s answer.
const SPLIT: &str = "--- gputest ---\n";

/// A window of the presenters' recording: its seconds on the Mac's clock and its lines, the process that
/// runs the test guest, the Mac's one-minute load average at its end, and the Mac's processes
/// (`ps -A -o pid=,ppid=,etime=,time=,comm=`) at its start and end.
pub struct Measured {
    pub seconds: f64,
    pub record: String,
    pub pid: u32,
    pub load: f64,
    pub before: String,
    pub after: String,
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
    #[error("{0} is not a store path")]
    NotStorePath(String),
}

/// Runs `program` with `args`, `input` on its standard input; its output, or what it said when it
/// failed.
pub fn run(program: &str, args: &[&str], input: &[u8]) -> Result<Output, Error> {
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
    let _ = child.stdin.take().map(|mut stdin| stdin.write_all(input));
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

    /// What the presenters recorded (`HYPERVISOR_RECORD`, a line an event) over `seconds` of the Mac's
    /// clock, and what the Mac ran meanwhile.
    pub fn window(&self, seconds: f64) -> Result<Measured, Error> {
        let output = mac("window", &[&seconds.to_string()])?;
        let output = String::from_utf8_lossy(&output);
        let measured = output.split_once('\n').and_then(|(head, rest)| {
            let mut head = head.split_whitespace();
            let start: f64 = head.next()?.parse().ok()?;
            let end: f64 = head.next()?.parse().ok()?;
            let mut parts = rest.splitn(3, SPLIT).map(str::to_owned);
            Some(Measured {
                seconds: end - start,
                pid: head.next()?.parse().ok()?,
                load: head.next()?.parse().ok()?,
                before: parts.next()?,
                after: parts.next()?,
                record: parts.next()?,
            })
        });
        measured.ok_or_else(|| Error::Answer(output.lines().next().unwrap_or_default().to_owned()))
    }

    /// Turns the guest's wheel down a quarter of a detent at each refresh of a 120 Hz display, for
    /// `seconds`, with the pointer in the middle of display 0. Returns at once.
    pub fn wheel(&self, seconds: f64) -> Result<(), Error> {
        const RATE: f64 = 120.0;
        let mut ticks = vec![Pointer::position(&[], 0, 0.5, 0.5).to_vec()];
        // The compositor takes the device meanwhile.
        ticks.extend((0..(RATE / 2.0) as usize).map(|_| Vec::new()));
        let mut pointer = Pointer::default();
        ticks.extend((0..(seconds * RATE) as usize).map(|_| pointer.wheel(0.0, -0.25)));
        self.input(&ticks, RATE, "&")
    }

    /// Clicks the left button with the pointer at `position` (`Pointer::position`'s events).
    pub fn click(&self, position: &[InputEvent]) -> Result<(), Error> {
        let button = |down| Pointer::button(BTN_LEFT, down).to_vec();
        let mut ticks = vec![Vec::new(); 5];
        ticks.extend([position.to_vec(), Vec::new(), button(true), button(false)]);
        ticks.extend([Vec::new(), Vec::new()]);
        self.input(&ticks, 10.0, "")
    }

    /// Gives `ticks`, `rate` of them a second, to an input agent of the guest's, as the app does.
    fn input(&self, ticks: &[Vec<InputEvent>], rate: f64, end: &str) -> Result<(), Error> {
        let mut hex = String::new();
        for events in ticks {
            let bytes = events.iter().flat_map(InputEvent::encode);
            hex.extend(bytes.map(|byte| format!("{byte:02x}")));
            hex.push('\n');
        }
        self.put("/tmp/gputest/input", hex.as_bytes())?;
        self.put("/tmp/gputest/pace.py", include_bytes!("../guest/pace.py"))?;
        let agent = "$(systemctl cat hypervisor-input@ | sed -n 's/^ExecStart=//p')";
        self.run(
            &format!("(python3 /tmp/gputest/pace.py {rate} </tmp/gputest/input | {agent}) >/dev/null 2>&1 {end}"),
            &[],
        )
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
