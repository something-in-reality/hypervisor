//! The virtio-gpu device: `hypervisor_devices::gpu` as a custom virtio device, with blob
//! resources mapped into its shared memory region. The renderer runs on a thread of its own,
//! as its calls wait for the render server; the device's queue takes the guest's requests to it
//! and its answers back.

#![expect(
    unsafe_code,
    reason = "a subclass of NSObject, without `Drop`, implementing the custom device delegates' \
              signatures; copies from guest memory the framework maps; host memory that is held \
              for as long as the framework maps it"
)]

use hypervisor_core::log;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use hypervisor_devices::gpu::{self, Display, Fences, Frame, Mapped, Reply, Venus, Wait};
use hypervisor_devices::virtio_gpu;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, Message, define_class, msg_send};
use objc2_foundation::{NSArray, NSData, NSError, NSObject, NSObjectProtocol};

use crate::custom::*;
use crate::display::FrameBuffer;
use crate::{Error, OnQueue, Screens};

/// The GPU, which every machine of the process has in turn. The renderer starts once in a process.
pub struct Gpu(Retained<GpuDevice>);

impl Gpu {
    /// The GPU that shows on `screens`. `restarted` is called when the guest restarts itself.
    pub fn new(screens: &Screens, restarted: impl Fn() + Send + 'static) -> Result<Gpu, Error> {
        GpuDevice::new(screens.clone(), restarted).map(Gpu)
    }

    /// The device's configuration for a new machine.
    pub(crate) fn configuration(&self) -> Retained<VZCustomVirtioDeviceConfiguration> {
        self.0.configuration()
    }

    /// Drops what is left of a machine that is gone, for the next one. `restarted` is not called for it
    /// afterwards. An error if the renderer still waits for the Mac's driver after [`CLEARS`].
    pub fn clear(&self) -> Result<(), Error> {
        let (cleared, done) = mpsc::channel();
        let device = OnQueue(self.0.clone());
        self.0.ivars().queue.exec_sync(move || {
            let OnQueue(device) = { device };
            device.forget();
            device.ivars().device.take();
            device.ivars().mapped.take();
            device.job(Job::Unplugged(cleared));
        });
        match done.recv_timeout(CLEARS) {
            // The renderer dropped the sender: nothing is left.
            Err(mpsc::RecvTimeoutError::Disconnected) | Ok(()) => Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::Framework {
                operation: "gpu",
                message: "the Mac's GPU driver does not answer".into(),
            }),
        }
    }
}

/// How long the renderer has to drop a machine's contexts and memory.
const CLEARS: Duration = Duration::from_secs(10);

/// The host-visible region's size: the guest's mapped Vulkan memory at once.
const REGION: u64 = 8 << 30;

/// Guest RAM is mapped in the largest of these aligned windows that is all RAM, or as asked.
const WINDOWS: [u64; 3] = [1 << 30, 64 << 20, 2 << 20];

/// A blob's memory in the host-visible region.
struct Placed {
    size: u64,
    /// Whether the region refused it, so that unmapping it fails and the guest never sees the memory.
    refused: Rc<Cell<bool>>,
    _memory: Mapped,
}

/// A request's element, and how many times the driver had reset the device when it was taken.
/// A reset ends the queue the element came from, so an element taken before one is dropped
/// unanswered.
struct Taken {
    element: Retained<VZVirtioQueueElement>,
    resets: u64,
}

/// A request waiting for its fence: the element and its answer.
type Pending = Arc<OnQueue<RefCell<Fences<(Taken, Vec<u8>)>>>>;

/// What the renderer's thread hands back to the device's queue.
enum Answer {
    /// A request's answer, for its element.
    Request(Taken, Reply),
    /// A new configuration space: a display plugged in, its new mode, or unplugged.
    Config(Vec<u8>),
    /// A reset's first half: what is mapped in the host-visible region is unmapped. The sender is
    /// dropped once all of it is.
    Unmap(mpsc::Sender<()>),
    /// A reset's second half: the renderer holds nothing of the last driver's.
    Reset,
}

