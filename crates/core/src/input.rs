//! The Mac's keyboard, trackpad and mouse as the guest's evdev devices: key codes, the touchpad's
//! multitouch protocol (type B) from the trackpad's touches, and a mouse's relative motion,
//! buttons and high-resolution wheels.

use crate::protocol::{Device, InputEvent, TOUCHPAD};

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const BTN_SIDE: u16 = 0x113;
pub const BTN_EXTRA: u16 = 0x114;
pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;
pub const REL_WHEEL_HI_RES: u16 = 0x0b;
pub const REL_HWHEEL_HI_RES: u16 = 0x0c;
const BTN_TOOL_FINGER: u16 = 0x145;
const BTN_TOUCH: u16 = 0x14a;
const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
const BTN_TOOL_TRIPLETAP: u16 = 0x14e;
const BTN_TOOL_QUADTAP: u16 = 0x14f;
const BTN_TOOL_QUINTTAP: u16 = 0x148;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;

/// The Linux key code (`KEY_*`) of a Mac virtual key code (`kVK_*`).
pub fn key(mac: u16) -> Option<u16> {
    let linux = match mac {
        0x00 => 30,  // A
        0x01 => 31,  // S
        0x02 => 32,  // D
        0x03 => 33,  // F
        0x04 => 35,  // H
        0x05 => 34,  // G
        0x06 => 44,  // Z
        0x07 => 45,  // X
        0x08 => 46,  // C
        0x09 => 47,  // V
        0x0a => 86,  // ISO section: KEY_102ND
        0x0b => 48,  // B
        0x0c => 16,  // Q
        0x0d => 17,  // W
        0x0e => 18,  // E
        0x0f => 19,  // R
        0x10 => 21,  // Y
        0x11 => 20,  // T
        0x12 => 2,   // 1
        0x13 => 3,   // 2
        0x14 => 4,   // 3
        0x15 => 5,   // 4
        0x16 => 7,   // 6
        0x17 => 6,   // 5
        0x18 => 13,  // =
        0x19 => 10,  // 9
        0x1a => 8,   // 7
        0x1b => 12,  // -
        0x1c => 9,   // 8
        0x1d => 11,  // 0
        0x1e => 27,  // ]
        0x1f => 24,  // O
        0x20 => 22,  // U
        0x21 => 26,  // [
        0x22 => 23,  // I
        0x23 => 25,  // P
        0x24 => 28,  // Return
        0x25 => 38,  // L
        0x26 => 36,  // J
        0x27 => 40,  // '
        0x28 => 37,  // K
        0x29 => 39,  // ;
        0x2a => 43,  // \
        0x2b => 51,  // ,
        0x2c => 53,  // /
        0x2d => 49,  // N
        0x2e => 50,  // M
        0x2f => 52,  // .
        0x30 => 15,  // Tab
        0x31 => 57,  // Space
        0x32 => 41,  // `
        0x33 => 14,  // Delete: KEY_BACKSPACE
        0x35 => 1,   // Escape
        0x36 => 126, // right Command: KEY_RIGHTMETA
        0x37 => 125, // Command: KEY_LEFTMETA
        0x38 => 42,  // Shift
        0x39 => 58,  // Caps Lock
        0x3a => 56,  // Option: KEY_LEFTALT
        0x3b => 29,  // Control
        0x3c => 54,  // right Shift
        0x3d => 100, // right Option: KEY_RIGHTALT
        0x3e => 97,  // right Control
        0x40 => 187, // F17
        0x41 => 83,  // keypad .
        0x43 => 55,  // keypad *
        0x45 => 78,  // keypad +
        0x47 => 69,  // keypad Clear: KEY_NUMLOCK
        0x48 => 115, // volume up
        0x49 => 114, // volume down
        0x4a => 113, // mute
        0x4b => 98,  // keypad /
        0x4c => 96,  // keypad Enter
        0x4e => 74,  // keypad -
        0x4f => 188, // F18
        0x50 => 189, // F19
        0x51 => 117, // keypad =
        0x52 => 82,  // keypad 0
        0x53 => 79,  // keypad 1
        0x54 => 80,  // keypad 2
        0x55 => 81,  // keypad 3
        0x56 => 75,  // keypad 4
        0x57 => 76,  // keypad 5
        0x58 => 77,  // keypad 6
        0x59 => 71,  // keypad 7
        0x5a => 190, // F20
        0x5b => 72,  // keypad 8
        0x5c => 73,  // keypad 9
        0x5d => 124, // JIS yen
        0x5e => 89,  // JIS underscore: KEY_RO
        0x5f => 121, // JIS keypad comma
        0x60 => 63,  // F5
        0x61 => 64,  // F6
        0x62 => 65,  // F7
        0x63 => 61,  // F3
        0x64 => 66,  // F8
        0x65 => 67,  // F9
        0x67 => 87,  // F11
        0x69 => 183, // F13
        0x6a => 186, // F16
        0x6b => 184, // F14
        0x6d => 68,  // F10
        0x6e => 127, // context menu: KEY_COMPOSE
        0x6f => 88,  // F12
        0x71 => 185, // F15
        0x72 => 110, // Help, Insert on PC keyboards: KEY_INSERT
        0x73 => 102, // Home
        0x74 => 104, // Page Up
        0x75 => 111, // forward Delete
        0x76 => 62,  // F4
        0x77 => 107, // End
        0x78 => 60,  // F2
        0x79 => 109, // Page Down
        0x7a => 59,  // F1
        0x7b => 105, // Left
        0x7c => 106, // Right
        0x7d => 108, // Down
        0x7e => 103, // Up
        _ => return None,
    };
    Some(linux)
}

