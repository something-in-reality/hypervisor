//! The virtio-gpu device: `hypervisor_devices::gpu` as a custom virtio device, with blob
//! resources mapped into its shared memory region. The renderer runs on a thread of its own,
//! as virglrenderer's OpenGL contexts are bound to the thread that made them; the device's queue
//! takes the guest's requests to it and its answers back.

#![expect(
    unsafe_code,
    reason = "a subclass of NSObject, without `Drop`, implementing the custom device delegates' \
              signatures; copies from guest memory the framework maps; host memory the renderer \
              keeps mapped while its blob lives"
)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::{Arc, mpsc};

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use hypervisor_devices::gpu::{self, Display, Fences, Frame, Gpu, Renderer, Reply, Wait};
use hypervisor_devices::virtio_gpu;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, Message, define_class, msg_send};
use objc2_foundation::{NSArray, NSData, NSError, NSObject, NSObjectProtocol};

use crate::custom::*;
use crate::display::FrameBuffer;
use crate::{Error, OnQueue, Screens};

/// The host-visible region's size: the guest's mapped Vulkan memory at once.
const REGION: u64 = 8 << 30;

/// Guest RAM is mapped in the largest of these aligned windows that is all RAM, or as asked.
const WINDOWS: [u64; 3] = [1 << 30, 64 << 20, 2 << 20];

/// A request waiting for its fence: the element and its answer.
type Pending = Arc<OnQueue<RefCell<Fences<(Retained<VZVirtioQueueElement>, Vec<u8>)>>>>;

/// What the renderer's thread hands back to the device's queue.
enum Answer {
    /// A request's answer, for its element.
    Request(Retained<VZVirtioQueueElement>, Reply),
    /// A new configuration space: a display's new size.
    Config(Vec<u8>),
}

/// Work for the renderer's thread.
enum Job {
    /// The device, whose guest memory requests read.
    Device(Retained<VZCustomVirtioDevice>),
    /// A request, and the element its answer goes to.
    Request(Vec<u8>, Retained<VZVirtioQueueElement>),
    /// A display's new size.
    Resize(usize, Display),
    /// The renderer's own work, which it asked for through its poll descriptor.
    Poll,
}

unsafe extern "C" {
    /// The descriptor virglrenderer makes readable when it has work for the renderer's thread,
    /// or -1; the renderer keeps it.
    fn virgl_renderer_get_poll_fd() -> i32;
}

/// Sends the renderer's thread a `Job::Poll` each time virglrenderer asks for one: a fence that
/// waits for query results is signalled once the renderer's thread has read them.
fn polls(jobs: mpsc::Sender<OnQueue<Job>>) {
    let descriptor = unsafe { virgl_renderer_get_poll_fd() };
    if descriptor < 0 {
        return;
    }
    // The renderer's descriptor, open while the renderer lives; the thread reads its own.
    let Ok(descriptor) = unsafe { BorrowedFd::borrow_raw(descriptor) }.try_clone_to_owned() else {
        return;
    };
    let mut wakes = File::from(descriptor);
    let spawned = crate::qos::interactive("hypervisor-gpu-poll", move || {
        loop {
            let mut ready = libc::pollfd {
                fd: wakes.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // The descriptor does not block: wait until it is readable.
            let waited = unsafe { libc::poll(&raw mut ready, 1, -1) };
            let read = if waited < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                wakes.read(&mut [0; 8])
            };
            match read {
                Ok(0) => return,
                Ok(_) => {
                    if jobs.send(OnQueue(Job::Poll)).is_err() {
                        return;
                    }
                }
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(_) => return,
            }
        }
    });
    if let Err(error) = spawned {
        eprintln!("gpu: no thread for the renderer's polls: {error}");
    }
}

pub(crate) struct Ivars {
    queue: DispatchRetained<DispatchQueue>,
    config: Vec<u8>,
    jobs: mpsc::Sender<OnQueue<Job>>,
    pending: Pending,
    device: RefCell<Option<Retained<VZCustomVirtioDevice>>>,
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
            while let Some(element) = queue.nextElement() {
                let request = element
                    .readBytesWithExactLength_error(element.readBuffersAvailableByteCount())
                    .map_or_else(|_| Vec::new(), |data| data.to_vec());
                match gpu::cursor_move(&request) {
                    Some((scanout, ok)) => {
                        self.ivars().screens.pointer_moved(scanout);
                        answer(&element, &ok);
                    }
                    None => self.job(Job::Request(request, element)),
                }
            }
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
            eprintln!("gpu: renderer: {}", record.args().to_string().trim_end());
        }
    }

    fn flush(&self) {}
}

