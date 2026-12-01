//! A guest as Virtualization.framework runs it. The crate is empty off macOS.
#![cfg(target_os = "macos")]

use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;

use hypervisor_core::config::{Hardware, Host};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A Virtualization.framework error, with the operation that raised it.
    #[error("{operation}: {message}")]
    Framework { operation: &'static str, message: String },
    #[error("`{path}`: {source}")]
    File { path: std::path::PathBuf, source: io::Error },
}

/// The Mac's limits: `hw.ncpu`, `hw.memsize`, and
/// `VZVirtualMachineConfiguration.maximumAllowedMemorySize`.
pub fn host() -> Host {
    todo!()
}

/// The guest's serial console: the descriptor the guest reads and the one it writes.
pub struct Serial {
    pub input: OwnedFd,
    pub output: OwnedFd,
}

/// How a machine starts.
pub enum Start<'a> {
    /// A cold boot from the disk, with the EFI variable store created anew.
    Boot,
    /// From the machine state saved at this path, with the EFI variable store as it is.
    Restore(&'a Path),
}

/// Why a machine stopped by itself.
#[derive(Debug)]
pub enum Stopped {
    /// The guest powered off.
    Guest,
    /// The machine failed.
    Error(String),
}

/// A started machine. Every method blocks until Virtualization.framework has answered.
pub struct Machine {
    _private: (),
}

impl Machine {
    /// Builds the machine from `hardware` and starts it: EFI boot loader, virtio-blk on the disk
    /// (synchronization `full`), NAT with the MAC, the serial console, entropy, the memory
    /// balloon, one virtio-fs device per share, the vsock device, and the sound streams. The
    /// machine identifier is read from `machine_identifier`, created when missing. `stopped` is
    /// called once, from another thread, if the machine stops by itself.
    pub fn start(
        _hardware: &Hardware,
        _efi_variables: &Path,
        _machine_identifier: &Path,
        _serial: Serial,
        _start: Start<'_>,
        _stopped: impl Fn(Stopped) + Send + 'static,
    ) -> Result<Machine, Error> {
        todo!()
    }

    /// Pauses the machine and saves its state to `state`. The machine stays paused.
    pub fn save(&self, _state: &Path) -> Result<(), Error> {
        todo!()
    }

    /// Asks the guest to power off; `stopped` reports `Stopped::Guest` when it has.
    pub fn request_stop(&self) -> Result<(), Error> {
        todo!()
    }

    /// Stops the machine at once, as pulling its power does.
    pub fn stop(&self) -> Result<(), Error> {
        todo!()
    }

    /// Sets the balloon's target: the memory the guest has, in bytes.
    pub fn set_memory(&self, _bytes: u64) {
        todo!()
    }

    /// Connects to a vsock port in the guest.
    pub fn connect(&self, _port: u32) -> io::Result<OwnedFd> {
        todo!()
    }
}