/// A key's press (`true`) or release on the keyboard, with its `SYN_REPORT`.
pub fn press(code: u16, down: bool) -> [InputEvent; 2] {
    [
        event(Device::Keyboard, EV_KEY, code, down.into()),
        event(Device::Keyboard, EV_SYN, 0, 0),
    ]
}

/// A trackpad touch's phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The finger touches.
    Touching,
    /// The finger lifted, or the touch was cancelled.
    Ended,
}

/// A trackpad touch: its identity, phase and normalized position (0 to 1, origin bottom left).
#[derive(Debug, Clone, Copy)]
pub struct Touch {
    pub identity: u64,
    pub phase: Phase,
    pub x: f64,
    pub y: f64,
}

/// The touchpad's slots: which touch holds each, and its tracking id.
#[derive(Default)]
pub struct Touchpad {
    slots: [Option<(u64, i32)>; 10],
    tracking: i32,
}

impl Touchpad {
    /// Whether fingers rest on the trackpad.
    pub fn touching(&self) -> bool {
        self.slots.iter().any(Option::is_some)
    }

    /// The events that bring the guest's touchpad to `touches`, the trackpad's touches now.
    pub fn update(&mut self, touches: &[Touch]) -> Vec<InputEvent> {
        let mut events = Vec::new();
        let abs = |code, value| event(Device::Touchpad, EV_ABS, code, value);
        let position = |touch: &Touch| {
            let x = (touch.x.clamp(0.0, 1.0) * TOUCHPAD.0 as f64) as i32;
            let y = ((1.0 - touch.y.clamp(0.0, 1.0)) * TOUCHPAD.1 as f64) as i32;
            (x, y)
        };
        for touch in touches {
            let held = self
                .slots
                .iter()
                .position(|slot| slot.is_some_and(|(identity, _)| identity == touch.identity));
            match (touch.phase, held) {
                (Phase::Touching, held) => {
                    let slot = match held {
                        Some(slot) => slot,
                        None => {
                            let Some(free) = self.slots.iter().position(Option::is_none) else {
                                continue;
                            };
                            self.tracking = (self.tracking + 1) & 0xffff;
                            self.slots[free] = Some((touch.identity, self.tracking));
                            events.push(abs(ABS_MT_SLOT, free as i32));
                            events.push(abs(ABS_MT_TRACKING_ID, self.tracking));
                            free
                        }
                    };
                    let (x, y) = position(touch);
                    events.push(abs(ABS_MT_SLOT, slot as i32));
                    events.push(abs(ABS_MT_POSITION_X, x));
                    events.push(abs(ABS_MT_POSITION_Y, y));
                }
                (Phase::Ended, Some(slot)) => {
                    self.slots[slot] = None;
                    events.push(abs(ABS_MT_SLOT, slot as i32));
                    events.push(abs(ABS_MT_TRACKING_ID, -1));
                }
                (Phase::Ended, None) => {}
            }
        }
        let count = self.slots.iter().flatten().count();
        let key = |code, on: bool| event(Device::Touchpad, EV_KEY, code, on.into());
        events.push(key(BTN_TOUCH, count > 0));
        for (code, fingers) in [
            (BTN_TOOL_FINGER, 1),
            (BTN_TOOL_DOUBLETAP, 2),
            (BTN_TOOL_TRIPLETAP, 3),
            (BTN_TOOL_QUADTAP, 4),
            (BTN_TOOL_QUINTTAP, 5),
        ] {
            events.push(key(code, count == fingers || (fingers == 5 && count > 5)));
        }
        if let Some(first) = touches.iter().find(|touch| touch.phase == Phase::Touching) {
            let (x, y) = position(first);
            events.push(abs(ABS_X, x));
            events.push(abs(ABS_Y, y));
        }
        events.push(event(Device::Touchpad, EV_SYN, 0, 0));
        events
    }

