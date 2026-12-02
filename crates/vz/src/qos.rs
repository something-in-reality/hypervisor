//! Threads at the quality of service of the work between a key and its frame on the screen.

use std::io;
use std::thread::{self, JoinHandle};

/// Spawns a thread named `name` at user-interactive quality of service, as an app's main thread
/// runs: macOS schedules it ahead of other work on a busy Mac.
pub(crate) fn interactive<T: Send + 'static>(
    name: &str,
    body: impl FnOnce() -> T + Send + 'static,
) -> io::Result<JoinHandle<T>> {
    thread::Builder::new().name(name.into()).spawn(move || {
        // Sets the calling thread's own class, which cannot fail for a valid class.
        #[expect(
            unsafe_code,
            reason = "a call with no preconditions on the calling thread"
        )]
        unsafe {
            libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0)
        };
        body()
    })
}
