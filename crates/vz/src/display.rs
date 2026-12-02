//! One Mac window per guest display. AppKit runs on the main thread; each window's view is a
//! `CAMetalLayer` that a presenter thread copies the guest's scanout into, and takes the keyboard
//! and the pointer for the guest's input devices. The pointer is the Mac's own cursor: its
//! position over the view is the guest's absolute pointer, and its image over the view is the
//! guest's cursor image, so it never waits for a guest frame.
//! Control-Option-Command-Escape releases the keyboard and pointer to macOS until the window is
//! clicked.
#![expect(
    unsafe_code,
    reason = "AppKit, Core Animation and Metal calls whose preconditions are their types; Metal \
              devices, queues and layers' drawables are used from the device's queue, as Metal \
              allows, and AppKit objects only on the main thread"
)]

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use hypervisor_core::input::{self, Pointer};
use hypervisor_core::protocol::InputEvent;
use hypervisor_devices::gpu::{CURSOR, Cursor, Display, Frame, Pixels};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSCursor, NSEvent,
    NSEventModifierFlags, NSEventType, NSImage, NSMainMenuWindowLevel, NSNormalWindowLevel,
    NSResponder, NSScreen, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_core_foundation::{
    CFData, CFMachPort, CFRetained, CFRunLoop, CGPoint, CGRect, CGSize, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider,
    CGDisplayCopyAllDisplayModes, CGDisplayIsBuiltin, CGDisplayMode, CGDisplayScreenSize, CGEvent,
    CGEventField, CGEventFlags, CGEventMask, CGEventTapLocation, CGEventTapOptions,
    CGEventTapPlacement, CGEventTapProxy, CGEventType, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGPreflightPostEventAccess, kCGColorSpaceSRGB,
};
use objc2_foundation::{NSNotification, NSNumber, NSObject, NSObjectProtocol, NSString};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLOrigin, MTLPixelFormat,
    MTLResourceOptions, MTLSize, MTLTexture,
};
use objc2_quartz_core::{
    CACurrentMediaTime, CAMetalDrawable, CAMetalLayer, CATransaction, kCAFilterLinear,
    kCAFilterNearest,
};

unsafe extern "C" {
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
}

/// `QOS_CLASS_USER_INTERACTIVE`.
const USER_INTERACTIVE: u32 = 0x21;

/// Runs the calling thread at user-interactive quality of service, as an app's main thread
/// runs: the threads between a key and its frame on the screen are scheduled ahead of other
/// work on a busy Mac.
pub(crate) fn interactive() {
    // Sets the calling thread's own scheduling class; it cannot fail for a valid class.
    unsafe { pthread_set_qos_class_self_np(USER_INTERACTIVE, 0) };
}

/// The windows' layers, which the GPU device presents into.
#[derive(Clone)]
pub struct Screens(Arc<Shared>);