/// Work for the renderer's thread.
enum Job {
    /// The device, whose guest memory requests read.
    Device(Retained<VZCustomVirtioDevice>),
    /// A request, and the element its answer goes to.
    Request(Vec<u8>, Taken),
    /// A display plugged in or its new mode (`Some`), or unplugged (`None`).
    Display(usize, Option<Display>),
    /// The feature bits the driver accepted.
    Features(u64),
    /// The driver reset the device.
    Reset,
    /// The machine is gone. The sender is dropped once nothing of it is left.
    Unplugged(mpsc::Sender<()>),
}

pub(crate) struct Ivars {
    queue: DispatchRetained<DispatchQueue>,
    config: Vec<u8>,
    jobs: mpsc::Sender<OnQueue<Job>>,
    pending: Pending,
    /// How many times the driver has reset the device.
    resets: Arc<AtomicU64>,
    device: RefCell<Option<Retained<VZCustomVirtioDevice>>>,
    /// What the guest has at each offset of the host-visible region, until it is unmapped.
    mapped: RefCell<HashMap<u64, Placed>>,
    /// The displays, which take the flushed frames.
    screens: Screens,
}

define_class!(
    /// The GPU's implementation. Its methods run on its own queue.
    #[unsafe(super(NSObject))]
    #[ivars = Ivars]
    pub(crate) struct GpuDevice;

    unsafe impl NSObjectProtocol for GpuDevice {}

    unsafe impl VZCustomVirtioDeviceConfigurationDelegate for GpuDevice {
        #[unsafe(method(customVirtioConfiguration:didCreateDevice:))]
        fn did_create_device(
            &self,
            _configuration: &VZCustomVirtioDeviceConfiguration,
            device: &VZCustomVirtioDevice,
        ) {
            device.setDelegate(Some(ProtocolObject::from_ref(self)));
            *self.ivars().device.borrow_mut() = Some(device.retain());
            self.job(Job::Device(device.retain()));
        }
    }

    unsafe impl VZCustomVirtioDeviceDelegate for GpuDevice {
        #[unsafe(method(customVirtioDevice:didReceiveNotificationForQueue:))]
        fn did_receive_notification(&self, _device: &VZCustomVirtioDevice, queue: &VZVirtioQueue) {
            let ivars = self.ivars();
            while let Some(element) = queue.nextElement() {
                let request = element
                    .readBytesWithExactLength_error(element.readBuffersAvailableByteCount())
                    .map_or_else(|_| Vec::new(), |data| data.to_vec());
                let taken = Taken {
                    element,
                    resets: ivars.resets.load(Ordering::Relaxed),
                };
                match gpu::cursor_move(&request) {
                    Some((scanout, ok)) => {
                        ivars.screens.pointer_moved(scanout);
                        answer(&ivars.resets, &taken, &ok);
                    }
                    None => self.job(Job::Request(request, taken)),
                }
            }
        }

        #[unsafe(method(customVirtioDeviceDidAcceptDriverOk:))]
        fn did_accept_driver_ok(&self, device: &VZCustomVirtioDevice) {
            let features = device.negotiatedFeatures().map_or(0, |features| {
                u64::from(features.subset1()) << 32 | u64::from(features.subset0())
            });
            self.job(Job::Features(features));
        }

        #[unsafe(method(customVirtioDeviceWillReset:))]
        fn will_reset(&self, _device: &VZCustomVirtioDevice) {
            self.forget();
            self.job(Job::Reset);
        }
    }
);

/// Writes the renderer's log (rutabaga_gfx's, and virglrenderer's through it) to standard error.
struct RendererLog;

impl log::Log for RendererLog {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target().contains("rutabaga_gfx")
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            log!("gpu: renderer: {}", record.args().to_string().trim_end());
        }
    }

    fn flush(&self) {}
}

