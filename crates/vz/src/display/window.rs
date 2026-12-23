//! An open display's window: an ordinary one, titled `<guest> <n>`, resizable, with macOS's own
//! full screen; and the guest's display as the window shows it.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use dispatch2::{DispatchQueue, MainThreadBound};
use hypervisor_core::display::mode;
use hypervisor_core::input;
use hypervisor_devices::gpu::Display;
use hypervisor_devices::virtio_gpu::MAX_SCANOUTS;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationPresentationOptions, NSBackingStoreType, NSScreen, NSWindow,
    NSWindowCollectionBehavior, NSWindowDelegate, NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGDisplayBounds, CGDisplayCopyAllDisplayModes, CGDisplayMode, CGDisplayScreenSize,
};
use objc2_foundation::{NSNotification, NSNumber, NSObject, NSObjectProtocol, NSString};

use super::Screens;
use super::input::InputView;
use super::presenter::{Presenter, Target};

/// An open display's window, its view and its delegate.
struct Window {
    window: Retained<NSWindow>,
    view: Retained<InputView>,
    /// Held here: a window holds its delegate weakly.
    _delegate: Retained<WindowDelegate>,
}

thread_local! {
    /// Each open display's window by its index, on the main thread.
    static WINDOWS: RefCell<[Option<Window>; MAX_SCANOUTS]> =
        RefCell::new(std::array::from_fn(|_| None));
    /// The top left the next window cascades from; the origin, where none is open, leaves the
    /// first where it was made.
    static CASCADE: Cell<Option<CGPoint>> = const { Cell::new(None) };
}

/// Display `index`'s view, while it has a window.
pub(super) fn view(index: usize) -> Option<Retained<InputView>> {
    WINDOWS.with_borrow(|windows| Some(windows.get(index)?.as_ref()?.view.clone()))
}

fn window(index: usize) -> Option<Retained<NSWindow>> {
    WINDOWS.with_borrow(|windows| Some(windows.get(index)?.as_ref()?.window.clone()))
}

/// The screen a new window opens on: the screen with the key window, or with the menu bar
/// (`mainScreen`).
fn placed_on(mtm: MainThreadMarker) -> Retained<NSScreen> {
    NSScreen::mainScreen(mtm)
        .or_else(|| NSScreen::screens(mtm).firstObject())
        .expect("a screen")
}

/// Makes display `index`'s window, its view showing a new presenter's layer whose frames number
/// on from `staged`, as macOS places a document window: its content two thirds of the visible
/// frame of its screen, centred, and each further window cascaded from the last. Returns the
/// presenter and the display's mode; the window is not shown until [`show`].
pub(super) fn open(
    mtm: MainThreadMarker,
    screens: &Screens,
    index: usize,
    staged: u64,
) -> (Arc<Presenter>, Display) {
    let screen = placed_on(mtm);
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
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer_screen(
            NSWindow::alloc(mtm),
            CGRect::new(origin, size),
            style,
            NSBackingStoreType::Buffered,
            false,
            Some(&screen),
        )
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
    let mode = display(&window);
    view.request_refresh(mode.refresh as f32);
    let delegate = WindowDelegate::new(mtm, screens.clone(), index);
    window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    if let Some(screen) = window.screen() {
        // A panel with an adaptive refresh rate slows down while its picture is still, and the
        // first frame after a pause waits for its slow refresh.
        eprintln!(
            "display {index} is on {}, refreshed every {:.1} to {:.1} ms",
            screen.localizedName(),
            screen.minimumRefreshInterval() * 1e3,
            screen.maximumRefreshInterval() * 1e3
        );
    }
    WINDOWS.with_borrow_mut(|windows| {
        windows[index] = Some(Window {
            window,
            view,
            _delegate: delegate,
        });
    });
    (presenter, mode)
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
    // The window and its delegate are released once the close is over, which the delegate is still
    // told of: a key window resigns.
    let closing = MainThreadBound::new(closing, mtm);
    DispatchQueue::main().exec_async(move || drop(closing));
    if !open {
        CASCADE.set(None);
    }
}

fn is_full_screen(window: &NSWindow) -> bool {
    window.styleMask().contains(NSWindowStyleMask::FullScreen)
}

/// How the Mac's menu bar and Dock behave in full screen: away while the guest has the pointer, and
/// otherwise shown at the screen's edges.
fn full_screen_options(held: bool) -> NSApplicationPresentationOptions {
    type Options = NSApplicationPresentationOptions;
    Options::FullScreen
        | match held {
            true => Options::HideDock | Options::HideMenuBar | Options::DisableProcessSwitching,
            false => Options::AutoHideDock | Options::AutoHideMenuBar,
        }
}

/// The guest has the keyboard, if `taken`, or the Mac has: in full screen the pointer goes with it.
pub(super) fn present(mtm: MainThreadMarker, taken: bool) {
    let app = NSApplication::sharedApplication(mtm);
    let full_screen = app
        .keyWindow()
        .is_some_and(|window| is_full_screen(&window));
    let options = match full_screen {
        true => full_screen_options(taken),
        false => NSApplicationPresentationOptions::Default,
    };
    if app.presentationOptions() != options {
        app.setPresentationOptions(options);
    }
}

