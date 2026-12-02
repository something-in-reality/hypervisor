//! A display's presenter: the thread that copies the guest's newest frame into the window's
//! `CAMetalLayer`, and the frames' way to it from the GPU device.

use std::ffi::c_void;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use hypervisor_core::display::{DRAWABLES, Event, Frames, Mailbox};
use hypervisor_devices::gpu::{Frame, Pixels};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGColor, CGColorSpace, kCGColorSpaceSRGB};
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLOrigin, MTLPixelFormat,
    MTLResourceOptions, MTLSize, MTLTexture,
};
use objc2_quartz_core::{
    CACurrentMediaTime, CAMetalDrawable, CAMetalLayer, CATextLayer, CATransaction, kCAFilterLinear,
    kCAFilterNearest,
};

use super::record::record;
use super::wall;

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

/// What waits for a frame to be copied: a flush's answer.
type Done = Box<dyn FnOnce() + Send>;

/// A frame handed to a presenter: a texture, or `height` rows `stride` bytes apart from `offset`
/// in a buffer; `flushed` is when the guest flushed it, on the media clock.
struct Staged {
    buffer: FrameBuffer,
    offset: usize,
    stride: usize,
    width: usize,
    height: usize,
    flushed: f64,
}

/// A display's layer and the thread that presents the guest's frames into it.
///
/// A frame is copied into a drawable and presented as it arrives, which puts it on the screen at
/// the display's next refresh; the newest frame is chosen once a drawable is in hand, so none
/// ages while the display and the GPU hold the layer's drawables.
pub(super) struct Presenter {
    /// The display's number, for the log.
    index: usize,
    layer: Retained<CAMetalLayer>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    mailbox: Mutex<Mailbox<Staged, Done>>,
    /// Signalled when a frame is staged.
    staged: Condvar,
    frames: Mutex<Frames>,
    /// The readout over the picture's bottom left corner, with `HYPERVISOR_OVERLAY` set: each
    /// second's frames, for looking at a scratch guest.
    overlay: Option<Retained<CATextLayer>>,
}

#[expect(
    unsafe_code,
    reason = "Metal command queues and CAMetalLayer's drawables are thread-safe, and layers \
              change in transactions on any thread"
)]
unsafe impl Send for Presenter {}
#[expect(
    unsafe_code,
    reason = "Metal command queues and CAMetalLayer's drawables are thread-safe"
)]
unsafe impl Sync for Presenter {}

impl Presenter {
    /// A presenter for display `index` with a layer of `scale` pixels to a point, and its
    /// thread.
    pub(super) fn new(index: usize, scale: f64) -> Arc<Self> {
        let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
        let queue = device.newCommandQueue().expect("a Metal command queue");
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        // The guest's picture is sRGB, which macOS matches to the panel's colours.
        let srgb = unsafe { CGColorSpace::with_name(Some(kCGColorSpaceSRGB)) };
        layer.setColorspace(srgb.as_deref());
        layer.setFramebufferOnly(false);
        layer.setMaximumDrawableCount(DRAWABLES);
        layer.setOpaque(true);
        layer.setContentsScale(scale);
        let overlay = std::env::var_os("HYPERVISOR_OVERLAY").map(|_| {
            let text = CATextLayer::new();
            text.setFrame(CGRect::new(
                CGPoint::new(0.0, 0.0),
                CGSize::new(460.0, 58.0),
            ));
            text.setContentsScale(scale);
            text.setFontSize(14.0);
            text.setForegroundColor(Some(&CGColor::new_srgb(1.0, 1.0, 1.0, 1.0)));
            text.setBackgroundColor(Some(&CGColor::new_srgb(0.0, 0.0, 0.0, 0.7)));
            layer.addSublayer(&text);
            text
        });
        let frames = match overlay {
            Some(_) => Frames::every(1.0),
            None => Frames::default(),
        };
        let presenter = Arc::new(Self {
            index,
            layer,
            queue,
            mailbox: Mutex::default(),
            staged: Condvar::new(),
            frames: Mutex::new(frames),
            overlay,
        });
        let thread = Arc::clone(&presenter);
        crate::qos::interactive(&format!("hypervisor-display-{index}"), move || thread.run())
            .expect("a presenter thread");
        presenter
    }

