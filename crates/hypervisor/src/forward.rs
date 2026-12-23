//! Listeners on the Mac whose connections are carried to the guest.

use std::fs;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};

use rustix::io::Errno;
use rustix::net::Shutdown;

/// Where a forward listens.
pub enum Listen {
    /// A Unix socket at this path; a socket file left there is replaced.
    #[allow(dead_code)]
    Unix(PathBuf),
    Tcp(SocketAddr),
}

/// A listening forward. Dropping it closes the listener and removes a Unix socket's file;
/// connections already carried stay until either side closes.
pub struct Forward {
    listener: Listener,
    carried: Arc<AtomicUsize>,
}

/// One carried connection, counted from its dial until both directions have ended.
struct Carried(Arc<AtomicUsize>);

impl Drop for Carried {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Listens at `listen` and carries each accepted connection, both directions with half-close, to
/// the stream `dial` returns. A connection whose dial fails is closed. Returns once listening.
pub fn serve<Guest: AsFd + Send + Sync + 'static>(
    listen: Listen,
    dial: impl Fn() -> io::Result<Guest> + Send + Sync + 'static,
) -> io::Result<Forward> {
    let dial = Arc::new(dial);
    let carried = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&carried);
    let listener = Listener::new(listen, move |client| {
        let (dial, count) = (Arc::clone(&dial), Arc::clone(&count));
        thread::spawn(move || {
            let Ok(guest) = dial() else { return };
            count.fetch_add(1, Ordering::SeqCst);
            let ends = Arc::new((client, guest, Carried(count)));
            let reverse = Arc::clone(&ends);
            thread::spawn(move || copy(&reverse.1, &reverse.0));
            copy(&ends.0, &ends.1);
        });
    })?;
    Ok(Forward { listener, carried })
}

impl Forward {
    /// The address a TCP forward listens at, with the port the system chose for port 0.
    pub fn address(&self) -> Option<SocketAddr> {
        match self.listener.address {
            Listen::Unix(_) => None,
            Listen::Tcp(address) => Some(address),
        }
    }

    /// How many connections are carried now.
    pub fn carried(&self) -> usize {
        self.carried.load(Ordering::SeqCst)
    }
}

/// Copies `from` to `to` until `from` ends or either fails, then shuts down `to`'s write side.
pub(crate) fn copy(from: impl AsFd, to: impl AsFd) {
    let mut buffer = vec![0; 256 << 10];
    'copy: loop {
        let length = match rustix::io::read(&from, &mut buffer) {
            Ok(0) => break,
            Ok(length) => length,
            Err(Errno::INTR) => continue,
            Err(_) => break,
        };
        let mut written = 0;
        while written < length {
            match rustix::io::write(&to, &buffer[written..length]) {
                Ok(count) => written += count,
                Err(Errno::INTR) => {}
                Err(_) => break 'copy,
            }
        }
    }
    let _ = rustix::net::shutdown(to, Shutdown::Write);
}

