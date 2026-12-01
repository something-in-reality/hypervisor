//! One Mac window per guest display. AppKit runs on the main thread; each window's view is a
//! `CAMetalLayer` that the GPU device presents the guest's scanout into from its own queue, and
//! takes the keyboard and the trackpad's touches for the guest's input devices.
//! Control-Option-Command-Escape releases them to macOS until the window is clicked.
#![expect(
    unsafe_code,
    reason = "AppKit, Core Animation and Metal calls whose preconditions are their types; Metal \
              devices, queues and layers' drawables are used from the device's queue, as Metal \
              allows, and AppKit objects only on the main thread"
)]

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use hypervisor_core::input::{self, Phase, Touch, Touchpad};
use hypervisor_core::protocol::InputEvent;
use hypervisor_devices::gpu::{Display, Frame, Pixels};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSCursor, NSEvent,
    NSEventModifierFlags, NSEventType, NSMainMenuWindowLevel, NSNormalWindowLevel, NSResponder,
    NSScreen, NSTouchPhase, NSTouchTypeMask, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGDisplayScreenSize;
use objc2_foundation::{NSNotification, NSNumber, NSObject, NSObjectProtocol, NSString};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLOrigin, MTLPixelFormat,
    MTLResourceOptions, MTLSize,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};

/// The windows' layers, which the GPU device presents into.
#[derive(Clone)]
pub struct Screens(Arc<Shared>);

struct Shared {
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    screens: Vec<Screen>,
    /// Takes the windows' input events for the guest.
    input: Mutex<Option<Input>>,
}

/// Takes input events for the guest.
type Input = Box<dyn Fn(&[InputEvent]) + Send>;

#[expect(
    unsafe_code,
    reason = "Metal devices, command queues and CAMetalLayer's drawables are thread-safe"
)]
unsafe impl Send for Shared {}
#[expect(
    unsafe_code,
    reason = "Metal devices, command queues and CAMetalLayer's drawables are thread-safe"
)]
unsafe impl Sync for Shared {}

/// Called with a display's new size.
type Resized = Box<dyn Fn(Display) + Send>;

struct Screen {
    layer: Retained<CAMetalLayer>,
    /// The view's size.
    size: Mutex<Display>,
    /// Called with the new size when the view's size in pixels changes.
    resized: Mutex<Option<Resized>>,
    /// Frames handed to the presenter and not yet copied into a drawable by the GPU, at most
    /// `FRAMES`.
    pending: Mutex<usize>,
    copied: Condvar,
    /// Presents the staged frames, waiting for drawables, apart from the GPU device's queue.
    presenter: DispatchRetained<DispatchQueue>,
    presented: Arc<Mutex<Presented>>,
}

impl Screen {
    /// Counts a frame copied into a drawable, or dropped.
    fn done(&self) {
        *self.pending.lock().unwrap() -= 1;
        self.copied.notify_one();
    }
}

/// Frames in flight per display: one presenting while the guest draws the next.
const FRAMES: usize = 2;

/// The pixels of the guest's 2D resources, in Metal buffers the GPU copies into drawables
/// directly.
pub struct FrameBuffer(Retained<ProtocolObject<dyn MTLBuffer>>);

#[expect(unsafe_code, reason = "Metal buffers are thread-safe")]
unsafe impl Send for FrameBuffer {}

impl Pixels for FrameBuffer {
    fn zeroed(len: usize) -> Self {
        let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
        let buffer = device
            .newBufferWithLength_options(len.max(1), MTLResourceOptions::StorageModeShared)
            .expect("a Metal buffer");
        let mut pixels = FrameBuffer(buffer);
        pixels.fill(0);
        pixels
    }
}

impl Deref for FrameBuffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // Shared storage: `contents` is `length` bytes the CPU may access while the buffer lives.
        unsafe { std::slice::from_raw_parts(self.0.contents().as_ptr().cast(), self.0.length()) }
    }
}

impl DerefMut for FrameBuffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe {
            std::slice::from_raw_parts_mut(self.0.contents().as_ptr().cast(), self.0.length())
        }
    }
}

/// Presented frames, from the drawables' `presentedTime`, reported every 5 s.
#[derive(Default)]
struct Presented {
    since: f64,
    last: f64,
    frames: u32,
    longest: f64,
}