struct Shared {
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    screens: Vec<Screen>,
    /// Takes the windows' input events for the guest.
    input: Mutex<Option<mpsc::Sender<Vec<InputEvent>>>>,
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

/// Called with a display's new size.
type Resized = Box<dyn Fn(Display) + Send>;

struct Screen {
    layer: Retained<CAMetalLayer>,
    /// When the guest last reported its pointer moving, on the media clock.
    moved: Mutex<f64>,
    /// The view's size.
    size: Mutex<Display>,
    /// Called with the new size when the view's size in pixels changes.
    resized: Mutex<Option<Resized>>,
    /// The newest frame the presenter has not taken, and what waits for frames to be copied.
    mailbox: Mutex<Mailbox>,
    /// Signalled when a frame is staged.
    staged: Condvar,
    presented: Arc<Mutex<Presented>>,
}

/// A display's frames between the GPU device and its presenter thread. A staged frame replaces
/// one the presenter has not taken yet, so the screen always shows the newest.
#[derive(Default)]
struct Mailbox {
    frame: Option<Staged>,
    /// The number of the last frame staged.
    staged: u64,
    /// The number of the last frame the GPU has copied into a drawable, or dropped.
    copied: u64,
    /// Calls to make once the frame of their number, or a later one, is copied.
    waiting: Vec<(u64, Done)>,
}

/// What waits for a frame to be copied: a flush's answer.
type Done = Box<dyn FnOnce() + Send>;

/// The pixels of the guest's scanouts, which the GPU copies into drawables directly: Metal buffers
/// holding its 2D resources' pixels or the renderer's host memory behind its blob resources, or
/// the renderer's Metal textures of its 3D resources.
#[derive(Clone)]
pub enum FrameBuffer {
    Buffer(Retained<ProtocolObject<dyn MTLBuffer>>),
    Texture(Retained<ProtocolObject<dyn MTLTexture>>),
}

#[expect(unsafe_code, reason = "Metal buffers and textures are thread-safe")]
unsafe impl Send for FrameBuffer {}

/// `VIRGL_NATIVE_HANDLE_METAL_TEXTURE`.
const NATIVE_HANDLE_METAL_TEXTURE: u32 = 2;

unsafe extern "C" {
    /// The resource's Metal texture for a scanout of `width` by `height` pixels, retained for the
    /// caller (UTM's virglrenderer).
    fn virgl_renderer_create_handle_for_scanout(
        res_id: u32,
        width: u32,
        height: u32,
        virgl_format: u32,
        padding: u32,
        stride: u32,
        offset: u32,
        handle: *mut *mut c_void,
    ) -> u32;
}

impl Pixels for FrameBuffer {
    fn zeroed(len: usize) -> Self {
        let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
        let buffer = device
            .newBufferWithLength_options(len.max(1), MTLResourceOptions::StorageModeShared)
            .expect("a Metal buffer");
        let mut pixels = FrameBuffer::Buffer(buffer);
        pixels.fill(0);
        pixels
    }

    fn host(address: u64, len: usize) -> Option<Self> {
        let device = MTLCreateSystemDefaultDevice()?;
        let bytes = NonNull::new(address as *mut c_void)?;
        // Page-aligned host memory of `len` bytes that the renderer keeps while the blob lives,
        // and the device drops this buffer with the blob.
        let buffer = unsafe {
            device.newBufferWithBytesNoCopy_length_options_deallocator(
                bytes,
                len,
                MTLResourceOptions::StorageModeShared,
                None,
            )
        };
        if buffer.is_none() {
            eprintln!(
                "display: no Metal buffer over {len:#x} bytes of host memory at {address:#x}"
            );
        }
        buffer.map(FrameBuffer::Buffer)
    }

    fn texture(resource_id: u32, width: u32, height: u32) -> Option<Self> {
        let mut handle = std::ptr::null_mut();
        // A 3D resource's texture: the format, padding, stride and offset describe shared memory
        // only.
        let kind = unsafe {
            virgl_renderer_create_handle_for_scanout(
                resource_id,
                width,
                height,
                0,
                0,
                0,
                0,
                &mut handle,
            )
        };
        if kind != NATIVE_HANDLE_METAL_TEXTURE {
            eprintln!("display: resource {resource_id} has no Metal texture");
            return None;
        }
        // A texture retained for this caller, released when the device drops it.
        unsafe { Retained::from_raw(handle.cast::<ProtocolObject<dyn MTLTexture>>()) }
            .map(FrameBuffer::Texture)
    }
}

impl FrameBuffer {
    /// The bytes of a buffer; a texture's are the GPU's alone.
    fn bytes(&self) -> (*mut u8, usize) {
        match self {
            FrameBuffer::Buffer(buffer) => (buffer.contents().as_ptr().cast(), buffer.length()),
            FrameBuffer::Texture(_) => (NonNull::dangling().as_ptr(), 0),
        }
    }
}

impl Deref for FrameBuffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        let (bytes, len) = self.bytes();
        // Shared storage: `contents` is `length` bytes the CPU may access while the buffer lives.
        unsafe { std::slice::from_raw_parts(bytes, len) }
    }
}

impl DerefMut for FrameBuffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        let (bytes, len) = self.bytes();
        unsafe { std::slice::from_raw_parts_mut(bytes, len) }
    }
}

