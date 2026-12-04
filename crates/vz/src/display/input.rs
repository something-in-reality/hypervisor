//! A display's view: the keyboard and the pointer for the guest's input devices, and the guest's
//! pointer image as the Mac's cursor over it.
//!
//! Keys go to the guest while one of its windows is key. The keys macOS keeps for itself
//! (Command-Tab, Mission Control) and Command's key equivalents go to it too while the guest has
//! them captured: from an `open` or a click in one of its windows until
//! Control-Option-Command-Escape, which gives them back to macOS.

use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::ptr::NonNull;

use dispatch2::DispatchQueue;
use hypervisor_core::input::{self, Pointer};
use hypervisor_core::protocol::InputEvent;
use hypervisor_devices::gpu::{CURSOR, Cursor};
use objc2::rc::Retained;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSApplication, NSCursor, NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSResponder,
    NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_core_foundation::{
    CFData, CFMachPort, CFRetained, CFRunLoop, CGPoint, CGRect, CGSize, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGEvent, CGEventField,
    CGEventFlags, CGEventMask, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo,
    CGPreflightPostEventAccess, kCGColorSpaceSRGB,
};
use objc2_foundation::{NSObject, NSRunLoop, NSRunLoopCommonModes};
use objc2_quartz_core::{CACurrentMediaTime, CADisplayLink, CAFrameRateRange};

use super::Screens;
use super::window;

/// A cursor image, which the main thread makes the view's cursor from.
struct CursorImage(CFRetained<CGImage>);

#[expect(unsafe_code, reason = "a CGImage is immutable and thread-safe")]
unsafe impl Send for CursorImage {}

/// A `CURSOR`-pixel square image of B8G8R8A8 rows with premultiplied alpha, as DRM's cursor
/// planes take.
fn cursor_image(pixels: &[u8]) -> Option<CFRetained<CGImage>> {
    let side = CURSOR as usize;
    let data = CFData::from_bytes(pixels);
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    let space = unsafe { CGColorSpace::with_name(Some(kCGColorSpaceSRGB)) }?;
    unsafe {
        CGImage::new(
            side,
            side,
            8,
            32,
            side * 4,
            Some(&space),
            CGBitmapInfo(
                CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
            ),
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

thread_local! {
    /// The session event tap that takes the keys macOS keeps for itself, on the main thread.
    static TAP: RefCell<Option<CFRetained<CFMachPort>>> = const { RefCell::new(None) };
}

/// Takes the keys macOS keeps for itself (Command-Tab, Mission Control, the app switcher's and
/// the Dock's shortcuts) before macOS acts on them: a session event tap at the head hands every
/// key down and up to the captured view of the key window instead. A tap that consumes keys
/// needs Accessibility for the app; without it none is created and the view takes the keys AppKit
/// gives it.
pub(super) fn tap_keys() {
    if !CGPreflightPostEventAccess() {
        eprintln!(
            "display: no Accessibility access: Command-Tab and Mission Control's keys stay with macOS"
        );
        return;
    }
    let keys: CGEventMask = 1 << CGEventType::KeyDown.0 | 1 << CGEventType::KeyUp.0;
    // `tapped` takes no user data and runs on the main run loop.
    let port = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            keys,
            Some(tapped),
            std::ptr::null_mut(),
        )
    };
    let Some(port) = port else {
        eprintln!("display: no event tap for the keys macOS keeps");
        return;
    };
    let source = CFMachPort::new_run_loop_source(None, Some(&port), 0);
    if let (Some(run_loop), Some(source)) = (CFRunLoop::main(), source) {
        // A constant CoreFoundation defines.
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
        TAP.set(Some(port));
        eprintln!("display: the keys macOS keeps go to the guest");
    }
}

/// The event tap's callback: a key of the captured key window goes to its view and no further;
/// the tap is enabled again when macOS disables it.
unsafe extern "C-unwind" fn tapped(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _user: *mut c_void,
) -> *mut CGEvent {
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        TAP.with_borrow(|tap| {
            if let Some(tap) = tap {
                CGEvent::tap_enable(tap, true);
            }
        });
        return event.as_ptr();
    }
    let Some(view) = captured_view() else {
        return event.as_ptr();
    };
    // The event the tap was handed, valid during the callback.
    let event = Some(unsafe { event.as_ref() });
    let code = CGEvent::integer_value_field(event, CGEventField::KeyboardEventKeycode) as u16;
    let repeat = CGEvent::integer_value_field(event, CGEventField::KeyboardEventAutorepeat) != 0;
    let chord = CGEventFlags::MaskControl | CGEventFlags::MaskAlternate | CGEventFlags::MaskCommand;
    let chord = CGEvent::flags(event).contains(chord);
    view.typed(code, kind == CGEventType::KeyDown, chord, repeat);
    std::ptr::null_mut()
}

