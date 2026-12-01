//! One Mac window per guest display. AppKit runs on the main thread; each window's view is a
//! `CAMetalLayer` that the GPU device presents the guest's scanout into from its own queue.
#![expect(
    unsafe_code,
    reason = "AppKit, Core Animation and Metal calls whose preconditions are their types; Metal \
              devices, queues and layers' drawables are used from the device's queue, as Metal \
              allows, and AppKit objects only on the main thread"
)]

use std::ptr::NonNull;
use std::sync::{Arc, Mutex};
use std::thread;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use hypervisor_devices::gpu::Frame;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEvent,
    NSEventModifierFlags, NSEventType, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSString};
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
}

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

/// Called with a display's new size in pixels.
type Resized = Box<dyn Fn((u32, u32)) + Send>;

struct Screen {
    layer: Retained<CAMetalLayer>,
    /// The view's size in pixels.
    size: Mutex<(u32, u32)>,
    /// Called with the new size when the view's size in pixels changes.
    resized: Mutex<Option<Resized>>,
    /// The frame copied from the guest, which the GPU copies into a drawable.
    staging: Mutex<Option<Retained<ProtocolObject<dyn MTLTexture>>>>,
    presented: Arc<Mutex<Presented>>,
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
    /// The size in pixels of display `index`.
    pub fn size(&self, index: usize) -> (u32, u32) {
        *self.0.screens[index].size.lock().unwrap()
    }

    /// Calls `resized` with the new size in pixels whenever display `index`'s window changes it.
    pub fn on_resize(&self, index: usize, resized: impl Fn((u32, u32)) + Send + 'static) {
        *self.0.screens[index].resized.lock().unwrap() = Some(Box::new(resized));
    }

    /// Shows `frame` on display `index` at the next refresh; waits while every drawable is in
    /// use, which paces the guest to the display.
    pub fn present(&self, index: usize, frame: Frame<'_>) {
        let shared = &self.0;
        let screen = &shared.screens[index];
        let (width, height) = (frame.width as usize, frame.height as usize);
        if frame.pixels.len() < width * height * 4 {
            return;
        }
        let mut staging = screen.staging.lock().unwrap();
        if staging
            .as_ref()
            .is_none_or(|t| t.width() != width || t.height() != height)
        {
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
            *staging = shared.device.newTextureWithDescriptor(&descriptor);
        }
        let Some(texture) = staging.as_ref() else {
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
            texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                region,
                0,
                NonNull::new_unchecked(frame.pixels.as_ptr().cast_mut().cast()),
                width * 4,
            )
        };
        screen.layer.setDrawableSize(CGSize {
            width: width as f64,
            height: height as f64,
        });
        let Some(drawable) = screen.layer.nextDrawable() else {
            return;
        };
        let Some(commands) = shared.queue.commandBuffer() else {
            return;
        };
        let Some(blit) = commands.blitCommandEncoder() else {
            return;
        };
        unsafe { blit.copyFromTexture_toTexture(texture, &drawable.texture()) };
        blit.endEncoding();
        let presented = Arc::clone(&screen.presented);
        let handler = RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
            let time = unsafe { drawable.as_ref() }.presentedTime();
            presented.lock().unwrap().record(index, time);
        });
        let drawable: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(&*drawable);
        unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(&handler)) };
        commands.presentDrawable(drawable);
        commands.commit();
        // The staging texture is written again at the next flush.
        commands.waitUntilCompleted();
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
        let view = window.contentView().expect("a window's content view");
        view.setWantsLayer(true);
        view.setLayer(Some(&layer));
        screens.push(Screen {
            layer,
            size: Mutex::new(pixels(&window)),
            resized: Mutex::new(None),
            staging: Mutex::new(None),
            presented: Arc::default(),
        });
        windows.push(window);
    }
    let shared = Screens(Arc::new(Shared {
        device,
        queue,
        screens,
    }));
    let delegates: Vec<_> = windows
        .iter()
        .enumerate()
        .map(|(index, window)| {
            let delegate = WindowDelegate::new(mtm, shared.clone(), index);
            window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            window.center();
            window.makeKeyAndOrderFront(None);
            window.toggleFullScreen(None);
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
    drop(delegates);
    worker.join().expect("the guest's thread")
}

/// The size in pixels of the window's content.
fn pixels(window: &NSWindow) -> (u32, u32) {
    let Some(view) = window.contentView() else {
        return (0, 0);
    };
    let size = view.convertRectToBacking(view.bounds()).size;
    (size.width as u32, size.height as u32)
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
        let size = pixels(&window);
        if std::mem::replace(&mut *screen.size.lock().unwrap(), size) != size
            && let Some(resized) = &*screen.resized.lock().unwrap()
        {
            resized(size);
        }
    }
}
