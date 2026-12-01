//! `hypervisor-agent input`: replays the hypervisor's `InputEvent`s on a uinput keyboard and a
//! uinput multitouch touchpad, each batch up to its `SYN_REPORT`.

use std::io::{self, Read};

use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, EventType, InputEvent as Event, KeyCode, PropType,
    UinputAbsSetup,
};
use hypervisor_core::protocol::{Device, InputEvent, TOUCHPAD};

pub fn run() -> io::Result<()> {
    let mut keyboard = keyboard()?;
    let mut touchpad = touchpad()?;
    let (mut keys, mut touches) = (Vec::new(), Vec::new());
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
            Device::Touchpad => (&mut touchpad, &mut touches),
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

/// A clickpad with ten touch slots, `TOUCHPAD.0` by `TOUCHPAD.1` units at 100 units per mm.
fn touchpad() -> io::Result<VirtualDevice> {
    let keys: AttributeSet<KeyCode> = [
        KeyCode::BTN_LEFT,
        KeyCode::BTN_TOUCH,
        KeyCode::BTN_TOOL_FINGER,
        KeyCode::BTN_TOOL_DOUBLETAP,
        KeyCode::BTN_TOOL_TRIPLETAP,
        KeyCode::BTN_TOOL_QUADTAP,
        KeyCode::BTN_TOOL_QUINTTAP,
    ]
    .into_iter()
    .collect();
    let properties: AttributeSet<PropType> = [PropType::POINTER, PropType::BUTTONPAD]
        .into_iter()
        .collect();
    let axis = |code, maximum| UinputAbsSetup::new(code, AbsInfo::new(0, 0, maximum, 0, 0, 100));
    let (width, height) = (TOUCHPAD.0 as i32, TOUCHPAD.1 as i32);
    let slots = UinputAbsSetup::new(
        AbsoluteAxisCode::ABS_MT_SLOT,
        AbsInfo::new(0, 0, 9, 0, 0, 0),
    );
    let tracking = UinputAbsSetup::new(
        AbsoluteAxisCode::ABS_MT_TRACKING_ID,
        AbsInfo::new(0, 0, 65535, 0, 0, 0),
    );
    VirtualDevice::builder()?
        .name("hypervisor touchpad")
        .with_keys(&keys)?
        .with_properties(&properties)?
        .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_X, width))?
        .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_Y, height))?
        .with_absolute_axis(&slots)?
        .with_absolute_axis(&tracking)?
        .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_MT_POSITION_X, width))?
        .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_MT_POSITION_Y, height))?
        .build()
}
