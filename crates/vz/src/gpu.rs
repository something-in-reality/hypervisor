//! The virtio-gpu device: `hypervisor_devices::gpu` as a custom virtio device, with blob
//! resources mapped into its shared memory region. The renderer runs on a thread of its own,
//! as its calls wait for the render server; the device's queue takes the guest's requests to it, and
//! what touches the framework back.

#![expect(
    unsafe_code,
    reason = "a subclass of NSObject, without `Drop`, implementing the custom device delegates' \
              signatures; copies from guest memory the framework maps; host memory that is held \
              for as long as the framework maps it"
)]

use hypervisor_core::log;
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use hypervisor_devices::gpu::{self, Answer, Cursor, Display, Frame, Host, Placed, REGION, Venus};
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
        let ivars = self.0.ivars();
        let queue = Arc::clone(&ivars.queue);
        ivars.queue.queue.exec_sync(move || {
            queue.resets.fetch_add(1, Ordering::Relaxed);
            queue.device.0.take();
        });
        self.0.job(Job::Unplugged(cleared));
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

/// How long the framework has to unmap the host-visible region's memory when the driver resets the device.
const UNMAPS: Duration = Duration::from_secs(5);

/// Guest RAM is mapped in the largest of these aligned windows that is all RAM, or as asked.
const WINDOWS: [u64; 3] = [1 << 30, 64 << 20, 2 << 20];

/// The device's queue, on which alone the framework's objects are used.
struct Queue {
    queue: DispatchRetained<DispatchQueue>,
    device: OnQueue<RefCell<Option<Retained<VZCustomVirtioDevice>>>>,
    /// How many times the driver has reset the device.
    resets: AtomicU64,
}

impl Queue {
    /// Runs `work` with the device on its queue; once the machine is gone, `work` is dropped there.
    fn run(self: &Arc<Self>, work: impl FnOnce(&VZCustomVirtioDevice) + Send + 'static) {
        let queue = Arc::clone(self);
        self.queue.exec_async(move || {
            if let Some(device) = &*queue.device.0.borrow() {
                work(device);
            }
        });
    }

    /// The answer to the request in `element`: written into its writable buffers and returned to the guest,
    /// unless the driver has reset the device meanwhile, which ends the queue that the element came from.
    fn answer(self: &Arc<Self>, element: Retained<VZVirtioQueueElement>) -> Answer {
        let resets = self.resets.load(Ordering::Relaxed);
        let (queue, element) = (Arc::clone(self), OnQueue(element));
        Answer::new(move |bytes| {
            let bytes = bytes.to_vec();
            queue.clone().queue.exec_async(move || {
                let element = element;
                let OnQueue(element) = element;
                if queue.resets.load(Ordering::Relaxed) != resets {
                    return;
                }
                let length = bytes.len().min(element.writeBuffersAvailableByteCount());
                if length > 0
                    && let Err(error) =
                        element.writeData_error(&NSData::with_bytes(&bytes[..length]))
                {
                    log!("gpu: answer: {}", crate::message(&error));
                }
                element.returnToQueue();
            });
        })
    }
}

/// The Mac, for the device on the renderer's thread.
struct Mac {
    queue: Arc<Queue>,
    screens: Screens,
}

impl Host for Mac {
    type Pixels = FrameBuffer;

    fn show(&mut self, index: usize, frame: Frame<'_, FrameBuffer>, paced: bool, answer: Answer) {
        self.screens.present(index, frame, paced, answer);
    }

    fn cursor(&mut self, cursor: Cursor) {
        self.screens.cursor(cursor);
    }

    fn map(&mut self, placed: Placed, answer: Answer) {
        self.queue.run(move |device| {
            let Some(region) = device.sharedMemoryRegions().firstObject() else {
                return answer.refuse();
            };
            let (address, offset, size) = (placed.memory.address(), placed.offset, placed.size);
            let held = Cell::new(Some(answer));
            let mapped = RcBlock::new(move |failure: *mut NSError| {
                if let (Some(answer), Some(failure)) = (held.take(), unsafe { failure.as_ref() }) {
                    let failure = crate::message(failure);
                    log!("gpu: map {size:#x} bytes to offset {offset:#x}: {failure}");
                    placed.refused.store(true, Ordering::Relaxed);
                    answer.refuse();
                }
            });
            // The device holds the memory until it has the region let go of it.
            unsafe {
                region.mapMemory_atOffset_size_completionHandler(
                    address as *mut c_void,
                    offset,
                    size,
                    &mapped,
                )
            };
        });
    }

