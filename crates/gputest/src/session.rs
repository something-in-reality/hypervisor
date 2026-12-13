//! The test guest on the Mac, driven from dev: a scratch hypervisor with an offscreen display,
//! or one window, in [`MAC`], reached through `locket ssh laptop`, and the guest's root shell
//! through the hypervisor's vsock connection. The guest is a clone of an image
//! [`crate::image::place`] put on the Mac, run by a given scratch app.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ChildStdin, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use hypervisor_core::input::{BTN_LEFT, Pointer};
use hypervisor_core::protocol::InputEvent;

/// The Mac's directory of the test guest: the default scratch app, the images in `image/`, the
/// guest's home `home` (its directory [`GUEST_DIRECTORY`] within), log, pid, what runs it
/// (`what`: image and app) and snapshot, and each launchd job's file, output and exit status.
/// Short, as a Unix socket's path within it is at most 104 bytes.
pub const MAC: &str = "/tmp/gt";

/// The test guest's directory, below [`MAC`]: `gputest` of the hypervisor's directory of the
/// guest's home.
const GUEST_DIRECTORY: &str = "home/.hypervisor/gputest";

/// The line between the parts of [`Guest::window`]'s answer.
const SPLIT: &str = "--- gputest ---";

/// A window of the presenter's recording: its seconds on the Mac's clock and its lines, the test
/// guest's hypervisor, the Mac's one-minute load average at its end, and the Mac's processes
/// (`ps -A -o pid=,ppid=,etime=,time=,comm=`) at its start and end.
pub struct Measured {
    pub seconds: f64,
    pub record: String,
    pub pid: u32,
    pub load: f64,
    pub before: String,
    pub after: String,
}

/// Seconds a test guest lives at most from its start: the Mac stops it then, also when the
/// session that started it is gone.
pub const LIMIT: u64 = 300;

/// Seconds one attempt at the Mac's lock waits for another run to release it.
const LOCK_WAIT: &str = "120";

/// The label of the test guest's hypervisor among the launchd jobs of the Mac user's login session.
const GUEST: &str = "local.hypervisor.gputest";

/// The label of a native program's run among them.
const NATIVE: &str = "local.hypervisor.gputest.native";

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
    #[error("the Mac's shell answered `{0}`")]
    Answer(String),
    #[error("the guest's session did not come up within {0} s")]
    NoSession(u64),
    #[error("no snapshot of the display within 5 s")]
    NoSnapshot,
    #[error("the guest that is up runs {0}: `gputest stop` first")]
    OtherGuest(String),
    #[error("another run held the Mac's lock for {LOCK_WAIT} s")]
    Locked,
    #[error("the Mac measured no window: {0}")]
    NoWindow(String),
    #[error("{0} is not a store path")]
    NotStorePath(String),
    #[error("{0} gave no output path on build")]
    NotBuilt(String),
    #[error("{image} was not copied to the Mac ({status})")]
    Copy {
        image: String,
        status: std::process::ExitStatus,
    },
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

/// Runs `argv` on the locket's host `host` (`locket ssh`, which hands the words over as they
/// are), `input` on its standard input; its output, or what it said when it failed.
pub fn on(host: &str, argv: &[&str], input: &[u8]) -> Result<Output, Error> {
    run("locket", &[&["ssh", host, "--"], argv].concat(), input)
}

/// What a [`Shell`] runs: for each line `<length>` on its input it reads that many bytes of
/// script, runs them in `sh` with no input, and answers a line `<status> <length of output>
/// <length of error output>`, then the two outputs.
const SERVE: &str = r#"d=$(mktemp -d) || exit; while read -r n; do dd bs=1 count="$n" of="$d/s" 2>/dev/null; sh "$d/s" </dev/null >"$d/o" 2>"$d/e"; s=$?; printf '%d %d %d\n' "$s" "$(($(wc -c <"$d/o")))" "$(($(wc -c <"$d/e")))"; cat "$d/o" "$d/e"; done; rm -rf "$d""#;

/// A shell that runs scripts one after another over one connection, which ends with this
/// process.
struct Shell {
    command: String,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Shell {
    /// Starts `program` with `args`, which is to run `sh -c` [`SERVE`].
    fn open(program: &str, args: &[&str]) -> Result<Shell, Error> {
        let command = format!("{program} {}", args.join(" "));
        let spawn = |source| Error::Spawn {
            command: command.clone(),
            source,
        };
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(spawn)?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(spawn(std::io::ErrorKind::BrokenPipe.into()));
        };
        Ok(Shell {
            command,
            stdin,
            stdout: BufReader::new(stdout),
        })
    }

