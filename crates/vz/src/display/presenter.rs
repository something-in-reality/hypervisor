//! A display's presenter: the thread that copies the guest's newest frame into the window's
//! `CAMetalLayer`, and the frames' way to it from the GPU device.

use std::cell::Cell;
use std::ffi::c_void;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use block2::RcBlock;
use hypervisor_core::display::{Clock, DRAWABLES, Event, Frames, Mailbox, Waiting};
use hypervisor_core::log;
use hypervisor_devices::gpu::{Answer, Frame, Layout, Mapped, Pixels};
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

/// A frame handed to a presenter; `number` counts the display's frames, and `flushed` is when the guest flushed
/// it, on the media clock.
struct Staged {
    pixels: FrameBuffer,
    layout: Layout,
    number: u64,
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
    mailbox: Mutex<Mailbox<Staged, Answer>>,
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
    /// A presenter for display `index` into `target`, and its threads.
    pub(super) fn new(index: usize, target: Target) -> Arc<Self> {
        let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
        let queue = device.newCommandQueue().expect("a Metal command queue");
        let (scale, refresh) = match target {
            Target::Layer { scale, refresh } => (scale, refresh),
            Target::Offscreen { refresh } => {
                return Self::start(Self {
                    index,
                    destination: Destination::Offscreen(Offscreen::new(device, refresh)),
                    queue,
                    mailbox: Mutex::new(Mailbox::new(Clock::new(refresh))),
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
            mailbox: Mutex::new(Mailbox::new(Clock::new(refresh))),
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

    /// Ends the presenter: its threads end, and every flush that waits for a frame is answered.
    pub(super) fn end(&self) {
        self.mailbox.lock().unwrap().end();
        self.staged.notify_all();
        self.due.notify_all();
    }

    /// A key went down: the next frame flushed is its answer.
    pub(super) fn pressed(&self) {
        self.frames.lock().unwrap().pressed(CACurrentMediaTime());
    }

    /// Stages `frame` for the next refresh, with its flush's `answer`; it never waits.
    pub(super) fn stage(&self, frame: Frame<'_, FrameBuffer>, paced: bool, answer: Answer) {
        let (index, flushed) = (self.index, CACurrentMediaTime());
        let (number, idle) = self.frames.lock().unwrap().flushed(flushed);
        if let Some(idle) = idle {
            let at = wall(flushed);
            log!("display {index}: frame after {idle:.1} s idle flushed at {at:.3}");
        }
        let staged = Staged {
            pixels: frame.pixels.clone(),
            layout: frame.layout,
            number,
            flushed,
        };
        self.mailbox.lock().unwrap().stage(staged, paced, answer);
        self.staged.notify_one();
        record(
            flushed,
            Event::Flush {
                display: index,
                number,
                width: frame.layout.width,
                height: frame.layout.height,
            },
        );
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
            mailbox.answer(now);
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
        loop {
            let mut mailbox = self.mailbox.lock().unwrap();
            let (width, height) = loop {
                match mailbox.frame() {
                    Some(staged) => break (staged.layout.width, staged.layout.height),
                    None if mailbox.ended() => return,
                    None => mailbox = self.staged.wait(mailbox).unwrap(),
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
                    let whole = backing % f64::from(width) == 0.0;
                    if layout != Some((width, height, whole)) {
                        layout = Some((width, height, whole));
                        CATransaction::begin();
                        layer.setDrawableSize(CGSize {
                            width: f64::from(width),
                            height: f64::from(height),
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
                    Destination::Offscreen(offscreen) => offscreen
                        .next(width as usize, height as usize)
                        .map(Surface::Texture),
                };
                record(
                    asked,
                    Event::Drawable {
                        display: index,
                        waited: CACurrentMediaTime() - asked,
                    },
                );
                // The newest frame; one of another size waits for a drawable of its own.
                let staged = (self.mailbox.lock().unwrap()).take_if(|staged| {
                    (staged.layout.width, staged.layout.height) == (width, height)
                });
                if let Some((staged, answers)) = staged {
                    // Without a drawable, or a command buffer, the frame is dropped, and its answers with it.
                    match surface {
                        Some(surface) => self.show(staged, answers, surface),
                        None => self.unshown(),
                    }
                }
            });
        }
    }

    /// Copies `staged` into `surface` and presents it. The answers are given from when the GPU has copied it, so
    /// the guest reuses no buffer that the copy still reads.
    fn show(self: &Arc<Self>, staged: Staged, answers: Waiting<Answer>, surface: Surface) {
        let Staged {
            pixels,
            layout,
            number,
            flushed,
        } = staged;
        let index = self.index;
        let (width, height) = (layout.width as usize, layout.height as usize);
        let (stride, offset) = (layout.stride as usize, layout.offset as usize);
        super::snapshot::offer(&pixels[offset..], stride, width, height);
        let Some(commands) = self.queue.commandBuffer() else {
            return self.unshown();
        };
        let Some(blit) = commands.blitCommandEncoder() else {
            return self.unshown();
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
                &pixels.0,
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
        let answers = Cell::new(answers);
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
                (presenter.mailbox.lock().unwrap()).copied(answers.take(), CACurrentMediaTime());
                presenter.due.notify_one();
                if let Destination::Offscreen(offscreen) = &presenter.destination {
                    presenter.presented(number, flushed, offscreen.show(CACurrentMediaTime()));
                }
            },
        );
        unsafe { commands.addCompletedHandler(RcBlock::as_ptr(&copied)) };
        commands.commit();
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
        if time == 0.0 {
            return self.unshown();
        }
        let mut frames = self.frames.lock().unwrap();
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

    /// A frame was not shown, for want of a drawable or since macOS dropped it.
    fn unshown(&self) {
        if let Some(unshown) = self.frames.lock().unwrap().unshown() {
            log!("display {}: {unshown} frames not shown", self.index);
        }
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
            let layout = Layout {
                width: 64,
                height: 64,
                stride: 256,
                offset: 0,
            };
            let pixels = &pixels;
            let (copied, wait) = mpsc::channel();
            let answer = Answer::new(move |_| copied.send(()).unwrap());
            presenter.stage(Frame { layout, pixels }, false, answer);
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        }
    }

    #[test]
    fn a_frame_leaves_nothing_behind() {
        let target = Target::Layer {
            scale: 1.0,
            refresh: 120,
        };
        let presenter = Presenter::new(0, target);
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