/// Flushed and presented frames. Every 5 s of presented frames, from the drawables'
/// `presentedTime`: their rate, the longest interval, the time from a flush to its frame on the
/// screen, and the time from a key going down to the next flush. The first frame presented, and
/// each frame flushed after a second without one, with its wall-clock time. macOS reports a
/// frame as presented only when the next one is, so what follows a pause is timed to its flush.
#[derive(Default)]
struct Presented {
    since: f64,
    last: f64,
    frames: u32,
    longest: f64,
    /// The sum and the maximum of flush-to-screen times in this window.
    waited: f64,
    slowest: f64,
    /// Frames whose drawable was never shown.
    unshown: u64,
    /// When the last frame was flushed, on the media clock.
    flushed: f64,
    /// When the last key went down that no frame was flushed since, on the media clock.
    pressed: Option<f64>,
    /// Keys whose next frame was flushed in this window, and the sum and the maximum of the time.
    keys: u32,
    typed: f64,
    slowest_key: f64,
}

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

/// A frame handed to a display's presenter: a texture, or `height` rows `stride` bytes apart from
/// `offset` in a buffer; `flushed` is when the guest flushed it, on the media clock.
struct Staged {
    number: u64,
    buffer: FrameBuffer,
    offset: usize,
    stride: usize,
    width: usize,
    height: usize,
    flushed: f64,
}

/// Seconds since the Unix epoch at `time` on the media clock that `presentedTime` uses.
fn wall(time: f64) -> f64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    now - (CACurrentMediaTime() - time)
}

impl Presented {
    /// A frame was flushed at `flushed`: the answer to the last key, if one waits.
    fn flushed(&mut self, index: usize, flushed: f64) {
        if self.flushed != 0.0 && flushed - self.flushed >= 1.0 {
            eprintln!(
                "display {index}: frame after {:.1} s idle flushed at {:.3}",
                flushed - self.flushed,
                wall(flushed)
            );
        }
        self.flushed = flushed;
        if let Some(pressed) = self.pressed.take() {
            self.keys += 1;
            self.typed += flushed - pressed;
            self.slowest_key = self.slowest_key.max(flushed - pressed);
        }
    }