/// The key window's view while this app is active and its guest has the keys captured.
fn captured_view() -> Option<Retained<InputView>> {
    let mtm = MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    if !app.isActive() {
        return None;
    }
    let view = app
        .keyWindow()?
        .contentView()?
        .downcast::<InputView>()
        .ok()?;
    view.ivars().screens.captured().then_some(view)
}

/// The guest's pointer image on a display becomes the Mac cursor's image over its view; where the
/// guest shows none, a clear one.
pub(super) fn cursor(cursor: Cursor) {
    let (scanout, hot, pixels) = match cursor {
        Cursor::Image {
            scanout,
            hot,
            pixels,
        } => (scanout, hot, pixels),
        Cursor::Hidden { scanout } => (scanout, (0, 0), vec![0; (CURSOR * CURSOR * 4) as usize]),
    };
    let Some(image) = cursor_image(&pixels) else {
        return;
    };
    let (width, height) = hypervisor_core::display::drawn(&pixels, CURSOR as usize);
    eprintln!(
        "display {scanout}: pointer image {width}x{height} drawn of {CURSOR}x{CURSOR}, hot spot {hot:?}"
    );
    let shown = Shown::Image(CursorImage(image), hot);
    DispatchQueue::main().exec_async(move || {
        if let Some(view) = window::view(scanout) {
            view.show(shown);
        }
    });
}

/// Asks display `index`'s Mac display for its full refresh rate, on the main thread.
pub(super) fn refresh(index: usize) {
    if let Some(link) = window::view(index).and_then(|view| view.ivars().link.get().cloned()) {
        link.setPaused(false);
    }
}

/// Display `index`'s Mac display refreshes `rate` times a second: its view's display link asks
/// for that rate, on the main thread.
pub(super) fn set_rate(index: usize, rate: f32) {
    if let Some(link) = window::view(index).and_then(|view| view.ivars().link.get().cloned()) {
        link.setPreferredFrameRateRange(CAFrameRateRange::new(rate, rate, rate));
    }
}

/// What the Mac's cursor shows over a display's view.
enum Shown {
    /// The Mac's arrow: the guest has given no pointer image.
    Arrow,
    /// The guest's pointer image, with its hot spot in the image's pixels.
    Image(CursorImage, (u32, u32)),
}

pub(super) struct ViewIvars {
    screens: Screens,
    /// The display the view shows.
    index: usize,
    pointer: RefCell<Pointer>,
    shown: RefCell<Shown>,
    /// The keys held down, released when Command is: macOS sends no key up for a key pressed
    /// with Command.
    held: RefCell<HashSet<u16>>,
    /// The display link whose frame rate is the request for the display's full refresh rate,
    /// paused while the guest is quiet.
    link: OnceCell<Retained<CADisplayLink>>,
}

/// The modifier keys' device-dependent flags in `NSEvent.modifierFlags`, by Mac key code.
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