    /// The touchpad's button: the trackpad clicked (`true`) or released.
    pub fn click(down: bool) -> [InputEvent; 2] {
        [
            event(Device::Touchpad, EV_KEY, BTN_LEFT, down.into()),
            event(Device::Touchpad, EV_SYN, 0, 0),
        ]
    }
}

/// The mouse: relative motion, buttons 1 to 5, and wheels in high-resolution units (120 a
/// detent) with the detents they add up to.
#[derive(Default)]
pub struct Mouse {
    /// Motion and wheel turns not yet sent: fractions of a unit.
    motion: (f64, f64),
    wheel: (f64, f64),
    /// High-resolution units sent since the last whole detent.
    detents: (i32, i32),
}

impl Mouse {
    /// The Linux button code (`BTN_*`) of a Mac mouse button number (0 left, 1 right, 2 middle,
    /// 3 back, 4 forward).
    pub fn button_code(number: isize) -> Option<u16> {
        Some(match number {
            0 => BTN_LEFT,
            1 => BTN_RIGHT,
            2 => BTN_MIDDLE,
            3 => BTN_SIDE,
            4 => BTN_EXTRA,
            _ => return None,
        })
    }

    /// A button's press (`true`) or release.
    pub fn button(code: u16, down: bool) -> [InputEvent; 2] {
        [
            event(Device::Mouse, EV_KEY, code, down.into()),
            event(Device::Mouse, EV_SYN, 0, 0),
        ]
    }

    /// Motion by `dx`, `dy` (right and down positive), in the guest's pointer units.
    pub fn motion(&mut self, dx: f64, dy: f64) -> Vec<InputEvent> {
        let x = take(&mut self.motion.0, dx);
        let y = take(&mut self.motion.1, dy);
        let mut events = Vec::new();
        if x != 0 {
            events.push(event(Device::Mouse, EV_REL, REL_X, x));
        }
        if y != 0 {
            events.push(event(Device::Mouse, EV_REL, REL_Y, y));
        }
        if !events.is_empty() {
            events.push(event(Device::Mouse, EV_SYN, 0, 0));
        }
        events
    }

    /// Wheel turns of `dx` and `dy` detents (right and up positive), fractions included.
    pub fn wheel(&mut self, dx: f64, dy: f64) -> Vec<InputEvent> {
        let mut events = Vec::new();
        for (turn, remainder, detents, high, low) in [
            (
                dy,
                &mut self.wheel.1,
                &mut self.detents.1,
                REL_WHEEL_HI_RES,
                REL_WHEEL,
            ),
            (
                dx,
                &mut self.wheel.0,
                &mut self.detents.0,
                REL_HWHEEL_HI_RES,
                REL_HWHEEL,
            ),
        ] {
            let units = take(remainder, turn * 120.0);
            if units == 0 {
                continue;
            }
            events.push(event(Device::Mouse, EV_REL, high, units));
            *detents += units;
            let whole = *detents / 120;
            if whole != 0 {
                *detents -= whole * 120;
                events.push(event(Device::Mouse, EV_REL, low, whole));
            }
        }
        if !events.is_empty() {
            events.push(event(Device::Mouse, EV_SYN, 0, 0));
        }
        events
    }
}

