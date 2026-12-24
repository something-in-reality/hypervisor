//! A display's presenter: the thread that copies the guest's newest frame into the window's
//! `CAMetalLayer`, and the frames' way to it from the GPU device.

use std::cell::Cell;
use std::ffi::c_void;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use hypervisor_core::display::{Clock, DRAWABLES, Event, Frames, Mailbox};
use hypervisor_core::log;
use hypervisor_devices::gpu::{Frame, Mapped, Pixels};
use objc2::rc::{Retained, autoreleasepool};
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

use super::offscreen::Offscreen;
use super::record::record;
use super::wall;

/// The pixels of the guest's scanouts, which the GPU copies into drawables directly: a Metal
/// buffer holding a 2D resource's pixels, or over a blob resource's memory.
#[derive(Clone)]
pub struct FrameBuffer(Retained<ProtocolObject<dyn MTLBuffer>>);

#[expect(unsafe_code, reason = "Metal buffers are thread-safe")]
unsafe impl Send for FrameBuffer {}

impl Pixels for FrameBuffer {
    fn zeroed(len: usize) -> Option<Self> {
        let buffer = MTLCreateSystemDefaultDevice()?
            .newBufferWithLength_options(len.max(1), MTLResourceOptions::StorageModeShared)?;
        let mut pixels = FrameBuffer(buffer);
        pixels.fill(0);
        Some(pixels)
    }

    fn host(memory: Mapped, len: usize) -> Option<Self> {
        let device = MTLCreateSystemDefaultDevice()?;
        let address = memory.address();
        let bytes = NonNull::new(address as *mut c_void)?;
        // Metal calls the block when nothing reads the buffer any more, copies included.
        let memory = Cell::new(Some(memory));
        let unused = RcBlock::new(move |_: NonNull<c_void>, _: usize| drop(memory.take()));
        // Page-aligned host memory of `len` bytes, mapped until then.
        let buffer = unsafe {
            device.newBufferWithBytesNoCopy_length_options_deallocator(
                bytes,
                len,
                MTLResourceOptions::StorageModeShared,
                Some(&unused),
            )
        };
        if buffer.is_none() {
            log!("display: no Metal buffer over {len:#x} bytes of host memory at {address:#x}");
        }
        buffer.map(FrameBuffer)
    }
}

