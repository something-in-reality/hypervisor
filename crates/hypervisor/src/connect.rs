//! `hypervisor connect`: standard input and output joined to a vsock port in the guest, as ssh's
//! `ProxyCommand` wants them.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use crate::{Error, control, forward};

/// Joins standard input and output to vsock `port` of the guest `name`, whose hypervisor listens
/// at `socket`, until either side ends, then exits the process with status 0.
///
/// The running hypervisor makes the connection and passes its descriptor over the control
/// socket, so the bytes cross neither process again. The control stream stays open as long as
/// the connection is used; the line written to it names the side that ended first, for the
/// hypervisor's log.
///
/// # Errors
///
/// `Error::Stopped` when no hypervisor answers for the guest, `Error::Unanswered` when the guest
/// does not answer on `port`.
pub fn connect(socket: &Path, name: String, port: u32) -> Result<ExitCode, Error> {
    // No hypervisor answering at the socket is what "does not run" means, whatever the error.
    let stream = control::request(socket, control::Request::Connect { port })
        .map_err(|_| Error::Stopped(name.clone()))?;
    // The hypervisor closes the stream without a descriptor when the guest does not answer.
    let guest =
        control::receive_descriptor(&stream).map_err(|_| Error::Unanswered { name, port })?;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            forward::copy(std::io::stdin(), &guest);
            // The hypervisor's log line is all that is lost with this write.
            let _ = (&stream).write_all(b"ssh closed it\n");
        });
        forward::copy(&guest, std::io::stdout());
        let _ = (&stream).write_all(b"the guest closed it\n");
        // Exits with the thread above still reading standard input, which ssh keeps open.
        std::process::exit(0)
    })
}
