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
    /// Sets the guest's `test_power` supplies to the Mac's power.
    Power(Power),
    /// Writes the guest's dirty data to its disks (`sync(2)`), before its machine state is saved.
    Sync,
    /// Asks for the notifications posted in the guest since the last ask.
    Notifications,
}

/// A notification posted in the guest through `org.freedesktop.Notifications`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    /// The posting application's name.
    pub app: String,
    pub summary: String,
    pub body: String,
}

/// The directory in the guest where the notification server leaves each notification, one JSON
/// file each, for the agent to collect.
pub const NOTIFICATIONS: &str = "/run/hypervisor/notifications";

/// The Mac's power source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Power {
    /// Whether the Mac draws from its power adapter.
    pub ac: bool,
    /// The internal battery; `None`, the Mac has none.
    pub battery: Option<Battery>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Battery {
    /// The charge, in percent.
    pub capacity: u8,
    pub status: BatteryStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatteryStatus {
    Charging,
    Discharging,
    /// On the adapter, not charging, and not full.
    NotCharging,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToHost {
    Memory(GuestMemory),
    Notifications(Vec<Notification>),
    /// The request was carried out.
    Done,
    Error {
        message: String,
    },
}

/// The input port in the guest: the hypervisor writes `InputEvent`s, which the agent replays on
/// its uinput keyboard, touchpad and mouse.
pub const INPUT_PORT: u32 = 1025;

/// The touchpad's size in units, 100 per mm: a MacBook Pro 14-inch's trackpad.
pub const TOUCHPAD: (u32, u32) = (15_000, 9_800);

/// The guest's input devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Keyboard,
    Touchpad,
    Mouse,
}

/// An evdev event (`linux/input-event-codes.h`) for one of the guest's input devices; 12 bytes
/// on the wire, little-endian: device, type, code, zero, value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputEvent {
    pub device: Device,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl InputEvent {
    pub const SIZE: usize = 12;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        let device: u16 = match self.device {
            Device::Keyboard => 0,
            Device::Touchpad => 1,
            Device::Mouse => 2,
        };
        bytes[0..2].copy_from_slice(&device.to_le_bytes());
        bytes[2..4].copy_from_slice(&self.kind.to_le_bytes());
        bytes[4..6].copy_from_slice(&self.code.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.value.to_le_bytes());
        bytes
    }

    /// The event in `bytes`; `None` for an unknown device.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Option<InputEvent> {
        let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        let device = match u16_at(0) {
            0 => Device::Keyboard,
            1 => Device::Touchpad,
            2 => Device::Mouse,
            _ => return None,
        };
        Some(InputEvent {
            device,
            kind: u16_at(2),
            code: u16_at(4),
            value: i32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_events_round_trip() {
        let event = InputEvent {
            device: Device::Touchpad,
            kind: 3,
            code: 0x35,
            value: -1,
        };
        assert_eq!(InputEvent::decode(&event.encode()), Some(event));
        assert_eq!(InputEvent::decode(&[9; 12]), None);
    }
}
