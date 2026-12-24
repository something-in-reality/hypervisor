//! The connection to the guest's agent (`hypervisor_core::protocol`).

use std::io::{self, BufRead, BufReader, Read, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hypervisor_core::log;
use hypervisor_core::protocol::{Power, ToGuest, ToHost};

/// The longest answer that is read, in bytes.
const ANSWER: u64 = 4096;

pub struct Agent<S> {
    stream: BufReader<S>,
    /// The power last sent.
    power: Option<Power>,
}

impl<S: Read + Write> Agent<S> {
    pub fn new(stream: S) -> Agent<S> {
        Agent {
            stream: BufReader::new(stream),
            power: None,
        }
    }

    /// Sends one message and reads its answer.
    pub fn ask(&mut self, message: &ToGuest) -> io::Result<ToHost> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        self.stream.get_mut().write_all(&line)?;
        let mut line = String::new();
        (&mut self.stream).take(ANSWER).read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    }

    /// Sets the guest's clock to `clock`, if given, and tells the guest the Mac's `power` when it
    /// changed. After an error the connection is of no further use.
    pub fn update(&mut self, clock: Option<SystemTime>, power: Power) -> io::Result<()> {
        if let Some(clock) = clock {
            let since = clock.duration_since(UNIX_EPOCH).unwrap_or_default();
            let realtime_ns = since.as_nanos() as u64;
            self.ask(&ToGuest::Clock { realtime_ns })?;
        }
        if self.power != Some(power) {
            if let ToHost::Error { message } = self.ask(&ToGuest::Power(power))? {
                log!("power not set in the guest: {message}");
            }
            self.power = Some(power);
        }
        Ok(())
    }
}

/// Whether the Mac slept between `last` and `now`, which are otherwise one `tick` apart.
pub fn slept(last: SystemTime, now: SystemTime, tick: Duration) -> bool {
    now.duration_since(last)
        .is_ok_and(|elapsed| elapsed > 5 * tick)
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;

    use super::*;

    const ON: Power = Power {
        ac: true,
        battery: None,
    };
    const OFF: Power = Power {
        ac: false,
        battery: None,
    };

    /// An agent whose guest answers each request with `answer`'s reply, or hangs up at `None`.
    /// The receiver has every request that the guest read.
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

    #[test]
    fn an_update_sends_the_clock_and_a_changed_power() {
        let (mut agent, requests) = guest(|_| Some(ToHost::Done));
        let now = UNIX_EPOCH + Duration::from_nanos(1_764_720_000_123_456_789);
        let mut sent = |clock, power| {
            agent.update(clock, power).unwrap();
            requests.try_iter().collect::<Vec<_>>()
        };
        assert_eq!(sent(None, ON), [ToGuest::Power(ON)]);
        assert_eq!(sent(None, ON), []);
        let clock = ToGuest::Clock {
            realtime_ns: 1_764_720_000_123_456_789,
        };
        assert_eq!(sent(Some(now), OFF), [clock, ToGuest::Power(OFF)]);
    }

    #[test]
    fn a_refused_power_is_not_sent_again() {
        let (mut agent, requests) = guest(|_| {
            Some(ToHost::Error {
                message: "no `test_power`".into(),
            })
        });
        agent.update(None, ON).unwrap();
        agent.update(None, ON).unwrap();
        assert_eq!(requests.try_iter().count(), 1);
    }

    #[test]
    fn a_guest_that_hangs_up_or_talks_otherwise_is_an_error() {
        let (mut agent, _requests) = guest(|_| None);
        assert!(agent.update(None, ON).is_err());
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs.write_all(b"login: \n").unwrap();
        let error = Agent::new(ours).ask(&ToGuest::Sync).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        thread::spawn(move || while theirs.write_all(&[b' '; 4096]).is_ok() {});
        assert!(Agent::new(ours).ask(&ToGuest::Sync).is_err());
    }

    #[test]
    fn the_mac_slept_when_the_clock_outran_the_ticks() {
        const TICK: Duration = Duration::from_secs(2);
        let last = UNIX_EPOCH + Duration::from_secs(1_764_720_000);
        assert!(!slept(last, last + 5 * TICK, TICK));
        assert!(slept(
            last,
            last + 5 * TICK + Duration::from_millis(1),
            TICK
        ));
        assert!(!slept(last, last - Duration::from_secs(3600), TICK));
    }
}