impl GpuDevice {
    /// The device with one scanout per display of `screens`; `None` without displays.
    pub(crate) fn new(
        screens: Option<Screens>,
        renderer: Renderer,
    ) -> Result<Option<Retained<Self>>, Error> {
        let Some(screens) = screens else {
            return Ok(None);
        };
        let displays = (0..screens.count())
            .map(|index| screens.size(index))
            .collect();
        if log::set_logger(&RendererLog).is_ok() {
            log::set_max_level(log::LevelFilter::Warn);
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
        let on_fence = {
            let queue = queue.clone();
            let pending = Arc::clone(&pending);
            move |fence: gpu::Fence| {
                let pending = Arc::clone(&pending);
                queue.exec_async(move || {
                    for (element, bytes) in pending.0.borrow_mut().complete(fence) {
                        answer(&element, &bytes);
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
        let polled = jobs.clone();
        let (made, configured) = mpsc::channel();
        let (replies, answered) = mpsc::channel::<OnQueue<Answer>>();
        crate::qos::interactive("hypervisor-gpu", move || {
            let gpu = match Gpu::new(displays, renderer, present, cursor, on_fence) {
                Ok(gpu) => gpu,
                Err(error) => {
                    let _ = made.send(Err(error.to_string()));
                    return;
                }
            };
            let _ = made.send(Ok(gpu.config()));
            polls(polled);
            render(gpu, received, replies);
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
            device: RefCell::new(None),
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
                        Answer::Request(element, reply) => device.0.reply(element, reply),
                        Answer::Config(config) => device.0.reconfigure(&config),
                    }
                });
            }
        })
        .map_err(|error| Error::Framework {
            operation: "gpu",
            message: error.to_string(),
        })?;
        let device = Arc::new(OnQueue(this.clone()));
        for index in 0..screens.count() {
            let (device, queue) = (Arc::clone(&device), this.ivars().queue.clone());
            screens.on_resize(index, move |size| {
                let device = Arc::clone(&device);
                queue.exec_async(move || device.0.job(Job::Resize(index, size)));
            });
        }
        Ok(Some(this))
    }

    /// Hands `job` to the renderer's thread.
    fn job(&self, job: Job) {
        if self.ivars().jobs.send(OnQueue(job)).is_err() {
            eprintln!("gpu: the renderer's thread has stopped");
        }
    }

    /// Gives the guest the renderer's answer to a request: now, at its fence, or once its blob
    /// is mapped or unmapped in the shared memory region.
    fn reply(&self, element: Retained<VZVirtioQueueElement>, reply: Reply) {
        let ivars = self.ivars();
        let Some(device) = &*ivars.device.borrow() else {
            return;
        };
        match reply.wait {
            Wait::Now => answer(&element, &reply.bytes),
            Wait::Shown { display, frame } => {
                let (queue, answered) = (ivars.queue.clone(), OnQueue((element, reply.bytes)));
                ivars.screens.after(display, frame, move || {
                    queue.exec_async(move || {
                        let answered = answered;
                        let OnQueue((element, bytes)) = answered;
                        answer(&element, &bytes);
                    });
                });
            }
            Wait::Fence(ring, fence_id) => {
                let held =
                    ivars
                        .pending
                        .0
                        .borrow_mut()
                        .push(ring, fence_id, (element, reply.bytes));
                if let Some((element, bytes)) = held {
                    answer(&element, &bytes);
                }
            }
            Wait::Map {
                address,
                offset,
                size,
                error,
            } => {
                let Some(region) = device.sharedMemoryRegions().firstObject() else {
                    return answer(&element, &error);
                };
                let ok = reply.bytes;
                let handler = RcBlock::new(move |failure: *mut NSError| {
                    match unsafe { failure.as_ref() } {
                        None => answer(&element, &ok),
                        Some(failure) => {
                            eprintln!(
                                "gpu: map {size:#x} bytes at {address:#x} to offset {offset:#x}: {}",
                                crate::message(failure)
                            );
                            answer(&element, &error);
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
            Wait::Unmap { offset, size } => {
                let Some(region) = device.sharedMemoryRegions().firstObject() else {
                    return answer(&element, &reply.bytes);
                };
                let ok = reply.bytes;
                let handler = RcBlock::new(move |failure: *mut NSError| {
                    if let Some(failure) = unsafe { failure.as_ref() } {
                        eprintln!(
                            "gpu: unmap {size:#x} bytes at offset {offset:#x}: {}",
                            crate::message(failure)
                        );
                    }
                    answer(&element, &ok);
                });
                unsafe {
                    region.unmapMemoryAtOffset_size_completionHandler(offset, size, &handler)
                };
            }
        }
    }

    /// Tells the guest of a new configuration space: a display's new size.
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
                eprintln!("gpu: display size: {}", crate::message(error));
            }
        });
        unsafe { device.updateDeviceSpecificConfiguration_completionHandler(&specific, &handler) };
    }

    /// The device's configuration: virtio-gpu with Venus and blobs, its two queues (control and
    /// cursor), and the host-visible region.
    pub(crate) fn configuration(&self) -> Retained<VZCustomVirtioDeviceConfiguration> {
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
                | 1 << virtio_gpu::F_BLOB_ALIGNMENT,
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
    mut gpu: Gpu<FrameBuffer>,
    jobs: mpsc::Receiver<OnQueue<Job>>,
    answers: mpsc::Sender<OnQueue<Answer>>,
) {
    let mut device = None;
    let mappings = RefCell::new(Vec::new());
    for job in jobs {
        let answer = match job.0 {
            Job::Device(new) => {
                device = Some(new);
                continue;
            }
            Job::Request(request, element) => {
                let Some(device) = &device else {
                    continue;
                };
                let memory = Memory {
                    device,
                    mappings: &mappings,
                };
                Answer::Request(element, gpu.process(&request, &memory))
            }
            Job::Poll => {
                gpu.poll();
                continue;
            }
            Job::Resize(index, size) => {
                eprintln!(
                    "gpu: display {index} {}x{}, {}x{} mm, {} Hz",
                    size.pixels.0,
                    size.pixels.1,
                    size.millimetres.0,
                    size.millimetres.1,
                    size.refresh
                );
                Answer::Config(gpu.resize(index, size))
            }
        };
        if answers.send(OnQueue(answer)).is_err() {
            return;
        }
    }
}

/// Writes the answer into the element's writable buffers and returns it to the guest.
fn answer(element: &VZVirtioQueueElement, bytes: &[u8]) {
    let length = bytes.len().min(element.writeBuffersAvailableByteCount());
    if length > 0
        && let Err(error) = element.writeData_error(&NSData::with_bytes(&bytes[..length]))
    {
        eprintln!("gpu: answer: {}", crate::message(&error));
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
