//! The messages between the hypervisor and the guest's agent, one JSON object per line.
//!
//! The hypervisor connects to the guest's vsock port `PORT`; systemd starts one agent per
//! connection with the connection as its standard input and output. Each `ToGuest` is answered by
//! one `ToHost`.

use serde::{Deserialize, Serialize};

use crate::memory::GuestMemory;

/// The agent's vsock port in the guest.
pub const PORT: u32 = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToGuest {
    /// Asks for the guest's memory figures.
    Memory,
    /// Steps the guest's wall clock to the Mac's: nanoseconds since the Unix epoch.
    Clock { realtime_ns: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToHost {
    Memory(GuestMemory),
    /// The request was carried out.
    Done,
    Error {
        message: String,
    },
}
