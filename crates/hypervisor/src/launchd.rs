//! A guest's launchd agent: `local.hypervisor.guest.<name>` in the user's login session
//! (`gui/<uid>`, where windows, sound and permission prompts live), which runs
//! `hypervisor run <name>` and runs it again whenever it ends. `apply` writes its file in
//! `~/Library/LaunchAgents`, so launchd also loads it at each login, and loads it; `delete` unloads
//! it, which stops the guest, and removes the file.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Error, file};

/// The agent's label: `local.hypervisor.guest.<name>`.
pub fn label(name: &str) -> String {
    format!("local.hypervisor.guest.{name}")
}

/// What the agent runs: `program run <name>`, with `HYPERVISOR_HOME` when it was set, logging to
/// `log`.
pub struct Job<'a> {
    pub name: &'a str,
    pub program: &'a Path,
    pub log: &'a Path,
    /// `HYPERVISOR_HOME`, when the hypervisor's directory is not the default.
    pub root: Option<&'a Path>,
}

impl Job<'_> {
    /// The agent's property list.
    ///
    /// `KeepAlive` runs the guest again whenever its process ends: it powered off, restarted
    /// itself (`run` ends the process for a new machine) or failed, at most once each 10 s
    /// (launchd's throttle). `ExitTimeOut` is launchd's longest wait from SIGTERM to SIGKILL, and
    /// a stop ends within 50 s. Without `ProcessType = Interactive` launchd throttles the
    /// guest's CPU and I/O.
    pub fn plist(&self) -> String {
        let string = |text: &str| format!("<string>{}</string>", escape(text));
        let path = |path: &Path| string(&path.display().to_string());
        let environment = self.root.map_or(String::new(), |root| {
            format!(
                "\n  <key>EnvironmentVariables</key>\n  <dict><key>{}</key>{}</dict>",
                hypervisor_core::config::ROOT_VARIABLE,
                path(root)
            )
        });
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  {label}
  <key>ProgramArguments</key>
  <array>{program}<string>run</string>{name}</array>{environment}
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ExitTimeOut</key>
  <integer>60</integer>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>StandardOutPath</key>
  {log}
  <key>StandardErrorPath</key>
  {log}
</dict>
</plist>
"#,
            label = string(&label(self.name)),
            program = path(self.program),
            name = string(self.name),
            log = path(self.log),
        )
    }
}

/// `text` with XML's five special characters escaped.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The agent of guest `name` for the user whose home is `home`.
pub struct Agent {
    label: String,
    /// `~/Library/LaunchAgents/<label>.plist`
    pub path: PathBuf,
}

impl Agent {
    pub fn new(home: &Path, name: &str) -> Agent {
        let label = label(name);
        let path = home
            .join("Library/LaunchAgents")
            .join(format!("{label}.plist"));
        Agent { label, path }
    }

    /// `gui/<uid>`, the user's login session.
    fn domain() -> String {
        format!("gui/{}", rustix::process::getuid().as_raw())
    }

    /// Whether launchd has the agent loaded.
    pub fn loaded(&self) -> bool {
        Command::new("/bin/launchctl")
            .arg("print")
            .arg(format!("{}/{}", Self::domain(), self.label))
            .output()
            .is_ok_and(|output| output.status.success())
    }

    /// Writes the agent's file when it differs from `plist`; returns whether it did.
    pub fn write(&self, plist: &str) -> Result<bool, Error> {
        if std::fs::read_to_string(&self.path).is_ok_and(|written| written == plist) {
            return Ok(false);
        }
        if let Some(directory) = self.path.parent() {
            std::fs::create_dir_all(directory).map_err(file(directory))?;
        }
        crate::store::replace(&self.path, plist)?;
        Ok(true)
    }

    /// Loads the agent's file, which starts the guest.
    pub fn bootstrap(&self) -> Result<(), Error> {
        launchctl(&[
            "bootstrap",
            &Self::domain(),
            &self.path.display().to_string(),
        ])
    }

    /// Unloads the agent, which stops the guest (SIGTERM, then SIGKILL after `ExitTimeOut`).
    pub fn bootout(&self) -> Result<(), Error> {
        launchctl(&["bootout", &format!("{}/{}", Self::domain(), self.label)])
    }
}

/// Runs `launchctl <arguments>`; an error carries what it printed.
fn launchctl(arguments: &[&str]) -> Result<(), Error> {
    let command = format!("launchctl {}", arguments.join(" "));
    let output = Command::new("/bin/launchctl")
        .args(arguments)
        .output()
        .map_err(|source| Error::Spawn {
            command: command.clone(),
            source,
        })?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(Error::Launchctl {
        command,
        said: if said.is_empty() {
            output.status.to_string()
        } else {
            said
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_runs_the_guest_again_whenever_it_ends() {
        let job = Job {
            name: "vm",
            program: Path::new("/Users/dyl/Applications/Hypervisor.app/Contents/MacOS/hypervisor"),
            log: Path::new("/Users/dyl/.hypervisor/vm/hypervisor.log"),
            root: None,
        };
        let plist = job.plist();
        assert!(plist.contains("<key>Label</key>\n  <string>local.hypervisor.guest.vm</string>"));
        assert!(plist.contains(
            "<array><string>/Users/dyl/Applications/Hypervisor.app/Contents/MacOS/hypervisor</string>\
             <string>run</string><string>vm</string></array>"
        ));
        assert!(plist.contains("<key>KeepAlive</key>\n  <true/>"));
        assert!(plist.contains("<key>ExitTimeOut</key>\n  <integer>60</integer>"));
        assert!(!plist.contains("EnvironmentVariables"));
        let root = Job {
            root: Some(Path::new("/tmp/a&b")),
            ..job
        };
        assert!(
            root.plist()
                .contains("<dict><key>HYPERVISOR_HOME</key><string>/tmp/a&amp;b</string></dict>")
        );
    }

    #[test]
    fn the_agent_is_the_users() {
        let agent = Agent::new(Path::new("/Users/dyl"), "vm");
        assert_eq!(
            agent.path,
            Path::new("/Users/dyl/Library/LaunchAgents/local.hypervisor.guest.vm.plist")
        );
    }

    #[test]
    fn a_written_agent_is_not_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let agent = Agent::new(dir.path(), "vm");
        assert!(agent.write("one").unwrap());
        assert!(!agent.write("one").unwrap());
        assert!(agent.write("two").unwrap());
        assert_eq!(std::fs::read_to_string(&agent.path).unwrap(), "two");
    }
}
