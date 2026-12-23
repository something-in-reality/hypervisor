//! An open display's window, titled `<guest> <n>`, and the guest's display as the window shows it.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use dispatch2::{DispatchQueue, MainThreadBound};
use hypervisor_core::display::mode;
use hypervisor_core::log;
use hypervisor_devices::gpu::Display;
use hypervisor_devices::virtio_gpu::MAX_SCANOUTS;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSResponder, NSScreen, NSWindow, NSWindowCollectionBehavior,
    NSWindowDelegate, NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGDisplayCopyAllDisplayModes, CGDisplayMode, CGDisplayScreenSize};
use objc2_foundation::{NSNotification, NSNumber, NSObject, NSObjectProtocol, NSString};

use super::Screens;
use super::input::InputView;
use super::presenter::{Presenter, Target};

const STYLE: NSWindowStyleMask = NSWindowStyleMask::Titled
    .union(NSWindowStyleMask::Closable)
    .union(NSWindowStyleMask::Miniaturizable)
    .union(NSWindowStyleMask::Resizable);

thread_local! {
    /// Each open display's window by its index, on the main thread.
    static WINDOWS: RefCell<[Option<Retained<DisplayWindow>>; MAX_SCANOUTS]> =
        RefCell::new(std::array::from_fn(|_| None));
    /// The top left the next window cascades from; the origin, where none is open, leaves the
    /// first where it was made.
    static CASCADE: Cell<Option<CGPoint>> = const { Cell::new(None) };
}

fn window(index: usize) -> Option<Retained<DisplayWindow>> {
    WINDOWS.with_borrow(|windows| windows.get(index)?.clone())
}

/// Display `index`'s view, while it has a window.
pub(super) fn view(index: usize) -> Option<Retained<InputView>> {
    window(index)?.contentView()?.downcast().ok()
}

/// The key window's view.
pub(super) fn key_view() -> Option<Retained<InputView>> {
    let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
    app.keyWindow()?.contentView()?.downcast().ok()
}

/// The screen a new window opens on: the screen with the key window, or with the menu bar
/// (`mainScreen`).
fn placed_on(mtm: MainThreadMarker) -> Option<Retained<NSScreen>> {
    NSScreen::mainScreen(mtm).or_else(|| NSScreen::screens(mtm).firstObject())
}

