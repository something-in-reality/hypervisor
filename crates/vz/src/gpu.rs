//! The virtio-gpu device: `hypervisor_devices::gpu` as a custom virtio device, with blob
//! resources mapped into its shared memory region.
//!
//! Present when `HYPERVISOR_GPU` is set to the scanout's size, `<width>x<height>`. With
//! `HYPERVISOR_GPU_CAPTURE=<directory>`, creating `<directory>/capture` makes the next flush of
//! the scanout write `<directory>/scanout.png`.
#![expect(
    unsafe_code,
    reason = "a subclass of NSObject, without `Drop`, implementing the custom device delegates' \
              signatures; copies from guest memory the framework maps; host memory the renderer \
              keeps mapped while its blob lives"
)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Arc;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use hypervisor_devices::gpu::{self, Display, Fences, Frame, Gpu, Wait};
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

pub(crate) struct Ivars {
    queue: DispatchRetained<DispatchQueue>,
    config: Vec<u8>,
    gpu: RefCell<Gpu<FrameBuffer>>,
    pending: Pending,
    device: RefCell<Option<Retained<VZCustomVirtioDevice>>>,
    mappings: RefCell<Vec<Mapping>>,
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
        }
    }

    unsafe impl VZCustomVirtioDeviceDelegate for GpuDevice {
        #[unsafe(method(customVirtioDevice:didReceiveNotificationForQueue:))]
        fn did_receive_notification(&self, device: &VZCustomVirtioDevice, queue: &VZVirtioQueue) {
            let ivars = self.ivars();
            let memory = Memory {
                device,
                mappings: &ivars.mappings,
            };
            while let Some(element) = queue.nextElement() {
                let request = element
                    .readBytesWithExactLength_error(element.readBuffersAvailableByteCount())
                    .map_or_else(|_| Vec::new(), |data| data.to_vec());
                let reply = ivars.gpu.borrow_mut().process(&request, &memory);
                match reply.wait {
                    Wait::Now => answer(&element, &reply.bytes),
                    Wait::Fence(ring, fence_id) => {
                        ivars
                            .pending
                            .0
                            .borrow_mut()
                            .push(ring, fence_id, (element, reply.bytes))
                    }
                    Wait::Map {
                        address,
                        offset,
                        size,
                        error,
                    } => {
                        let Some(region) = device.sharedMemoryRegions().firstObject() else {
                            answer(&element, &error);
                            continue;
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
                            answer(&element, &reply.bytes);
                            continue;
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
                            region
                                .unmapMemoryAtOffset_size_completionHandler(offset, size, &handler)
                        };
                    }
                }
            }
        }
    }
);

/// Writes the renderer's log (rutabaga_gfx's, and virglrenderer's through it) to standard error.
struct RendererLog;

impl log::Log for RendererLog {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target().starts_with("rutabaga_gfx")
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!("gpu: renderer: {}", record.args().to_string().trim_end());
        }
    }

    fn flush(&self) {}
}

impl GpuDevice {
    /// The device with one scanout per display of `screens`, or one offscreen at the size
    /// `HYPERVISOR_GPU` gives; `None` with neither.
    pub(crate) fn new(screens: Option<Screens>) -> Result<Option<Retained<Self>>, Error> {
        let displays = match &screens {
            Some(screens) => (0..screens.count())
                .map(|index| screens.size(index))
                .collect(),
            None => {
                let Ok(size) = std::env::var("HYPERVISOR_GPU") else {
                    return Ok(None);
                };
                let pixels = size
                    .split_once('x')
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .ok_or_else(|| Error::Framework {
                        operation: "gpu",
                        message: format!("`HYPERVISOR_GPU` is `{size}`, not `<width>x<height>`"),
                    })?;
                // An offscreen scanout on a 254 ppi, 60 Hz panel.
                vec![Display {
                    pixels,
                    millimetres: (pixels.0 / 10, pixels.1 / 10),
                    refresh: 60,
                }]
            }
        };
        if log::set_logger(&RendererLog).is_ok() {
            log::set_max_level(log::LevelFilter::Debug);
        }
        let capture = std::env::var_os("HYPERVISOR_GPU_CAPTURE").map(PathBuf::from);
        let queue = DispatchQueue::new("hypervisor.gpu", DispatchQueueAttr::SERIAL);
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
            move |index, frame: Frame<'_, FrameBuffer>| {
                if let Some(screens) = &screens {
                    screens.present(index, frame);
                }
            }
        };
        let gpu =
            Gpu::new(displays, capture, present, on_fence).map_err(|error| Error::Framework {
                operation: "gpu",
                message: error.to_string(),
            })?;
        let ivars = Ivars {
            queue,
            config: gpu.config(),
            gpu: RefCell::new(gpu),
            pending,
            device: RefCell::new(None),
            mappings: RefCell::new(Vec::new()),
        };
        let this: Retained<Self> =
            unsafe { msg_send![super(Self::alloc().set_ivars(ivars)), init] };
        if let Some(screens) = screens {
            let device = Arc::new(OnQueue(this.clone()));
            for index in 0..screens.count() {
                let (device, queue) = (Arc::clone(&device), this.ivars().queue.clone());
                screens.on_resize(index, move |size| {
                    let device = Arc::clone(&device);
                    queue.exec_async(move || device.0.resize(index, size));
                });
            }
        }
        Ok(Some(this))
    }

    /// Gives scanout `index` the new size and tells the guest.
    fn resize(&self, index: usize, size: Display) {
        let ivars = self.ivars();
        let config = ivars.gpu.borrow_mut().resize(index, size);
        eprintln!(
            "gpu: display {index} {}x{}, {}x{} mm, {} Hz",
            size.pixels.0, size.pixels.1, size.millimetres.0, size.millimetres.1, size.refresh
        );
        let Some(device) = &*ivars.device.borrow() else {
            return;
        };
        let specific = VZVirtioDeviceSpecificConfiguration::initWithConfigurationData(
            VZVirtioDeviceSpecificConfiguration::alloc(),
            &NSData::with_bytes(&config),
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
