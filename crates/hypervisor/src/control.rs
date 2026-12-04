//! The control socket, `<directory>/control.sock`: how `plan`, `list`, `display`, `console`,
//! `connect` and other guests' hypervisors reach a running one. A request is one JSON line.

use std::fs;
use std::io::{self, BufRead, BufReader, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use hypervisor_core::memory::Peer;
use hypervisor_core::plan::Running;
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};
use serde::{Deserialize, Serialize};

use crate::forward::{Listen, Listener};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Answered with the `Running` value as one JSON line.
    State,
    /// The connection becomes the serial console's byte stream.
    Console,
    /// Answered with a connection to this vsock port in the guest, as a descriptor
    /// (`send_descriptor`); closed without one when the guest does not answer.
    Connect { port: u32 },
    /// Answered with a `Displayed` as one JSON line.
    Display(Display),
}

/// What `Request::Display` asks of the guest's displays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Display {
    /// Opens the lowest display that is off in a new window, which is made key and its app
    /// active.
    Open,
    /// Closes a display, as its window's close button does.
    Close { display: usize },
    /// The open displays.
    List,
}

/// The answer to `Request::Display`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Displayed {
    /// `Open` opened this display.
    Opened(usize),
    /// `Close` closed its display.
    Closed,
    /// `List`: the open displays, in order.
    Open(Vec<OpenDisplay>),
    /// Why the request was refused.
    Refused(String),
}

/// An open display: its index, its mode, and the Mac screen its window is on (`offscreen` for
/// one without a window).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenDisplay {
    pub display: usize,
    pub pixels: (u32, u32),
    pub refresh: u32,
    pub screen: String,
}

/// A listening control socket and its link in the running directory. Dropping it removes both.
pub struct Control {
    _listener: Listener,
    link: PathBuf,
}

/// The longest request line read.
const LIMIT: usize = 4096;
/// How long `state` waits on a peer.
const TIMEOUT: Duration = Duration::from_secs(1);

/// Listens at `socket`, replacing a socket file left there, links `<running>/<name>` to it, and
/// calls `handle` on a thread of its own with each connection's request and stream.
pub fn serve(
    socket: &Path,
    running: &Path,
    name: &str,
    handle: impl Fn(Request, UnixStream) + Send + Sync + 'static,
) -> io::Result<Control> {
    let handle = Arc::new(handle);
    let listener = Listener::new(Listen::Unix(socket.to_owned()), move |connection| {
        let handle = Arc::clone(&handle);
        thread::spawn(move || {
            let stream = UnixStream::from(connection);
            if let Some(request) = read_request(&stream) {
                handle(request, stream);
            }
        });
    })?;
    fs::create_dir_all(running)?;
    let link = running.join(name);
    match fs::remove_file(&link) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    std::os::unix::fs::symlink(socket, &link)?;
    Ok(Control {
        _listener: listener,
        link,
    })
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.link);
    }
}

/// Reads one request line byte by byte, so the bytes after it stay in the stream.
fn read_request(mut stream: &UnixStream) -> Option<Request> {
    let mut line = Vec::new();
    let mut byte = [0];
    while line.len() < LIMIT {
        stream.read_exact(&mut byte).ok()?;
        match byte[0] {
            b'\n' => return serde_json::from_slice(&line).ok(),
            byte => line.push(byte),
        }
    }
    None
}

/// Sends `request` to the hypervisor listening at `socket`.
pub fn request(socket: &Path, request: Request) -> io::Result<UnixStream> {
    let mut stream = UnixStream::connect(socket)?;
    let mut line = serde_json::to_vec(&request)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    Ok(stream)
}

/// Sends `descriptor` over the Unix socket `socket`, as `SCM_RIGHTS` beside one byte.
pub fn send_descriptor(socket: impl AsFd, descriptor: BorrowedFd<'_>) -> io::Result<()> {
    let descriptors = [descriptor];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    ancillary.push(SendAncillaryMessage::ScmRights(&descriptors));
    rustix::net::sendmsg(
        socket,
        &[IoSlice::new(&[0])],
        &mut ancillary,
        SendFlags::empty(),
    )?;
    Ok(())
}

/// Receives the descriptor `send_descriptor` sent over the Unix socket `socket`.
pub fn receive_descriptor(socket: impl AsFd) -> io::Result<OwnedFd> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let mut byte = [0];
    rustix::net::recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut byte)],
        &mut ancillary,
        RecvFlags::empty(),
    )?;
    ancillary
        .drain()
        .find_map(|message| match message {
            RecvAncillaryMessage::ScmRights(mut descriptors) => descriptors.next(),
            _ => None,
        })
        .ok_or_else(|| io::Error::from(io::ErrorKind::ConnectionRefused))
}