    /// Records a frame flushed at `flushed` and shown at `time`, both on the media clock.
    fn record(&mut self, index: usize, flushed: f64, time: f64) {
        if time == 0.0 {
            self.unshown += 1;
            if self.unshown.is_power_of_two() {
                eprintln!("display {index}: {} frames not shown", self.unshown);
            }
            return;
        }
        // A frame that a pause followed is reported when the pause ends, as presented then.
        if self.flushed - flushed >= 0.1 && time >= self.flushed {
            return;
        }
        if self.last == 0.0 {
            eprintln!(
                "display {index}: first frame presented at {:.3}",
                wall(time)
            );
        }
        if self.frames == 0 {
            (self.since, self.longest, self.waited, self.slowest) = (time, 0.0, 0.0, 0.0);
        } else {
            self.longest = self.longest.max(time - self.last);
        }
        self.last = time;
        self.frames += 1;
        self.waited += time - flushed;
        self.slowest = self.slowest.max(time - flushed);
        let elapsed = time - self.since;
        if elapsed >= 5.0 {
            if self.keys > 0 {
                eprintln!(
                    "display {index}: key to flush {:.1} ms mean, {:.1} ms max over {} keys",
                    self.typed / f64::from(self.keys) * 1e3,
                    self.slowest_key * 1e3,
                    self.keys
                );
                (self.keys, self.typed, self.slowest_key) = (0, 0.0, 0.0);
            }
            eprintln!(
                "display {index}: {} frames presented in {elapsed:.1} s ({:.1}/s), longest interval {:.1} ms, flush to screen {:.1} ms mean, {:.1} ms max",
                self.frames - 1,
                (self.frames - 1) as f64 / elapsed,
                self.longest * 1e3,
                self.waited / self.frames as f64 * 1e3,
                self.slowest * 1e3,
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

    /// Sends the windows' keyboard and pointer events to `input`.
    /// `input` runs on a thread of its own, so the main thread never waits on the guest.
    pub fn on_input(&self, input: impl Fn(&[InputEvent]) + Send + 'static) {
        let (events, received) = mpsc::channel::<Vec<InputEvent>>();
        thread::Builder::new()
            .name("hypervisor-input".into())
            .spawn(move || {
                interactive();
                for events in received {
                    input(&events);
                }
            })
            .expect("an input thread");
        *self.0.input.lock().unwrap() = Some(events);
    }

    /// A key went down: the next frame flushed to each display is its answer.
    fn pressed(&self) {
        let now = CACurrentMediaTime();
        for screen in &self.0.screens {
            screen.presented.lock().unwrap().pressed = Some(now);
        }
    }

    fn input(&self, events: &[InputEvent]) {
        if let Some(input) = &*self.0.input.lock().unwrap() {
            let _ = input.send(events.to_vec());
        }
    }

    /// Stages `frame` for display `index`'s next refresh and returns its number. It never waits:
    /// the guest is paced by `after`, which holds each flush's answer until its frame is copied. A
    /// frame that cannot be shown is number 0, which waits for nothing.
    pub fn present(&self, index: usize, frame: Frame<'_, FrameBuffer>) -> u64 {
        let flushed = CACurrentMediaTime();
        let screen = &self.0.screens[index];
        let (width, height) = (frame.width as usize, frame.height as usize);
        let (stride, offset) = (frame.stride as usize, frame.offset as usize);
        let mut mailbox = screen.mailbox.lock().unwrap();
        if matches!(frame.pixels, FrameBuffer::Buffer(_))
            && (stride < width * 4 || frame.pixels.len() < offset + stride * height)
        {
            return 0;
        }
        screen.presented.lock().unwrap().flushed(index, flushed);
        mailbox.staged += 1;
        let number = mailbox.staged;
        mailbox.frame = Some(Staged {
            number,
            buffer: frame.pixels.clone(),
            offset,
            stride,
            width,
            height,
            flushed,
        });
        screen.staged.notify_one();
        number
    }

    /// The guest's pointer image on a display becomes the Mac cursor's image over its view; where
    /// the guest shows none, a clear one.
    pub fn cursor(&self, cursor: Cursor) {
        let (scanout, hot, pixels) = match cursor {
            Cursor::Image {
                scanout,
                hot,
                pixels,
            } => (scanout, hot, pixels),
            Cursor::Hidden { scanout } => {
                (scanout, (0, 0), vec![0; (CURSOR * CURSOR * 4) as usize])
            }
        };
        let Some(image) = cursor_image(&pixels) else {
            return;
        };
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            eprintln!("display {scanout}: the guest's pointer image arrived, hot spot {hot:?}")
        });
        let shown = Shown::Image(CursorImage(image), hot);
        DispatchQueue::main().exec_async(move || {
            VIEWS.with_borrow(|views| {
                if let Some(view) = views.get(scanout) {
                    view.show(shown);
                }
            });
        });
    }

    /// The guest reported its pointer moving on display `index`: the first report after a second
    /// without one is logged with its wall-clock time, which against the time of the Mac's
    /// event is how long the guest's compositor takes to follow the pointer.
    pub fn pointer_moved(&self, index: usize) {
        let Some(screen) = self.0.screens.get(index) else {
            return;
        };
        let now = CACurrentMediaTime();
        let mut moved = screen.moved.lock().unwrap();
        if now - *moved >= 1.0 {
            eprintln!(
                "display {index}: guest pointer moved after {:.1} s at {:.3}",
                now - *moved,
                wall(now)
            );
        }
        *moved = now;
    }

    /// The displays' sizes in pixels.
    fn sizes(&self) -> Vec<(u32, u32)> {
        (0..self.count())
            .map(|index| self.size(index).pixels)
            .collect()
    }

    /// Calls `then` once display `index` has copied frame `number`, or a later one: at once if
    /// it has.
    pub fn after(&self, index: usize, number: u64, then: impl FnOnce() + Send + 'static) {
        let mut mailbox = self.0.screens[index].mailbox.lock().unwrap();
        if mailbox.copied >= number {
            drop(mailbox);
            then();
        } else {
            mailbox.waiting.push((number, Box::new(then)));
        }
    }

    /// Display `index`'s presenter: waits for a staged frame, then for the layer's next drawable,
    /// and copies into it the newest frame staged by then, so a frame never ages while the
    /// display or the GPU holds the drawables.
    fn presenter(&self, index: usize) {
        let screen = &self.0.screens[index];
        interactive();
        let mut first = true;
        // The frame size and filter the layer is set for.
        let mut layout = None;
        // Frames taken and frames that got no drawable since `since`, reported every 5 s.
        let (mut since, mut taken, mut undrawn, mut staged_since) = (Instant::now(), 0, 0, 0);
        loop {
            let mut mailbox = screen.mailbox.lock().unwrap();
            let (width, height) = loop {
                if since.elapsed() >= Duration::from_secs(5) {
                    eprintln!(
                        "display {index}: {} frames staged, {taken} taken, {undrawn} without a drawable in 5 s",
                        mailbox.staged - staged_since
                    );
                    (since, taken, undrawn, staged_since) = (Instant::now(), 0, 0, mailbox.staged);
                }
                match &mailbox.frame {
                    Some(staged) => break (staged.width, staged.height),
                    None => {
                        mailbox = screen
                            .staged
                            .wait_timeout(mailbox, Duration::from_secs(5))
                            .unwrap()
                            .0
                    }
                }
            };
            drop(mailbox);
            if std::mem::take(&mut first) {
                let bounds = screen.layer.bounds().size;
                eprintln!(
                    "display {index}: first frame {width}x{height} into a layer of {}x{} points",
                    bounds.width, bounds.height
                );
            }
            // The layer's drawable size and filter follow the frame: a frame the window shows at
            // a whole multiple of its pixels keeps them sharp. They change in a transaction of
            // their own, as this thread has no run loop to commit an implicit one.
            let backing = screen.layer.bounds().size.width * screen.layer.contentsScale();
            let whole = backing % width as f64 == 0.0;
            if layout != Some((width, height, whole)) {
                layout = Some((width, height, whole));
                CATransaction::begin();
                screen.layer.setDrawableSize(CGSize {
                    width: width as f64,
                    height: height as f64,
                });
                screen.layer.setMagnificationFilter(if whole {
                    unsafe { kCAFilterNearest }
                } else {
                    unsafe { kCAFilterLinear }
                });
                CATransaction::commit();
                CATransaction::flush();
            }
            // Waits while the display and the GPU hold every drawable, a second at most.
            let drawable = screen.layer.nextDrawable();
            // The newest frame; one of another size waits for a drawable of its own.
            let staged = screen
                .mailbox
                .lock()
                .unwrap()
                .frame
                .take_if(|staged| (staged.width, staged.height) == (width, height));
            let Some(staged) = staged else {
                continue;
            };
            taken += 1;
            let number = staged.number;
            if !drawable.is_some_and(|drawable| self.show(index, staged, &drawable)) {
                undrawn += 1;
                self.copied(index, number);
            }
        }
    }

    /// Copies the frame (a texture, or at `offset` in a buffer with rows `stride` bytes apart)
    /// into `drawable` and presents it; whether the copy was committed. Once the GPU has copied
    /// it, what waits for the frame runs, so the guest reuses no buffer the copy still reads.
    fn show(
        &self,
        index: usize,
        staged: Staged,
        drawable: &ProtocolObject<dyn CAMetalDrawable>,
    ) -> bool {
        let Staged {
            number,
            buffer,
            offset,
            stride,
            width,
            height,
            flushed,
        } = staged;
        let screen = &self.0.screens[index];
        let Some(commands) = self.0.queue.commandBuffer() else {
            return false;
        };
        let Some(blit) = commands.blitCommandEncoder() else {
            return false;
        };
        let size = MTLSize {
            width,
            height,
            depth: 1,
        };
        let origin = MTLOrigin { x: 0, y: 0, z: 0 };
        match &buffer {
            FrameBuffer::Buffer(source) => unsafe {
                blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                    source,
                    offset,
                    stride,
                    stride * height,
                    size,
                    &drawable.texture(),
                    0,
                    0,
                    origin,
                )
            },
            FrameBuffer::Texture(source) => unsafe {
                blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                    source,
                    0,
                    0,
                    origin,
                    size,
                    &drawable.texture(),
                    0,
                    0,
                    origin,
                )
            },
        }
        blit.endEncoding();
        let presented = Arc::clone(&screen.presented);
        let shown = RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
            let time = unsafe { drawable.as_ref() }.presentedTime();
            presented.lock().unwrap().record(index, flushed, time);
        });
        let drawable: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(drawable);
        unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(&shown)) };
        let screens = self.clone();
        let copied = RcBlock::new(
            move |commands: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                if let Some(error) = unsafe { commands.as_ref() }.error() {
                    eprintln!("display {index}: Metal: {}", crate::message(&error));
                }
                screens.copied(index, number);
            },
        );
        unsafe { commands.addCompletedHandler(RcBlock::as_ptr(&copied)) };
        commands.presentDrawable(drawable);
        commands.commit();
        drop(buffer);
        true
    }

    /// Frame `number` of display `index` is copied, or dropped: runs what waited for it.
    fn copied(&self, index: usize, number: u64) {
        let mut mailbox = self.0.screens[index].mailbox.lock().unwrap();
        mailbox.copied = mailbox.copied.max(number);
        let (ready, waiting) = std::mem::take(&mut mailbox.waiting)
            .into_iter()
            .partition(|(waits, _)| *waits <= number);
        mailbox.waiting = waiting;
        drop(mailbox);
        ready.into_iter().for_each(|(_, then): (u64, Done)| then());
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
    // The windows open under the accessory policy: macOS shows an accessory app's windows
    // whether or not it activates the app, and a regular app's only once it has been active.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
    let queue = device.newCommandQueue().expect("a Metal command queue");

    let mut windows = Vec::new();
    let mut screens = Vec::new();
    let macs = NSScreen::screens(mtm);
    // Scratch guests (`HYPERVISOR_TEST_SCREEN=built-in`) show on the Mac's built-in panel alone,
    // and never take the focus from the owner's apps.
    let scratch = std::env::var("HYPERVISOR_TEST_SCREEN").is_ok_and(|screen| screen == "built-in");
    let built_in = macs
        .iter()
        .find(|mac| CGDisplayIsBuiltin(screen_number(mac)));
    for index in 0..displays as usize {
        // Display `index` covers the Mac's screen `index`, or the last.
        let mac = match (&built_in, scratch) {
            (Some(built_in), true) => built_in.clone(),
            (None, true) => {
                panic!("`HYPERVISOR_TEST_SCREEN=built-in` on a Mac without a built-in panel")
            }
            (_, false) => macs
                .iter()
                .nth(index.min(macs.count().saturating_sub(1)))
                .expect("a screen"),
        };
        let window: Retained<NSWindow> = DisplayWindow::new(mtm, mac.frame()).into_super();
        unsafe { window.setReleasedWhenClosed(false) };
        cover(&window);
        let size = display(&window);
        // A panel with an adaptive refresh rate slows down while its picture is still, and the
        // first frame after a pause waits for its slow refresh.
        eprintln!(
            "display {index} is on {}, {}x{} pixels, {}x{} mm at {} Hz, refreshed every {:.1} to {:.1} ms",
            mac.localizedName(),
            size.pixels.0,
            size.pixels.1,
            size.millimetres.0,
            size.millimetres.1,
            size.refresh,
            mac.minimumRefreshInterval() * 1e3,
            mac.maximumRefreshInterval() * 1e3
        );
        window.setTitle(&NSString::from_str(title));
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        // The guest's picture is sRGB, which macOS matches to the panel's colours.
        let srgb = unsafe { CGColorSpace::with_name(Some(kCGColorSpaceSRGB)) };
        layer.setColorspace(srgb.as_deref());
        layer.setFramebufferOnly(false);
        // One drawable on the screen and one being filled: a frame is shown at the next refresh.
        layer.setMaximumDrawableCount(2);
        layer.setOpaque(true);
        layer.setContentsScale(window.backingScaleFactor());
        screens.push(Screen {
            layer,
            moved: Mutex::new(0.0),
            size: Mutex::new(size),
            resized: Mutex::new(None),
            mailbox: Mutex::default(),
            staged: Condvar::new(),
            presented: Arc::default(),
        });
        windows.push(window);
    }
    let shared = Screens(Arc::new(Shared {
        queue,
        screens,
        input: Mutex::new(None),
    }));
    for index in 0..shared.0.screens.len() {
        let screens = shared.clone();
        thread::Builder::new()
            .name(format!("hypervisor-display-{index}"))
            .spawn(move || screens.presenter(index))
            .expect("a presenter thread");
    }
    // Each pointer move reaches the guest as it happens.
    NSEvent::setMouseCoalescingEnabled(false);
    for (index, (window, screen)) in windows.iter().zip(&shared.0.screens).enumerate() {
        // A scratch guest's view starts released: nothing of the owner's input is taken until
        // its window is clicked.
        let view = InputView::new(mtm, shared.clone(), index, !scratch);
        view.setWantsLayer(true);
        view.setLayer(Some(&screen.layer));
        window.setContentView(Some(&view));
        window.makeFirstResponder(Some(&view));
        VIEWS.with_borrow_mut(|views| views.push(view));
    }
    if !scratch {
        tap_keys();
    }
    let delegates: Vec<_> = windows
        .iter()
        .enumerate()
        .map(|(index, window)| {
            let delegate = WindowDelegate::new(mtm, shared.clone(), index);
            window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            window.setAcceptsMouseMovedEvents(true);
            if !scratch {
                window.makeKeyAndOrderFront(None);
            }
            // In front even while another app is active: activation is the user's to give.
            window.orderFrontRegardless();
            delegate
        })
        .collect();
    // With its windows on the screen the app becomes a regular one, in the Dock and the app
    // switcher, and is activated once, never again, so a running guest never takes the focus
    // later. Cooperative activation (`activate`) waits for the active app to yield, which no app
    // does for a process launchd starts, and macOS refuses this one while the user types: the
    // windows show all the same, and a click gives them the keyboard. A scratch guest stays an
    // accessory, out of the Dock, and is never activated.
    if !scratch {
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        #[expect(
            deprecated,
            reason = "the one activation that needs no other app to yield, for a process launchd starts"
        )]
        app.activateIgnoringOtherApps(true);
    }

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
    VIEWS.with_borrow_mut(Vec::clear);
    drop(delegates);
    worker.join().expect("the guest's thread")
}