impl GpuDevice {
    /// The device presenting into `screens`, every display off until one opens.
    pub(crate) fn new(
        screens: Screens,
        restarted: impl Fn() + Send + 'static,
    ) -> Result<Retained<Self>, Error> {
        let guest = screens.guest().to_owned();
        // virglrenderer's proxy reports its failures, a dead worker's among them, at info.
        if log::set_logger(&RendererLog).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
        // The device's queue runs at user-interactive quality of service: it carries each
        // request to the renderer and each answer back.
        let queue = DispatchQueue::new(
            "hypervisor.gpu",
            Some(&DispatchQueueAttr::with_qos_class(
                DispatchQueueAttr::SERIAL,
                DispatchQoS::UserInteractive,
                0,
            )),
        );
        let pending: Pending = Arc::new(OnQueue(RefCell::new(Fences::default())));
        let resets = Arc::new(AtomicU64::new(0));
        let on_fence = {
            let queue = queue.clone();
            let (pending, resets) = (Arc::clone(&pending), Arc::clone(&resets));
            move |fence: gpu::Fence| {
                let (pending, resets) = (Arc::clone(&pending), Arc::clone(&resets));
                queue.exec_async(move || {
                    for (taken, bytes) in pending.0.borrow_mut().complete(fence) {
                        answer(&resets, &taken, &bytes);
                    }
                });
            }
        };
        let present = {
            let screens = screens.clone();
            move |index, frame: Frame<'_, FrameBuffer>| screens.present(index, frame)
        };
        let cursor = {
            let screens = screens.clone();
            move |cursor| screens.cursor(cursor)
        };
        // The renderer's thread makes the device and reports its configuration space.
        let (jobs, received) = mpsc::channel::<OnQueue<Job>>();
        let (made, configured) = mpsc::channel();
        let (replies, answered) = mpsc::channel::<OnQueue<Answer>>();
        crate::qos::interactive("hypervisor-gpu", move || {
            let gpu = match Venus::new(on_fence) {
                Ok(venus) => gpu::Gpu::new(venus, &guest, present, cursor),
                Err(error) => {
                    let _ = made.send(Err(error.to_string()));
                    return;
                }
            };
            let _ = made.send(Ok(gpu.config()));
            render(gpu, received, replies, restarted);
        })
        .map_err(|error| Error::Framework {
            operation: "gpu",
            message: error.to_string(),
        })?;
        let config = configured
            .recv()
            .map_err(|error| error.to_string())
            .and_then(|made| made)
            .map_err(|message| Error::Framework {
                operation: "gpu",
                message,
            })?;
        let ivars = Ivars {
            queue,
            config,
            jobs,
            pending,
            resets,
            device: RefCell::new(None),
            mapped: RefCell::default(),
            screens: screens.clone(),
        };
        let this: Retained<Self> =
            unsafe { msg_send![super(Self::alloc().set_ivars(ivars)), init] };
        // Answers go back to the device's queue, in the order the renderer gave them.
        let device = Arc::new(OnQueue(this.clone()));
        let queue = this.ivars().queue.clone();
        crate::qos::interactive("hypervisor-gpu-answers", move || {
            for reply in answered {
                let device = Arc::clone(&device);
                queue.exec_async(move || {
                    let reply = reply;
                    let OnQueue(answer) = reply;
                    match answer {
                        Answer::Request(taken, reply) => device.0.reply(taken, reply),
                        Answer::Config(config) => device.0.reconfigure(&config),
                        Answer::Unmap(all) => {
                            let offsets: Vec<u64> =
                                device.0.ivars().mapped.borrow().keys().copied().collect();
                            for offset in offsets {
                                let all = all.clone();
                                device.0.unmap(offset, move || drop(all));
                            }
                        }
                        // A fence the last driver's contexts signalled since the reset began
                        // is forgotten with them.
                        Answer::Reset => drop(device.0.ivars().pending.0.borrow_mut().reset()),
                    }
                });
            }
        })
        .map_err(|error| Error::Framework {
            operation: "gpu",
            message: error.to_string(),
        })?;
        let (device, queue) = (Arc::new(OnQueue(this.clone())), this.ivars().queue.clone());
        screens.on_change(move |index, mode| {
            let device = Arc::clone(&device);
            queue.exec_async(move || device.0.job(Job::Display(index, mode)));
        });
        Ok(this)
    }

