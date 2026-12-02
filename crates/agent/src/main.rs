//! `hypervisor-agent`: the guest side of `hypervisor_core::protocol`; with `input`, the window's
//! keyboard and pointer; with `session`, the guest side of `hypervisor_core::clipboard`; with
//! `notifications`, the guest's notification server.
//!
//! systemd starts one agent per vsock connection with the connection as standard input and
//! output. Each line read is a `ToGuest`, answered by one `ToHost` line; the agent exits at the
//! end of its input.

use std::io::{self, BufRead, Write};
use std::path::Path;

use clap::Parser;
use hypervisor_core::chain;
use hypervisor_core::memory::GuestMemory;
use hypervisor_core::protocol::{BatteryStatus, NOTIFICATIONS, Power, ToGuest, ToHost};
use rustix::time::{ClockId, Timespec, clock_settime};

mod input;
mod notifications;
mod session;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Replay the window's keyboard and pointer events on uinput devices (vsock port 1025).
    Input,
    /// Carry the clipboard of the user's Wayland session (vsock port 1026).
    Session,
    /// Own `org.freedesktop.Notifications` on the user's session bus and leave each notification
    /// for the hypervisor.
    Notifications,
}

fn main() -> io::Result<()> {
    match Cli::parse().command {
        Some(Command::Input) => input::run(),
        Some(Command::Session) => session::run(),
        Some(Command::Notifications) => notifications::serve().map_err(io::Error::other),
        None => system(),
    }
}

/// Why a request was not carried out; the hypervisor receives it as text (`ToHost::Error`).
#[derive(Debug, thiserror::Error)]
enum Error {
    /// The file or directory at `path` was not read or written.
    #[error("`{path}`")]
    File {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error("`CLOCK_REALTIME` was not set")]
    Clock(#[source] rustix::io::Errno),
    #[error("no `{0}` in `/proc/meminfo`")]
    Meminfo(&'static str),
}

/// Wraps an I/O error with the path it concerns.
fn file(path: &str) -> impl FnOnce(io::Error) -> Error + '_ {
    move |source| Error::File {
        path: path.to_owned(),
        source,
    }
}

/// Answers the hypervisor's requests (vsock port 1024).
fn system() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let reply = match serde_json::from_str(&line?) {
            Ok(request) => handle(request).unwrap_or_else(|error| ToHost::Error {
                message: chain(&error),
            }),
            Err(error) => ToHost::Error {
                message: format!("invalid request: {error}"),
            },
        };
        serde_json::to_writer(&mut stdout, &reply)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
    }
    Ok(())
}

/// Carries out one request.
fn handle(request: ToGuest) -> Result<ToHost, Error> {
    match request {
        ToGuest::Memory => {
            let path = "/proc/meminfo";
            let text = std::fs::read_to_string(path).map_err(file(path))?;
            meminfo(&text).map(ToHost::Memory)
        }
        ToGuest::Clock { realtime_ns } => {
            let time = Timespec {
                tv_sec: (realtime_ns / 1_000_000_000) as _,
                tv_nsec: (realtime_ns % 1_000_000_000) as _,
            };
            clock_settime(ClockId::Realtime, time).map_err(Error::Clock)?;
            Ok(ToHost::Done)
        }
        ToGuest::Notifications => notifications::collect(Path::new(NOTIFICATIONS))
            .map(ToHost::Notifications)
            .map_err(file(NOTIFICATIONS)),
        ToGuest::Power(power) => {
            for (name, value) in test_power(&power) {
                let path = format!("/sys/module/test_power/parameters/{name}");
                std::fs::write(&path, value).map_err(file(&path))?;
            }
            Ok(ToHost::Done)
        }
        ToGuest::Sync => {
            rustix::fs::sync();
            Ok(ToHost::Done)
        }
    }
}

/// The `test_power` module's parameters for `power`.
fn test_power(power: &Power) -> Vec<(&'static str, String)> {
    let mut parameters = vec![("ac_online", if power.ac { "on" } else { "off" }.into())];
    match power.battery {
        Some(battery) => parameters.extend([
            ("battery_present", "true".into()),
            ("battery_capacity", battery.capacity.to_string()),
            (
                "battery_status",
                match battery.status {
                    BatteryStatus::Charging => "charging",
                    BatteryStatus::Discharging => "discharging",
                    BatteryStatus::NotCharging => "not-charging",
                    BatteryStatus::Full => "full",
                }
                .into(),
            ),
        ]),
        None => parameters.push(("battery_present", "false".into())),
    }
    parameters
}

/// `MemTotal`, `MemFree`, `MemAvailable` and `Balloon` of `/proc/meminfo`'s text, in bytes. A
/// kernel without the `Balloon` line reports none.
fn meminfo(text: &str) -> Result<GuestMemory, Error> {
    let field = |name: &'static str| -> Result<u64, Error> {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|value| value.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
            .map(|kib| kib * 1024)
            .ok_or(Error::Meminfo(name))
    };
    Ok(GuestMemory {
        total: field("MemTotal")?,
        free: field("MemFree")?,
        available: field("MemAvailable")?,
        balloon: field("Balloon").unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use hypervisor_core::protocol::Battery;

    use super::*;

    #[test]
    fn test_power_parameters() {
        let power = Power {
            ac: true,
            battery: Some(Battery {
                capacity: 87,
                status: BatteryStatus::NotCharging,
            }),
        };
        assert_eq!(
            test_power(&power),
            [
                ("ac_online", "on".to_owned()),
                ("battery_present", "true".to_owned()),
                ("battery_capacity", "87".to_owned()),
                ("battery_status", "not-charging".to_owned()),
            ]
        );
        let desktop = Power {
            ac: true,
            battery: None,
        };
        assert_eq!(
            test_power(&desktop),
            [
                ("ac_online", "on".to_owned()),
                ("battery_present", "false".to_owned())
            ]
        );
    }

    #[test]
    fn parses_meminfo() {
        let text = "MemTotal:        2014340 kB\n\
                    MemFree:          123456 kB\n\
                    MemAvailable:    1500000 kB\n\
                    Buffers:            4096 kB\n\
                    Balloon:            8192 kB\n";
        assert_eq!(
            meminfo(text).unwrap(),
            GuestMemory {
                total: 2014340 * 1024,
                free: 123456 * 1024,
                available: 1500000 * 1024,
                balloon: 8192 * 1024,
            }
        );
        // A kernel without the balloon's line reports none held.
        let without = text.replace("Balloon:            8192 kB\n", "");
        assert_eq!(meminfo(&without).unwrap().balloon, 0);
        for (text, missing) in [
            ("MemTotal: 1 kB\n", "MemFree"),
            (
                "MemTotal: 1 kB\nMemFree: 1 kB\nMemAvailable: lots kB\n",
                "MemAvailable",
            ),
            (
                "MemTotal: 1\nMemFree: 1 kB\nMemAvailable: 1 kB\n",
                "MemTotal",
            ),
        ] {
            assert_eq!(
                meminfo(text).unwrap_err().to_string(),
                format!("no `{missing}` in `/proc/meminfo`")
            );
        }
    }

    #[test]
    fn a_failed_request_is_answered_with_its_cause() {
        let missing = io::Error::from(io::ErrorKind::NotFound);
        let error = file("/sys/module/test_power/parameters/ac_online")(missing);
        assert_eq!(
            chain(&error),
            "`/sys/module/test_power/parameters/ac_online`: entity not found"
        );
    }
}
