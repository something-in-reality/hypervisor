//! A display's window: borderless over its Mac screen, or an ordinary one while macOS has the
//! keyboard and pointer; and the guest's display as the window shows it.

use hypervisor_core::display::mode;
use hypervisor_devices::gpu::Display;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSMainMenuWindowLevel, NSNormalWindowLevel, NSResponder, NSScreen,
    NSWindow, NSWindowCollectionBehavior, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGDisplayCopyAllDisplayModes, CGDisplayMode, CGDisplayScreenSize};
use objc2_foundation::{NSNotification, NSNumber, NSObject, NSObjectProtocol, NSString};

use super::Screens;

/// Makes the window cover its screen, menu bar and Dock included.
pub(super) fn cover(window: &NSWindow) {
    let Some(screen) = window.screen() else {
        return;
    };
    window.setStyleMask(NSWindowStyleMask::Borderless);
    window.setLevel(NSMainMenuWindowLevel + 1);
    // On the Space the screen shows, a full-screen app's included; on another the window is never
    // composited and no frame reaches the screen.
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    window.setFrame_display(screen.frame(), true);
}

/// Makes the window an ordinary one, two thirds of its screen.
pub(super) fn uncover(window: &NSWindow) {
    let Some(screen) = window.screen() else {
        return;
    };
    let visible = screen.visibleFrame();
    let size = CGSize::new(
        visible.size.width * 2.0 / 3.0,
        visible.size.height * 2.0 / 3.0,
    );
    let origin = CGPoint::new(
        visible.origin.x + (visible.size.width - size.width) / 2.0,
        visible.origin.y + (visible.size.height - size.height) / 2.0,
    );
    window.setCollectionBehavior(NSWindowCollectionBehavior::Default);
    window.setStyleMask(
        NSWindowStyleMask::Titled
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable,
    );
    window.setLevel(NSNormalWindowLevel);
    window.setFrame_display(CGRect::new(origin, size), true);
}

define_class!(
    /// A display's window: borderless while it covers its screen, and able to take the keyboard
    /// all the same.
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    pub(super) struct DisplayWindow;

    impl DisplayWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }
    }
);

impl DisplayWindow {
    pub(super) fn new(mtm: MainThreadMarker, frame: CGRect) -> Retained<Self> {
        unsafe {
            msg_send![
                Self::alloc(mtm),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        }
    }
}

/// The screen's CoreGraphics display.
pub(super) fn screen_number(screen: &NSScreen) -> u32 {
    screen
        .deviceDescription()
        .objectForKey(&NSString::from_str("NSScreenNumber"))
        .and_then(|number| number.downcast::<NSNumber>().ok())
        .map_or(0, |number| number.unsignedIntValue())
}

/// The window's content as the guest's display: its share of the screen's [`mode`] in pixels and
/// of the panel in millimetres, and the screen's refresh rate.
pub(super) fn display(window: &NSWindow) -> Display {
    let (Some(screen), Some(view)) = (window.screen(), window.contentView()) else {
        return Display {
            pixels: (0, 0),
            millimetres: (0, 0),
            refresh: 60,
        };
    };
    let number = screen_number(&screen);
    let frame = screen.frame().size;
    let backing = screen.convertRectToBacking(screen.frame()).size;
    let backing = (backing.width as u32, backing.height as u32);
    let grid = mode(backing, native_pixels(number));
    let content = view.bounds().size;
    let share = |part: f64, whole: f64, of: f64| (of * part / whole.max(1.0)).round() as u32;
    let pixels = (
        share(content.width, frame.width, grid.0 as f64),
        share(content.height, frame.height, grid.1 as f64),
    );
    let panel = CGDisplayScreenSize(number);
    Display {
        pixels,
        millimetres: (
            share(content.width, frame.width, panel.width),
            share(content.height, frame.height, panel.height),
        ),
        refresh: screen.maximumFramesPerSecond().max(1) as u32,
    }
}

/// The panel's native mode in pixels: the display mode macOS marks native
/// (`kDisplayModeNativeFlag`).
fn native_pixels(display: u32) -> Option<(u32, u32)> {
    const NATIVE: u32 = 0x0200_0000;
    // No options: the modes the display offers.
    let modes = unsafe { CGDisplayCopyAllDisplayModes(display, None) }?;
    // The array holds display modes.
    let modes = unsafe { modes.cast_unchecked::<CGDisplayMode>() };
    modes
        .iter()
        .find(|mode| CGDisplayMode::io_flags(Some(mode)) & NATIVE != 0)
        .map(|mode| {
            (
                CGDisplayMode::pixel_width(Some(&mode)) as u32,
                CGDisplayMode::pixel_height(Some(&mode)) as u32,
            )
        })
}

pub(super) struct Ivars {
    screens: Screens,
    index: usize,
}

define_class!(
    /// Reports a display window's new size in pixels.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub(super) struct WindowDelegate;

    unsafe impl NSObjectProtocol for WindowDelegate {}

    unsafe impl NSWindowDelegate for WindowDelegate {
        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, notification: &NSNotification) {
            self.resized(notification);
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing_properties(&self, notification: &NSNotification) {
            self.resized(notification);
        }
    }
);

impl WindowDelegate {
    pub(super) fn new(mtm: MainThreadMarker, screens: Screens, index: usize) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars { screens, index });
        unsafe { msg_send![super(this), init] }
    }

    fn resized(&self, notification: &NSNotification) {
        let Some(window) = notification
            .object()
            .and_then(|object| object.downcast::<NSWindow>().ok())
        else {
            return;
        };
        let Ivars { screens, index } = self.ivars();
        let screen = &screens.0.screens[*index];
        if let Some(layer) = screen.presenter.layer() {
            layer.setContentsScale(window.backingScaleFactor());
        }
        let size = display(&window);
        if std::mem::replace(&mut *screen.size.lock().unwrap(), size) != size
            && let Some(resized) = &*screen.resized.lock().unwrap()
        {
            resized(size);
        }
    }
}
