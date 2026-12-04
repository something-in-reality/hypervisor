//! `hypervisor-agent input`: replays the hypervisor's `InputEvent`s on a uinput keyboard and a
//! uinput absolute pointer, each batch up to its `SYN_REPORT`.

use std::io::{self, Read};

use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, EventType, InputEvent as Event, KeyCode,
    RelativeAxisCode, UinputAbsSetup,
};
use hypervisor_core::protocol::{Device, InputEvent, POINTER};

pub fn run() -> io::Result<()> {
    let mut keyboard = keyboard()?;
    let mut pointer = pointer()?;
    let (mut keys, mut motions) = (Vec::new(), Vec::new());
    let mut stdin = io::stdin().lock();
    let mut bytes = [0; InputEvent::SIZE];
    loop {
        match stdin.read_exact(&mut bytes) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error),
        }
        let Some(event) = InputEvent::decode(&bytes) else {
            continue;
        };
        let (device, batch) = match event.device {
            Device::Keyboard => (&mut keyboard, &mut keys),
            Device::Pointer => (&mut pointer, &mut motions),
        };
        if event.kind == EventType::SYNCHRONIZATION.0 {
            device.emit(batch)?;
            batch.clear();
        } else {
            batch.push(Event::new(event.kind, event.code, event.value));
        }
    }
}

/// A keyboard with every key code up to `KEY_MICMUTE`.
fn keyboard() -> io::Result<VirtualDevice> {
    let keys: AttributeSet<KeyCode> = (1..=KeyCode::KEY_MICMUTE.0).map(KeyCode::new).collect();
    VirtualDevice::builder()?
        .name("hypervisor keyboard")
        .with_keys(&keys)?
        .build()
}

/// An absolute pointer whose axes the compositor maps over its layout, with five buttons and vertical and
/// horizontal wheels in high resolution: the Mac's cursor, as a compositor's pointer.
fn pointer() -> io::Result<VirtualDevice> {
    let keys: AttributeSet<KeyCode> = [
        KeyCode::BTN_LEFT,
        KeyCode::BTN_RIGHT,
        KeyCode::BTN_MIDDLE,
        KeyCode::BTN_SIDE,
        KeyCode::BTN_EXTRA,
    ]
    .into_iter()
    .collect();
    let wheels: AttributeSet<RelativeAxisCode> = [
        RelativeAxisCode::REL_WHEEL,
        RelativeAxisCode::REL_HWHEEL,
        RelativeAxisCode::REL_WHEEL_HI_RES,
        RelativeAxisCode::REL_HWHEEL_HI_RES,
    ]
    .into_iter()
    .collect();
    let axis = |code| UinputAbsSetup::new(code, AbsInfo::new(0, 0, POINTER, 0, 0, 0));
    VirtualDevice::builder()?
        .name("hypervisor pointer")
        .with_keys(&keys)?
        .with_relative_axes(&wheels)?
        .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_X))?
        .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_Y))?
        .build()
}