/// Adds `amount` to `remainder` and takes out its whole part.
fn take(remainder: &mut f64, amount: f64) -> i32 {
    *remainder += amount;
    let whole = remainder.trunc();
    *remainder -= whole;
    whole as i32
}

fn event(device: Device, kind: u16, code: u16, value: i32) -> InputEvent {
    InputEvent {
        device,
        kind,
        code,
        value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(identity: u64, phase: Phase, x: f64) -> Touch {
        Touch {
            identity,
            phase,
            x,
            y: 0.0,
        }
    }

    fn values(events: &[InputEvent], code: u16) -> Vec<i32> {
        events
            .iter()
            .filter(|e| e.kind == EV_ABS && e.code == code)
            .map(|e| e.value)
            .collect()
    }

    #[test]
    fn keys_map_letters_modifiers_and_arrows() {
        assert_eq!(key(0x00), Some(30));
        assert_eq!(key(0x37), Some(125));
        assert_eq!(key(0x7e), Some(103));
        assert_eq!(key(0x3f), None);
    }

    #[test]
    fn touches_take_slots_and_release_them() {
        let mut pad = Touchpad::default();
        let first = pad.update(&[
            touch(7, Phase::Touching, 0.5),
            touch(9, Phase::Touching, 1.0),
        ]);
        assert_eq!(values(&first, ABS_MT_TRACKING_ID), vec![1, 2]);
        assert_eq!(values(&first, ABS_MT_POSITION_X), vec![7500, 15000]);
        assert!(
            first
                .iter()
                .any(|e| e.code == BTN_TOOL_DOUBLETAP && e.value == 1)
        );
        let lifted = pad.update(&[touch(7, Phase::Ended, 0.5), touch(9, Phase::Touching, 1.0)]);
        assert_eq!(values(&lifted, ABS_MT_TRACKING_ID), vec![-1]);
        assert!(
            lifted
                .iter()
                .any(|e| e.code == BTN_TOOL_FINGER && e.value == 1)
        );
        assert_eq!(lifted.last().map(|e| e.kind), Some(EV_SYN));
    }

    fn rels(events: &[InputEvent], code: u16) -> Vec<i32> {
        events
            .iter()
            .filter(|e| e.kind == EV_REL && e.code == code)
            .map(|e| e.value)
            .collect()
    }

    #[test]
    fn a_wheel_sends_high_resolution_units_and_whole_detents() {
        let mut mouse = Mouse::default();
        assert_eq!(rels(&mouse.wheel(0.0, 0.5), REL_WHEEL_HI_RES), vec![60]);
        assert_eq!(rels(&mouse.wheel(0.0, 0.5), REL_WHEEL_HI_RES), vec![60]);
        let both = mouse.wheel(0.0, 0.0);
        assert!(both.is_empty());
        let mut mouse = Mouse::default();
        let events = mouse.wheel(-1.0, 1.0);
        assert_eq!(rels(&events, REL_WHEEL), vec![1]);
        assert_eq!(rels(&events, REL_HWHEEL), vec![-1]);
        let mut mouse = Mouse::default();
        mouse.wheel(0.0, 0.5);
        assert_eq!(rels(&mouse.wheel(0.0, 0.5), REL_WHEEL), vec![1]);
    }

    #[test]
    fn motion_keeps_fractions() {
        let mut mouse = Mouse::default();
        assert!(mouse.motion(0.4, 0.0).is_empty());
        assert_eq!(rels(&mouse.motion(0.7, 0.0), REL_X), vec![1]);
    }
}