impl FrameBuffer {
    fn bytes(&self) -> (*mut u8, usize) {
        (self.0.contents().as_ptr().cast(), self.0.length())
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

/// Where a presenter copies frames.
pub(super) enum Target {
    /// A window's layer of `scale` pixels to a point, shown at its display's refresh, `refresh`
    /// times a second.
    Layer { scale: f64, refresh: u32 },
    /// Textures no screen shows, refreshed `refresh` times a second (`offscreen`).
    Offscreen { refresh: u32 },
}

/// A presenter's target as it is made.
enum Destination {
    Layer(Retained<CAMetalLayer>),
    Offscreen(Offscreen),
}

/// What a frame is copied into: a layer's drawable, or an offscreen texture.
enum Surface {
    Drawable(Retained<ProtocolObject<dyn CAMetalDrawable>>),
    Texture(Retained<ProtocolObject<dyn MTLTexture>>),
}

/// A display's layer and the thread that presents the guest's frames into it, from the display's
/// open until its close ([`end`](Self::end)).
///
/// A frame is copied into a drawable and presented as it arrives, which puts it on the screen at
/// the display's next refresh; the newest frame is chosen once a drawable is in hand, so none
/// ages while the display and the GPU hold the layer's drawables.
pub(super) struct Presenter {
    /// The display's number, for the log.
    index: usize,
    destination: Destination,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    mailbox: Mutex<Mailbox<Staged, Done>>,
    /// Signalled when a frame is staged.
    staged: Condvar,
    /// Signalled when a paced answer is due, the clock changes, or the mailbox ends.
    due: Condvar,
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
    /// A presenter for display `index` into `target`, and its threads; its frames number on
    /// from `staged`, the display's frames staged before ([`Mailbox::numbered_from`]).
    pub(super) fn new(index: usize, target: Target, staged: u64) -> Arc<Self> {
        let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
        let queue = device.newCommandQueue().expect("a Metal command queue");
        let (scale, refresh) = match target {
            Target::Layer { scale, refresh } => (scale, refresh),
            Target::Offscreen { refresh } => {
                return Self::start(Self {
                    index,
                    destination: Destination::Offscreen(Offscreen::new(device, refresh)),
                    queue,
                    mailbox: Mutex::new(Mailbox::numbered_from(staged, Clock::new(refresh))),
                    staged: Condvar::new(),
                    due: Condvar::new(),
                    frames: Mutex::default(),
                    overlay: None,
                });
            }
        };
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
        Self::start(Self {
            index,
            destination: Destination::Layer(layer),
            queue,
            mailbox: Mutex::new(Mailbox::numbered_from(staged, Clock::new(refresh))),
            staged: Condvar::new(),
            due: Condvar::new(),
            frames: Mutex::new(frames),
            overlay,
        })
    }

    /// Starts `presenter`'s thread, and the thread that gives its paced answers at their
    /// refreshes: a time-constraint one, which macOS wakes on time.
    fn start(presenter: Self) -> Arc<Self> {
        let index = presenter.index;
        let presenter = Arc::new(presenter);
        let thread = Arc::clone(&presenter);
        crate::qos::interactive(&format!("hypervisor-display-{index}"), move || thread.run())
            .expect("a presenter thread");
        let thread = Arc::clone(&presenter);
        crate::qos::realtime(&format!("hypervisor-display-{index}-answers"), move || {
            thread.answer()
        })
        .expect("an answering thread");
        presenter
    }

    /// The layer the frames are presented into, if they go to a window.
    pub(super) fn layer(&self) -> Option<&CAMetalLayer> {
        match &self.destination {
            Destination::Layer(layer) => Some(layer),
            Destination::Offscreen(_) => None,
        }
    }

    /// Ends the presenter: its thread ends, the frame staged and not taken is dropped, and every
    /// flush waiting for a frame is answered. Returns the frames staged on it, which the
    /// display's next presenter numbers on from.
    pub(super) fn end(&self) -> u64 {
        let (waiting, staged) = {
            let mut mailbox = self.mailbox.lock().unwrap();
            (mailbox.end(), mailbox.staged())
        };
        self.staged.notify_all();
        self.due.notify_all();
        waiting.into_iter().for_each(|then| then());
        staged
    }

    /// A key went down: the next frame flushed is its answer.
    pub(super) fn pressed(&self) {
        self.frames.lock().unwrap().pressed(CACurrentMediaTime());
    }

    /// Stages `frame` for the next refresh and returns its number. It never waits:
    /// [`after`](Self::after) holds each flush's answer until its frame is copied. A frame that
    /// cannot be shown is number 0, which waits for nothing.
    pub(super) fn stage(&self, frame: Frame<'_, FrameBuffer>) -> u64 {
        let flushed = CACurrentMediaTime();
        let (width, height) = (frame.width as usize, frame.height as usize);
        let (stride, offset) = (frame.stride as usize, frame.offset as usize);
        if stride < width * 4 || frame.pixels.len() < offset + stride * height {
            return 0;
        }
        let index = self.index;
        if let Some(idle) = self.frames.lock().unwrap().flushed(flushed) {
            log!(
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

    /// Calls `then` once frame `number` or a later one is copied: at once if it is. A `paced`
    /// one is called at the display's first refresh after that copy, one period of its mode
    /// after the copy at most.
    pub(super) fn after(&self, number: u64, paced: bool, then: impl FnOnce() + Send + 'static) {
        let answered = self
            .mailbox
            .lock()
            .unwrap()
            .after(number, paced, Box::new(then));
        match answered {
            Some(then) => then(),
            None => self.due.notify_one(),
        }
    }

    /// The window's screen refreshes `refresh` times a second.
    pub(super) fn set_refresh(&self, refresh: u32) {
        self.mailbox.lock().unwrap().set_rate(refresh);
        self.due.notify_one();
    }

    /// The window's screen refreshed at `at`, on the clock of `CACurrentMediaTime`.
    pub(super) fn refreshed(&self, at: f64) {
        self.mailbox.lock().unwrap().refreshed(at);
    }

    /// The answering thread: gives each paced answer at its frame's refresh; until the
    /// presenter is ended.
    fn answer(self: Arc<Self>) {
        let mut mailbox = self.mailbox.lock().unwrap();
        while !mailbox.ended() {
            let now = CACurrentMediaTime();
            let ready = mailbox.due(now);
            if !ready.is_empty() {
                drop(mailbox);
                ready.into_iter().for_each(|then| then());
                mailbox = self.mailbox.lock().unwrap();
                continue;
            }
            mailbox = match mailbox.next() {
                Some(refresh) => {
                    let wait = Duration::from_secs_f64((refresh - now).max(0.0));
                    self.due.wait_timeout(mailbox, wait).unwrap().0
                }
                None => self.due.wait(mailbox).unwrap(),
            };
        }
    }

    /// The presenter's thread: waits for a staged frame, then for the layer's next drawable, and
    /// copies into it the newest frame staged by then; until the presenter is ended.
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
                    log!(
                        "display {index}: {} frames staged, {taken} taken, {undrawn} without a drawable in 5 s",
                        mailbox.staged() - staged_since
                    );
                    (since, taken, undrawn, staged_since) =
                        (Instant::now(), 0, 0, mailbox.staged());
                }
                match mailbox.frame() {
                    Some(staged) => break (staged.width, staged.height),
                    None if mailbox.ended() => return,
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
            // The thread has no run loop to release what a frame autoreleases.
            autoreleasepool(|_| {
                if std::mem::take(&mut first) {
                    match self.layer() {
                        Some(layer) => {
                            let bounds = layer.bounds().size;
                            log!(
                                "display {index}: first frame {width}x{height} into a layer of {}x{} points",
                                bounds.width,
                                bounds.height
                            );
                        }
                        None => {
                            log!("display {index}: first frame {width}x{height}, offscreen")
                        }
                    }
                }
                // The layer's drawable size and filter follow the frame: a frame the window shows at
                // a whole multiple of its pixels keeps them sharp. They change in a transaction of
                // their own, as this thread has no run loop to commit an implicit one.
                if let Some(layer) = self.layer() {
                    let backing = layer.bounds().size.width * layer.contentsScale();
                    let whole = backing % width as f64 == 0.0;
                    if layout != Some((width, height, whole)) {
                        layout = Some((width, height, whole));
                        CATransaction::begin();
                        layer.setDrawableSize(CGSize {
                            width: width as f64,
                            height: height as f64,
                        });
                        layer.setMagnificationFilter(if whole {
                            unsafe { kCAFilterNearest }
                        } else {
                            unsafe { kCAFilterLinear }
                        });
                        CATransaction::commit();
                        CATransaction::flush();
                    }
                }
                // Waits while the display and the GPU hold every drawable, a second at most, or
                // for an offscreen display's next refresh.
                let asked = CACurrentMediaTime();
                let surface = match &self.destination {
                    Destination::Layer(layer) => layer.nextDrawable().map(Surface::Drawable),
                    Destination::Offscreen(offscreen) => {
                        offscreen.next(width, height).map(Surface::Texture)
                    }
                };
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
                    return;
                };
                taken += 1;
                if !surface.is_some_and(|surface| self.show(number, staged, surface)) {
                    undrawn += 1;
                    self.copied(number);
                }
            });
        }
    }

    /// Copies frame `number` into `surface` and presents it; whether the copy was committed.
    /// Once the GPU has copied it, what waits for the frame runs, so the guest reuses no buffer
    /// the copy still reads.
    fn show(self: &Arc<Self>, number: u64, staged: Staged, surface: Surface) -> bool {
        let Staged {
            buffer,
            offset,
            stride,
            width,
            height,
            flushed,
        } = staged;
        let index = self.index;
        super::snapshot::offer(&buffer[offset..], stride, width, height);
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
        let texture = match &surface {
            Surface::Drawable(drawable) => drawable.texture(),
            Surface::Texture(texture) => texture.clone(),
        };
        unsafe {
            blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                &buffer.0,
                offset,
                stride,
                stride * height,
                size,
                &texture,
                0,
                0,
                origin,
            )
        }
        blit.endEncoding();
        if let Surface::Drawable(drawable) = &surface {
            let presenter = Arc::clone(self);
            let shown = RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
                let time = unsafe { drawable.as_ref() }.presentedTime();
                presenter.presented(number, flushed, time);
            });
            let drawable: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(&**drawable);
            unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(&shown)) };
            commands.presentDrawable(drawable);
        }
        let presenter = Arc::clone(self);
        let committed = CACurrentMediaTime();
        self.frames.lock().unwrap().drawable(flushed, committed);
        let copied = RcBlock::new(
            move |commands: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                let commands = unsafe { commands.as_ref() };
                if let Some(error) = commands.error() {
                    log!("display {index}: Metal: {}", crate::message(&error));
                }
                presenter.frames.lock().unwrap().copied(
                    committed,
                    commands.GPUStartTime(),
                    commands.GPUEndTime(),
                );
                presenter.copied(number);
                if let Destination::Offscreen(offscreen) = &presenter.destination {
                    presenter.presented(number, flushed, offscreen.show(CACurrentMediaTime()));
                }
            },
        );
        unsafe { commands.addCompletedHandler(RcBlock::as_ptr(&copied)) };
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
                log!("display {index}: {unshown} frames not shown");
            }
            return;
        }
        let before = frames.counted();
        let report = frames.presented(flushed, time);
        if before == 0 && frames.counted() == 1 {
            log!(
                "display {index}: first frame presented at {:.3}",
                wall(time)
            );
        }
        if let Some(report) = report {
            log!("display {index}: {report}");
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

    /// Frame `number` is copied, or dropped: runs what waited for it unpaced; what waited
    /// paced is due.
    fn copied(&self, number: u64) {
        let ready = self
            .mailbox
            .lock()
            .unwrap()
            .copied(number, CACurrentMediaTime());
        self.due.notify_one();
        ready.into_iter().for_each(|then| then());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    /// The Mach ports and the memory blocks that this process holds.
    #[expect(unsafe_code, reason = "calls that fill in the counts they are given")]
    fn held() -> (usize, usize) {
        #[repr(C)]
        #[derive(Default)]
        struct Blocks {
            in_use: u32,
            bytes: [usize; 3],
        }
        unsafe extern "C" {
            fn malloc_zone_statistics(zone: *mut c_void, blocks: *mut Blocks);
            fn mach_port_names(
                task: u32,
                names: *mut *mut u32,
                ports: *mut u32,
                types: *mut *mut u32,
                count: *mut u32,
            ) -> i32;
        }
        let (mut names, mut types) = (std::ptr::null_mut(), std::ptr::null_mut());
        let (mut ports, mut count) = (0, 0);
        let mut blocks = Blocks::default();
        unsafe {
            let task = mach2::traps::mach_task_self();
            mach_port_names(task, &mut names, &mut ports, &mut types, &mut count);
            for list in [names as usize, types as usize] {
                let bytes = ports as usize * size_of::<u32>();
                mach2::vm::mach_vm_deallocate(task, list as u64, bytes as u64);
            }
            malloc_zone_statistics(std::ptr::null_mut(), &mut blocks);
        }
        (ports as usize, blocks.in_use as usize)
    }

    /// Shows `frames` frames, each once the one before is copied.
    fn show(presenter: &Presenter, frames: usize) {
        let pixels = FrameBuffer::zeroed(64 * 64 * 4).unwrap();
        for _ in 0..frames {
            let number = presenter.stage(Frame {
                width: 64,
                height: 64,
                stride: 256,
                offset: 0,
                pixels: &pixels,
            });
            let (copied, wait) = mpsc::channel();
            presenter.after(number, false, move || copied.send(()).unwrap());
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        }
    }

    #[test]
    fn a_frame_leaves_nothing_behind() {
        let target = Target::Layer {
            scale: 1.0,
            refresh: 120,
        };
        let presenter = Presenter::new(0, target, 0);
        // Metal's caches are full after about a thousand frames.
        show(&presenter, 1200);
        let (ports, blocks) = held();
        show(&presenter, 1000);
        let (more_ports, more_blocks) = held();
        presenter.end();
        assert!(more_ports < ports + 100, "ports: {ports} to {more_ports}");
        assert!(
            more_blocks < blocks + 500,
            "blocks: {blocks} to {more_blocks}"
        );
    }
}
