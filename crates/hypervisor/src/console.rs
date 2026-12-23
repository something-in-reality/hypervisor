//! The guest's serial console: `console.log`, and the clients of the control socket that attach to it.

use std::fs::OpenOptions;
use std::io::{self, PipeWriter, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// The Mac's side of the guest's serial console.
pub struct Console {
    input: Arc<PipeWriter>,
    /// The ends that the guest reads and writes.
    guest: (OwnedFd, OwnedFd),
    /// The attached clients, which receive the guest's output.
    clients: Arc<Mutex<Vec<UnixStream>>>,
}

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
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(length @ 1..) = (&reader).read(&mut buffer) {
                if (&*input).write_all(&buffer[..length]).is_err() {
                    break;
                }
            }
        });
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
}
