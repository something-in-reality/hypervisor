//! The guest's serial console: written to `console.log`, and attached to by `hypervisor console`.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;

/// The Mac's side of the guest's serial console.
pub struct Console {
    _private: (),
}

impl Console {
    /// Creates the console's two pipes and starts a thread that appends everything the guest
    /// writes to `log` and to each attached client. Returns the console and the guest's ends:
    /// the descriptor the guest reads, and the one it writes.
    pub fn open(_log: &Path) -> io::Result<(Console, OwnedFd, OwnedFd)> {
        todo!()
    }

    /// Attaches a client: it receives the guest's output from now on, and its bytes are the
    /// guest's input until it closes.
    pub fn attach(&self, _client: UnixStream) {
        todo!()
    }
}

/// Joins the terminal to a console stream: the terminal in raw mode, every byte both ways,
/// until Control-] or the stream's end; the terminal's mode is restored.
pub fn join(_stream: UnixStream) -> io::Result<()> {
    todo!()
}