/// The screens that the pointer stays on while the guest has the keyboard: those that show the guest
/// in full screen, if the key window is one of them.
pub(super) fn held(mtm: MainThreadMarker) -> Vec<input::Screen> {
    let key = NSApplication::sharedApplication(mtm).keyWindow();
    if !key.is_some_and(|window| is_full_screen(&window)) {
        return Vec::new();
    }
    WINDOWS.with_borrow(|windows| {
        let windows = windows.iter().flatten().map(|window| &window.window);
        let screens = windows.filter(|window| is_full_screen(window));
        screens
            .filter_map(|window| {
                let bounds = CGDisplayBounds(screen_number(&*window.screen()?));
                Some(input::Screen {
                    x: bounds.origin.x,
                    y: bounds.origin.y,
                    width: bounds.size.width,
                    height: bounds.size.height,
                })
            })
            .collect()
    })
}

/// The screen's CoreGraphics display.
fn screen_number(screen: &NSScreen) -> u32 {
    screen
        .deviceDescription()
        .objectForKey(&NSString::from_str("NSScreenNumber"))
        .and_then(|number| number.downcast::<NSNumber>().ok())
        .map_or(0, |number| number.unsignedIntValue())
}

/// The window's content as the guest's display: its share of the screen's [`mode`] in pixels and
/// of the panel in millimetres, and the screen's refresh rate.
fn display(window: &NSWindow) -> Display {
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
    /// Whether the window is entering or leaving full screen, which resizes it in steps.
    transition: Cell<bool>,
}

define_class!(
    /// Sets a display's mode from its window: when a live resize ends, when the window has
    /// entered or left full screen, when it is resized otherwise (zoomed, tiled), and when it
    /// moves to another screen or its scale changes. Its close is the display's, and the guest has
    /// the keyboard while it is the key window.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub(super) struct WindowDelegate;

    unsafe impl NSObjectProtocol for WindowDelegate {}

    unsafe impl NSWindowDelegate for WindowDelegate {
        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, notification: &NSNotification) {
            if let Some(window) = window_of(notification)
                && !window.inLiveResize()
                && !self.ivars().transition.get()
            {
                self.resized(&window);
            }
        }

        #[unsafe(method(windowDidEndLiveResize:))]
        fn window_did_end_live_resize(&self, notification: &NSNotification) {
            self.settled(notification);
        }

        /// Nothing of the Mac shows in full screen.
        #[unsafe(method(window:willUseFullScreenPresentationOptions:))]
        fn full_screen_options(
            &self,
            _window: &NSWindow,
            _proposed: NSApplicationPresentationOptions,
        ) -> NSApplicationPresentationOptions {
            full_screen_options(self.ivars().screens.has_keys())
        }

        #[unsafe(method(windowWillEnterFullScreen:))]
        fn window_will_enter_full_screen(&self, _notification: &NSNotification) {
            self.ivars().transition.set(true);
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn window_did_enter_full_screen(&self, notification: &NSNotification) {
            self.settled(notification);
            present(self.mtm(), self.ivars().screens.has_keys());
        }

        #[unsafe(method(windowDidFailToEnterFullScreen:))]
        fn window_did_fail_to_enter_full_screen(&self, window: &NSWindow) {
            self.ivars().transition.set(false);
            self.resized(window);
        }

        #[unsafe(method(windowWillExitFullScreen:))]
        fn window_will_exit_full_screen(&self, _notification: &NSNotification) {
            self.ivars().transition.set(true);
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn window_did_exit_full_screen(&self, notification: &NSNotification) {
            self.settled(notification);
            present(self.mtm(), self.ivars().screens.has_keys());
        }

        #[unsafe(method(windowDidFailToExitFullScreen:))]
        fn window_did_fail_to_exit_full_screen(&self, window: &NSWindow) {
            self.ivars().transition.set(false);
            self.resized(window);
        }

        #[unsafe(method(windowDidChangeScreen:))]
        fn window_did_change_screen(&self, notification: &NSNotification) {
            self.settled(notification);
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing_properties(&self, notification: &NSNotification) {
            self.settled(notification);
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _notification: &NSNotification) {
            self.ivars().screens.take_keys();
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            self.ivars().screens.release_keys();
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, notification: &NSNotification) {
            let Ivars { screens, index, .. } = self.ivars();
            if let Some(mtm) = MainThreadMarker::new()
                && window_of(notification).is_some()
            {
                screens.closed(mtm, *index);
            }
        }
    }
);

/// The window a notification is about.
fn window_of(notification: &NSNotification) -> Option<Retained<NSWindow>> {
    notification
        .object()
        .and_then(|object| object.downcast::<NSWindow>().ok())
}

impl WindowDelegate {
    fn new(mtm: MainThreadMarker, screens: Screens, index: usize) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            screens,
            index,
            transition: Cell::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }

    /// The window's size is settled: no live resize or full-screen transition is under way.
    fn settled(&self, notification: &NSNotification) {
        self.ivars().transition.set(false);
        if let Some(window) = window_of(notification) {
            self.resized(&window);
        }
    }

    /// The display's mode is the window's content; the layer follows the window's scale.
    fn resized(&self, window: &NSWindow) {
        let Ivars { screens, index, .. } = self.ivars();
        if let Some(screen) = screens.screen(*index)
            && let Some(layer) = screen.presenter.layer()
        {
            layer.setContentsScale(window.backingScaleFactor());
        }
        screens.change(*index, display(window));
    }
}