    fn unmap(&mut self, placed: Placed, answer: Answer) {
        self.queue.run(move |device| {
            let Some(region) = device.sharedMemoryRegions().firstObject() else {
                return;
            };
            let (offset, size) = (placed.offset, placed.size);
            let held = Cell::new(Some((placed, answer)));
            let unmapped = RcBlock::new(move |failure: *mut NSError| {
                if let (Some((placed, _answer)), Some(failure)) =
                    (held.take(), unsafe { failure.as_ref() })
                    && !placed.refused.load(Ordering::Relaxed)
                {
                    let failure = crate::message(failure);
                    log!("gpu: unmap {size:#x} bytes at offset {offset:#x}: {failure}");
                    // The guest may still see it.
                    std::mem::forget(placed);
                }
            });
            unsafe { region.unmapMemoryAtOffset_size_completionHandler(offset, size, &unmapped) };
        });
    }
}

/// Work for the renderer's thread.
enum Job {
    /// The device, whose guest memory requests read.
    Device(OnQueue<Retained<VZCustomVirtioDevice>>),
    Request(Vec<u8>, Answer),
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
    queue: Arc<Queue>,
    config: Vec<u8>,
    jobs: mpsc::Sender<Job>,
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
            *self.ivars().queue.device.0.borrow_mut() = Some(device.retain());
            self.job(Job::Device(OnQueue(device.retain())));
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
                let answer = ivars.queue.answer(element);
                match gpu::cursor_move(&request) {
                    Some((scanout, ok)) => {
                        ivars.screens.pointer_moved(scanout);
                        answer.set(&ok);
                    }
                    None => self.job(Job::Request(request, answer)),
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
            self.ivars().queue.resets.fetch_add(1, Ordering::Relaxed);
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
        let queue = Arc::new(Queue {
            queue,
            device: OnQueue(RefCell::new(None)),
            resets: AtomicU64::new(0),
        });
        let mac = Mac {
            queue: Arc::clone(&queue),
            screens: screens.clone(),
        };
        // The renderer's thread makes the device and reports its configuration space.
        let (jobs, received) = mpsc::channel();
        let (made, configured) = mpsc::channel();
        crate::qos::interactive("hypervisor-gpu", move || {
            let queue = Arc::clone(&mac.queue);
            let gpu = match Venus::new() {
                Ok(venus) => gpu::Gpu::new(venus, mac, &guest),
                Err(error) => {
                    let _ = made.send(Err(error.to_string()));
                    return;
                }
            };
            let _ = made.send(Ok(gpu.config()));
            render(gpu, &queue, received, restarted);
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
            jobs: jobs.clone(),
            screens: screens.clone(),
        };
        let this: Retained<Self> =
            unsafe { msg_send![super(Self::alloc().set_ivars(ivars)), init] };
        screens.on_change(move |index, mode| drop(jobs.send(Job::Display(index, mode))));
        Ok(this)
    }

    /// Hands `job` to the renderer's thread.
    fn job(&self, job: Job) {
        if self.ivars().jobs.send(job).is_err() {
            log!("gpu: the renderer's thread has stopped");
        }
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
            &ivars.queue.queue,
            ProtocolObject::from_ref(self),
        );
        configuration.setProvider(Some(&provider));
        configuration.setSupportsSaveRestore(false);
        configuration
    }
}

/// Tells the guest of a new configuration space: a display plugged in, its new mode, or unplugged.
fn reconfigure(device: &VZCustomVirtioDevice, config: &[u8]) {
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

/// The renderer's thread: runs each job on the device, guest memory read through the framework's
/// mappings.
fn render(
    mut gpu: gpu::Gpu<Venus, Mac>,
    queue: &Arc<Queue>,
    jobs: mpsc::Receiver<Job>,
    restarted: impl Fn(),
) {
    let mut device = None;
    let mappings = RefCell::new(Vec::new());
    for job in jobs {
        match job {
            Job::Device(OnQueue(new)) => device = Some(new),
            Job::Request(request, answer) => {
                if let Some(device) = &device {
                    let mappings = &mappings;
                    gpu.process(&request, &Memory { device, mappings }, answer);
                }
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
            }
            Job::Reset => {
                // The next driver finds the region empty.
                let (done, unmapped) = mpsc::channel::<()>();
                gpu.reset(Answer::new(move |_| drop(done)));
                if unmapped.recv_timeout(UNMAPS) == Err(mpsc::RecvTimeoutError::Timeout) {
                    log!("gpu: reset: the host-visible region kept blobs mapped for {UNMAPS:?}");
                }
                mappings.borrow_mut().clear();
                log!("gpu: reset by the driver");
            }
            Job::Unplugged(_cleared) => {
                gpu.unplugged(Answer::new(|_| ()));
                mappings.borrow_mut().clear();
                device = None;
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
                if let Some(config) = gpu.display(index, display) {
                    queue.run(move |device| reconfigure(device, &config));
                }
            }
        }
    }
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