/// Sends `request` to the hypervisor at `socket` and reads its answer line as a `T`, waiting at
/// most `wait` for it; `None` when nothing answers there.
fn ask<T: serde::de::DeserializeOwned>(
    socket: &Path,
    request: Request,
    wait: Duration,
) -> Option<T> {
    let stream = self::request(socket, request).ok()?;
    stream.set_read_timeout(Some(wait)).ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// The running guest behind `socket`; `None` when nothing answers there within `TIMEOUT`.
pub fn state(socket: &Path) -> Option<Running> {
    ask(socket, Request::State, TIMEOUT)
}

/// Asks the hypervisor at `socket` for `display`; `None` when nothing answers there. An open
/// waits for its window, so the answer is waited for up to 10 s.
pub fn display(socket: &Path, display: Display) -> Option<Displayed> {
    ask(socket, Request::Display(display), Duration::from_secs(10))
}

/// The running guests: each link in `running` whose hypervisor answers, by name.
pub fn guests(running: &Path) -> Vec<(String, Running)> {
    let Ok(entries) = fs::read_dir(running) else {
        return Vec::new();
    };
    let mut guests: Vec<(String, Running)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            Some((name, state(&entry.path())?))
        })
        .collect();
    guests.sort_by(|a, b| a.0.cmp(&b.0));
    guests
}

