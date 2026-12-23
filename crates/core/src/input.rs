//! The Mac's keyboard and pointer as the guest's evdev devices: key codes, and an absolute pointer
//! whose position is the Mac cursor's over the guest's displays, with a mouse's buttons and
//! high-resolution wheels.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::protocol::{Device, InputEvent, POINTER};

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const BTN_SIDE: u16 = 0x113;
pub const BTN_EXTRA: u16 = 0x114;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;
pub const REL_WHEEL_HI_RES: u16 = 0x0b;
pub const REL_HWHEEL_HI_RES: u16 = 0x0c;
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;

/// The Linux key code (`KEY_*`) of a Mac virtual key code (`kVK_*`).
fn key(mac: u16) -> Option<u16> {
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

/// Caps Lock's Mac virtual key code.
const CAPS_LOCK: u16 = 0x39;

/// The modifier keys' Mac virtual key codes with their device-dependent flags in
/// `NSEvent.modifierFlags`.
const MODIFIERS: [(u16, usize); 8] = [
    (0x3b, 0x0001), // Control
    (0x38, 0x0002), // Shift
    (0x3c, 0x0004), // right Shift
    (0x37, 0x0008), // Command
    (0x36, 0x0010), // right Command
    (0x3a, 0x0020), // Option
    (0x3d, 0x0040), // right Option
    (0x3e, 0x2000), // right Control
];

/// The guest's keyboard as a window's key events drive it, by Mac virtual key code: the keys it
/// holds down. Each method returns the events that bring the guest's device to the new state,
/// none where it is there already.
#[derive(Default)]
pub struct Keyboard {
    /// The Linux codes of the keys held down.
    held: BTreeSet<u16>,
}

impl Keyboard {
    /// Key `mac` goes down or up. A key the guest's keyboard lacks sends nothing.
    pub fn key(&mut self, mac: u16, down: bool) -> Vec<InputEvent> {
        let Some(code) = key(mac) else {
            return Vec::new();
        };
        let changed = if down {
            self.held.insert(code)
        } else {
            self.held.remove(&code)
        };
        if changed {
            press(code, down).into()
        } else {
            Vec::new()
        }
    }

    /// Modifier key `mac` changed, after which the modifiers held are `flags`
    /// (`NSEvent.modifierFlags`). Caps Lock, which macOS reports once a toggle, is pressed and
    /// released.
    pub fn modifier(&mut self, mac: u16, flags: usize) -> Vec<InputEvent> {
        if mac == CAPS_LOCK {
            return [self.key(mac, true), self.key(mac, false)].concat();
        }
        match MODIFIERS.iter().find(|(key, _)| *key == mac) {
            Some((_, flag)) => self.key(mac, flags & flag != 0),
            None => Vec::new(),
        }
    }

    /// Releases every key held.
    pub fn release(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.held)
            .into_iter()
            .flat_map(|code| press(code, false))
            .collect()
    }
}

/// A key's press (`true`) or release on the keyboard, with its `SYN_REPORT`.
fn press(code: u16, down: bool) -> [InputEvent; 2] {
    [
        event(Device::Keyboard, EV_KEY, code, down.into()),
        event(Device::Keyboard, EV_SYN, 0, 0),
    ]
}

/// A display's output in the guest's compositor: where its layout puts the display, in logical
/// pixels, as the guest's session reports it (`hypervisor-agent session`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    pub display: usize,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// The display an output of the guest's compositor is, by its model: the name in the display's
/// EDID, `<guest> <n>`, whose last word is the display's index (`devices::gpu`).
pub fn display_named(model: &str) -> Option<usize> {
    model.rsplit_once(' ')?.1.parse().ok()
}

/// The pointer: the Mac cursor's position over the guest's displays, a mouse's buttons 1 to 5,
/// and wheels in high-resolution units (120 a detent) with the detents they add up to.
#[derive(Default)]
pub struct Pointer {
    /// Wheel turns not yet sent: fractions of a unit.
    wheel: (f64, f64),
    /// High-resolution units sent since the last whole detent.
    detents: (i32, i32),
}

