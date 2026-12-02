//! The hypervisor's connection to the guest's agent (`protocol`).

use std::io::{self, BufRead, BufReader, Read, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hypervisor_core::protocol::{Notification, Power, ToGuest, ToHost};

/// A connection to the guest's agent, with what was sent over it.
pub struct Agent<S> {
    stream: BufReader<S>,
    /// Whether the guest's clock was stepped over this connection.
    stepped: bool,
    /// The power last sent over this connection.
    power: Option<Power>,
}

impl<S: Read + Write> Agent<S> {
    pub fn new(stream: S) -> Agent<S> {
        Agent {
            stream: BufReader::new(stream),
            stepped: false,
            power: None,
        }
    }

    /// The connection.
    pub fn stream(&self) -> &S {
        self.stream.get_ref()
    }

    /// Sends one message and reads its answer.
    pub fn ask(&mut self, message: &ToGuest) -> io::Result<ToHost> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        self.stream.get_mut().write_all(&line)?;
        let mut line = String::new();
        self.stream.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    }

    /// Brings the agent up to date at `now` and returns the notifications posted in the guest
    /// since the last exchange.
    ///
    /// The guest's clock is stepped on a new connection and when the Mac `slept`. The Mac's
    /// `power` is sent on a new connection and when it changes. The guest's memory figures are
    /// asked for, and its answer is what shows the agent alive.
    ///
    /// # Errors
    ///
    /// A request that is not sent or not answered, or an answer to the memory request that
    /// holds no figures; the connection is then of no further use.
    pub fn exchange(
        &mut self,
        now: SystemTime,
        slept: bool,
        power: Power,
    ) -> io::Result<Vec<Notification>> {
        if slept || !self.stepped {
            let realtime_ns = now
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64;
            self.ask(&ToGuest::Clock { realtime_ns })?;
            self.stepped = true;
        }
        if self.power != Some(power) {
            if let ToHost::Error { message } = self.ask(&ToGuest::Power(power))? {
                eprintln!("power not set in the guest: {message}");
            }
            self.power = Some(power);
        }
        let ToHost::Memory(_) = self.ask(&ToGuest::Memory)? else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        match self.ask(&ToGuest::Notifications)? {
            ToHost::Notifications(notifications) => Ok(notifications),
            _ => Ok(Vec::new()),
        }
    }
}