define_class!(
    /// A display window's view: the layer the scanout is presented into, the keyboard and the
    /// pointer.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    pub(super) struct InputView;

    impl InputView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        /// The display refreshed while its full rate is requested: the paced answers whose frame
        /// is copied are given, and the request ends once the guest is quiet.
        #[unsafe(method(refreshed:))]
        fn refreshed(&self, link: &CADisplayLink) {
            let ivars = self.ivars();
            let now = CACurrentMediaTime();
            let quiet = ivars.screens.screen(ivars.index).is_none_or(|screen| {
                screen.presenter.refreshed(link.timestamp());
                screen.refresh.lock().unwrap().tick(now)
            });
            if quiet {
                link.setPaused(true);
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.pressed(event);
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            self.typed(event.keyCode(), false, false, false);
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let taken = self.ivars().screens.captured() && event.r#type() == NSEventType::KeyDown;
            if taken {
                self.pressed(event);
            }
            taken
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            let code = event.keyCode();
            if code == 0x39 {
                // Caps Lock reports each toggle.
                self.key(code, true);
                self.key(code, false);
                return;
            }
            let Some((_, mask)) = MODIFIERS.iter().find(|(key, _)| *key == code) else {
                return;
            };
            let down = event.modifierFlags().0 & mask != 0;
            if !down && matches!(code, 0x36 | 0x37) {
                let held: Vec<u16> = self.ivars().held.borrow().iter().copied().collect();
                for key in held {
                    self.key(key, false);
                }
            }
            self.key(code, down);
        }

        /// A click on the window of an inactive app reaches the guest as well as activating it.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        /// The cursor over the view is the guest's.
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if let Some(cursor) = self.cursor() {
                self.addCursorRect_cursor(self.bounds(), &cursor);
            }
        }

        /// A click captures the keys macOS keeps for itself, and reaches the guest.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.ivars().screens.capture(true);
            self.button(event, true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.button(event, false);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.button(event, true);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.button(event, false);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            self.button(event, true);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.button(event, false);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.moved(event, false);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.moved(event, true);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.moved(event, true);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.moved(event, true);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            self.scrolled(event);
        }
    }
);