impl Presented {
    fn record(&mut self, index: usize, time: f64) {
        if time == 0.0 {
            return;
        }
        if self.frames == 0 {
            (self.since, self.last, self.longest) = (time, time, 0.0);
        }
        self.longest = self.longest.max(time - self.last);
        self.last = time;
        self.frames += 1;
        let elapsed = time - self.since;
        if elapsed >= 5.0 {
            eprintln!(
                "display {index}: {} frames presented in {elapsed:.1} s ({:.1}/s), longest interval {:.1} ms",
                self.frames - 1,
                (self.frames - 1) as f64 / elapsed,
                self.longest * 1e3,
            );
            self.frames = 0;
        }
    }
}

impl Screens {
    /// The number of displays.
    pub fn count(&self) -> usize {
        self.0.screens.len()
    }

    /// The size of display `index`.
    pub fn size(&self, index: usize) -> Display {
        *self.0.screens[index].size.lock().unwrap()
    }

    /// Calls `resized` with the new size whenever display `index`'s window changes it.
    pub fn on_resize(&self, index: usize, resized: impl Fn(Display) + Send + 'static) {
        *self.0.screens[index].resized.lock().unwrap() = Some(Box::new(resized));
    }

    /// Sends the windows' keyboard and trackpad events to `input`.
    pub fn on_input(&self, input: impl Fn(&[InputEvent]) + Send + 'static) {
        *self.0.input.lock().unwrap() = Some(Box::new(input));
    }

    fn input(&self, events: &[InputEvent]) {
        if let Some(input) = &*self.0.input.lock().unwrap() {
            input(events);
        }
    }

    /// Shows `frame` on display `index` at the next refresh: the GPU copies it from its buffer
    /// into a drawable. While `FRAMES` frames wait for that, this waits, which paces the guest to
    /// the display.
    pub fn present(&self, index: usize, frame: Frame<'_, FrameBuffer>) {
        let screen = &self.0.screens[index];
        let (width, height) = (frame.width as usize, frame.height as usize);
        if frame.pixels.len() < width * height * 4 {
            return;
        }
        let mut pending = screen.pending.lock().unwrap();
        while *pending >= FRAMES {
            pending = screen.copied.wait(pending).unwrap();
        }
        *pending += 1;
        drop(pending);
        let buffer = FrameBuffer(frame.pixels.0.clone());
        let screens = self.clone();
        screen
            .presenter
            .exec_async(move || screens.show(index, buffer, width, height));
    }

    /// Copies the frame in `buffer` into display `index`'s next drawable and presents it.
    fn show(&self, index: usize, buffer: FrameBuffer, width: usize, height: usize) {
        let screen = &self.0.screens[index];
        screen.layer.setDrawableSize(CGSize {
            width: width as f64,
            height: height as f64,
        });
        let commands = self.0.queue.commandBuffer();
        let (Some(drawable), Some(commands)) = (screen.layer.nextDrawable(), commands) else {
            return screen.done();
        };
        let Some(blit) = commands.blitCommandEncoder() else {
            return screen.done();
        };
        unsafe {
            blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                &buffer.0,
                0,
                width * 4,
                width * height * 4,
                MTLSize { width, height, depth: 1 },
                &drawable.texture(),
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
            )
        };
        blit.endEncoding();
        let presented = Arc::clone(&screen.presented);
        let shown = RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
            let time = unsafe { drawable.as_ref() }.presentedTime();
            presented.lock().unwrap().record(index, time);
        });
        let drawable: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(&*drawable);
        unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(&shown)) };
        let screens = self.clone();
        let copied = RcBlock::new(move |_: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            screens.0.screens[index].done();
        });
        unsafe { commands.addCompletedHandler(RcBlock::as_ptr(&copied)) };
        commands.presentDrawable(drawable);
        commands.commit();
        drop(buffer);
    }
}