    /// The layer the frames are presented into.
    pub(super) fn layer(&self) -> &CAMetalLayer {
        &self.layer
    }

    /// A key went down: the next frame flushed is its answer.
    pub(super) fn pressed(&self) {
        self.frames.lock().unwrap().pressed(CACurrentMediaTime());
    }

    /// Stages `frame` for the next refresh and returns its number. It never waits: the guest is
    /// paced by [`after`](Self::after), which holds each flush's answer until its frame is
    /// copied. A frame that cannot be shown is number 0, which waits for nothing.
    pub(super) fn stage(&self, frame: Frame<'_, FrameBuffer>) -> u64 {
        let flushed = CACurrentMediaTime();
        let (width, height) = (frame.width as usize, frame.height as usize);
        let (stride, offset) = (frame.stride as usize, frame.offset as usize);
        if matches!(frame.pixels, FrameBuffer::Buffer(_))
            && (stride < width * 4 || frame.pixels.len() < offset + stride * height)
        {
            return 0;
        }
        let index = self.index;
        if let Some(idle) = self.frames.lock().unwrap().flushed(flushed) {
            eprintln!(
                "display {index}: frame after {idle:.1} s idle flushed at {:.3}",
                wall(flushed)
            );
        }
        let number = self.mailbox.lock().unwrap().stage(Staged {
            buffer: frame.pixels.clone(),
            offset,
            stride,
            width,
            height,
            flushed,
        });
        self.staged.notify_one();
        record(
            flushed,
            Event::Flush {
                display: index,
                number,
                width: frame.width,
                height: frame.height,
            },
        );
        number
    }

    /// Calls `then` once frame `number` or a later one is copied: at once if it is.
    pub(super) fn after(&self, number: u64, then: impl FnOnce() + Send + 'static) {
        let copied = self.mailbox.lock().unwrap().after(number, Box::new(then));
        if let Some(then) = copied {
            then();
        }
    }

    /// The presenter's thread: waits for a staged frame, then for the layer's next drawable, and
    /// copies into it the newest frame staged by then.
    fn run(self: Arc<Self>) {
        let index = self.index;
        let mut first = true;
        // The frame size and filter the layer is set for.
        let mut layout = None;
        // Frames taken and frames that got no drawable since `since`, reported every 5 s.
        let (mut since, mut taken, mut undrawn, mut staged_since) = (Instant::now(), 0, 0, 0);
        loop {
            let mut mailbox = self.mailbox.lock().unwrap();
            let (width, height) = loop {
                if since.elapsed() >= Duration::from_secs(5) {
                    eprintln!(
                        "display {index}: {} frames staged, {taken} taken, {undrawn} without a drawable in 5 s",
                        mailbox.staged() - staged_since
                    );
                    (since, taken, undrawn, staged_since) =
                        (Instant::now(), 0, 0, mailbox.staged());
                }
                match mailbox.frame() {
                    Some(staged) => break (staged.width, staged.height),
                    None => {
                        mailbox = self
                            .staged
                            .wait_timeout(mailbox, Duration::from_secs(5))
                            .unwrap()
                            .0
                    }
                }
            };
            drop(mailbox);
            if std::mem::take(&mut first) {
                let bounds = self.layer.bounds().size;
                eprintln!(
                    "display {index}: first frame {width}x{height} into a layer of {}x{} points",
                    bounds.width, bounds.height
                );
            }
            // The layer's drawable size and filter follow the frame: a frame the window shows at
            // a whole multiple of its pixels keeps them sharp. They change in a transaction of
            // their own, as this thread has no run loop to commit an implicit one.
            let backing = self.layer.bounds().size.width * self.layer.contentsScale();
            let whole = backing % width as f64 == 0.0;
            if layout != Some((width, height, whole)) {
                layout = Some((width, height, whole));
                CATransaction::begin();
                self.layer.setDrawableSize(CGSize {
                    width: width as f64,
                    height: height as f64,
                });
                self.layer.setMagnificationFilter(if whole {
                    unsafe { kCAFilterNearest }
                } else {
                    unsafe { kCAFilterLinear }
                });
                CATransaction::commit();
                CATransaction::flush();
            }
            // Waits while the display and the GPU hold every drawable, a second at most.
            let asked = CACurrentMediaTime();
            let drawable = self.layer.nextDrawable();
            record(
                asked,
                Event::Drawable {
                    display: index,
                    waited: CACurrentMediaTime() - asked,
                },
            );
            // The newest frame; one of another size waits for a drawable of its own.
            let staged = self
                .mailbox
                .lock()
                .unwrap()
                .take_if(|staged| (staged.width, staged.height) == (width, height));
            let Some((number, staged)) = staged else {
                continue;
            };
            taken += 1;
            if !drawable.is_some_and(|drawable| self.show(number, staged, &drawable)) {
                undrawn += 1;
                self.copied(number);
            }
        }
    }

