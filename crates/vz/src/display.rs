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
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained, MainThreadBound};
use hypervisor_core::input::{self, Phase, Touch, Touchpad};
use hypervisor_core::protocol::InputEvent;
use hypervisor_devices::gpu::{Display, Frame};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSCursor, NSEvent,
    NSEventModifierFlags, NSEventType, NSResponder, NSTouchPhase, NSTouchTypeMask, NSView,
    NSWindow, NSWindowCollectionBehavior, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGDisplayScreenSize;
use objc2_foundation::{NSNotification, NSNumber, NSObject, NSObjectProtocol, NSString};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLOrigin, MTLPixelFormat, MTLRegion,
    MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};

/// The windows' layers, which the GPU device presents into.
#[derive(Clone)]
pub struct Screens(Arc<Shared>);

struct Shared {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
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
    /// Frames copied from the guest, free for the next: at most `STAGING`, each in a drawable's
    /// command buffer until the GPU has copied it.
    staging: Mutex<Staging>,
    freed: Condvar,
    /// Presents the staged frames, waiting for drawables, apart from the GPU device's queue.
    presenter: DispatchRetained<DispatchQueue>,
    presented: Arc<Mutex<Presented>>,
}

impl Screen {
    /// Frees a staging texture for the next frame.
    fn release(&self, texture: Texture) {
        self.staging.lock().unwrap().free.push(texture);
        self.freed.notify_one();
    }
}

/// The frames a display stages, as many as `STAGING`.
#[derive(Default)]
struct Staging {
    free: Vec<Texture>,
    allocated: usize,
}

/// Frames staged per display: one presenting while the next is copied from the guest.
const STAGING: usize = 2;

/// A Metal texture, which Metal lets any thread use.
struct Texture(Retained<ProtocolObject<dyn MTLTexture>>);

#[expect(unsafe_code, reason = "Metal textures are thread-safe")]
unsafe impl Send for Texture {}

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

    /// Shows `frame` on display `index` at the next refresh. The frame is copied before this
    /// returns; while `STAGING` frames wait for drawables, this waits, which paces the guest to
    /// the display.
    pub fn present(&self, index: usize, frame: Frame<'_>) {
        let screen = &self.0.screens[index];
        let (width, height) = (frame.width as usize, frame.height as usize);
        if frame.pixels.len() < width * height * 4 {
            return;
        }
        let Some(texture) = self.staged(index, width, height) else {
            return;
        };
        let region = MTLRegion {
            origin: MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize {
                width,
                height,
                depth: 1,
            },
        };
        unsafe {
            texture.0.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                region,
                0,
                NonNull::new_unchecked(frame.pixels.as_ptr().cast_mut().cast()),
                width * 4,
            )
        };
        let screens = self.clone();
        screen
            .presenter
            .exec_async(move || screens.show(index, texture));
    }

    /// A free staging texture of `width` by `height` for display `index`, waiting for one while
    /// all are in use.
    fn staged(&self, index: usize, width: usize, height: usize) -> Option<Texture> {
        let screen = &self.0.screens[index];
        let mut staging = screen.staging.lock().unwrap();
        loop {
            if let Some(texture) = staging.free.pop() {
                if texture.0.width() == width && texture.0.height() == height {
                    return Some(texture);
                }
                staging.allocated -= 1;
                continue;
            }
            if staging.allocated < STAGING {
                let descriptor = unsafe {
                    MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                        MTLPixelFormat::BGRA8Unorm,
                        width,
                        height,
                        false,
                    )
                };
                descriptor.setStorageMode(MTLStorageMode::Shared);
                descriptor.setUsage(MTLTextureUsage::ShaderRead);
                let texture = self.0.device.newTextureWithDescriptor(&descriptor)?;
                staging.allocated += 1;
                return Some(Texture(texture));
            }
            staging = screen.freed.wait(staging).unwrap();
        }
    }

    /// Copies `texture` into display `index`'s next drawable and presents it; the texture is
    /// free again once the GPU has copied it.
    fn show(&self, index: usize, texture: Texture) {
        let screen = &self.0.screens[index];
        screen.layer.setDrawableSize(CGSize {
            width: texture.0.width() as f64,
            height: texture.0.height() as f64,
        });
        let commands = self.0.queue.commandBuffer();
        let (Some(drawable), Some(commands)) = (screen.layer.nextDrawable(), commands) else {
            return screen.release(texture);
        };
        let Some(blit) = commands.blitCommandEncoder() else {
            return screen.release(texture);
        };
        unsafe { blit.copyFromTexture_toTexture(&texture.0, &drawable.texture()) };
        blit.endEncoding();
        let presented = Arc::clone(&screen.presented);
        let shown = RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
            let time = unsafe { drawable.as_ref() }.presentedTime();
            presented.lock().unwrap().record(index, time);
        });
        let drawable: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(&*drawable);
        unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(&shown)) };
        let screens = self.clone();
        let texture = Mutex::new(Some(texture));
        let copied = RcBlock::new(move |_: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            if let Some(texture) = texture.lock().unwrap().take() {
                screens.0.screens[index].release(texture);
            }
        });
        unsafe { commands.addCompletedHandler(RcBlock::as_ptr(&copied)) };
        commands.presentDrawable(drawable);
        commands.commit();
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
    for _ in 0..displays {
        let frame = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(1280.0, 800.0));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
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
            staging: Mutex::default(),
            freed: Condvar::new(),
            presenter: DispatchQueue::new("hypervisor.present", DispatchQueueAttr::SERIAL),
            presented: Arc::default(),
        });
        windows.push(window);
    }
    let shared = Screens(Arc::new(Shared {
        device,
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
            window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
            window.center();
            window.makeKeyAndOrderFront(None);
            delegate
        })
        .collect();
    app.activate();
    // Full screen once the run loop runs: the transition needs it.
    let full = MainThreadBound::new(windows.clone(), mtm);
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("the main queue runs on the main thread");
        for window in full.get(mtm) {
            window.toggleFullScreen(None);
        }
    });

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

    /// Returns the keyboard and trackpad to macOS: every held key released, the window out of
    /// full screen and the cursor shown.
    fn release(&self) {
        let held: Vec<u16> = self.ivars().held.borrow().iter().copied().collect();
        for key in held {
            self.key(key, false);
        }
        self.ivars().captured.set(false);
        NSCursor::unhide();
        if let Some(window) = self.window()
            && window.styleMask().contains(NSWindowStyleMask::FullScreen)
        {
            window.toggleFullScreen(None);
        }
    }
}