    /// Drops the requests that are not answered yet.
    fn forget(&self) {
        let ivars = self.ivars();
        ivars.resets.fetch_add(1, Ordering::Relaxed);
        drop(ivars.pending.0.borrow_mut().reset());
    }

    /// Hands `job` to the renderer's thread.
    fn job(&self, job: Job) {
        if self.ivars().jobs.send(OnQueue(job)).is_err() {
            log!("gpu: the renderer's thread has stopped");
        }
    }

    /// Unmaps what is mapped at `offset` in the host-visible region, then lets go of its memory and
    /// calls `then`. Memory that the region would not let go of stays.
    fn unmap(&self, offset: u64, then: impl FnOnce() + 'static) {
        let device = self.ivars().device.borrow();
        let region =
            (device.as_ref()).and_then(|device| device.sharedMemoryRegions().firstObject());
        let mapped = self.ivars().mapped.borrow_mut().remove(&offset);
        let (Some(region), Some(placed)) = (region, mapped) else {
            return then();
        };
        let size = placed.size;
        let held = Cell::new(Some((placed, then)));
        let handler = RcBlock::new(move |failure: *mut NSError| {
            let Some((placed, then)) = held.take() else {
                return;
            };
            if let Some(failure) = unsafe { failure.as_ref() }
                && !placed.refused.get()
            {
                log!(
                    "gpu: unmap {size:#x} bytes at offset {offset:#x}: {}",
                    crate::message(failure)
                );
                std::mem::forget(placed);
            }
            then();
        });
        unsafe { region.unmapMemoryAtOffset_size_completionHandler(offset, size, &handler) };
    }

    /// Gives the guest the renderer's answer to a request: now, at its fence, or once its blob
    /// is mapped or unmapped in the shared memory region. A request the driver made before a
    /// reset has no answer.
    fn reply(&self, taken: Taken, reply: Reply) {
        let ivars = self.ivars();
        let Some(device) = &*ivars.device.borrow() else {
            return;
        };
        if taken.resets != ivars.resets.load(Ordering::Relaxed) {
            return;
        }
        let resets = Arc::clone(&ivars.resets);
        match reply.wait {
            Wait::Now => answer(&resets, &taken, &reply.bytes),
            Wait::Shown {
                display,
                frame,
                paced,
            } => {
                let (queue, answered) = (ivars.queue.clone(), OnQueue((taken, reply.bytes)));
                ivars.screens.after(display, frame, paced, move || {
                    queue.exec_async(move || {
                        let answered = answered;
                        let OnQueue((taken, bytes)) = answered;
                        answer(&resets, &taken, &bytes);
                    });
                });
            }
            Wait::Fence(ring, fence_id) => {
                let held = ivars
                    .pending
                    .0
                    .borrow_mut()
                    .push(ring, fence_id, (taken, reply.bytes));
                if let Some((taken, bytes)) = held {
                    answer(&resets, &taken, &bytes);
                }
            }
            Wait::Map {
                memory,
                offset,
                size,
                error,
            } => {
                let address = memory.address();
                let region = device.sharedMemoryRegions().firstObject();
                let mut mapped = ivars.mapped.borrow_mut();
                let (Some(region), Entry::Vacant(free)) = (region, mapped.entry(offset)) else {
                    return answer(&resets, &taken, &error);
                };
                let refused = Rc::new(Cell::new(false));
                free.insert(Placed {
                    size,
                    refused: Rc::clone(&refused),
                    _memory: memory,
                });
                drop(mapped);
                let ok = reply.bytes;
                let handler = RcBlock::new(move |failure: *mut NSError| {
                    match unsafe { failure.as_ref() } {
                        None => answer(&resets, &taken, &ok),
                        Some(failure) => {
                            refused.set(true);
                            log!(
                                "gpu: map {size:#x} bytes at {address:#x} to offset {offset:#x}: {}",
                                crate::message(failure)
                            );
                            answer(&resets, &taken, &error);
                        }
                    }
                });
                unsafe {
                    region.mapMemory_atOffset_size_completionHandler(
                        address as *mut c_void,
                        offset,
                        size,
                        &handler,
                    )
                };
            }
            Wait::Unmap { offset } => {
                self.unmap(offset, move || answer(&resets, &taken, &reply.bytes));
            }
        }
    }