/// Whether the wall clock ran ahead of the ticks between the exchange at `last` and `now`, as it
/// does while the Mac sleeps: more than five of `tick` passed.
pub fn slept(last: SystemTime, now: SystemTime, tick: Duration) -> bool {
    now.duration_since(last)
        .is_ok_and(|elapsed| elapsed > 5 * tick)
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;

    use hypervisor_core::memory::GuestMemory;
    use hypervisor_core::protocol::{Battery, BatteryStatus};

    use super::*;

    const TICK: Duration = Duration::from_secs(2);
    const MEMORY: ToHost = ToHost::Memory(GuestMemory {
        total: 4,
        free: 1,
        available: 2,
        balloon: 0,
    });

    fn power(capacity: u8) -> Power {
        Power {
            ac: false,
            battery: Some(Battery {
                capacity,
                status: BatteryStatus::Discharging,
            }),
        }
    }

    fn notification(summary: &str) -> Notification {
        Notification {
            app: "mail".into(),
            summary: summary.into(),
            body: String::new(),
        }
    }

    /// An agent whose guest answers each request with `answer`'s reply, or hangs up at `None`.
    /// The receiver has every request the guest read.
    fn guest(
        answer: impl Fn(&ToGuest) -> Option<ToHost> + Send + 'static,
    ) -> (Agent<UnixStream>, Receiver<ToGuest>) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (sender, requests) = mpsc::channel();
        thread::spawn(move || {
            let mut writer = theirs.try_clone().unwrap();
            for line in BufReader::new(theirs).lines() {
                let request: ToGuest = serde_json::from_str(&line.unwrap()).unwrap();
                let reply = answer(&request);
                sender.send(request).unwrap();
                let Some(reply) = reply else { return };
                let mut line = serde_json::to_vec(&reply).unwrap();
                line.push(b'\n');
                writer.write_all(&line).unwrap();
            }
        });
        (Agent::new(ours), requests)
    }

    /// A guest whose agent answers as the guest's does, with one notification per ask.
    fn healthy() -> (Agent<UnixStream>, Receiver<ToGuest>) {
        guest(|request| {
            Some(match request {
                ToGuest::Memory => MEMORY,
                ToGuest::Notifications => ToHost::Notifications(vec![notification("1 new")]),
                _ => ToHost::Done,
            })
        })
    }

    #[test]
    fn a_new_connection_steps_the_clock_and_sends_the_power() {
        let (mut agent, requests) = healthy();
        let now = UNIX_EPOCH + Duration::from_nanos(1_764_720_000_123_456_789);
        let notifications = agent.exchange(now, false, power(80)).unwrap();
        assert_eq!(notifications, [notification("1 new")]);
        assert_eq!(
            requests.try_iter().collect::<Vec<_>>(),
            [
                ToGuest::Clock {
                    realtime_ns: 1_764_720_000_123_456_789
                },
                ToGuest::Power(power(80)),
                ToGuest::Memory,
                ToGuest::Notifications,
            ]
        );
    }

    #[test]
    fn later_exchanges_send_what_changed() {
        let (mut agent, requests) = healthy();
        let now = SystemTime::now();
        agent.exchange(now, false, power(80)).unwrap();
        requests.try_iter().count();

        agent.exchange(now, false, power(80)).unwrap();
        assert_eq!(
            requests.try_iter().collect::<Vec<_>>(),
            [ToGuest::Memory, ToGuest::Notifications]
        );

        agent.exchange(now, false, power(79)).unwrap();
        assert_eq!(
            requests.try_iter().collect::<Vec<_>>(),
            [
                ToGuest::Power(power(79)),
                ToGuest::Memory,
                ToGuest::Notifications
            ]
        );

        agent.exchange(now, true, power(79)).unwrap();
        assert!(matches!(
            requests.try_iter().collect::<Vec<_>>()[..],
            [
                ToGuest::Clock { .. },
                ToGuest::Memory,
                ToGuest::Notifications
            ]
        ));
    }

    #[test]
    fn a_guest_that_refuses_the_power_or_has_no_notifications_still_answers() {
        let (mut agent, requests) = guest(|request| {
            Some(match request {
                ToGuest::Memory => MEMORY,
                ToGuest::Clock { .. } => ToHost::Done,
                _ => ToHost::Error {
                    message: "no `test_power`".into(),
                },
            })
        });
        let now = SystemTime::now();
        assert_eq!(agent.exchange(now, false, power(80)).unwrap(), []);
        // The power is not sent again until it changes.
        assert_eq!(agent.exchange(now, false, power(80)).unwrap(), []);
        assert_eq!(requests.try_iter().count(), 4 + 2);
    }

    #[test]
    fn an_agent_that_hangs_up_or_answers_without_figures_fails_the_exchange() {
        let (mut agent, _requests) = guest(|request| match request {
            ToGuest::Clock { .. } => Some(ToHost::Done),
            _ => None,
        });
        let now = SystemTime::now();
        assert!(agent.exchange(now, false, power(80)).is_err());

        let (mut agent, _requests) = guest(|request| {
            Some(match request {
                ToGuest::Memory => ToHost::Error {
                    message: "no `MemTotal` in `/proc/meminfo`".into(),
                },
                _ => ToHost::Done,
            })
        });
        let error = agent.exchange(now, false, power(80)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn an_answer_that_is_no_message_is_an_error() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs.write_all(b"login: \n").unwrap();
        let error = Agent::new(ours).ask(&ToGuest::Sync).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn the_mac_slept_when_the_wall_clock_outran_the_ticks() {
        let last = UNIX_EPOCH + Duration::from_secs(1_764_720_000);
        assert!(!slept(last, last + TICK, TICK));
        assert!(!slept(last, last + 5 * TICK, TICK));
        assert!(slept(
            last,
            last + 5 * TICK + Duration::from_millis(1),
            TICK
        ));
        assert!(slept(last, last + Duration::from_secs(8 * 3600), TICK));
        // A clock set back is no sleep.
        assert!(!slept(last, last - Duration::from_secs(3600), TICK));
    }
}