    /// Copies frame `number` into `drawable` and presents it; whether the copy was committed.
    /// Once the GPU has copied it, what waits for the frame runs, so the guest reuses no buffer
    /// the copy still reads.
    fn show(
        self: &Arc<Self>,
        number: u64,
        staged: Staged,
        drawable: &ProtocolObject<dyn CAMetalDrawable>,
    ) -> bool {
        let Staged {
            buffer,
            offset,
            stride,
            width,
            height,
            flushed,
        } = staged;
        let index = self.index;
        let Some(commands) = self.queue.commandBuffer() else {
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
        let presenter = Arc::clone(self);
        let shown = RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
            let time = unsafe { drawable.as_ref() }.presentedTime();
            presenter.presented(number, flushed, time);
        });
        let drawable: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(drawable);
        unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(&shown)) };
        let presenter = Arc::clone(self);
        let committed = CACurrentMediaTime();
        self.frames.lock().unwrap().drawable(flushed, committed);
        let copied = RcBlock::new(
            move |commands: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                let commands = unsafe { commands.as_ref() };
                if let Some(error) = commands.error() {
                    eprintln!("display {index}: Metal: {}", crate::message(&error));
                }
                presenter.frames.lock().unwrap().copied(
                    committed,
                    commands.GPUStartTime(),
                    commands.GPUEndTime(),
                );
                presenter.copied(number);
            },
        );
        unsafe { commands.addCompletedHandler(RcBlock::as_ptr(&copied)) };
        commands.presentDrawable(drawable);
        commands.commit();
        true
    }

    /// Frame `number`, flushed at `flushed`, was presented at `time` on the media clock, 0 if its drawable
    /// was dropped unshown.
    fn presented(&self, number: u64, flushed: f64, time: f64) {
        let index = self.index;
        record(
            CACurrentMediaTime(),
            Event::Shown {
                display: index,
                number,
                at: time,
            },
        );
        let mut frames = self.frames.lock().unwrap();
        if time == 0.0 {
            if let Some(unshown) = frames.unshown() {
                eprintln!("display {index}: {unshown} frames not shown");
            }
            return;
        }
        let before = frames.counted();
        let report = frames.presented(flushed, time);
        if before == 0 && frames.counted() == 1 {
            eprintln!(
                "display {index}: first frame presented at {:.3}",
                wall(time)
            );
        }
        if let Some(report) = report {
            eprintln!("display {index}: {report}");
            if let Some(overlay) = &self.overlay {
                // A transaction of its own, as this thread has no run loop.
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                // A string, which a text layer takes.
                unsafe { overlay.setString(Some(&NSString::from_str(&report.readout()))) };
                CATransaction::commit();
                CATransaction::flush();
            }
        }
    }

    /// Frame `number` is copied, or dropped: runs what waited for it.
    fn copied(&self, number: u64) {
        let ready = self.mailbox.lock().unwrap().copied(number);
        ready.into_iter().for_each(|then| then());
    }
}