impl Pointer {
    /// The pointer at `x`, `y` of display `index`, each from 0 at the display's left or top to 1.
    ///
    /// A compositor maps an absolute pointer's axes over its layout's bounding box, so the point
    /// is placed by display `index`'s output in `layout` and given as its share of the box. A
    /// display without an output in `layout` (its session has not reported it) is taken to be
    /// the whole box, which it is when it is the one display.
    pub fn position(layout: &[Output], index: usize, x: f64, y: f64) -> [InputEvent; 3] {
        let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
        let edges = |start: fn(&Output) -> i32, length: fn(&Output) -> u32| {
            let low = layout.iter().map(start).min()?;
            let high = layout
                .iter()
                .map(|output| i64::from(start(output)) + i64::from(length(output)))
                .max()?;
            Some((f64::from(low), high as f64 - f64::from(low)))
        };
        let placed = layout
            .iter()
            .find(|output| output.display == index)
            .zip(edges(|o| o.x, |o| o.width))
            .zip(edges(|o| o.y, |o| o.height));
        let (x, y) = match placed {
            Some(((output, (left, width)), (top, height))) => (
                (f64::from(output.x) + x * f64::from(output.width) - left) / width.max(1.0),
                (f64::from(output.y) + y * f64::from(output.height) - top) / height.max(1.0),
            ),
            None => (x, y),
        };
        let axis = |share: f64| {
            let units = f64::from(POINTER) + 1.0;
            ((share * units) as i32).clamp(0, POINTER)
        };
        [
            event(Device::Pointer, EV_ABS, ABS_X, axis(x)),
            event(Device::Pointer, EV_ABS, ABS_Y, axis(y)),
            event(Device::Pointer, EV_SYN, 0, 0),
        ]
    }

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
            event(Device::Pointer, EV_KEY, code, down.into()),
            event(Device::Pointer, EV_SYN, 0, 0),
        ]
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
            events.push(event(Device::Pointer, EV_REL, high, units));
            *detents += units;
            let whole = *detents / 120;
            if whole != 0 {
                *detents -= whole * 120;
                events.push(event(Device::Pointer, EV_REL, low, whole));
            }
        }
        if !events.is_empty() {
            events.push(event(Device::Pointer, EV_SYN, 0, 0));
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
    use proptest::prelude::*;

    use super::*;

    fn values(events: &[InputEvent], kind: u16, code: u16) -> Vec<i32> {
        events
            .iter()
            .filter(|e| e.kind == kind && e.code == code)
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

    const COMMAND: u16 = 0x37;
    const RIGHT_COMMAND: u16 = 0x36;
    const J: u16 = 0x26;
    const COMMAND_FLAG: usize = 0x0008;

    /// The keys pressed (`true`) and released, in order.
    fn keys(events: &[InputEvent]) -> Vec<(u16, bool)> {
        assert!(events.iter().all(|e| e.device == Device::Keyboard));
        events
            .iter()
            .filter(|e| e.kind == EV_KEY)
            .map(|e| (e.code, e.value == 1))
            .collect()
    }

    #[test]
    fn a_key_pressed_with_command_is_released_at_its_own_key_up() {
        let mut keyboard = Keyboard::default();
        let events = [
            keyboard.modifier(COMMAND, COMMAND_FLAG),
            keyboard.key(J, true),
            keyboard.key(J, false),
            keyboard.key(J, true),
            keyboard.key(J, false),
            keyboard.modifier(COMMAND, 0),
        ]
        .concat();
        assert_eq!(
            keys(&events),
            [
                (125, true),
                (36, true),
                (36, false),
                (36, true),
                (36, false),
                (125, false)
            ]
        );
    }

    #[test]
    fn a_key_held_longer_than_command_stays_held_until_its_key_up() {
        let mut keyboard = Keyboard::default();
        keyboard.modifier(COMMAND, COMMAND_FLAG);
        keyboard.key(J, true);
        assert_eq!(keys(&keyboard.modifier(COMMAND, 0)), [(125, false)]);
        assert_eq!(keys(&keyboard.key(J, false)), [(36, false)]);
        assert!(keyboard.release().is_empty());
    }

    #[test]
    fn each_command_key_is_held_by_its_own_flag() {
        let mut keyboard = Keyboard::default();
        keyboard.modifier(COMMAND, COMMAND_FLAG);
        assert_eq!(
            keys(&keyboard.modifier(RIGHT_COMMAND, COMMAND_FLAG | 0x0010)),
            [(126, true)]
        );
        assert_eq!(keys(&keyboard.modifier(COMMAND, 0x0010)), [(125, false)]);
        assert_eq!(keys(&keyboard.modifier(RIGHT_COMMAND, 0)), [(126, false)]);
    }

    #[test]
    fn a_release_lifts_every_key_and_a_late_key_up_sends_nothing() {
        let mut keyboard = Keyboard::default();
        keyboard.modifier(COMMAND, COMMAND_FLAG);
        keyboard.key(J, true);
        assert_eq!(keys(&keyboard.release()), [(36, false), (125, false)]);
        assert!(keyboard.key(J, false).is_empty());
        assert!(keyboard.modifier(COMMAND, 0).is_empty());
    }

    #[test]
    fn caps_lock_is_pressed_and_released_at_each_toggle() {
        let mut keyboard = Keyboard::default();
        for flags in [0x1_0000, 0] {
            assert_eq!(
                keys(&keyboard.modifier(CAPS_LOCK, flags)),
                [(58, true), (58, false)]
            );
        }
        assert!(keyboard.release().is_empty());
    }

    fn output(display: usize, x: i32, y: i32, width: u32, height: u32) -> Output {
        Output {
            display,
            x,
            y,
            width,
            height,
        }
    }

    fn axes(events: &[InputEvent]) -> (i32, i32) {
        (
            values(events, EV_ABS, ABS_X)[0],
            values(events, EV_ABS, ABS_Y)[0],
        )
    }

    #[test]
    fn an_output_is_its_display_by_its_model() {
        assert_eq!(display_named("dev 0"), Some(0));
        assert_eq!(display_named("a-long-gues 15"), Some(15));
        assert_eq!(display_named("dev"), None);
        assert_eq!(display_named("Color LCD"), None);
    }

    #[test]
    fn one_display_spans_the_axes_with_or_without_its_output() {
        for layout in [vec![], vec![output(0, 0, 0, 1512, 982)]] {
            let centre = Pointer::position(&layout, 0, 0.5, 0.5);
            assert_eq!(axes(&centre), (32768, 32768));
            assert_eq!(centre[2].kind, EV_SYN);
            assert_eq!(
                axes(&Pointer::position(&layout, 0, 1.0, 1.0)),
                (POINTER, POINTER)
            );
        }
    }

    #[test]
    fn the_pointer_is_placed_by_its_output_in_the_layout() {
        // Display 1 left of display 0, at another scale, its top 200 lower: the box is
        // 2000x1000 logical pixels from -1000,0.
        let layout = [
            output(0, 0, 0, 1000, 1000),
            output(1, -1000, 200, 1000, 500),
        ];
        // Display 1's top left is the box's left, a fifth of the way down.
        assert_eq!(axes(&Pointer::position(&layout, 1, 0.0, 0.0)), (0, 13107));
        // Display 0's centre is three quarters across, halfway down.
        assert_eq!(
            axes(&Pointer::position(&layout, 0, 0.5, 0.5)),
            (49152, 32768)
        );
        // A display the layout does not have spans the axes.
        assert_eq!(
            axes(&Pointer::position(&layout, 2, 0.25, 0.25)),
            (16384, 16384)
        );
    }

    #[test]
    fn a_wheel_sends_high_resolution_units_and_whole_detents() {
        let mut pointer = Pointer::default();
        let hi_res = |events: &[InputEvent]| values(events, EV_REL, REL_WHEEL_HI_RES);
        assert_eq!(hi_res(&pointer.wheel(0.0, 0.5)), vec![60]);
        assert_eq!(hi_res(&pointer.wheel(0.0, 0.5)), vec![60]);
        assert!(pointer.wheel(0.0, 0.0).is_empty());
        let mut pointer = Pointer::default();
        let events = pointer.wheel(-1.0, 1.0);
        assert_eq!(values(&events, EV_REL, REL_WHEEL), vec![1]);
        assert_eq!(values(&events, EV_REL, REL_HWHEEL), vec![-1]);
        let mut pointer = Pointer::default();
        pointer.wheel(0.0, 0.5);
        assert_eq!(values(&pointer.wheel(0.0, 0.5), EV_REL, REL_WHEEL), vec![1]);
    }

    fn layout() -> impl Strategy<Value = Vec<Output>> {
        proptest::collection::vec(
            (-4000i32..4000, -4000i32..4000, 1u32..4000, 1u32..4000),
            1..5,
        )
        .prop_map(|places| {
            places
                .into_iter()
                .enumerate()
                .map(|(display, (x, y, width, height))| output(display, x, y, width, height))
                .collect()
        })
    }

    proptest! {
        /// A point of a display is where the compositor maps the axes over its layout's bounding
        /// box: on that display's output, to within a unit of the axes.
        #[test]
        fn a_point_lands_on_its_display_s_output(
            layout in layout(),
            pick in any::<prop::sample::Index>(),
            x in 0.0f64..=1.0,
            y in 0.0f64..=1.0,
        ) {
            let output = layout[pick.index(layout.len())];
            let (ax, ay) = axes(&Pointer::position(&layout, output.display, x, y));
            let left = layout.iter().map(|o| o.x).min().unwrap();
            let top = layout.iter().map(|o| o.y).min().unwrap();
            let right = layout.iter().map(|o| i64::from(o.x) + i64::from(o.width)).max().unwrap();
            let bottom = layout.iter().map(|o| i64::from(o.y) + i64::from(o.height)).max().unwrap();
            let units = f64::from(POINTER) + 1.0;
            // The compositor's mapping of an axis value to the layout, as libinput's.
            let at = |value: i32, low: i32, span: i64| f64::from(low) + f64::from(value) * span as f64 / units;
            let (px, py) = (at(ax, left, right - i64::from(left)), at(ay, top, bottom - i64::from(top)));
            let slack = |span: i64| span as f64 / units + 1e-6;
            let (sx, sy) = (slack(right - i64::from(left)), slack(bottom - i64::from(top)));
            prop_assert!(px >= f64::from(output.x) - sx);
            prop_assert!(px <= f64::from(output.x) + f64::from(output.width) + sx);
            prop_assert!(py >= f64::from(output.y) - sy);
            prop_assert!(py <= f64::from(output.y) + f64::from(output.height) + sy);
        }
    }
}
