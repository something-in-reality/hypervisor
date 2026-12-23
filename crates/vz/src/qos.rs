//! Threads at the quality of service of the work between a key and its frame on the screen.

use hypervisor_core::log;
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

/// Spawns a thread named `name` under a time-constraint policy: macOS wakes it from a timed wait
/// within 0.1 ms, where a thread of any quality-of-service class waits up to half the time
/// more (measured on an M3 Pro: an 8 ms wait woke 2 ms late at user-interactive, 0.02 ms under
/// this policy). Its work is a short computation at each wake.
pub(crate) fn realtime<T: Send + 'static>(
    name: &str,
    body: impl FnOnce() -> T + Send + 'static,
) -> io::Result<JoinHandle<T>> {
    thread::Builder::new().name(name.into()).spawn(move || {
        set_time_constraint();
        body()
    })
}

/// Puts the calling thread under a time-constraint policy: aperiodic, 0.5 ms of computation
/// within 2 ms of a wake.
#[expect(
    unsafe_code,
    reason = "mach calls on the calling thread with a policy of the size they are given"
)]
fn set_time_constraint() {
    use mach2::thread_policy::{
        THREAD_TIME_CONSTRAINT_POLICY, THREAD_TIME_CONSTRAINT_POLICY_COUNT, thread_policy_set,
        thread_time_constraint_policy,
    };
    let mut timebase = mach2::mach_time::mach_timebase_info::default();
    unsafe { mach2::mach_time::mach_timebase_info(&mut timebase) };
    let ticks =
        |ms: f64| (ms * 1e6 * f64::from(timebase.denom) / f64::from(timebase.numer.max(1))) as u32;
    let mut policy = thread_time_constraint_policy {
        period: 0,
        computation: ticks(0.5),
        constraint: ticks(2.0),
        preemptible: 1,
    };
    // The thread's port without a reference of its own to release.
    let thread = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
    let result = unsafe {
        thread_policy_set(
            thread,
            THREAD_TIME_CONSTRAINT_POLICY,
            (&raw mut policy).cast(),
            THREAD_TIME_CONSTRAINT_POLICY_COUNT,
        )
    };
    if result != mach2::kern_return::KERN_SUCCESS {
        log!("display: no time-constraint policy for an answering thread: {result}");
    }
}