impl InputView {
    /// The view of display `index`. It is sent the pointer's moves over it whether or not its
    /// window is key or its app active: a tracking area of its visible rectangle.
    pub(super) fn new(mtm: MainThreadMarker, screens: Screens, index: usize) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars {
            screens,
            index,
            pointer: RefCell::default(),
            shown: RefCell::new(Shown::Arrow),
            held: RefCell::default(),
            link: OnceCell::new(),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), init] };
        // The view, which implements `mouseMoved:`, owns the area; `InVisibleRect` keeps the area
        // the view's visible rectangle, whatever the rectangle given.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                CGRect::ZERO,
                NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(&view),
                None,
            )
        };
        view.addTrackingArea(&area);
        view
    }

    /// Makes the view's request for `rate` refreshes a second of its display, which begins
    /// with the guest's activity: a display link of the view, which follows it across displays.
    pub(super) fn request_refresh(&self, rate: f32) {
        // The view implements `refreshed:`, which takes the link.
        let link = unsafe { self.displayLinkWithTarget_selector(self, sel!(refreshed:)) };
        link.setPreferredFrameRateRange(CAFrameRateRange::new(rate, rate, rate));
        link.setPaused(true);
        // A constant Foundation defines.
        unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
        let _ = self.ivars().link.set(link);
    }

    fn pressed(&self, event: &NSEvent) {
        let chord = NSEventModifierFlags::Control
            | NSEventModifierFlags::Option
            | NSEventModifierFlags::Command;
        let chord = event.modifierFlags().contains(chord);
        self.typed(event.keyCode(), true, chord, event.isARepeat());
    }

    /// A key pressed or released, `chord` with Control, Option and Command held:
    /// Control-Option-Command-Escape releases the keys macOS keeps, any other goes to the guest;
    /// macOS's repeats do not, the guest repeats keys itself.
    fn typed(&self, code: u16, down: bool, chord: bool, repeat: bool) {
        if down && chord && code == 0x35 {
            self.release();
        } else if !(down && repeat) {
            self.key(code, down);
        }
    }

    fn send(&self, events: &[InputEvent]) {
        self.ivars().screens.input(events);
    }

    fn key(&self, mac: u16, down: bool) {
        let Some(code) = input::key(mac) else {
            return;
        };
        if down {
            self.ivars().screens.pressed();
        }
        let mut held = self.ivars().held.borrow_mut();
        if down {
            held.insert(mac);
        } else {
            held.remove(&mac);
        }
        drop(held);
        self.send(&input::press(code, down));
    }

    /// The guest's pointer image changed.
    fn show(&self, shown: Shown) {
        *self.ivars().shown.borrow_mut() = shown;
        self.cursor_changed();
    }

    /// The cursor the view gives the Mac's pointer: the guest's image, sized as the frame is
    /// shown. `None`, the Mac's arrow, while the guest has given no image.
    fn cursor(&self) -> Option<Retained<NSCursor>> {
        let ivars = self.ivars();
        // Scanout pixels to the view's points; the frame fills the view.
        let width = ivars
            .screens
            .size(ivars.index)
            .map_or(0, |size| size.pixels.0);
        let scale = self.bounds().size.width / f64::from(width.max(1));
        let side = hypervisor_core::display::cursor_points(CURSOR, width, self.bounds().size.width);
        let size = CGSize::new(side, side);
        let shown = ivars.shown.borrow();
        let Shown::Image(CursorImage(image), hot) = &*shown else {
            return None;
        };
        let image = NSImage::initWithCGImage_size(NSImage::alloc(), image, size);
        // The hot spot is from the image's top left, in points.
        let hot = CGPoint::new(f64::from(hot.0) * scale, f64::from(hot.1) * scale);
        Some(NSCursor::initWithImage_hotSpot(
            NSCursor::alloc(),
            &image,
            hot,
        ))
    }

    /// Gives the Mac's pointer the view's cursor: at once where it is over the view of the key
    /// window, and from then on whenever it enters.
    fn cursor_changed(&self) {
        let Some(window) = self.window() else {
            return;
        };
        window.invalidateCursorRectsForView(self);
        let point = self.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None);
        let (origin, size) = (self.bounds().origin, self.bounds().size);
        let inside = (origin.x..origin.x + size.width).contains(&point.x)
            && (origin.y..origin.y + size.height).contains(&point.y);
        if window.isKeyWindow() && inside {
            self.cursor().unwrap_or_else(NSCursor::arrowCursor).set();
        }
    }

    /// The pointer's position at `event`: the Mac cursor's place in the view, or on its nearest
    /// edge while `held` there by a button, placed by the display's output in the guest's layout.
    /// `None` where the cursor is outside the view.
    fn position(&self, event: &NSEvent, held: bool) -> Option<[InputEvent; 3]> {
        let ivars = self.ivars();
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let size = self.bounds().size;
        // The view's origin is its bottom left; the display's is its top left.
        let (x, y) = (
            point.x / size.width.max(1.0),
            1.0 - point.y / size.height.max(1.0),
        );
        let inside = (0.0..1.0).contains(&x) && (0.0..1.0).contains(&y);
        (inside || held).then(|| Pointer::position(&ivars.screens.layout(), ivars.index, x, y))
    }

    /// A button of the mouse or the trackpad, pressed or released where the cursor is.
    fn button(&self, event: &NSEvent, down: bool) {
        if let (Some(code), Some(position)) = (
            Pointer::button_code(event.buttonNumber()),
            self.position(event, true),
        ) {
            self.send(&position);
            self.send(&Pointer::button(code, down));
        }
    }

    /// The cursor moved, `held` by a button or free.
    fn moved(&self, event: &NSEvent, held: bool) {
        if let Some(position) = self.position(event, held) {
            self.send(&position);
        }
    }

    /// Scrolling, as macOS gives it: a wheel's lines, or the trackpad's points with their
    /// momentum, ten points to a detent, in the direction macOS scrolls.
    fn scrolled(&self, event: &NSEvent) {
        let per_detent = if event.hasPreciseScrollingDeltas() {
            10.0
        } else {
            1.0
        };
        let (dx, dy) = (
            -event.scrollingDeltaX() / per_detent,
            event.scrollingDeltaY() / per_detent,
        );
        let events = self.ivars().pointer.borrow_mut().wheel(dx, dy);
        self.send(&events);
    }

    /// Gives the keys macOS keeps for itself back to it, every held key released.
    fn release(&self) {
        let held: Vec<u16> = self.ivars().held.borrow().iter().copied().collect();
        for key in held {
            self.key(key, false);
        }
        self.ivars().screens.capture(false);
    }
}
