//! A display's view: the keyboard and the pointer for the guest's input devices, and the guest's
//! pointer image as the Mac's cursor over it.
//!
//! Every key is the guest's while one of its windows is key, but for Control-Command-F.

use std::cell::{OnceCell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use hypervisor_core::input::Pointer;
use hypervisor_core::log;
use hypervisor_core::protocol::InputEvent;
use hypervisor_devices::gpu::{CURSOR, Cursor};
use objc2::rc::Retained;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSCursor, NSEvent, NSEventMask, NSEventType, NSImage, NSResponder, NSTrackingArea,
    NSTrackingAreaOptions, NSView,
};
use objc2_application_services::{AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt};
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFMachPort, CFRetained, CFRunLoop, CGPoint, CGRect, CGSize,
    kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGEvent, CGEventField,
    CGEventMask, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy,
    CGEventType, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo, CGPreflightPostEventAccess,
    kCGColorSpaceSRGB,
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
    /// The event tap, on the main thread, once it was made.
    static TAP: RefCell<Option<CFRetained<CFMachPort>>> = const { RefCell::new(None) };
}

/// Whether the app has the Accessibility access that the event tap needs; if not, macOS tells the
/// user so and leads them to its place in System Settings.
pub(super) fn ask_for_keys() -> bool {
    // A constant ApplicationServices defines.
    let prompt = unsafe { kAXTrustedCheckOptionPrompt };
    let options = CFDictionary::from_slices(&[prompt], &[CFBoolean::new(true)]);
    // The options are a string and a boolean, as the function takes them.
    unsafe { AXIsProcessTrustedWithOptions(Some(options.as_opaque())) }
}

/// Makes the tap that is handed the login session's key events before macOS acts on them.
/// `None` without Accessibility, which the user may give at any time.
fn make_tap() -> Option<CFRetained<CFMachPort>> {
    // It asks macOS anew each time, unless `CGRequestPostEventAccess` was called, which keeps its answer
    // for the process.
    if !CGPreflightPostEventAccess() {
        return None;
    }
    let kinds = [
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ];
    let keys = kinds
        .iter()
        .fold(0, |mask: CGEventMask, kind| mask | 1 << kind.0);
    // `tapped` takes no user data and runs on the main run loop.
    let tap = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            keys,
            Some(tapped),
            std::ptr::null_mut(),
        )
    }?;
    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0)?;
    // A constant CoreFoundation defines.
    CFRunLoop::main()?.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    Some(tap)
}

/// Turns the tap on or off. One that does not turn on, since macOS ends a tap when Accessibility is taken
/// away, makes way for a new one, if that can be made.
fn tap(on: bool) {
    TAP.with_borrow_mut(|tap| {
        if let Some(tap) = tap {
            CGEvent::tap_enable(tap, on);
        }
        if on && !tap.as_deref().is_some_and(CGEvent::tap_is_enabled) {
            if let Some(ended) = tap.take() {
                ended.invalidate();
            }
            *tap = make_tap();
        }
    });
}

/// The tap's callback: hands on what is not the guest's.
unsafe extern "C-unwind" fn tapped(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _user: *mut c_void,
) -> *mut CGEvent {
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        if window::key_view().is_some() {
            tap(true);
        }
        return event.as_ptr();
    }
    // The event the tap was handed, valid during the callback.
    let key = Some(unsafe { event.as_ref() });
    let code = CGEvent::integer_value_field(key, CGEventField::KeyboardEventKeycode) as u16;
    let down = kind == CGEventType::KeyDown;
    if typed(code, down, CGEvent::flags(key).0) {
        std::ptr::null_mut()
    } else {
        event.as_ptr()
    }
}

/// Hands the guest the app's key events before AppKit dispatches them. These are the ones that the
/// tap did not see: without Accessibility, or while another app has secure input.
pub(crate) fn monitor_keys() {
    let handler = RcBlock::new(|event: NonNull<NSEvent>| {
        // The event the monitor was handed, valid during the call.
        let key = unsafe { event.as_ref() };
        let down = key.r#type() == NSEventType::KeyDown;
        if typed(key.keyCode(), down, key.modifierFlags().0 as u64) {
            std::ptr::null_mut()
        } else {
            event.as_ptr()
        }
    });
    let keys = NSEventMask::KeyDown | NSEventMask::KeyUp | NSEventMask::FlagsChanged;
    // The block returns the event it was given, or null to end its dispatch.
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(keys, &handler) };
    // Installed for as long as the app runs.
    std::mem::forget(monitor);
}

/// Hands a key event to the guest of the key window. Returns whether the Mac is not to have it.
fn typed(code: u16, down: bool, flags: u64) -> bool {
    let Some(view) = window::key_view() else {
        return false;
    };
    let screens = &view.ivars().screens;
    let Some(events) = screens.0.keyboard.lock().unwrap().key(code, down, flags) else {
        return false;
    };
    screens.input(&events);
    true
}

impl Screens {
    /// Gives the guest the keyboard: a window of its is key.
    pub(super) fn take_keys(&self) {
        if !self.0.scratch {
            tap(true);
        }
    }

    /// Gives the Mac the keyboard, with every key the guest holds released.
    pub(super) fn release_keys(&self) {
        tap(false);
        let events = self.0.keyboard.lock().unwrap().release();
        self.input(&events);
    }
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
    log!(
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
    /// The display link whose frame rate is the request for the display's full refresh rate,
    /// paused while the guest is quiet.
    link: OnceCell<Retained<CADisplayLink>>,
}

define_class!(
    /// A display window's view: the layer the scanout is presented into, and the pointer.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    pub(super) struct InputView;

    impl InputView {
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

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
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
                    | NSTrackingAreaOptions::EnabledDuringMouseDrag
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

    fn send(&self, events: &[InputEvent]) {
        self.ivars().screens.input(events);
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
}
