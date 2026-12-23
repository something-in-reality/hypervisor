//! `hypervisor-agent input`: replays the hypervisor's `InputEvent`s on a uinput keyboard and a
//! uinput absolute pointer, each batch up to its `SYN_REPORT`.

use std::io;

use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, InputEvent as Event, KeyCode, RelativeAxisCode,
    UinputAbsSetup,
};
use hypervisor_core::input::EV_SYN;
use hypervisor_core::protocol::{Device, POINTER, batches};

pub fn run() -> io::Result<()> {
    let mut keyboard = keyboard()?;
    let mut pointer = pointer()?;
    for batch in batches(io::stdin().lock()) {
        let batch = batch?;
        let device = match batch[0].device {
            Device::Keyboard => &mut keyboard,
            Device::Pointer => &mut pointer,
        };
        // `emit` ends the batch with a report of its own.
        let events = batch.iter().filter(|event| event.kind != EV_SYN);
        let events: Vec<_> = events
            .map(|event| Event::new(event.kind, event.code, event.value))
            .collect();
        device.emit(&events)?;
    }
    Ok(())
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