/// Runs `body` on a new thread while the main thread shows `displays` windows titled `title`,
/// each full screen, and returns what `body` returns once it has, with the windows closed.
pub fn run<T: Send + 'static>(
    title: &str,
    displays: u32,
    body: impl FnOnce(Screens) -> T + Send + 'static,
) -> T {
    let mtm = MainThreadMarker::new().expect("`display::run` runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
    let queue = device.newCommandQueue().expect("a Metal command queue");

    let mut windows = Vec::new();
    let mut screens = Vec::new();
    let macs = NSScreen::screens(mtm);
    for index in 0..displays as usize {
        // Display `index` covers the Mac's screen `index`, or the last.
        let mac = macs
            .iter()
            .nth(index.min(macs.count().saturating_sub(1)))
            .expect("a screen");
        let window: Retained<NSWindow> = DisplayWindow::new(mtm, mac.frame()).into_super();
        unsafe { window.setReleasedWhenClosed(false) };
        cover(&window);
        {
            let size = mac.convertRectToBacking(mac.frame()).size;
            eprintln!(
                "display {index} is on {}, {}x{} pixels at {} Hz",
                mac.localizedName(),
                size.width,
                size.height,
                mac.maximumFramesPerSecond()
            );
        }
        window.setTitle(&NSString::from_str(title));
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setFramebufferOnly(false);
        layer.setOpaque(true);
        layer.setContentsScale(window.backingScaleFactor());
        screens.push(Screen {
            layer,
            size: Mutex::new(display(&window)),
            resized: Mutex::new(None),
            pending: Mutex::new(0),
            copied: Condvar::new(),
            presenter: DispatchQueue::new("hypervisor.present", DispatchQueueAttr::SERIAL),
            presented: Arc::default(),
        });
        windows.push(window);
    }
    let shared = Screens(Arc::new(Shared {
        queue,
        screens,
        input: Mutex::new(None),
    }));
    for (window, screen) in windows.iter().zip(&shared.0.screens) {
        let view = InputView::new(mtm, shared.clone());
        view.setWantsLayer(true);
        view.setLayer(Some(&screen.layer));
        view.setAllowedTouchTypes(NSTouchTypeMask::Indirect);
        window.setContentView(Some(&view));
        window.makeFirstResponder(Some(&view));
    }
    NSCursor::hide();
    let delegates: Vec<_> = windows
        .iter()
        .enumerate()
        .map(|(index, window)| {
            let delegate = WindowDelegate::new(mtm, shared.clone(), index);
            window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            window.makeKeyAndOrderFront(None);
            delegate
        })
        .collect();
    app.activate();

    let screens = shared.clone();
    let worker = thread::spawn(move || {
        let result = body(screens);
        DispatchQueue::main().exec_async(|| {
            let mtm = MainThreadMarker::new().expect("the main queue runs on the main thread");
            let app = NSApplication::sharedApplication(mtm);
            app.stop(None);
            // `stop` takes effect after the next event.
            let event = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                NSEventType::ApplicationDefined,
                CGPoint::new(0.0, 0.0),
                NSEventModifierFlags::empty(),
                0.0,
                0,
                None,
                0,
                0,
                0,
            );
            if let Some(event) = event {
                app.postEvent_atStart(&event, true);
            }
        });
        result
    });
    app.run();
    for window in &windows {
        window.setDelegate(None);
        window.close();
    }
    NSCursor::unhide();
    drop(delegates);
    worker.join().expect("the guest's thread")
}

/// Makes the window cover its screen, menu bar and Dock included.
fn cover(window: &NSWindow) {
    let Some(screen) = window.screen() else {
        return;
    };
    window.setStyleMask(NSWindowStyleMask::Borderless);
    window.setLevel(NSMainMenuWindowLevel + 1);
    window.setFrame_display(screen.frame(), true);
}