thread_local! {
    /// The session event tap that takes the keys macOS keeps for itself, on the main thread.
    static TAP: RefCell<Option<CFRetained<CFMachPort>>> = const { RefCell::new(None) };
    /// Each display's view, on the main thread.
    static VIEWS: RefCell<Vec<Retained<InputView>>> = const { RefCell::new(Vec::new()) };
}

/// Takes the keys macOS keeps for itself (Command-Tab, Mission Control, the app switcher's and
/// the Dock's shortcuts) before macOS acts on them: a session event tap at the head hands every
/// key down and up to the captured view of the key window instead. A tap that consumes keys
/// needs Accessibility for the app; without it none is created and the view takes the keys AppKit
/// gives it.
fn tap_keys() {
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

/// The key window's view while this app is active and the view has the keyboard.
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
    view.ivars().captured.get().then_some(view)
}

/// Makes the window cover its screen, menu bar and Dock included.
fn cover(window: &NSWindow) {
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

/// The screen's CoreGraphics display.
fn screen_number(screen: &NSScreen) -> u32 {
    screen
        .deviceDescription()
        .objectForKey(&NSString::from_str("NSScreenNumber"))
        .and_then(|number| number.downcast::<NSNumber>().ok())
        .map_or(0, |number| number.unsignedIntValue())
}

/// The window's content as the guest's display: its size in the pixels that reach the panel
/// resampled at most once, and in millimetres on the panel, and the screen's refresh rate. Where
/// the screen's backing store is a whole multiple of the panel's native mode, macOS scales it
/// down exactly, and the pixels are the panel's own; in a scaled mode macOS resamples the backing
/// store to the panel, as it does every app's picture, and the pixels are the backing store's.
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
    let native = native_pixels(number)
        .filter(|&(width, height)| {
            backing.0.is_multiple_of(width) && backing.1.is_multiple_of(height)
        })
        .unwrap_or(backing);
    let content = view.bounds().size;
    let share = |part: f64, whole: f64, of: f64| (of * part / whole.max(1.0)).round() as u32;
    let pixels = (
        share(content.width, frame.width, native.0 as f64),
        share(content.height, frame.height, native.1 as f64),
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

/// What the Mac's cursor shows over a display's view.
enum Shown {
    /// The Mac's arrow: the guest has given no pointer image.
    Arrow,
    /// The guest's pointer image, with its hot spot in the image's pixels.
    Image(CursorImage, (u32, u32)),
}

pub(crate) struct ViewIvars {
    screens: Screens,
    /// The display the view shows.
    index: usize,
    pointer: RefCell<Pointer>,
    shown: RefCell<Shown>,
    /// Whether the keyboard and pointer go to the guest.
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
    /// A display window's view: the layer the scanout is presented into, the keyboard and the
    /// pointer.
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
            self.typed(event.keyCode(), false, false, false);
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

        /// A click on the window of an inactive app reaches the guest as well as activating it.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        /// The cursor over the view is the guest's while the guest has the pointer.
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if let Some(cursor) = self.cursor() {
                self.addCursorRect_cursor(self.bounds(), &cursor);
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if !self.ivars().captured.replace(true) {
                if let Some(window) = self.window() {
                    cover(&window);
                }
                self.cursor_changed();
                return;
            }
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
    fn new(
        mtm: MainThreadMarker,
        screens: Screens,
        index: usize,
        captured: bool,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars {
            screens,
            index,
            pointer: RefCell::default(),
            shown: RefCell::new(Shown::Arrow),
            captured: Cell::new(captured),
            held: RefCell::default(),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn pressed(&self, event: &NSEvent) {
        let chord = NSEventModifierFlags::Control
            | NSEventModifierFlags::Option
            | NSEventModifierFlags::Command;
        let chord = event.modifierFlags().contains(chord);
        self.typed(event.keyCode(), true, chord, event.isARepeat());
    }

    /// A key pressed or released, `chord` with Control, Option and Command held:
    /// Control-Option-Command-Escape releases the keyboard and pointer, any other goes to the
    /// guest; macOS's repeats do not, the guest repeats keys itself.
    fn typed(&self, code: u16, down: bool, chord: bool, repeat: bool) {
        if down && chord && code == 0x35 {
            self.release();
        } else if !(down && repeat) {
            self.key(code, down);
        }
    }

    /// Sends `events` while the keyboard and pointer are captured.
    fn send(&self, events: &[InputEvent]) {
        if self.ivars().captured.get() {
            self.ivars().screens.input(events);
        }
    }

    fn key(&self, mac: u16, down: bool) {
        let Some(code) = input::key(mac) else {
            return;
        };
        if down && self.ivars().captured.get() {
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
    /// shown. `None`, the Mac's arrow, while macOS has the pointer or the guest has given no
    /// image.
    fn cursor(&self) -> Option<Retained<NSCursor>> {
        let ivars = self.ivars();
        if !ivars.captured.get() {
            return None;
        }
        // Scanout pixels to the view's points; the frame fills the view.
        let width = ivars.screens.size(ivars.index).pixels.0;
        let scale = self.bounds().size.width / f64::from(width.max(1));
        let side = f64::from(CURSOR) * scale;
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
    /// edge while `held` there by a button. `None` where the cursor is outside the view: the key
    /// window is sent the cursor's moves over the whole screen.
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
        (inside || held).then(|| Pointer::position(&ivars.screens.sizes(), ivars.index, x, y))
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

    /// Returns the keyboard and pointer to macOS: every held key released, the window an
    /// ordinary one and the cursor the Mac's.
    fn release(&self) {
        let held: Vec<u16> = self.ivars().held.borrow().iter().copied().collect();
        for key in held {
            self.key(key, false);
        }
        self.ivars().captured.set(false);
        if let Some(window) = self.window() {
            uncover(&window);
        }
        self.cursor_changed();
    }
}