    /// Runs `script`; its standard output, or what it said when it failed.
    fn run(&mut self, script: &str) -> Result<Vec<u8>, Error> {
        let closed = |source| Error::Spawn {
            command: self.command.clone(),
            source,
        };
        write!(self.stdin, "{}\n{script}", script.len())
            .and_then(|()| self.stdin.flush())
            .map_err(closed)?;
        let mut answer = String::new();
        self.stdout.read_line(&mut answer).map_err(closed)?;
        let numbers: Vec<usize> = answer
            .split_whitespace()
            .filter_map(|number| number.parse().ok())
            .collect();
        let &[status, output, error] = &numbers[..] else {
            return Err(Error::Answer(answer.trim().to_owned()));
        };
        let mut said = vec![0; output + error];
        self.stdout.read_exact(&mut said).map_err(closed)?;
        if status == 0 {
            said.truncate(output);
            Ok(said)
        } else {
            Err(Error::Failed {
                command: "a script on the Mac".into(),
                status: ExitStatus::from_raw((status as i32) << 8),
                output: String::from_utf8_lossy(&said).trim().to_owned(),
            })
        }
    }
}

/// The Mac's shell, opened by the first script: `locket ssh` takes over a second to connect, so
/// one connection carries every script of a run.
static MAC_SHELL: Mutex<Option<Shell>> = Mutex::new(None);

/// Runs the shell script `script` on the Mac; its standard output.
pub fn mac(script: &str) -> Result<Vec<u8>, Error> {
    let mut shell = MAC_SHELL.lock().unwrap_or_else(PoisonError::into_inner);
    let open = match shell.take() {
        Some(open) => open,
        None => Shell::open("locket", &["ssh", "laptop", "--", "sh", "-c", SERVE])?,
    };
    let open = shell.insert(open);
    let answer = open.run(script);
    // A connection that broke is opened anew by the next script.
    if matches!(answer, Err(Error::Spawn { .. } | Error::Answer(_))) {
        *shell = None;
    }
    answer
}

/// The test guest, up.
pub struct Guest {
    /// The ssh configuration that reaches it.
    config: PathBuf,
    /// Seconds from the start to the guest's session, when this session started it.
    pub boot: Option<f64>,
}