    /// Tells the guest of a new configuration space: a display plugged in, its new mode, or
    /// unplugged.
    fn reconfigure(&self, config: &[u8]) {
        let Some(device) = &*self.ivars().device.borrow() else {
            return;
        };
        let specific = VZVirtioDeviceSpecificConfiguration::initWithConfigurationData(
            VZVirtioDeviceSpecificConfiguration::alloc(),
            &NSData::with_bytes(config),
        );
        let handler = RcBlock::new(|error: *mut NSError| {
            if let Some(error) = unsafe { error.as_ref() } {
                log!("gpu: display change: {}", crate::message(error));
            }
        });
        unsafe { device.updateDeviceSpecificConfiguration_completionHandler(&specific, &handler) };
    }

    /// The device's configuration: virtio-gpu with Venus and blobs, its two queues (control and
    /// cursor), and the host-visible region.
    fn configuration(&self) -> Retained<VZCustomVirtioDeviceConfiguration> {
        let ivars = self.ivars();
        let configuration = VZCustomVirtioDeviceConfiguration::new();
        configuration.setDeviceID(virtio_gpu::DEVICE_ID);
        configuration.setPCIClassID(0x03);
        configuration.setPCISubclassID(0x80);
        configuration.setVirtioQueueCount(2);
        configuration.optionalFeatures().setSubset0(
            1 << virtio_gpu::F_VIRGL
                | 1 << virtio_gpu::F_EDID
                | 1 << virtio_gpu::F_RESOURCE_BLOB
                | 1 << virtio_gpu::F_CONTEXT_INIT
                | 1 << virtio_gpu::F_BLOB_ALIGNMENT
                | 1 << virtio_gpu::F_FLUSH_REFRESH,
        );
        let specific = VZVirtioDeviceSpecificConfiguration::initWithConfigurationData(
            VZVirtioDeviceSpecificConfiguration::alloc(),
            &NSData::with_bytes(&ivars.config),
        );
        configuration.setDeviceSpecificConfiguration(Some(&specific));
        let region = VZVirtioSharedMemoryRegionConfiguration::initWithRegionID_size(
            VZVirtioSharedMemoryRegionConfiguration::alloc(),
            virtio_gpu::SHM_ID_HOST_VISIBLE,
            REGION,
        );
        configuration.setSharedMemoryRegions(&NSArray::from_retained_slice(&[region]));
        let provider = VZCustomVirtioDeviceDelegateProvider::initWithDeviceQueue_delegate(
            VZCustomVirtioDeviceDelegateProvider::alloc(),
            &ivars.queue,
            ProtocolObject::from_ref(self),
        );
        configuration.setProvider(Some(&provider));
        configuration.setSupportsSaveRestore(false);
        configuration
    }
}

