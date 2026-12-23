//! A running guest's socket, on which the command asks the guest's process. A request is one JSON
//! line; [`Request`] says what answers it.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Answered with a [`State`].
    State,
    /// Brings the guest's displays to the front, or opens one if none is open. Answered with a
    /// `Result<(), String>`.
    Show,
    /// Opens a display in a new window. Answered with a `Result<usize, String>`, its number.
    Display,
    /// Closes a display. Answered with a `Result<(), String>`.
    Close(usize),
    /// Powers the guest off. The connection ends when the guest's process does.
    Stop,
    /// The connection becomes the serial console's stream.
    Console,
    /// The connection's bytes are `InputEvent`s for the guest's keyboard and pointer.
    Input,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// When the guest's machine was started; `None` before the first is.
    pub started: Option<SystemTime>,
}

/// The longest request line that is read.
const LIMIT: usize = 4096;

/// Listens at `socket` for as long as the process runs, and calls `handle` on a thread of its own
/// with each connection's request and stream. A socket that an earlier process left is replaced.
pub fn serve(
    socket: &Path,
    handle: impl Fn(Request, UnixStream) + Send + Sync + 'static,
) -> io::Result<()> {
    match std::fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
    let handle = Arc::new(handle);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handle = Arc::clone(&handle);
            thread::spawn(move || {
                if let Some(request) = read_request(&stream) {
                    handle(request, stream);
                }
            });
        }
    });
    Ok(())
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

/// Writes an answer. A client that has gone needs none.
pub fn answer(mut stream: &UnixStream, answer: &impl Serialize) {
    let line = serde_json::to_string(answer).expect("an answer writes as JSON");
    let _ = writeln!(stream, "{line}");
}

/// Sends `request` to the guest's process that listens at `socket`.
pub fn request(socket: &Path, request: Request) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(socket)?;
    answer(&stream, &request);
    Ok(stream)
}

/// Sends `request` and reads its answer, waiting for it at most `wait`. `None` where no process
/// answers.
pub fn ask<T: DeserializeOwned>(socket: &Path, request: Request, wait: Duration) -> Option<T> {
    let stream = UnixStream::connect(socket).ok()?;
    // macOS refuses this once the other side has answered and hung up.
    stream.set_read_timeout(Some(wait)).ok()?;
    answer(&stream, &request);
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// The guest that listens at `socket`; `None` where none runs.
pub fn state(socket: &Path) -> Option<State> {
    ask(socket, Request::State, Duration::from_secs(1))
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    const STATE: State = State {
        started: Some(SystemTime::UNIX_EPOCH),
    };

    /// Serves at `socket`: `State` with `STATE`, and `Console` by echoing five bytes.
    fn serve_at(socket: &Path) {
        serve(socket, |request, mut stream| match request {
            Request::State => answer(&stream, &STATE),
            _ => {
                let mut input = [0; 5];
                stream.read_exact(&mut input).unwrap();
                stream.write_all(&input).unwrap();
            }
        })
        .unwrap()
    }

    #[test]
    fn a_silent_or_abandoned_socket_is_no_guest_and_is_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("control.sock");
        let silent = UnixListener::bind(&socket).unwrap();
        let wait = Duration::from_millis(20);
        assert_eq!(ask::<State>(&socket, Request::State, wait), None);
        drop(silent);
        assert_eq!(state(&socket), None);
        serve_at(&socket);
        assert_eq!(state(&socket), Some(STATE));
    }

    #[test]
    fn a_line_that_is_no_request_ends_the_connection() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("control.sock");
        serve_at(&socket);
        for line in [b"\"reboot\"\n".to_vec(), vec![b' '; LIMIT + 1]] {
            let mut stream = UnixStream::connect(&socket).unwrap();
            // The process may have hung up before the last byte.
            let _ = stream.write_all(&line);
            let mut reply = Vec::new();
            assert_eq!(stream.read_to_end(&mut reply).unwrap_or(0), 0);
        }
    }

    #[test]
    fn a_handler_reads_what_follows_the_request() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("control.sock");
        serve_at(&socket);
        let mut stream = request(&socket, Request::Console).unwrap();
        stream.write_all(b"root\n").unwrap();
        let mut echo = [0; 5];
        stream.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"root\n");
    }
}