impl Guest {
    /// The test guest: the one up in [`MAC`] if it runs `image` (a Mac path) with `app` (a
    /// Hypervisor.app on the Mac) under `env` (`VAR=value` each, the hypervisor's environment and
    /// so its render server's, `HYPERVISOR_TEST_SCREEN` among them for an offscreen display), or
    /// a new one started from a clone of `image`, under the Mac's lock for scratch guests, which
    /// it holds while it runs.
    pub fn up(image: &str, app: &str, env: &[String]) -> Result<Guest, Error> {
        let config = std::env::temp_dir().join("gputest-ssh");
        std::fs::write(
            &config,
            format!(
                "Host gputest\n  User root\n  ProxyCommand locket ssh laptop -- env HOME={MAC}/home {app}/Contents/MacOS/hypervisor connect gputest\n  StrictHostKeyChecking no\n  UserKnownHostsFile /dev/null\n  LogLevel ERROR\n  PreferredAuthentications none,password\n  ConnectTimeout 20\n  ServerAliveInterval 5\n  ServerAliveCountMax 3\n  ControlMaster auto\n  ControlPath /tmp/gputest-ssh-%C\n  ControlPersist 600\n"
            ),
        )
        .map_err(|source| Error::Spawn {
            command: format!("write {}", config.display()),
            source,
        })?;
        let began = Instant::now();
        let answer = match mac(&start(image, app, env)) {
            // lockf's EX_TEMPFAIL: another run held the lock for all of the wait.
            Err(Error::Failed { status, .. }) if status.code() == Some(75) => {
                return Err(Error::Locked);
            }
            answer => answer?,
        };
        let answer = String::from_utf8_lossy(&answer).trim().to_owned();
        if let Some(other) = answer.strip_prefix("other ") {
            return Err(Error::OtherGuest(other.to_owned()));
        }
        let started = answer == "started";
        let mut guest = Guest { config, boot: None };
        let limit = 120;
        while guest.shell(&[], "ready", &[]).is_err() {
            if began.elapsed() > Duration::from_secs(limit) {
                return Err(Error::NoSession(limit));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        guest.boot = started.then(|| began.elapsed().as_secs_f64());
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

    /// The next frame the display shows, as a PNG file's bytes.
    pub fn snapshot(&self) -> Result<Vec<u8>, Error> {
        let png = mac(&format!(
            "rm -f {MAC}/snap.png; n=0; until [ -e {MAC}/snap.png ]; do sleep 0.05; n=$((n + 1)); [ $n -gt 100 ] && exit 0; done; cat {MAC}/snap.png"
        ))?;
        if png.is_empty() {
            return Err(Error::NoSnapshot);
        }
        Ok(png)
    }

    /// What the presenter recorded (`HYPERVISOR_RECORD`, a line an event) over `seconds` of the
    /// Mac's clock, and what the Mac ran meanwhile.
    pub fn window(&self, seconds: f64) -> Result<Measured, Error> {
        let lines = mac(&format!(
            "f={MAC}/record; now() {{ perl -MTime::HiRes=time -e 'printf \"%.6f\", time'; }}; ps1() {{ ps -A -o pid=,ppid=,etime=,time=,comm=; }}; p0=$(ps1); a=$(wc -l < $f); t0=$(now); sleep {seconds}; b=$(wc -l < $f); t1=$(now); p1=$(ps1); echo \"$t0 $t1 $(cat {MAC}/pid) $(sysctl -n vm.loadavg | tr -d '{{}}')\"; printf '%s\\n' \"$p0\" '{SPLIT}' \"$p1\" '{SPLIT}'; sed -n \"$((a + 1)),${{b}}p\" $f"
        ))?;
        let lines = String::from_utf8_lossy(&lines).into_owned();
        let parts = lines.split_once('\n').and_then(|(head, rest)| {
            let mut head = head.split_whitespace();
            let t0: f64 = head.next()?.parse().ok()?;
            let t1: f64 = head.next()?.parse().ok()?;
            let pid = head.next()?.parse().ok()?;
            let load = head.next()?.parse().ok()?;
            let (before, rest) = rest.split_once(SPLIT)?;
            let (after, record) = rest.split_once(SPLIT)?;
            Some(Measured {
                seconds: t1 - t0,
                record: record.trim_start_matches('\n').to_owned(),
                pid,
                load,
                before: before.to_owned(),
                after: after.to_owned(),
            })
        });
        parts.ok_or_else(|| Error::NoWindow(lines.lines().next().unwrap_or_default().to_owned()))
    }

    /// Turns the guest's wheel down a quarter of a detent each refresh of a 120 Hz display for
    /// `seconds`, after placing the pointer at the middle of display 0 and half a second for the
    /// compositor to take the device: the Mac writes the events to the guest's input port
    /// (`hypervisor connect gputest 1025`), as the window's view does, paced on its own clock, and
    /// the stream ends by itself.
    pub fn wheel(&self, seconds: f64) -> Result<(), Error> {
        const RATE: f64 = 120.0;
        let mut ticks = vec![Pointer::position(&[], 0, 0.5, 0.5).to_vec()];
        ticks.extend((0..(RATE / 2.0) as usize).map(|_| Vec::new()));
        let mut pointer = Pointer::default();
        ticks.extend((0..(seconds * RATE) as usize).map(|_| pointer.wheel(0.0, -0.25)));
        mac(&format!("{} &", input(&ticks, RATE))).map(drop)
    }

    /// Clicks the left button with the pointer at `position` (`Pointer::position`'s events),
    /// half a second after the compositor takes the device, and returns once the stream ends.
    pub fn click(&self, position: &[InputEvent]) -> Result<(), Error> {
        let button = |down| Pointer::button(BTN_LEFT, down).to_vec();
        let mut ticks = vec![Vec::new(); 5];
        ticks.extend([position.to_vec(), Vec::new(), button(true), button(false)]);
        ticks.extend([Vec::new(), Vec::new()]);
        mac(&input(&ticks, 10.0)).map(drop)
    }

    /// Opens the lowest display that is off and returns its index: the control socket's
    /// `Display(Open)`, which `hypervisor display gputest` sends.
    pub fn open(&self) -> Result<usize, Error> {
        let answer = display(&serde_json::json!("open"))?;
        answer["opened"]
            .as_u64()
            .map(|index| index as usize)
            .ok_or_else(|| Error::Answer(answer.to_string()))
    }

    /// Closes display `index`: the control socket's `Display(Close)`.
    pub fn close(&self, index: usize) -> Result<(), Error> {
        let answer = display(&serde_json::json!({ "close": { "display": index } }))?;
        match answer.as_str() {
            Some("closed") => Ok(()),
            _ => Err(Error::Answer(answer.to_string())),
        }
    }

    /// The last layout of the guest's outputs the hypervisor logged, `layout: display 0 at …`;
    /// none before the guest's session reported one.
    pub fn layout(&self) -> Result<Option<String>, Error> {
        let line = mac(&format!("grep '^layout: ' {MAC}/hv.log | tail -1"))?;
        let line = String::from_utf8_lossy(&line).trim().to_owned();
        Ok((!line.is_empty()).then_some(line))
    }

    /// Stops the guest, unless it is to be kept for the next run.
    pub fn end(self, keep: bool) -> Result<(), Error> {
        if keep { Ok(()) } else { stop() }
    }
}

/// A native program of the tree at `rev` (`package`, a flake output of the Mac's), a commit on a
/// branch of dev's repository: built on the Mac at background priority, then run once under the
/// Mac's lock as a launchd job ([`job`]), killed after `limit` seconds; its standard output, and
/// whether it exited 0.
pub fn native(rev: &str, package: &str, limit: u64) -> Result<(String, bool), Error> {
    let built = mac(&format!(
        "set -e; git -C /Users/dyl/code/hypervisor fetch -q /Users/dyl/dev/code/hypervisor '+refs/heads/*:refs/remotes/dev/*'; /usr/sbin/taskpolicy -b nice -n 19 nix build --no-link --print-out-paths --max-jobs 1 --cores 4 'git+file:///Users/dyl/code/hypervisor?rev={rev}#{package}'"
    ))?;
    let built = String::from_utf8_lossy(&built);
    let built = built.lines().last().unwrap_or("").trim().to_owned();
    if !built.starts_with("/nix/store/") {
        return Err(Error::NotBuilt(format!("{package} at {rev}")));
    }
    let run = format!("/usr/bin/perl -e 'alarm shift; exec @ARGV' {limit} {built}/bin/{package}");
    let job = job(NATIVE, &run, &[], "native.out", "native.err");
    let output = mac(&format!(
        r#"set -e
mkdir -p {MAC}; cd {MAC}
{job}
n=0; until [ -s {NATIVE}.status ] || [ $n -ge $((({LOCK_WAIT} + {limit} + 10) * 5)) ]; do sleep 0.2; n=$((n + 1)); done
launchctl bootout gui/$(id -u)/{NATIVE} 2>/dev/null || true; rm -f {NATIVE}.plist
cat native.out; cat native.err >&2
exit "$(cat {NATIVE}.status 2>/dev/null || echo 1)"
"#
    ));
    match output {
        Ok(output) => Ok((String::from_utf8_lossy(&output).into_owned(), true)),
        // lockf's EX_TEMPFAIL: another run held the lock for all of the wait.
        Err(Error::Failed { status, .. }) if status.code() == Some(75) => Err(Error::Locked),
        Err(Error::Failed { output, .. }) => Ok((output, false)),
        Err(error) => Err(error),
    }
}

/// Sends the control socket's `Display` request with `display`, and returns its answer.
fn display(display: &serde_json::Value) -> Result<serde_json::Value, Error> {
    let request = serde_json::json!({ "display": display });
    let answer = mac(&format!(
        "printf '%s\\n' '{request}' | /usr/bin/nc -U {MAC}/{GUEST_DIRECTORY}/control.sock"
    ))?;
    let answer = String::from_utf8_lossy(&answer);
    serde_json::from_str(answer.trim()).map_err(|_| Error::Answer(answer.trim().to_owned()))
}

/// The Mac's script that writes `ticks` to the guest's input port (`hypervisor connect gputest
/// 1025`), as the window's view does, a tick's events every 1/`rate` s of its own clock; the
/// stream ends after the last.
fn input(ticks: &[Vec<InputEvent>], rate: f64) -> String {
    let hex: Vec<String> = ticks
        .iter()
        .map(|events| {
            events
                .iter()
                .flat_map(InputEvent::encode)
                .map(|byte| format!("{byte:02x}"))
                .collect()
        })
        .collect();
    format!(
        "cat > {MAC}/input.hex <<'HEX'\n{}\nHEX\napp=$(cut -d' ' -f2 {MAC}/what)\nperl -MTime::HiRes=time,sleep -e 'binmode STDOUT; $| = 1; my $t = time; while (<STDIN>) {{ chomp; print pack(\"H*\", $_); $t += 1 / $ARGV[0]; my $d = $t - time; sleep($d) if $d > 0 }}' {rate} < {MAC}/input.hex | env HOME={MAC}/home \"$app/Contents/MacOS/hypervisor\" connect gputest 1025 >/dev/null 2>&1",
        hex.join("\n")
    )
}

/// Stops the test guest that is up, by its pid, waiting up to 50 s for its stop, and removes its
/// job from launchd.
pub fn stop() -> Result<(), Error> {
    mac(&format!(
        "if p=$(cat {MAC}/pid 2>/dev/null); then kill -TERM $p 2>/dev/null; n=0; while kill -0 $p 2>/dev/null && [ $n -lt 500 ]; do sleep 0.1; n=$((n + 1)); done; rm -f {MAC}/pid; fi; launchctl bootout gui/$(id -u)/{GUEST} 2>/dev/null; rm -f {MAC}/{GUEST}.plist"
    ))
    .map(drop)
}

/// `text` as XML character data.
fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A shell fragment that starts the shell command `command` under the Mac's lock as the launchd
/// job `label`, with the variables `env` (`VAR=value` each) beside launchd's own, its standard
/// output in `out` and its standard error in `err` (files of [`MAC`], emptied first). When the
/// command has ended, or lockf's wait for the lock has run out (EX_TEMPFAIL, 75), the exit status
/// is in `<label>.status`, which is not there before.
///
/// launchd starts the program as it starts the installed hypervisor: a job of the owner's login
/// session with the installed agent's process type, so that its threads and its children's are
/// scheduled as the installed one's are, whatever limits the session that asks runs under. The
/// job is in no directory launchd reads; whoever starts it removes it (`launchctl bootout`).
fn job(label: &str, command: &str, env: &[String], out: &str, err: &str) -> String {
    let variables: String = env
        .iter()
        .filter_map(|var| var.split_once('='))
        .map(|(name, value)| format!("<key>{}</key><string>{}</string>", xml(name), xml(value)))
        .collect();
    let command = xml(command);
    let under_lock = xml(&format!(
        r#"/usr/bin/lockf -k -t {LOCK_WAIT} /tmp/hypervisor-mac.lock /bin/sh -c "$0"; echo $? > {MAC}/{label}.status"#
    ));
    format!(
        r#"cat > {MAC}/{label}.plist <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProcessType</key><string>Interactive</string>
<key>RunAtLoad</key><true/>
<key>ProgramArguments</key><array><string>/bin/sh</string><string>-c</string><string>{under_lock}</string><string>{command}</string></array>
<key>EnvironmentVariables</key><dict>{variables}</dict>
<key>StandardOutPath</key><string>{MAC}/{out}</string>
<key>StandardErrorPath</key><string>{MAC}/{err}</string>
</dict></plist>
PLIST
launchctl bootout gui/$(id -u)/{label} 2>/dev/null || true
rm -f {MAC}/{label}.status; : > {MAC}/{out}; : > {MAC}/{err}
launchctl bootstrap gui/$(id -u) {MAC}/{label}.plist"#
    )
}

/// The Mac's script that starts the test guest from `image` with `app` under `env` unless it is
/// up, and says `started`, `up`, or `other <image> <app> <env>` for a guest up from others. It refuses while another
/// scratch guest runs (the lock, or the display agent's reused guest in /tmp/hv/q) or with a
/// quarter of the Mac's memory or less free.
fn start(image: &str, app: &str, env: &[String]) -> String {
    let what = [&[image.to_owned(), app.to_owned()], env]
        .concat()
        .join(" ");
    let env = [
        &[
            format!("HOME={MAC}/home"),
            format!("HYPERVISOR_SNAPSHOT={MAC}/snap.png"),
            format!("HYPERVISOR_RECORD={MAC}/record"),
        ],
        env,
    ]
    .concat();
    let job = job(
        GUEST,
        &format!("echo $$ > {MAC}/pid; exec {app}/Contents/MacOS/hypervisor run gputest"),
        &env,
        "hv.log",
        "hv.log",
    );
    format!(
        r#"set -e
cd {MAC}
if [ -s pid ] && kill -0 "$(cat pid)" 2>/dev/null; then
  [ "$(cat what)" = "{what}" ] && echo up || echo "other $(cat what)"; exit 0
fi
if [ -s /tmp/hv/q/pid ] && kill -0 "$(cat /tmp/hv/q/pid)" 2>/dev/null; then echo "another scratch guest runs (/tmp/hv/q)" >&2; exit 1; fi
free=$(memory_pressure | sed -n 's/.*free percentage: \([0-9]*\)%.*/\1/p')
[ "${{free:-0}}" -gt 25 ] || {{ echo "only ${{free}}% of the Mac's memory is free" >&2; exit 1; }}
[ -e {image} ] || {{ echo "no image {image}" >&2; exit 1; }}
[ -x {app}/Contents/MacOS/hypervisor ] || {{ echo "no app {app}" >&2; exit 1; }}
rm -rf home snap.png record pid; mkdir -p {GUEST_DIRECTORY}
cp -c {image} {GUEST_DIRECTORY}/disk.raw
echo "{what}" > what
printf 'memory = "8GiB"\ndisk_size = "16GiB"\n' > {GUEST_DIRECTORY}/config.toml
# A scratch app's guest takes nothing of the login session its job runs in: an offscreen
# display, or a window that takes no focus.
{job}
# The pid file is written under the lock; the status is there instead when the wait for the lock
# ran out or the hypervisor did not start.
n=0; until [ -s pid ]; do
  [ ! -s {GUEST}.status ] || {{ cat hv.log >&2; exit "$(cat {GUEST}.status)"; }}
  [ $n -lt $((({LOCK_WAIT} + 10) * 10)) ] || {{ echo "launchd did not start {GUEST}" >&2; exit 1; }}
  sleep 0.1; n=$((n + 1))
done
# Display 0 opens as the guest starts, as `hypervisor display gputest` opens it.
n=0; until [ -S {GUEST_DIRECTORY}/control.sock ]; do
  [ $n -lt 100 ] || {{ echo "no control socket" >&2; exit 1; }}
  sleep 0.1; n=$((n + 1))
done
printf '{{"display":"open"}}\n' | /usr/bin/nc -U {GUEST_DIRECTORY}/control.sock | grep -q '{{"opened":0}}' || {{ echo "display 0 did not open" >&2; exit 1; }}
# The guest's limit, whatever becomes of the session: TERM at {LIMIT} s, KILL 50 s later, unless
# the pid file names another guest by then.
p=$(cat pid)
(trap '' HUP; sleep {LIMIT}; [ "$(cat {MAC}/pid 2>/dev/null)" = "$p" ] || exit 0
  echo "gputest: the guest's limit of {LIMIT} s" >> {MAC}/hv.log; kill -TERM $p; sleep 50
  [ "$(cat {MAC}/pid 2>/dev/null)" = "$p" ] && kill -KILL $p) < /dev/null > /dev/null 2>&1 &
echo started
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_runs_scripts_one_after_another() {
        let mut shell = Shell::open("sh", &["-c", SERVE]).unwrap();
        assert_eq!(shell.run("echo one").unwrap(), b"one\n");
        // A script's own input is empty, and a here-document is the script's text.
        assert_eq!(
            shell.run("cat; cat <<'END'\n$0 \"two\"\nEND\n").unwrap(),
            b"$0 \"two\"\n"
        );
        // Bytes that are no text come back as they are.
        assert_eq!(
            shell.run("printf '\\000\\377\\n\\n'").unwrap(),
            [0, 255, b'\n', b'\n']
        );
        match shell.run("echo out; echo err >&2; exit 75") {
            Err(Error::Failed { status, output, .. }) => {
                assert_eq!(status.code(), Some(75));
                assert_eq!(output, "out\nerr");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(shell.run("true").unwrap(), b"");
    }
}