/// The renderer's thread: runs each job on the device, guest memory read through the device's
/// mappings, and hands the answers back.
fn render(
    mut gpu: gpu::Gpu<Venus, FrameBuffer>,
    jobs: mpsc::Receiver<OnQueue<Job>>,
    answers: mpsc::Sender<OnQueue<Answer>>,
    restarted: impl Fn(),
) {
    let mut device = None;
    let mappings = RefCell::new(Vec::new());
    for job in jobs {
        let answer = match job.0 {
            Job::Device(new) => {
                device = Some(new);
                continue;
            }
            Job::Request(request, taken) => {
                let Some(device) = &device else {
                    continue;
                };
                let memory = Memory {
                    device,
                    mappings: &mappings,
                };
                Answer::Request(taken, gpu.process(&request, &memory))
            }
            Job::Features(features) => {
                log!(
                    "gpu: the driver accepted features {features:#x}, flushes {}",
                    if features & 1 << virtio_gpu::F_FLUSH_REFRESH != 0 {
                        "answered at the display's refresh"
                    } else {
                        "answered at the copy"
                    }
                );
                if gpu.negotiated(features) {
                    restarted();
                }
                continue;
            }
            Job::Reset => {
                // The next driver finds the region empty: the receiver ends when the device's queue
                // has unmapped all of it.
                let (unmapped, all) = mpsc::channel::<()>();
                if answers.send(OnQueue(Answer::Unmap(unmapped))).is_err() {
                    return;
                }
                if all.recv_timeout(Duration::from_secs(5)) == Err(mpsc::RecvTimeoutError::Timeout)
                {
                    log!("gpu: reset: the host-visible region kept blobs mapped for 5 s");
                }
                log!("gpu: reset by the driver");
                gpu.reset();
                Answer::Reset
            }
            Job::Unplugged(_cleared) => {
                gpu.unplugged();
                mappings.borrow_mut().clear();
                device = None;
                Answer::Reset
            }
            Job::Display(index, display) => {
                match display {
                    Some(mode) => log!(
                        "gpu: display {index} {}x{}, {}x{} mm, {} Hz",
                        mode.pixels.0,
                        mode.pixels.1,
                        mode.millimetres.0,
                        mode.millimetres.1,
                        mode.refresh
                    ),
                    None => log!("gpu: display {index} unplugged"),
                }
                match gpu.display(index, display) {
                    Some(config) => Answer::Config(config),
                    None => {
                        log!("gpu: display {index}: no such scanout");
                        continue;
                    }
                }
            }
        };
        if answers.send(OnQueue(answer)).is_err() {
            return;
        }
    }
}

/// Writes the answer into the element's writable buffers and returns it to the guest, unless
/// the driver has reset the device since the element was taken.
fn answer(resets: &AtomicU64, taken: &Taken, bytes: &[u8]) {
    if taken.resets != resets.load(Ordering::Relaxed) {
        return;
    }
    let element = &taken.element;
    let length = bytes.len().min(element.writeBuffersAvailableByteCount());
    if length > 0
        && let Err(error) = element.writeData_error(&NSData::with_bytes(&bytes[..length]))
    {
        log!("gpu: answer: {}", crate::message(&error));
    }
    element.returnToQueue();
}

/// A mapping of guest RAM: its guest physical range and host address.
pub(crate) struct Mapping {
    start: u64,
    end: u64,
    bytes: *mut u8,
    /// Keeps `bytes` mapped.
    _object: Retained<VZGuestMemoryMapping>,
}

/// Guest RAM through the device's mappings, kept while the machine runs.
struct Memory<'a> {
    device: &'a VZCustomVirtioDevice,
    mappings: &'a RefCell<Vec<Mapping>>,
}

impl gpu::GuestMemory for Memory<'_> {
    fn host(&self, address: u64, len: usize) -> Option<*mut u8> {
        let end = address.checked_add(len as u64)?;
        let within = |m: &Mapping| {
            // In bounds of the mapping, which stays mapped while it is retained.
            (m.start <= address && end <= m.end)
                .then(|| unsafe { m.bytes.add((address - m.start) as usize) })
        };
        let mut mappings = self.mappings.borrow_mut();
        if let Some(found) = mappings.iter().rev().find_map(within) {
            return Some(found);
        }
        let mapping = WINDOWS
            .iter()
            .map(|size| (address & !(size - 1), *size))
            .chain([(address, len as u64)])
            .filter_map(|(start, size)| {
                let object = self
                    .device
                    .guestMemoryMappingAtPhysicalAddress_length(start, size as usize)?;
                let start = object.physicalAddress();
                Some(Mapping {
                    start,
                    end: start + object.length() as u64,
                    bytes: object.mutableBytes().cast(),
                    _object: object,
                })
            })
            .find(|m| within(m).is_some())?;
        let found = within(&mapping);
        mappings.push(mapping);
        found
    }

    fn read(&self, address: u64, into: &mut [u8]) -> bool {
        let Some(from) = self.host(address, into.len()) else {
            return false;
        };
        // `from` is guest RAM of `into.len()` bytes, mapped while the machine runs.
        unsafe { std::ptr::copy_nonoverlapping(from, into.as_mut_ptr(), into.len()) };
        true
    }
}