/// Every other running guest: each of `guests` but `name`.
pub fn peers(running: &Path, name: &str) -> Vec<Peer> {
    guests(running)
        .into_iter()
        .filter(|(peer, _)| peer != name)
        .map(|(name, running)| Peer {
            name,
            memory: running.memory,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use hypervisor_core::config::{Config, Host};

    use super::*;

    fn running(name: &str, memory: u64) -> Running {
        let text = format!("name = \"{name}\"\nhome = true");
        let config = Config::parse(&text, Path::new("/Users/dyl")).unwrap();
        let host = Host {
            cpus: 10,
            memory: 18 << 30,
            maximum_guest_memory: 16 << 30,
            nested_virtualization: false,
            rosetta: false,
        };
        Running {
            hardware: config.hardware(&host),
            config,
            memory,
        }
    }

    /// Serves `State` with `running(name, memory)` at `<dir>/<name>.sock`.
    fn serve_state(dir: &Path, name: &str, memory: u64) -> Control {
        let answer = running(name, memory);
        serve(
            &dir.join(format!("{name}.sock")),
            &dir.join("running"),
            name,
            move |request, mut stream| {
                assert_eq!(request, Request::State);
                let mut line = serde_json::to_vec(&answer).unwrap();
                line.push(b'\n');
                stream.write_all(&line).unwrap();
            },
        )
        .unwrap()
    }

    #[test]
    fn state_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let _control = serve_state(dir.path(), "dev", 8 << 30);
        assert_eq!(
            state(&dir.path().join("dev.sock")),
            Some(running("dev", 8 << 30))
        );
        assert_eq!(
            state(&dir.path().join("running/dev")),
            Some(running("dev", 8 << 30))
        );
    }

    #[test]
    fn stale_socket_gives_none() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stale.sock");
        drop(UnixListener::bind(&socket).unwrap());
        assert!(socket.exists());
        assert_eq!(state(&socket), None);
        assert_eq!(state(&dir.path().join("missing.sock")), None);
    }

    #[test]
    fn silent_peer_gives_none() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("silent.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        let asked = std::time::Instant::now();
        let answer: Option<Running> = ask(&socket, Request::State, Duration::from_millis(50));
        assert_eq!(answer, None);
        assert!(asked.elapsed() >= Duration::from_millis(50));
    }

    #[test]
    fn invalid_request_closes_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let _control = serve_state(dir.path(), "dev", 8 << 30);
        let mut stream = UnixStream::connect(dir.path().join("dev.sock")).unwrap();
        stream.write_all(b"\"reboot\"\n").unwrap();
        let mut reply = Vec::new();
        assert_eq!(stream.read_to_end(&mut reply).unwrap(), 0);
    }

    #[test]
    fn peers_skip_self_and_dead_links() {
        let dir = tempfile::tempdir().unwrap();
        let _dev = serve_state(dir.path(), "dev", 8 << 30);
        let _work = serve_state(dir.path(), "work", 12 << 30);
        let stale = dir.path().join("gone.sock");
        drop(UnixListener::bind(&stale).unwrap());
        std::os::unix::fs::symlink(&stale, dir.path().join("running/gone")).unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("none.sock"),
            dir.path().join("running/none"),
        )
        .unwrap();
        assert_eq!(
            peers(&dir.path().join("running"), "dev"),
            [Peer {
                name: "work".into(),
                memory: 12 << 30
            }]
        );
        assert_eq!(peers(&dir.path().join("missing"), "dev"), []);
    }

    #[test]
    fn drop_removes_socket_and_link() {
        let dir = tempfile::tempdir().unwrap();
        let control = serve_state(dir.path(), "dev", 8 << 30);
        let link = dir.path().join("running/dev");
        assert_eq!(fs::read_link(&link).unwrap(), dir.path().join("dev.sock"));
        drop(control);
        assert!(!dir.path().join("dev.sock").exists());
        assert!(fs::symlink_metadata(&link).is_err());
    }

    #[test]
    fn requests_keep_their_lines() {
        for (request, line) in [
            (Request::State, r#""state""#),
            (Request::Console, r#""console""#),
            (Request::Connect { port: 22 }, r#"{"connect":{"port":22}}"#),
            (Request::Display(Display::Open), r#"{"display":"open"}"#),
            (
                Request::Display(Display::Close { display: 1 }),
                r#"{"display":{"close":{"display":1}}}"#,
            ),
            (Request::Display(Display::List), r#"{"display":"list"}"#),
        ] {
            assert_eq!(serde_json::to_string(&request).unwrap(), line);
            assert_eq!(serde_json::from_str::<Request>(line).unwrap(), request);
        }
        let open = OpenDisplay {
            display: 0,
            pixels: (2016, 1309),
            refresh: 120,
            screen: "Built-in Retina Display".into(),
        };
        for (answer, line) in [
            (Displayed::Opened(2), r#"{"opened":2}"#),
            (Displayed::Closed, r#""closed""#),
            (
                Displayed::Open(vec![open]),
                r#"{"open":[{"display":0,"pixels":[2016,1309],"refresh":120,"screen":"Built-in Retina Display"}]}"#,
            ),
            (
                Displayed::Refused("display 3 is not open".into()),
                r#"{"refused":"display 3 is not open"}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&answer).unwrap(), line);
            assert_eq!(serde_json::from_str::<Displayed>(line).unwrap(), answer);
        }
    }

    #[test]
    fn a_request_longer_than_the_limit_closes_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let _control = serve_state(dir.path(), "dev", 8 << 30);
        let mut stream = UnixStream::connect(dir.path().join("dev.sock")).unwrap();
        // The server may close before the last bytes are written.
        let _ = stream.write_all(&vec![b' '; LIMIT + 1]);
        let _ = stream.write_all(b"\"state\"\n");
        let mut reply = Vec::new();
        assert_eq!(stream.read_to_end(&mut reply).unwrap_or(0), 0);
    }

    /// The bytes after a request's line stay in the stream for its handler, as `connect`'s
    /// line and the console's input do.
    #[test]
    fn a_handler_reads_what_follows_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("dev.sock");
        let _control = serve(
            &socket,
            &dir.path().join("running"),
            "dev",
            |request, mut stream| {
                assert_eq!(request, Request::Console);
                let mut input = [0; 5];
                stream.read_exact(&mut input).unwrap();
                stream.write_all(&input).unwrap();
            },
        )
        .unwrap();
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream.write_all(b"\"console\"\nroot\n").unwrap();
        let mut echo = [0; 5];
        stream.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"root\n");
    }

    #[test]
    fn a_descriptor_crosses_a_socket() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (reads, mut writes) = io::pipe().unwrap();
        send_descriptor(&ours, reads.as_fd()).unwrap();
        drop(reads);
        let mut received = fs::File::from(receive_descriptor(&theirs).unwrap());
        writes.write_all(b"through").unwrap();
        drop(writes);
        let mut text = String::new();
        received.read_to_string(&mut text).unwrap();
        assert_eq!(text, "through");
    }

    /// `connect` takes a stream closed without a descriptor for a guest that does not answer.
    #[test]
    fn a_stream_closed_without_a_descriptor_is_an_error() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(ours);
        assert!(receive_descriptor(&theirs).is_err());
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        ours.write_all(&[0]).unwrap();
        let error = receive_descriptor(&theirs).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
    }
}
