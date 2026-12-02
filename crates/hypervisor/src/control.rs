//! The control socket, `<directory>/control.sock`: how `plan`, `console`, `connect` and other
//! guests' hypervisors reach a running one. A request is one JSON line.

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

/// The running guest behind `socket`; `None` when nothing answers there.
pub fn state(socket: &Path) -> Option<Running> {
    let stream = request(socket, Request::State).ok()?;
    stream.set_read_timeout(Some(TIMEOUT)).ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// Every other running guest: each link in `running` but `name`'s whose hypervisor answers.
pub fn peers(running: &Path, name: &str) -> Vec<Peer> {
    let Ok(entries) = fs::read_dir(running) else {
        return Vec::new();
    };
    let mut peers: Vec<Peer> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let peer = entry.file_name().into_string().ok()?;
            if peer == name {
                return None;
            }
            let running = state(&entry.path())?;
            Some(Peer {
                name: peer,
                memory: running.memory,
            })
        })
        .collect();
    peers.sort_by(|a, b| a.name.cmp(&b.name));
    peers
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use hypervisor_core::config::{Config, Hardware, Mac, Sound};

    use super::*;

    fn running(name: &str, memory: u64) -> Running {
        let directory = PathBuf::from(format!("/guests/{name}"));
        Running {
            config: Config {
                name: name.into(),
                directory: directory.clone(),
                disk_size: None,
                memory: None,
                sound: Sound::default(),
                home: true,
                nested_virtualization: false,
                rosetta: false,
                displays: 0,
                renderer: Default::default(),
                shares: Vec::new(),
                forwards: Vec::new(),
                usb: Vec::new(),
            },
            hardware: Hardware {
                cpus: 8,
                memory: 16 << 30,
                mac: Mac([2, 1, 2, 3, 4, 5]),
                disk: directory.join("disk.raw"),
                shares: Vec::new(),
                sound: Sound::default(),
                nested_virtualization: false,
                rosetta: false,
                displays: 0,
                renderer: Default::default(),
            },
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
        assert_eq!(state(&socket), None);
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
}
