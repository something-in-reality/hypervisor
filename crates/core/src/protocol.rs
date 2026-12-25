//! The messages between the hypervisor and the guest's agent, one JSON object per line.
//!
//! The hypervisor connects to the guest's vsock port [`PORT`]; systemd starts one agent per
//! connection with the connection as its standard input and output. Each [`ToGuest`] is answered by
//! one [`ToHost`].

use std::io::{self, Read};

use serde::{Deserialize, Serialize};

use crate::input::EV_SYN;

/// The agent's vsock port in the guest.
pub const PORT: u32 = 1024;

/// A request to the guest's agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToGuest {
    /// Steps the guest's wall clock to the Mac's: nanoseconds since the Unix epoch.
    Clock { realtime_ns: u64 },
    /// Sets the guest's `test_power` supplies to the Mac's power.
    Power(Power),
    /// Writes the guest's dirty data to its disks (`sync(2)`), before its power is cut.
    Sync,
}

/// The Mac's power source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Power {
    /// Whether the Mac draws from its power adapter.
    pub ac: bool,
    /// The internal battery; `None`, the Mac has none.
    pub battery: Option<Battery>,
}

/// The Mac's internal battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Battery {
    /// The charge, in percent.
    pub capacity: u8,
    /// What the battery does.
    pub status: BatteryStatus,
}

/// A battery's status, as Linux names it (`power_supply`'s `status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatteryStatus {
    Charging,
    Discharging,
    /// On the adapter, not charging, and not full.
    NotCharging,
    Full,
}

impl Battery {
    /// The battery IOKit describes: its charge as `current` of `maximum`, whether it is
    /// charging or charged, and whether the Mac draws from its adapter (`ac`).
    pub fn new(current: i64, maximum: i64, charging: bool, charged: bool, ac: bool) -> Battery {
        let status = match (charging, ac, charged) {
            (true, _, _) => BatteryStatus::Charging,
            (false, false, _) => BatteryStatus::Discharging,
            (false, true, true) => BatteryStatus::Full,
            (false, true, false) => BatteryStatus::NotCharging,
        };
        Battery {
            capacity: (current.saturating_mul(100) / maximum.max(1)).clamp(0, 100) as u8,
            status,
        }
    }
}

/// The agent's answer to a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToHost {
    /// The request was carried out.
    Done,
    /// The request failed.
    Error { message: String },
}

/// The input port in the guest: the hypervisor writes [`InputEvent`]s, which the agent replays on
/// its uinput keyboard and pointer.
pub const INPUT_PORT: u32 = 1025;

/// The largest value of the pointer's axes, from 0, which a compositor maps over its layout's
/// bounding box (`input::Pointer::position`).
pub const POINTER: i32 = 65_535;

/// The guest's input devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Keyboard,
    /// The absolute pointer: position, buttons and wheels.
    Pointer,
}

/// An evdev event (`linux/input-event-codes.h`) for one of the guest's input devices; 12 bytes
/// on the wire, little-endian: device, type, code, zero, value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputEvent {
    /// The device that reports it.
    pub device: Device,
    /// The event's type (`EV_*`).
    pub kind: u16,
    /// What of the device changed: a key, a button or an axis.
    pub code: u16,
    /// The key's state, the axis's position, or the distance moved.
    pub value: i32,
}

impl InputEvent {
    /// The bytes of an event on the wire.
    pub const SIZE: usize = 12;

