//! The test guest on the Mac, driven from dev: a scratch hypervisor with an offscreen display in
//! [`MAC`], reached through `belmont ssh laptop`, and the guest's root shell through the
//! hypervisor's vsock connection.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The Mac's directory of the test guest: the scratch app, the pristine image `disk.raw`, the
/// guest's directory `g`, its home, file, log, pid and snapshot. Short, as a Unix socket's path
/// within it is at most 104 bytes.
pub const MAC: &str = "/tmp/gt";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("`{command}` did not start")]
    Spawn {
        command: String,
        source: std::io::Error,
    },
    #[error("`{command}` failed: {output}")]
    Failed { command: String, output: String },
    #[error("the guest's session did not come up within {0} s")]
    NoSession(u64),
    #[error("no snapshot of the display within 5 s")]
    NoSnapshot,
}

/// Runs `program` with `args`, `input` on its standard input; its output, or what it said when it
/// failed.
fn run(program: &str, args: &[&str], input: &[u8]) -> Result<Output, Error> {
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
            output: String::from_utf8_lossy(&said).trim().to_owned(),
        })
    }
}

/// Runs the shell script `script` on the Mac; its standard output.
pub fn mac(script: &str) -> Result<Vec<u8>, Error> {
    Ok(run(
        "belmont",
        &["ssh", "laptop", "--", "sh", "-s"],
        script.as_bytes(),
    )?
    .stdout)
}

/// The test guest, up.
pub struct Guest {
    /// The ssh configuration that reaches it.
    config: PathBuf,
    /// Whether this session started it, so stops it at its end.
    started: bool,
    /// Seconds from the start to the guest's session, when this session started it.
    pub boot: Option<f64>,
    /// `VAR=value` words for every program `guest/guest.sh` starts.
    env: String,
}

impl Guest {
    /// The test guest: the one up in [`MAC`], or a new one started from the image, offscreen,
    /// under the Mac's lock for scratch guests, which it holds while it runs. `env` is the
    /// environment, `VAR=value` each, of every program [`Guest::shell`] starts.
    pub fn up(env: &[String]) -> Result<Guest, Error> {
        let config = std::env::temp_dir().join("gputest-ssh");
        std::fs::write(
            &config,
            format!(
                "Host gputest\n  User root\n  ProxyCommand belmont ssh laptop -- env HOME={MAC}/home {MAC}/Hypervisor.app/Contents/MacOS/hypervisor connect {MAC}/g.toml\n  StrictHostKeyChecking no\n  UserKnownHostsFile /dev/null\n  LogLevel ERROR\n  PreferredAuthentications none,password\n  ConnectTimeout 20\n  ControlMaster auto\n  ControlPath /tmp/gputest-ssh-%C\n  ControlPersist 600\n"
            ),
        )
        .map_err(|source| Error::Spawn {
            command: format!("write {}", config.display()),
            source,
        })?;
        let began = Instant::now();
        let answer = mac(&start())?;
        let started = String::from_utf8_lossy(&answer).trim() == "started";
        let mut guest = Guest {
            config,
            started,
            boot: None,
            env: env.join(" "),
        };
        let limit = 120;
        while guest.shell("ready", &[]).is_err() {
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
        let config = self.config.to_string_lossy();
        let output = run("ssh", &["-F", &config, "gputest", command], input)?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Writes `bytes` to `path` in the guest.
    pub fn put(&self, path: &str, bytes: &[u8]) -> Result<(), Error> {
        self.run(
            &format!("mkdir -p \"$(dirname {path})\" && cat > {path}"),
            bytes,
        )
        .map(drop)
    }

    /// Runs `guest/guest.sh` with `action` and `args`.
    pub fn shell(&self, action: &str, args: &[&str]) -> Result<String, Error> {
        let command = format!(
            "GPUTEST_ENV='{}' sh -s -- {action} {}",
            self.env,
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

    /// Stops the guest if this session started it, or if `always`.
    pub fn end(self, always: bool) -> Result<(), Error> {
        if self.started || always {
            mac(&format!(
                "p=$(cat {MAC}/pid 2>/dev/null) || exit 0; kill -TERM $p 2>/dev/null; n=0; while kill -0 $p 2>/dev/null && [ $n -lt 500 ]; do sleep 0.1; n=$((n + 1)); done; rm -f {MAC}/pid"
            ))?;
        }
        Ok(())
    }
}

/// The Mac's script that starts the test guest unless it is up, and says `started` or `up`. It
/// refuses while another scratch guest runs (the lock, or the display agent's reused guest in
/// /tmp/hv/q) or with a quarter of the Mac's memory or less free.
fn start() -> String {
    format!(
        r#"set -e
cd {MAC}
if [ -s pid ] && kill -0 "$(cat pid)" 2>/dev/null; then echo up; exit 0; fi
if [ -s /tmp/hv/q/pid ] && kill -0 "$(cat /tmp/hv/q/pid)" 2>/dev/null; then echo "another scratch guest runs (/tmp/hv/q)" >&2; exit 1; fi
free=$(memory_pressure | sed -n 's/.*free percentage: \([0-9]*\)%.*/\1/p')
[ "${{free:-0}}" -gt 25 ] || {{ echo "only ${{free}}% of the Mac's memory is free" >&2; exit 1; }}
[ -e disk.raw ] && [ -x Hypervisor.app/Contents/MacOS/hypervisor ] || {{ echo "no image or app in {MAC}" >&2; exit 1; }}
rm -rf g home snap.png; mkdir -p g home
cp -c disk.raw g/disk.raw
printf 'name = "gputest"\ndirectory = "{MAC}/g"\nmemory = "8GiB"\ndisk_size = "16GiB"\ndisplays = 1\n' > g.toml
HOME={MAC}/home HYPERVISOR_TEST_SCREEN=offscreen HYPERVISOR_SNAPSHOT={MAC}/snap.png \
  nohup /usr/bin/lockf -k -t 0 /tmp/hypervisor-mac.lock sh -c 'echo $$ > {MAC}/pid; exec {MAC}/Hypervisor.app/Contents/MacOS/hypervisor run {MAC}/g.toml' > hv.log 2>&1 &
n=0; until [ -s pid ]; do sleep 0.1; n=$((n + 1)); [ $n -gt 50 ] && {{ cat hv.log >&2; exit 1; }}; done
echo started
"#
    )
}
