//! `hypervisor-agent`: the guest side of `hypervisor_core::protocol`; with `input`, the window's
//! keyboard and trackpad; with `session`, the guest side of `hypervisor_core::clipboard`; with
//! `notifications`, the guest's notification server.
//!
//! systemd starts one agent per vsock connection with the connection as standard input and
//! output. Each line read is a `ToGuest`, answered by one `ToHost` line; the agent exits at the
//! end of its input.

use std::io::{self, BufRead, Write};
use std::path::Path;

use clap::Parser;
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
    /// Replay the window's keyboard and trackpad events on uinput devices (vsock port 1025).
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

/// Answers the hypervisor's requests (vsock port 1024).
fn system() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let reply = match serde_json::from_str(&line?) {
            Ok(request) => handle(request).unwrap_or_else(|message| ToHost::Error { message }),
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
fn handle(request: ToGuest) -> Result<ToHost, String> {
    match request {
        ToGuest::Memory => {
            let text = std::fs::read_to_string("/proc/meminfo")
                .map_err(|error| format!("cannot read `/proc/meminfo`: {error}"))?;
            meminfo(&text).map(ToHost::Memory)
        }
        ToGuest::Clock { realtime_ns } => {
            let time = Timespec {
                tv_sec: (realtime_ns / 1_000_000_000) as _,
                tv_nsec: (realtime_ns % 1_000_000_000) as _,
            };
            clock_settime(ClockId::Realtime, time)
                .map_err(|error| format!("cannot set `CLOCK_REALTIME`: {error}"))?;
            Ok(ToHost::Done)
        }
        ToGuest::Notifications => notifications::collect(Path::new(NOTIFICATIONS))
            .map(ToHost::Notifications)
            .map_err(|error| format!("cannot collect `{NOTIFICATIONS}`: {error}")),
        ToGuest::Power(power) => {
            for (name, value) in test_power(&power) {
                let path = format!("/sys/module/test_power/parameters/{name}");
                std::fs::write(&path, value)
                    .map_err(|error| format!("cannot write `{path}`: {error}"))?;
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
fn meminfo(text: &str) -> Result<GuestMemory, String> {
    let field = |name: &str| -> Result<u64, String> {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|value| value.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
            .map(|kib| kib * 1024)
            .ok_or_else(|| format!("no `{name}` in `/proc/meminfo`"))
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
            meminfo(text),
            Ok(GuestMemory {
                total: 2014340 * 1024,
                free: 123456 * 1024,
                available: 1500000 * 1024,
                balloon: 8192 * 1024,
            })
        );
        assert_eq!(
            meminfo("MemTotal: 1 kB\n"),
            Err("no `MemFree` in `/proc/meminfo`".to_owned())
        );
    }
}