    /// The event's bytes on the wire.
    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        let device: u16 = match self.device {
            Device::Keyboard => 0,
            Device::Pointer => 3,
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
            3 => Device::Pointer,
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

/// Reads `events` in batches, each up to its `SYN_REPORT`, until they end.
pub fn batches(mut events: impl Read) -> impl Iterator<Item = io::Result<Vec<InputEvent>>> {
    std::iter::from_fn(move || {
        let mut batch = Vec::new();
        let mut bytes = [0; InputEvent::SIZE];
        loop {
            match events.read_exact(&mut bytes) {
                Ok(()) => batch.extend(InputEvent::decode(&bytes)),
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return None,
                Err(error) => return Some(Err(error)),
            }
            if batch.last().is_some_and(|event| event.kind == EV_SYN) {
                return Some(Ok(batch));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_batch_ends_with_its_report() {
        let event = |device, kind| InputEvent {
            device,
            kind,
            code: 0,
            value: 0,
        };
        let sent = [
            vec![event(Device::Keyboard, 1), event(Device::Keyboard, EV_SYN)],
            vec![
                event(Device::Pointer, 3),
                event(Device::Pointer, 3),
                event(Device::Pointer, EV_SYN),
            ],
        ];
        let mut bytes: Vec<u8> = sent.iter().flatten().flat_map(InputEvent::encode).collect();
        // What follows the last report is no batch, and an event of an unknown device is none.
        bytes.extend([9; 2 * InputEvent::SIZE + 1]);
        let read: Vec<_> = batches(&bytes[..]).map(Result::unwrap).collect();
        assert_eq!(read, sent);
    }

    /// The lines a guest's agent of another release reads and writes.
    #[test]
    fn messages_keep_their_lines() {
        let power = Power {
            ac: false,
            battery: Some(Battery {
                capacity: 87,
                status: BatteryStatus::NotCharging,
            }),
        };
        for (message, line) in [
            (ToGuest::Sync, r#""sync""#),
            (
                ToGuest::Clock {
                    realtime_ns: 1_764_720_000_000_000_000,
                },
                r#"{"clock":{"realtime_ns":1764720000000000000}}"#,
            ),
            (
                ToGuest::Power(power),
                r#"{"power":{"ac":false,"battery":{"capacity":87,"status":"not_charging"}}}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&message).unwrap(), line);
            assert_eq!(serde_json::from_str::<ToGuest>(line).unwrap(), message);
        }
        for (message, line) in [
            (ToHost::Done, r#""done""#.to_owned()),
            (
                ToHost::Error {
                    message: "no".into(),
                },
                r#"{"error":{"message":"no"}}"#.to_owned(),
            ),
        ] {
            assert_eq!(serde_json::to_string(&message).unwrap(), line);
            assert_eq!(serde_json::from_str::<ToHost>(&line).unwrap(), message);
        }
        // A request of another release is refused, not misread: `memory`, which hypervisors
        // asked each tick until the figures went.
        assert!(serde_json::from_str::<ToGuest>(r#""memory""#).is_err());
        assert!(serde_json::from_str::<ToGuest>(r#""reboot""#).is_err());
    }

    #[test]
    fn a_battery_from_iokit_s_figures() {
        let battery = |current, maximum, charging, charged, ac| {
            let battery = Battery::new(current, maximum, charging, charged, ac);
            (battery.capacity, battery.status)
        };
        assert_eq!(
            battery(4200, 6000, false, false, false),
            (70, BatteryStatus::Discharging)
        );
        assert_eq!(
            battery(87, 100, true, false, true),
            (87, BatteryStatus::Charging)
        );
        assert_eq!(
            battery(100, 100, false, true, true),
            (100, BatteryStatus::Full)
        );
        // On the adapter and held below full.
        assert_eq!(
            battery(80, 100, false, false, true),
            (80, BatteryStatus::NotCharging)
        );
        // A charged flag without the adapter is a battery in use.
        assert_eq!(
            battery(100, 100, false, true, false),
            (100, BatteryStatus::Discharging)
        );
    }

    proptest! {
        #[test]
        fn a_battery_s_charge_is_a_percentage(
            current: i64,
            maximum: i64,
            flags: (bool, bool, bool),
        ) {
            let battery = Battery::new(current, maximum, flags.0, flags.1, flags.2);
            prop_assert!(battery.capacity <= 100);
            prop_assert_eq!(battery.status == BatteryStatus::Charging, flags.0);
        }

        #[test]
        fn an_input_event_decodes_as_encoded(
            pointer: bool,
            kind: u16,
            code: u16,
            value: i32,
        ) {
            let device = if pointer { Device::Pointer } else { Device::Keyboard };
            let event = InputEvent { device, kind, code, value };
            prop_assert_eq!(InputEvent::decode(&event.encode()), Some(event));
        }

        #[test]
        fn bytes_decode_to_what_encodes_them(bytes: [u8; InputEvent::SIZE]) {
            if let Some(event) = InputEvent::decode(&bytes) {
                let mut encoded = event.encode();
                // Bytes 6 and 7 are padding.
                encoded[6..8].copy_from_slice(&bytes[6..8]);
                prop_assert_eq!(encoded, bytes);
            }
        }
    }
}
