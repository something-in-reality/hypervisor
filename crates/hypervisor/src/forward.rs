//! Listeners on the Mac whose connections are carried to the guest.

use std::io;
use std::net::SocketAddr;
use std::os::fd::OwnedFd;
use std::path::PathBuf;

/// Where a forward listens.
pub enum Listen {
    /// A Unix socket at this path; a socket file left there is replaced.
    Unix(PathBuf),
    Tcp(SocketAddr),
}

/// A listening forward. Dropping it closes the listener and removes a Unix socket's file;
/// connections already carried stay until either side closes.
pub struct Forward {
    _private: (),
}

/// Listens at `listen` and carries each accepted connection, both directions with half-close, to
/// the stream `dial` returns. A connection whose dial fails is closed. Returns once listening.
pub fn serve(
    _listen: Listen,
    _dial: impl Fn() -> io::Result<OwnedFd> + Send + Sync + 'static,
) -> io::Result<Forward> {
    todo!()
}

impl Forward {
    /// The address a TCP forward listens at, with the port the system chose for port 0.
    pub fn address(&self) -> Option<SocketAddr> {
        todo!()
    }
}