/// Makes the window an ordinary one, two thirds of its screen.
fn uncover(window: &NSWindow) {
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
    struct DisplayWindow;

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
    fn new(mtm: MainThreadMarker, frame: CGRect) -> Retained<Self> {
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

/// The size of the window's content: in pixels, and in millimetres on its screen's panel.
fn display(window: &NSWindow) -> Display {
    let pixels = window.contentView().map_or((0, 0), |view| {
        let size = view.convertRectToBacking(view.bounds()).size;
        (size.width as u32, size.height as u32)
    });
    let millimetres = window.screen().map_or((0, 0), |screen| {
        let number = screen
            .deviceDescription()
            .objectForKey(&NSString::from_str("NSScreenNumber"))
            .and_then(|number| number.downcast::<NSNumber>().ok())
            .map_or(0, |number| number.unsignedIntValue());
        let panel = CGDisplayScreenSize(number);
        let frame = screen.convertRectToBacking(screen.frame()).size;
        let share = |pixels: u32, total: f64, mm: f64| (mm * pixels as f64 / total.max(1.0)) as u32;
        (
            share(pixels.0, frame.width, panel.width),
            share(pixels.1, frame.height, panel.height),
        )
    });
    Display {
        pixels,
        millimetres,
    }
}

pub(crate) struct Ivars {
    screens: Screens,
    index: usize,
}

define_class!(
    /// Reports a display window's new size in pixels.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct WindowDelegate;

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
    fn new(mtm: MainThreadMarker, screens: Screens, index: usize) -> Retained<Self> {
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
        screen.layer.setContentsScale(window.backingScaleFactor());
        let size = display(&window);
        if std::mem::replace(&mut *screen.size.lock().unwrap(), size) != size
            && let Some(resized) = &*screen.resized.lock().unwrap()
        {
            resized(size);
        }
    }
}

pub(crate) struct ViewIvars {
    screens: Screens,
    touchpad: RefCell<Touchpad>,
    /// Whether the keyboard and trackpad go to the guest.
    captured: Cell<bool>,
    /// The keys held down, released when Command is: macOS sends no key up for a key pressed
    /// with Command.
    held: RefCell<HashSet<u16>>,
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
    /// A display window's view: the layer the scanout is presented into, and the keyboard and
    /// trackpad.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    struct InputView;

    impl InputView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.pressed(event);
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            self.key(event.keyCode(), false);
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let taken = self.ivars().captured.get() && event.r#type() == NSEventType::KeyDown;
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

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            if !self.ivars().captured.replace(true) {
                NSCursor::hide();
                if let Some(window) = self.window() {
                    cover(&window);
                }
                return;
            }
            self.send(&Touchpad::click(true));
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            self.send(&Touchpad::click(false));
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, _event: &NSEvent) {
            self.send(&Touchpad::click(true));
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, _event: &NSEvent) {
            self.send(&Touchpad::click(false));
        }

        #[unsafe(method(touchesBeganWithEvent:))]
        fn touches_began(&self, event: &NSEvent) {
            self.touches(event);
        }

        #[unsafe(method(touchesMovedWithEvent:))]
        fn touches_moved(&self, event: &NSEvent) {
            self.touches(event);
        }

        #[unsafe(method(touchesEndedWithEvent:))]
        fn touches_ended(&self, event: &NSEvent) {
            self.touches(event);
        }

        #[unsafe(method(touchesCancelledWithEvent:))]
        fn touches_cancelled(&self, event: &NSEvent) {
            self.touches(event);
        }
    }
);

impl InputView {
    fn new(mtm: MainThreadMarker, screens: Screens) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars {
            screens,
            touchpad: RefCell::default(),
            captured: Cell::new(true),
            held: RefCell::default(),
        });
        unsafe { msg_send![super(this), init] }
    }

    /// A key pressed: Control-Option-Command-Escape releases the keyboard and trackpad, any other
    /// goes to the guest; macOS's repeats do not, the guest repeats keys itself.
    fn pressed(&self, event: &NSEvent) {
        let chord = NSEventModifierFlags::Control
            | NSEventModifierFlags::Option
            | NSEventModifierFlags::Command;
        if event.keyCode() == 0x35 && event.modifierFlags().contains(chord) {
            self.release();
        } else if !event.isARepeat() {
            self.key(event.keyCode(), true);
        }
    }

    /// Sends `events` while the keyboard and trackpad are captured.
    fn send(&self, events: &[InputEvent]) {
        if self.ivars().captured.get() {
            self.ivars().screens.input(events);
        }
    }

    fn key(&self, mac: u16, down: bool) {
        let Some(code) = input::key(mac) else {
            return;
        };
        let mut held = self.ivars().held.borrow_mut();
        if down {
            held.insert(mac);
        } else {
            held.remove(&mac);
        }
        drop(held);
        self.send(&input::press(code, down));
    }

    fn touches(&self, event: &NSEvent) {
        let touches = event.touchesMatchingPhase_inView(NSTouchPhase::Any, Some(self));
        let touches: Vec<Touch> = touches
            .iter()
            .map(|touch| {
                let identity: usize = unsafe { msg_send![&*touch.identity(), hash] };
                let phase = if touch.phase().intersects(NSTouchPhase::Touching) {
                    Phase::Touching
                } else {
                    Phase::Ended
                };
                let position = touch.normalizedPosition();
                Touch {
                    identity: identity as u64,
                    phase,
                    x: position.x,
                    y: position.y,
                }
            })
            .collect();
        let events = self.ivars().touchpad.borrow_mut().update(&touches);
        self.send(&events);
    }

    /// Returns the keyboard and trackpad to macOS: every held key released, the window an
    /// ordinary one and the cursor shown.
    fn release(&self) {
        let held: Vec<u16> = self.ivars().held.borrow().iter().copied().collect();
        for key in held {
            self.key(key, false);
        }
        self.ivars().captured.set(false);
        NSCursor::unhide();
        if let Some(window) = self.window() {
            uncover(&window);
        }
    }
}