/// Makes display `index`'s window, its view showing a new presenter's layer whose frames number
/// on from `staged`, as macOS places a document window: its content two thirds of the visible
/// frame of its screen, centred, and each further window cascaded from the last. Returns the
/// presenter and the display's mode, or `None` if the Mac has no screen; the window is not shown until
/// [`show`].
pub(super) fn open(
    mtm: MainThreadMarker,
    screens: &Screens,
    index: usize,
    staged: u64,
) -> Option<(Arc<Presenter>, Display)> {
    let screen = placed_on(mtm)?;
    let (frame, visible) = (screen.frame(), screen.visibleFrame());
    let size = CGSize::new(
        (visible.size.width * 2.0 / 3.0).round(),
        (visible.size.height * 2.0 / 3.0).round(),
    );
    // Relative to the screen's origin, as the initializer given a screen takes it: without one
    // the rectangle is constrained to the main screen.
    let origin = CGPoint::new(
        visible.origin.x - frame.origin.x + ((visible.size.width - size.width) / 2.0).round(),
        visible.origin.y - frame.origin.y + ((visible.size.height - size.height) / 2.0).round(),
    );
    let window = DisplayWindow::alloc(mtm).set_ivars(Ivars {
        screens: screens.clone(),
        index,
        transition: Cell::new(false),
    });
    let window: Retained<DisplayWindow> = unsafe {
        msg_send![
            super(window),
            initWithContentRect: CGRect::new(origin, size),
            styleMask: STYLE,
            backing: NSBackingStoreType::Buffered,
            defer: false,
            screen: Some(&*screen),
        ]
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setRestorable(false);
    window.setTitle(&NSString::from_str(&format!("{} {index}", screens.guest())));
    window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
    // Each display a window of its own, whatever the owner's preference for tabs.
    window.setTabbingMode(NSWindowTabbingMode::Disallowed);
    // The first window cascades from its own top left, which leaves it in place on its screen;
    // each next one from the point the last returned.
    let from = CASCADE.get().unwrap_or_else(|| {
        let frame = window.frame();
        CGPoint::new(frame.origin.x, frame.origin.y + frame.size.height)
    });
    CASCADE.set(Some(window.cascadeTopLeftFromPoint(from)));

    let target = Target::Layer {
        scale: window.backingScaleFactor(),
        refresh: window
            .screen()
            .map_or(60, |screen| screen.maximumFramesPerSecond().max(1) as u32),
    };
    let presenter = Presenter::new(index, target, staged);
    let view = InputView::new(mtm, screens.clone(), index);
    view.setWantsLayer(true);
    view.setLayer(presenter.layer().map(|layer| &**layer));
    window.setContentView(Some(&view));
    let mode = window.display()?;
    view.request_refresh(mode.refresh as f32);
    window.setDelegate(Some(ProtocolObject::from_ref(&*window)));
    if let Some(screen) = window.screen() {
        // A panel with an adaptive refresh rate slows down while its picture is still, and the
        // first frame after a pause waits for its slow refresh.
        log!(
            "display {index} is on {}, refreshed every {:.1} to {:.1} ms",
            screen.localizedName(),
            screen.minimumRefreshInterval() * 1e3,
            screen.maximumRefreshInterval() * 1e3
        );
    }
    WINDOWS.with_borrow_mut(|windows| windows[index] = Some(window));
    Some((presenter, mode))
}

/// Shows display `index`'s window in front of every app's, with the focus if `activate`.
pub(super) fn show(mtm: MainThreadMarker, index: usize, activate: bool) {
    let Some(window) = window(index) else {
        return;
    };
    window.orderFrontRegardless();
    if activate {
        window.makeKeyAndOrderFront(None);
        crate::app::activate(&NSApplication::sharedApplication(mtm));
    }
}

/// Closes display `index`'s window, as its close button does; `false` when it has none. The
/// delegate is told (`windowWillClose:`), which closes the display.
pub(super) fn close(_: MainThreadMarker, index: usize) -> bool {
    let Some(window) = window(index) else {
        return false;
    };
    window.close();
    true
}

/// Forgets display `index`'s window, which is closing.
pub(super) fn closed(mtm: MainThreadMarker, index: usize) {
    let (closing, open) = WINDOWS.with_borrow_mut(|windows| {
        let closing = windows[index].take();
        (closing, windows.iter().any(Option::is_some))
    });
    let Some(closing) = closing else {
        return;
    };
    // Released once the close is over, which the window is still told of: a key window resigns.
    let closing = MainThreadBound::new(closing, mtm);
    DispatchQueue::main().exec_async(move || drop(closing));
    if !open {
        CASCADE.set(None);
    }
}

/// The screen's CoreGraphics display.
fn screen_number(screen: &NSScreen) -> u32 {
    screen
        .deviceDescription()
        .objectForKey(&NSString::from_str("NSScreenNumber"))
        .and_then(|number| number.downcast::<NSNumber>().ok())
        .map_or(0, |number| number.unsignedIntValue())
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
    /// Whether the window is entering or leaving full screen, which resizes it in steps.
    transition: Cell<bool>,
}

define_class!(
    /// A display's window, and its own delegate. The display's mode follows its content, its close is
    /// the display's, and the guest has the keyboard while it is key.
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub(super) struct DisplayWindow;

    unsafe impl NSObjectProtocol for DisplayWindow {}

    unsafe impl NSWindowDelegate for DisplayWindow {
        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _: &NSNotification) {
            if !self.inLiveResize() && !self.ivars().transition.get() {
                self.settled();
            }
        }

        #[unsafe(method(windowDidEndLiveResize:))]
        fn window_did_end_live_resize(&self, _: &NSNotification) {
            self.settled();
        }

        #[unsafe(method(windowWillEnterFullScreen:))]
        fn window_will_enter_full_screen(&self, _: &NSNotification) {
            self.ivars().transition.set(true);
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn window_did_enter_full_screen(&self, _: &NSNotification) {
            self.settled();
        }

        #[unsafe(method(windowDidFailToEnterFullScreen:))]
        fn window_did_fail_to_enter_full_screen(&self, _: &NSWindow) {
            self.settled();
        }

        #[unsafe(method(windowWillExitFullScreen:))]
        fn window_will_exit_full_screen(&self, _: &NSNotification) {
            self.ivars().transition.set(true);
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn window_did_exit_full_screen(&self, _: &NSNotification) {
            self.settled();
        }

        #[unsafe(method(windowDidFailToExitFullScreen:))]
        fn window_did_fail_to_exit_full_screen(&self, _: &NSWindow) {
            self.settled();
        }

        #[unsafe(method(windowDidChangeScreen:))]
        fn window_did_change_screen(&self, _: &NSNotification) {
            self.settled();
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing_properties(&self, _: &NSNotification) {
            self.settled();
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _: &NSNotification) {
            self.ivars().screens.take_keys();
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _: &NSNotification) {
            self.ivars().screens.release_keys();
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _: &NSNotification) {
            self.ivars().screens.closed(self.mtm(), self.ivars().index);
        }
    }
);

impl DisplayWindow {
    /// The content as the guest's display: its share of the screen's [`mode`] in pixels and of the panel
    /// in millimetres, and the screen's refresh rate. `None` while the window is on no screen, as when
    /// the Mac's last one is unplugged.
    fn display(&self) -> Option<Display> {
        let (screen, view) = (self.screen()?, self.contentView()?);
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
        Some(Display {
            pixels,
            millimetres: (
                share(content.width, frame.width, panel.width),
                share(content.height, frame.height, panel.height),
            ),
            refresh: screen.maximumFramesPerSecond().max(1) as u32,
        })
    }

    /// The window's size is settled: the display's mode is its content, and the layer follows its scale.
    /// On no screen, the display keeps its mode.
    fn settled(&self) {
        let Ivars {
            screens,
            index,
            transition,
        } = self.ivars();
        transition.set(false);
        if let Some(screen) = screens.screen(*index)
            && let Some(layer) = screen.presenter.layer()
        {
            layer.setContentsScale(self.backingScaleFactor());
        }
        if let Some(mode) = self.display() {
            screens.change(*index, mode);
        }
    }
}
