//! The guest's serial console: `console.log`, and the terminals that `hypervisor console` attaches.

use std::fs::OpenOptions;
use std::io::{self, PipeWriter, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use rustix::termios::{self, OptionalActions, Termios};

use crate::store::Guest;
use crate::{Error, control, file};

/// The Mac's side of the guest's serial console.
pub struct Console {
    input: Arc<PipeWriter>,
    /// The ends that the guest reads and writes.
    guest: (OwnedFd, OwnedFd),
    /// The attached clients, which receive the guest's output.
    clients: Arc<Mutex<Vec<UnixStream>>>,
}

/// Control-], which detaches `join`.
const ESCAPE: u8 = 0x1d;
/// How long a client may block the guest's output before it is dropped.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(1);

impl Console {
    /// Appends everything that the guest writes to `log`, and sends it to each attached client.
    pub fn open(log: &Path) -> io::Result<Console> {
        let (guest_reads, input) = io::pipe()?;
        let (mut output, guest_writes) = io::pipe()?;
        let mut log = OpenOptions::new().create(true).append(true).open(log)?;
        let clients = Arc::new(Mutex::new(Vec::<UnixStream>::new()));
        let receivers = Arc::clone(&clients);
        thread::spawn(move || {
            let mut buffer = vec![0; 64 << 10];
            loop {
                let bytes = match output.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(length) => &buffer[..length],
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                let _ = log.write_all(bytes);
                receivers
                    .lock()
                    .unwrap()
                    .retain_mut(|client| client.write_all(bytes).is_ok());
            }
        });
        Ok(Console {
            input: Arc::new(input),
            guest: (guest_reads.into(), guest_writes.into()),
            clients,
        })
    }

    /// The descriptors that a machine's console reads and writes.
    pub fn guest(&self) -> io::Result<(OwnedFd, OwnedFd)> {
        Ok((self.guest.0.try_clone()?, self.guest.1.try_clone()?))
    }

    /// Attaches a client: it receives the guest's output from now on, and its bytes are the
    /// guest's input until it closes.
    pub fn attach(&self, client: UnixStream) {
        let Ok(reader) = client.try_clone() else {
            return;
        };
        let _ = client.set_write_timeout(Some(CLIENT_TIMEOUT));
        self.clients.lock().unwrap().push(client);
        let input = Arc::clone(&self.input);
        thread::spawn(move || copy(&reader, &*input, None));
    }
}

/// Joins the terminal to the serial console of `guest`.
pub fn console(guest: &Guest) -> Result<(), Error> {
    let socket = guest.socket();
    let stream = control::request(&socket, control::Request::Console)
        .map_err(|_| Error::Off(guest.name.clone()))?;
    join(stream).map_err(file(&socket))
}

/// Joins the terminal to a console stream: the terminal in raw mode, every byte both ways,
/// until Control-] or the stream's end; the terminal's mode is restored.
///
/// Without a terminal on standard input, copies standard input until its end, then shows the
/// stream's output for one more second.
fn join(stream: UnixStream) -> io::Result<()> {
    let raw = Raw::enter()?;
    let (ended, end) = mpsc::channel();
    let output = stream.try_clone()?;
    let output_ended = ended.clone();
    thread::spawn(move || {
        let _ = copy(&output, io::stdout().lock(), None);
        let _ = output_ended.send(End::Stream);
    });
    thread::spawn(move || {
        let _ = copy(io::stdin().lock(), &stream, Some(ESCAPE));
        let _ = stream.shutdown(Shutdown::Write);
        let _ = ended.send(End::Input);
    });
    if let Ok(End::Input) = end.recv()
        && raw.is_none()
    {
        let _ = end.recv_timeout(Duration::from_secs(1));
    }
    Ok(())
}

/// Which side of `join` ended first.
enum End {
    Stream,
    Input,
}

/// Copies `from` to `to`, flushing after each read, until `from` ends or `escape` is read; the
/// escape byte is not copied.
fn copy(mut from: impl Read, mut to: impl Write, escape: Option<u8>) -> io::Result<()> {
    let mut buffer = [0; 4096];
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => &buffer[..length],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let at = escape.and_then(|escape| read.iter().position(|&byte| byte == escape));
        to.write_all(&read[..at.unwrap_or(read.len())])?;
        to.flush()?;
        if at.is_some() {
            return Ok(());
        }
    }
}

/// Standard input's terminal in raw mode; dropping it restores the mode it had.
struct Raw(Termios);

impl Raw {
    /// Puts standard input's terminal in raw mode; `None` when standard input is no terminal.
    fn enter() -> io::Result<Option<Raw>> {
        let stdin = io::stdin();
        if !termios::isatty(&stdin) {
            return Ok(None);
        }
        let original = termios::tcgetattr(&stdin)?;
        let mut raw = original.clone();
        raw.make_raw();
        termios::tcsetattr(&stdin, OptionalActions::Now, &raw)?;
        Ok(Some(Raw(original)))
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(io::stdin(), OptionalActions::Now, &self.0);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{PipeReader, PipeWriter};

    use super::*;

    fn read(mut from: impl Read, length: usize) -> Vec<u8> {
        let mut buffer = vec![0; length];
        from.read_exact(&mut buffer).unwrap();
        buffer
    }

    #[test]
    fn output_reaches_log_and_clients_and_input_reaches_guest() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("console.log");
        fs::write(&log, "old\n").unwrap();
        let console = Console::open(&log).unwrap();
        let (guest_reads, guest_writes) = console.guest().unwrap();
        let guest_reads = PipeReader::from(guest_reads);
        let mut guest_writes = PipeWriter::from(guest_writes);

        let (ours, first) = UnixStream::pair().unwrap();
        console.attach(ours);
        guest_writes.write_all(b"login: ").unwrap();
        assert_eq!(read(&first, 7), b"login: ");
        assert_eq!(fs::read_to_string(&log).unwrap(), "old\nlogin: ");

        (&first).write_all(b"root\n").unwrap();
        assert_eq!(read(&guest_reads, 5), b"root\n");

        let (ours, second) = UnixStream::pair().unwrap();
        console.attach(ours);
        guest_writes.write_all(b"# ").unwrap();
        assert_eq!(read(&first, 2), b"# ");
        assert_eq!(read(&second, 2), b"# ");
        (&second).write_all(b"ls\n").unwrap();
        assert_eq!(read(&guest_reads, 3), b"ls\n");

        assert_eq!(fs::read_to_string(&log).unwrap(), "old\nlogin: # ");
    }

    #[test]
    fn copy_stops_at_escape() {
        let mut to = Vec::new();
        copy(&b"ab\x1dcd"[..], &mut to, Some(ESCAPE)).unwrap();
        assert_eq!(to, b"ab");
        to.clear();
        copy(&b"ab\x1dcd"[..], &mut to, None).unwrap();
        assert_eq!(to, b"ab\x1dcd");
    }
}
