//! The control socket, `<directory>/control.sock`: how `plan`, `console` and other guests'
//! hypervisors reach a running one. A request is one JSON line.

use std::io;
use std::os::unix::net::UnixStream;
use std::path::Path;

use hypervisor_core::memory::Peer;
use hypervisor_core::plan::Running;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Answered with the `Running` value as one JSON line.
    State,
    /// The connection becomes the serial console's byte stream.
    Console,
}

/// A listening control socket and its link in the running directory. Dropping it removes both.
pub struct Control {
    _private: (),
}

/// Listens at `socket`, replacing a socket file left there, links `<running>/<name>` to it, and
/// calls `handle` on a thread of its own with each connection's request and stream.
pub fn serve(
    _socket: &Path,
    _running: &Path,
    _name: &str,
    _handle: impl Fn(Request, UnixStream) + Send + Sync + 'static,
) -> io::Result<Control> {
    todo!()
}

/// Sends `request` to the hypervisor listening at `socket`.
pub fn request(_socket: &Path, _request: Request) -> io::Result<UnixStream> {
    todo!()
}

/// The running guest behind `socket`; `None` when nothing answers there.
pub fn state(_socket: &Path) -> Option<Running> {
    todo!()
}

/// Every other running guest: each link in `running` but `name`'s whose hypervisor answers.
pub fn peers(_running: &Path, _name: &str) -> Vec<Peer> {
    todo!()
}