/// A bound listener and its accept thread, which passes each connection to a handler. Dropping
/// it ends the thread and removes a Unix socket's file.
pub(crate) struct Listener {
    /// The bound address; a TCP port 0 is resolved.
    address: Listen,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Listener {
    /// Binds `listen`, replacing a socket file left at a Unix path, and starts the accept thread.
    pub(crate) fn new(
        listen: Listen,
        handle: impl Fn(OwnedFd) + Send + 'static,
    ) -> io::Result<Listener> {
        type Accept = Box<dyn Fn() -> io::Result<OwnedFd> + Send>;
        let (address, accept): (Listen, Accept) = match listen {
            Listen::Unix(path) => {
                remove_socket(&path)?;
                let listener = UnixListener::bind(&path)?;
                let accept = move || listener.accept().map(|(stream, _)| stream.into());
                (Listen::Unix(path), Box::new(accept))
            }
            Listen::Tcp(address) => {
                let listener = TcpListener::bind(address)?;
                let address = listener.local_addr()?;
                let accept = move || listener.accept().map(|(stream, _)| stream.into());
                (Listen::Tcp(address), Box::new(accept))
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            loop {
                let connection = accept();
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(connection) = connection {
                    handle(connection);
                }
            }
        });
        Ok(Listener {
            address,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Listener {
    /// Sets the stop flag and connects once, which wakes the accept thread to see it.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let woken = match &self.address {
            Listen::Unix(path) => UnixStream::connect(path).is_ok(),
            Listen::Tcp(address) => TcpStream::connect(address).is_ok(),
        };
        if woken && let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Listen::Unix(path) = &self.address {
            let _ = fs::remove_file(path);
        }
    }
}

/// Removes a socket file at `path`; anything else there stays, and binding then fails.
pub(crate) fn remove_socket(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(path),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::sync::Mutex;

    use super::*;

    /// A forward at `<dir>/f.sock` whose dial hands out one end of a pair; the other end goes to
    /// the returned receiver.
    fn forward(dir: &Path) -> (Forward, PathBuf, std::sync::mpsc::Receiver<UnixStream>) {
        let path = dir.join("f.sock");
        let (sender, receiver) = std::sync::mpsc::channel();
        let sender = Mutex::new(sender);
        let forward = serve(Listen::Unix(path.clone()), move || {
            let (ours, guest) = UnixStream::pair()?;
            sender.lock().unwrap().send(guest).unwrap();
            Ok(OwnedFd::from(ours))
        })
        .unwrap();
        (forward, path, receiver)
    }

    #[test]
    fn unix_both_ways_with_half_close() {
        let dir = tempfile::tempdir().unwrap();
        let (_forward, path, guests) = forward(dir.path());
        let mut client = UnixStream::connect(&path).unwrap();
        let mut guest = guests.recv().unwrap();

        client.write_all(b"ping").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut received = Vec::new();
        guest.read_to_end(&mut received).unwrap();
        assert_eq!(received, b"ping");

        guest.write_all(b"pong").unwrap();
        drop(guest);
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, b"pong");
    }

    #[test]
    fn carries_many_buffers_intact() {
        let dir = tempfile::tempdir().unwrap();
        let (_forward, path, guests) = forward(dir.path());
        let client = UnixStream::connect(&path).unwrap();
        let mut guest = guests.recv().unwrap();
        let data: Vec<u8> = (0..8u32 << 20).map(|i| (i % 251) as u8).collect();
        let sent = data.clone();
        let mut writer = client.try_clone().unwrap();
        let writing = thread::spawn(move || {
            writer.write_all(&sent).unwrap();
            writer.shutdown(Shutdown::Write).unwrap();
        });
        let mut received = Vec::new();
        guest.read_to_end(&mut received).unwrap();
        writing.join().unwrap();
        assert!(received == data);
    }

    /// Waits for `forward` to carry `count` connections.
    fn carries(forward: &Forward, count: usize) {
        let asked = std::time::Instant::now();
        while forward.carried() != count {
            assert!(asked.elapsed() < std::time::Duration::from_secs(5));
            thread::yield_now();
        }
    }

    #[test]
    fn carried_connections_are_counted_until_both_sides_end() {
        let dir = tempfile::tempdir().unwrap();
        let (forward, path, guests) = forward(dir.path());
        assert_eq!(forward.carried(), 0);
        let first = UnixStream::connect(&path).unwrap();
        let first_guest = guests.recv().unwrap();
        let second = UnixStream::connect(&path).unwrap();
        let second_guest = guests.recv().unwrap();
        carries(&forward, 2);
        // Half closed is still carried: the guest may answer.
        first.shutdown(Shutdown::Write).unwrap();
        thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(forward.carried(), 2);
        drop(first_guest);
        carries(&forward, 1);
        drop((second, second_guest));
        carries(&forward, 0);
        drop(first);
    }

    #[test]
    fn dial_failure_closes_the_client() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.sock");
        let _forward = serve(Listen::Unix(path.clone()), || {
            Err::<OwnedFd, _>(io::ErrorKind::ConnectionRefused.into())
        })
        .unwrap();
        let mut client = UnixStream::connect(&path).unwrap();
        let mut received = Vec::new();
        assert_eq!(client.read_to_end(&mut received).unwrap(), 0);
        assert_eq!(_forward.carried(), 0);
    }

    #[test]
    fn drop_removes_the_socket_file() {
        let dir = tempfile::tempdir().unwrap();
        let (forward, path, _guests) = forward(dir.path());
        assert!(path.exists());
        drop(forward);
        assert!(!path.exists());
    }

    #[test]
    fn replaces_a_socket_file_left_behind() {
        let dir = tempfile::tempdir().unwrap();
        drop(UnixListener::bind(dir.path().join("f.sock")).unwrap());
        let (_forward, path, guests) = forward(dir.path());
        let _client = UnixStream::connect(&path).unwrap();
        guests.recv().unwrap();
    }

    #[test]
    fn tcp_on_port_0() {
        let (sender, guests) = std::sync::mpsc::channel();
        let sender = Mutex::new(sender);
        let forward = serve(Listen::Tcp("127.0.0.1:0".parse().unwrap()), move || {
            let (ours, guest) = UnixStream::pair()?;
            sender.lock().unwrap().send(guest).unwrap();
            Ok(OwnedFd::from(ours))
        })
        .unwrap();
        let address = forward.address().unwrap();
        assert_ne!(address.port(), 0);
        let mut client = TcpStream::connect(address).unwrap();
        let mut guest = guests.recv().unwrap();
        client.write_all(b"ping").unwrap();
        let mut buffer = [0; 4];
        guest.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"ping");
        guest.write_all(b"pong").unwrap();
        client.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"pong");
        drop(forward);
        // A child another test spawns holds a copy of the listener from its fork to its exec.
        let dropped = std::time::Instant::now();
        while TcpStream::connect(address).is_ok() {
            assert!(dropped.elapsed() < std::time::Duration::from_secs(1));
            thread::yield_now();
        }
    }
}
