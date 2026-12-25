//! A virtio-gpu device: Venus contexts and blob resources forwarded to a [`Renderer`], and 2D
//! resources (the guest's dumb buffers) in host memory for the scanout.

use hypervisor_core::log;
use std::any::Any;
use std::collections::{BTreeSet, HashMap};
use std::ops::DerefMut;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use zerocopy::IntoBytes;

use crate::virtio_gpu::*;

mod answer;
#[cfg(any(feature = "gpu", test))]
mod fences;
#[cfg(feature = "gpu")]
mod venus;
pub use crate::virtio_gpu::{MAX_SCANOUTS, SHM_ID_HOST_VISIBLE};
pub use answer::Answer;

#[cfg(feature = "gpu")]
pub use venus::Venus;

/// A fence timeline: a ring of a context.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Ring {
    /// The context.
    pub ctx_id: u32,
    /// The ring's index in the context.
    pub ring_idx: u8,
}

/// A point on a ring's timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fence {
    /// The timeline.
    pub ring: Ring,
    /// The point, by the number that the driver gave it.
    pub fence_id: u64,
}

/// The renderer's refusal of a call, which it has logged.
#[derive(Debug)]
pub struct Refused;

/// Host memory backing part of a resource: `len` bytes at `base`, mapped while the machine
/// runs.
pub struct Region {
    pub base: *mut u8,
    pub len: usize,
}

/// A blob resource as `RESOURCE_CREATE_BLOB` describes it.
pub struct CreateBlob {
    /// Whose memory it is (`VIRTIO_GPU_BLOB_MEM_*`).
    pub mem: u32,
    /// What it is used for (`VIRTIO_GPU_BLOB_FLAG_*`).
    pub flags: u32,
    /// The context's own id for the memory.
    pub id: u64,
    /// Its size in bytes.
    pub size: u64,
}

/// A blob's memory, page-aligned, mapped on the host for as long as a clone of this lives.
#[derive(Clone)]
pub struct Mapped {
    address: u64,
    _mapping: Arc<dyn Any + Send + Sync>,
}

impl Mapped {
    /// The memory at `address`, which `mapping` keeps mapped until it is dropped.
    pub fn new(address: u64, mapping: impl Any + Send + Sync) -> Mapped {
        Mapped {
            address,
            _mapping: Arc::new(mapping),
        }
    }

    /// Where the memory begins in this process.
    pub fn address(&self) -> u64 {
        self.address
    }
}

/// What the device forwards to: the guest's contexts, their command streams and fences, and the
/// blob resources they share with the guest.
pub trait Renderer {
    /// The number of capsets offered to the guest.
    fn capsets(&self) -> u32;
    /// The id, greatest version and greatest size of the capset at `index`.
    fn capset_info(&self, index: u32) -> Result<(u32, u32, u32), Refused>;
    /// The capset `id`'s bytes, in `version`.
    fn capset(&self, id: u32, version: u32) -> Result<Vec<u8>, Refused>;
    /// Makes context `ctx_id` for the guest's program `name`. `init` holds its capset's id (`CTX_CREATE`).
    fn create_context(&mut self, ctx_id: u32, init: u32, name: &str) -> Result<(), Refused>;
    /// Ends a context and the work it was given.
    fn destroy_context(&mut self, ctx_id: u32) -> Result<(), Refused>;
    /// Runs a context's command stream, after the fences `fences` of other contexts.
    fn submit(&mut self, ctx_id: u32, commands: &mut [u8], fences: &[u64]) -> Result<(), Refused>;
    /// Holds `answer` until the work that `fence`'s ring has been given is done, or its context is gone.
    fn create_fence(&mut self, fence: Fence, answer: Answer) -> Result<(), Refused>;
    /// Makes `blob`, of context `ctx_id`, the resource `resource_id`. `backing` is the guest's memory for it, if
    /// it has any.
    fn create_blob(
        &mut self,
        ctx_id: u32,
        resource_id: u32,
        blob: CreateBlob,
        backing: Option<Vec<Region>>,
    ) -> Result<(), Refused>;
    /// Drops a resource.
    fn unref(&mut self, resource_id: u32) -> Result<(), Refused>;
    /// Gives a resource the guest's memory `backing`.
    fn attach_backing(&mut self, resource_id: u32, backing: Vec<Region>) -> Result<(), Refused>;
    /// Takes the guest's memory from a resource.
    fn detach_backing(&mut self, resource_id: u32) -> Result<(), Refused>;
    /// Gives context `ctx_id` the resource.
    fn attach(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), Refused>;
    /// Takes the resource from context `ctx_id`.
    fn detach(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), Refused>;
    /// Maps the `size` bytes of a blob's memory, which outlive the blob while they are mapped.
    fn map(&mut self, resource_id: u32, size: u64) -> Result<Mapped, Refused>;
    /// How the guest may cache a blob's mapping (`VIRTIO_GPU_MAP_CACHE_*`).
    fn map_info(&mut self, resource_id: u32) -> Result<u32, Refused>;
}

/// Guest RAM as the host sees it.
pub trait GuestMemory {
    /// The host address of the `len` bytes of guest RAM at guest physical `address`, which stay
    /// mapped while the machine runs; `None` when the range is not guest RAM.
    fn host(&self, address: u64, len: usize) -> Option<*mut u8>;
    /// Copies guest RAM at `address` into `into`; `false` when the range is not guest RAM.
    fn read(&self, address: u64, into: &mut [u8]) -> bool;
}

/// The longest side of a 2D resource: Linux's virtio-gpu offers no mode beyond it.
const SIDE_MAX: u32 = 8192;

/// The bytes of a 2D resource's pixels; `None` for a size no scanout or cursor has.
fn image_size(width: u32, height: u32) -> Option<usize> {
    let sides = 1..=SIDE_MAX;
    (sides.contains(&width) && sides.contains(&height))
        .then(|| width as usize * height as usize * 4)
}

/// Whether a display shows pixels of `format` as they are: blue, green, red and alpha or
/// padding in byte order, the layout the presenter copies. Linux's virtio-gpu scans out
/// `DRM_FORMAT_HOST_XRGB8888` alone, which is `B8G8R8X8` on a little-endian guest.
fn shown(format: u32) -> bool {
    matches!(format, FORMAT_B8G8R8A8_UNORM | FORMAT_B8G8R8X8_UNORM)
}

/// The fence a command asks for with `FLAG_FENCE` on a ring of its context: the command is
/// answered when the renderer signals it, once the GPU has done the command's work. A fenced
/// command that names no ring is the device's own work, done when it is answered.
fn fence(hdr: &ctrl_hdr) -> Option<Fence> {
    let ring = FLAG_FENCE | FLAG_INFO_RING_IDX;
    (hdr.flags & ring == ring).then_some(Fence {
        ring: Ring {
            ctx_id: hdr.ctx_id,
            ring_idx: hdr.ring_idx,
        },
        fence_id: hdr.fence_id,
    })
}

/// Memory for a scanout's pixels, which the host may show without copying it.
pub trait Pixels: DerefMut<Target = [u8]> + Sized + 'static {
    /// `len` zeroed bytes; `None` when the host has no memory for them.
    fn zeroed(len: usize) -> Option<Self>;
    /// The first `len` bytes of `memory`; `None` when they cannot be shown from there.
    fn host(memory: Mapped, len: usize) -> Option<Self>;
}

/// The guest pages backing a 2D resource, with each one's offset in the resource.
#[derive(Default)]
struct Backing {
    entries: Vec<mem_entry>,
    starts: Vec<usize>,
}

impl Backing {
    fn new(entries: Vec<mem_entry>) -> Self {
        let starts = entries
            .iter()
            .scan(0, |start, entry| {
                let this = *start;
                *start += entry.length as usize;
                Some(this)
            })
            .collect();
        Backing { entries, starts }
    }

    /// Reads `into.len()` bytes at `offset` in the resource.
    fn read(&self, offset: usize, into: &mut [u8], memory: &dyn GuestMemory) -> bool {
        let first = self.starts.partition_point(|&start| start <= offset);
        let Some(first) = first.checked_sub(1) else {
            return into.is_empty();
        };
        let mut done = 0;
        let mut skip = offset - self.starts[first];
        for entry in &self.entries[first..] {
            let take = (entry.length as usize)
                .saturating_sub(skip)
                .min(into.len() - done);
            if !memory.read(
                entry.addr.saturating_add(skip as u64),
                &mut into[done..done + take],
            ) {
                return false;
            }
            done += take;
            skip = 0;
            if done == into.len() {
                return true;
            }
        }
        false
    }
}

/// A blob resource: its size, its memory once the renderer has mapped it, its place in the
/// host-visible region while the guest maps it, and its memory as pixels once a scanout shows it.
struct Blob<P> {
    /// In whole pages, and within the region.
    size: u64,
    memory: Option<Mapped>,
    placed: Option<Placed>,
    pixels: Option<P>,
}

impl<P> Blob<P> {
    /// The blob's memory, which the renderer maps at the first use.
    fn memory(&mut self, renderer: &mut impl Renderer, id: u32) -> Result<Mapped, Refused> {
        let memory = match self.memory.take() {
            Some(memory) => memory,
            None => renderer.map(id, self.size)?,
        };
        Ok(self.memory.insert(memory).clone())
    }
}

/// Where a frame's pixels lie in its resource: `height` rows of `width` pixels, `stride` bytes apart from byte
/// `offset`. A pixel is 4 bytes: blue, green, red, and alpha or padding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
}

impl Layout {
    /// A layout that a display can show from a resource of `len` bytes: of a mode's size, of a format that `shown`
    /// takes, and within the resource.
    fn new(
        (width, height): (u32, u32),
        stride: u32,
        offset: u32,
        format: u32,
        len: u64,
    ) -> Option<Layout> {
        image_size(width, height)?;
        let end = u64::from(offset) + u64::from(stride) * u64::from(height);
        (shown(format) && stride >= width * 4 && end <= len).then_some(Layout {
            width,
            height,
            stride,
            offset,
        })
    }
}

/// What the guest set a scanout to show: a resource's pixels.
#[derive(Clone, Copy)]
struct Scanout {
    resource_id: u32,
    layout: Layout,
}

/// A 2D resource: 4 bytes per pixel, and the guest pages backing it.
struct Image<P> {
    width: u32,
    height: u32,
    format: u32,
    pixels: P,
    backing: Backing,
}

/// A display's mode: its size in pixels, its panel's in millimetres, and the panel's refresh
/// rate in hertz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Display {
    pub pixels: (u32, u32),
    pub millimetres: (u32, u32),
    pub refresh: u32,
}

/// A frame of a scanout.
pub struct Frame<'a, P> {
    /// Where the frame lies in `pixels`, and within them.
    pub layout: Layout,
    /// The resource's pixels.
    pub pixels: &'a P,
}

/// The cursor's side: 64 by 64 pixels, as virtio-gpu defines it.
pub const CURSOR: u32 = 64;

/// The guest's pointer image on a scanout, from the cursor queue. The host's own pointer shows
/// it, so the guest's reports of where its pointer is (`MOVE_CURSOR`) are answered and dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cursor {
    /// A new image, `CURSOR` pixels square in B8G8R8A8 rows, with its hot spot.
    Image {
        scanout: usize,
        hot: (u32, u32),
        pixels: Vec<u8>,
    },
    /// No pointer image on the scanout.
    Hidden { scanout: usize },
}

/// The Mac as the device needs it: its displays, and the region through which the guest sees host memory.
pub trait Host {
    /// The memory that a display reads a resource's pixels from.
    type Pixels: Pixels;

    /// Shows `frame` on display `index`. `answer` is held for as long as the display reads the frame's pixels,
    /// and a `paced` one until the display's next refresh.
    fn show(&mut self, index: usize, frame: Frame<'_, Self::Pixels>, paced: bool, answer: Answer);
    /// Shows the guest's pointer.
    fn cursor(&mut self, cursor: Cursor);
    /// Maps `placed` into the region; `answer` is held until it is, and refused if it cannot be.
    fn map(&mut self, placed: Placed, answer: Answer);
    /// Unmaps `placed` from the region; `answer` is held until it is.
    fn unmap(&mut self, placed: Placed, answer: Answer);
}

/// Host memory at `offset` in the host-visible region.
#[derive(Clone)]
pub struct Placed {
    /// The memory, mapped in this process.
    pub memory: Mapped,
    /// Where it begins in the region, in bytes.
    pub offset: u64,
    /// Its size, in whole pages.
    pub size: u64,
    /// Whether the region refused it, so that unmapping it fails and the guest never sees the memory.
    pub refused: Arc<AtomicBool>,
}

/// The virtio-gpu device. It takes the driver's requests, keeps its resources and scanouts, and has the
/// [`Renderer`] draw and the [`Host`] show.
pub struct Gpu<R, H: Host> {
    renderer: R,
    host: H,
    /// The guest's name, by which each display's EDID names it: `<guest> <index>`.
    guest: String,
    /// The display plugged into each scanout, by its mode; `None` where none is.
    displays: [Option<Display>; MAX_SCANOUTS],
    images: HashMap<u32, Image<H::Pixels>>,
    blobs: HashMap<u32, Blob<H::Pixels>>,
    /// The renderer's contexts.
    contexts: BTreeSet<u32>,
    /// What the guest set each scanout to show.
    scanouts: [Option<Scanout>; MAX_SCANOUTS],
    /// The features the driver accepted, 0 before it has and after a reset.
    features: u64,
    /// Whether the guest's kernel has let go of the device.
    left: bool,
}

/// The host's page size: the alignment of blob sizes and offsets in the host-visible region.
const PAGE: u64 = 16 << 10;

/// The device's virtio id.
pub const DEVICE_ID: u16 = 16;

/// The feature bits that the device offers.
pub const FEATURES: u32 = 1 << F_VIRGL
    | 1 << F_EDID
    | 1 << F_RESOURCE_BLOB
    | 1 << F_CONTEXT_INIT
    | 1 << F_BLOB_ALIGNMENT
    | 1 << F_FLUSH_REFRESH;

/// Whether a driver that accepted `features` is Linux's. The firmware's accepts none of the device's.
fn kernel(features: u64) -> bool {
    features & u64::from(FEATURES) != 0
}

/// The host-visible region's size: the guest's mapped Vulkan memory at once.
pub const REGION: u64 = 8 << 30;

/// The most bytes that the guest's 2D resources have together, each in pages of its own: sixteen displays' worth of
/// a console's.
const IMAGES: usize = 1 << 30;

/// The most blobs at once: as many allocations as Vulkan promises a program (`maxMemoryAllocationCount`). Each
/// holds two of the process's 10240 descriptors.
const BLOBS: usize = 4096;

impl<R: Renderer, H: Host> Gpu<R, H> {
    /// A device of guest `guest` with `MAX_SCANOUTS` scanouts and no display plugged in, forwarding to
    /// `renderer` and shown by `host`.
    pub fn new(renderer: R, host: H, guest: &str) -> Gpu<R, H> {
        Gpu {
            renderer,
            host,
            guest: guest.to_owned(),
            displays: [None; MAX_SCANOUTS],
            scanouts: [None; MAX_SCANOUTS],
            images: HashMap::new(),
            blobs: HashMap::new(),
            contexts: BTreeSet::new(),
            features: 0,
            left: false,
        }
    }

    /// The driver accepted `features`. Returns whether the guest restarts: its firmware takes the
    /// device that its kernel had.
    pub fn negotiated(&mut self, features: u64) -> bool {
        self.features = features;
        let at = if self.paced() { "refresh" } else { "copy" };
        log!("gpu: the driver accepted features {features:#x}, flushes answered at the {at}");
        std::mem::take(&mut self.left) && !kernel(features)
    }

    /// The driver reset the device: every context and resource is destroyed and no scanout shows
    /// one, as before the driver's first request, and no feature is negotiated. `done` is held until
    /// nothing is mapped in the host-visible region.
    pub fn reset(&mut self, done: Answer) {
        self.left |= kernel(std::mem::take(&mut self.features));
        for ctx_id in std::mem::take(&mut self.contexts) {
            let _ = self.renderer.destroy_context(ctx_id);
        }
        for (resource_id, blob) in self.blobs.drain() {
            let _ = self.renderer.unref(resource_id);
            if let Some(placed) = blob.placed {
                self.host.unmap(placed, done.clone());
            }
        }
        self.images.clear();
        self.scanouts.fill(None);
    }

    /// The machine is gone: the next driver is another machine's.
    pub fn unplugged(&mut self, done: Answer) {
        self.reset(done);
        self.left = false;
    }

    /// Plugs a display of mode `display` into scanout `index`, sets the mode of the one there,
    /// or with `None` unplugs it, and returns the configuration space that tells the guest
    /// (`VIRTIO_GPU_EVENT_DISPLAY`); `None` when `index` is no scanout.
    pub fn display(&mut self, index: usize, display: Option<Display>) -> Option<Vec<u8>> {
        *self.displays.get_mut(index)? = display;
        Some(self.config())
    }

    /// Whether the driver accepted `F_FLUSH_REFRESH`: its fenced flushes are paced.
    fn paced(&self) -> bool {
        self.features & 1 << F_FLUSH_REFRESH != 0
    }

    /// The configuration space's bytes. Displays are all that changes in it, so it always reports their event.
    pub fn config(&self) -> Vec<u8> {
        config {
            events_read: EVENT_DISPLAY,
            num_scanouts: MAX_SCANOUTS as u32,
            num_capsets: self.renderer.capsets(),
            blob_alignment: PAGE as u32,
            ..Default::default()
        }
        .as_bytes()
        .to_vec()
    }

    /// Handles one request from the control or cursor queue, and sets its `answer`.
    pub fn process(&mut self, request: &[u8], memory: &dyn GuestMemory, answer: Answer) {
        let Some((hdr, body)) = split::<ctrl_hdr>(request) else {
            return answer.set(reply(RESP_ERR_UNSPEC, &ctrl_hdr::default()).as_bytes());
        };
        match self.command(&hdr, body, memory, &answer) {
            Ok(bytes) => answer.set(&bytes),
            Err(type_) => {
                log!("gpu: command {:#06x} failed: {type_:#06x}", hdr.type_);
                return answer.set(reply(type_, &hdr).as_bytes());
            }
        }
        if let Some(fence) = fence(&hdr) {
            // A renderer that takes no fence has done the work already.
            let _ = self.renderer.create_fence(fence, answer);
        }
    }

    /// Does the command, and returns the answer's bytes or the error response type. What is not done when it
    /// returns holds `answer`.
    fn command(
        &mut self,
        hdr: &ctrl_hdr,
        body: &[u8],
        memory: &dyn GuestMemory,
        answer: &Answer,
    ) -> Result<Vec<u8>, u32> {
        let nodata = || Ok(reply(RESP_OK_NODATA, hdr).as_bytes().to_vec());
        let unspec = |_| RESP_ERR_UNSPEC;
        match hdr.type_ {
            CMD_GET_DISPLAY_INFO => {
                let mut info = resp_display_info {
                    hdr: reply(RESP_OK_DISPLAY_INFO, hdr),
                    ..Default::default()
                };
                for (mode, display) in info.pmodes.iter_mut().zip(&self.displays) {
                    if let Some(display) = display {
                        *mode = display_one {
                            r: rect {
                                x: 0,
                                y: 0,
                                width: display.pixels.0,
                                height: display.pixels.1,
                            },
                            enabled: 1,
                            flags: 0,
                        };
                    }
                }
                Ok(info.as_bytes().to_vec())
            }
            CMD_GET_EDID => {
                let (c, _) = parse::<get_edid>(body)?;
                let display = *self
                    .displays
                    .get(c.scanout as usize)
                    .ok_or(RESP_ERR_INVALID_SCANOUT_ID)?;
                let mut response = resp_edid {
                    hdr: reply(RESP_OK_EDID, hdr),
                    size: 0,
                    padding: 0,
                    edid: [0; 1024],
                };
                // A scanout with no display has no EDID, as a connector with nothing plugged in.
                if let Some(display) = display {
                    response.size = 256;
                    response.edid[..256].copy_from_slice(&edid(
                        display.pixels,
                        display.millimetres,
                        display.refresh,
                        &self.name(c.scanout),
                        c.scanout,
                    ));
                }
                Ok(response.as_bytes().to_vec())
            }
            CMD_GET_CAPSET_INFO => {
                let (c, _) = parse::<get_capset_info>(body)?;
                let (capset_id, version, size) =
                    self.renderer.capset_info(c.capset_index).map_err(unspec)?;
                let info = resp_capset_info {
                    hdr: reply(RESP_OK_CAPSET_INFO, hdr),
                    capset_id,
                    capset_max_version: version,
                    capset_max_size: size,
                    padding: 0,
                };
                Ok(info.as_bytes().to_vec())
            }
            CMD_GET_CAPSET => {
                let (c, _) = parse::<get_capset>(body)?;
                let capset = self
                    .renderer
                    .capset(c.capset_id, c.capset_version)
                    .map_err(unspec)?;
                let mut bytes = reply(RESP_OK_CAPSET, hdr).as_bytes().to_vec();
                bytes.extend_from_slice(&capset);
                Ok(bytes)
            }
            CMD_RESOURCE_CREATE_2D => {
                let (c, _) = parse::<resource_create_2d>(body)?;
                self.is_new(c.resource_id)?;
                let size = image_size(c.width, c.height).ok_or(RESP_ERR_INVALID_PARAMETER)?;
                let pages = |len: usize| len.next_multiple_of(PAGE as usize);
                let held = self.images.values().map(|image| pages(image.pixels.len()));
                if held.sum::<usize>() + pages(size) > IMAGES {
                    return Err(RESP_ERR_OUT_OF_MEMORY);
                }
                let pixels = H::Pixels::zeroed(size).ok_or(RESP_ERR_OUT_OF_MEMORY)?;
                self.images.insert(
                    c.resource_id,
                    Image {
                        width: c.width,
                        height: c.height,
                        format: c.format,
                        pixels,
                        backing: Backing::default(),
                    },
                );
                nodata()
            }
            CMD_RESOURCE_UNREF => {
                let (c, _) = parse::<resource_id>(body)?;
                if self.images.remove(&c.resource_id).is_none() {
                    let blob = self.blobs.remove(&c.resource_id);
                    self.renderer
                        .unref(c.resource_id)
                        .map_err(|_| RESP_ERR_INVALID_RESOURCE_ID)?;
                    if let Some(placed) = blob.and_then(|blob| blob.placed) {
                        self.host.unmap(placed, answer.clone());
                    }
                }
                for scanout in &mut self.scanouts {
                    scanout.take_if(|scanout| scanout.resource_id == c.resource_id);
                }
                nodata()
            }
            CMD_SET_SCANOUT => {
                let (c, _) = parse::<set_scanout>(body)?;
                let scanout = (c.resource_id != 0).then(|| -> Result<_, u32> {
                    let image = self
                        .images
                        .get(&c.resource_id)
                        .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                    let size = (image.width, image.height);
                    let len = image.pixels.len() as u64;
                    let layout = Layout::new(size, image.width * 4, 0, image.format, len)
                        .ok_or(RESP_ERR_INVALID_PARAMETER)?;
                    Ok(Scanout {
                        resource_id: c.resource_id,
                        layout,
                    })
                });
                self.set_scanout(c.scanout_id, scanout.transpose()?)?;
                nodata()
            }
            CMD_SET_SCANOUT_BLOB => {
                let (c, _) = parse::<set_scanout_blob>(body)?;
                let scanout = (c.resource_id != 0).then(|| -> Result<_, u32> {
                    let blob = self
                        .blobs
                        .get_mut(&c.resource_id)
                        .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                    let layout = Layout::new(
                        (c.width, c.height),
                        c.strides[0],
                        c.offsets[0],
                        c.format,
                        blob.size,
                    )
                    .ok_or(RESP_ERR_INVALID_PARAMETER)?;
                    if blob.pixels.is_none() {
                        let memory = blob
                            .memory(&mut self.renderer, c.resource_id)
                            .map_err(unspec)?;
                        blob.pixels = Some(
                            H::Pixels::host(memory, blob.size as usize).ok_or(RESP_ERR_UNSPEC)?,
                        );
                    }
                    Ok(Scanout {
                        resource_id: c.resource_id,
                        layout,
                    })
                });
                self.set_scanout(c.scanout_id, scanout.transpose()?)?;
                nodata()
            }
            CMD_RESOURCE_FLUSH => {
                let (c, _) = parse::<resource_flush>(body)?;
                let paced = self.paced() && hdr.flags & FLAG_FENCE != 0;
                for (index, scanout) in self.scanouts.iter().enumerate() {
                    if let Some(Scanout {
                        resource_id,
                        layout,
                    }) = *scanout
                        && resource_id == c.resource_id
                        && self.displays[index].is_some()
                        && let Some(pixels) = match self.images.get(&resource_id) {
                            Some(image) => Some(&image.pixels),
                            None => {
                                (self.blobs.get(&resource_id)).and_then(|blob| blob.pixels.as_ref())
                            }
                        }
                    {
                        let frame = Frame { layout, pixels };
                        self.host.show(index, frame, paced, answer.clone());
                    }
                }
                nodata()
            }
            CMD_TRANSFER_TO_HOST_2D => {
                let (c, _) = parse::<transfer_to_host_2d>(body)?;
                let image = self
                    .images
                    .get_mut(&c.resource_id)
                    .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                transfer(image, &c, memory)?;
                nodata()
            }
            CMD_RESOURCE_ATTACH_BACKING => {
                let (c, rest) = parse::<resource_attach_backing>(body)?;
                let entries = entries(rest, c.nr_entries)?;
                if let Some(image) = self.images.get_mut(&c.resource_id) {
                    image.backing = Backing::new(entries);
                } else {
                    let iovecs = iovecs(&entries, memory)?;
                    self.renderer
                        .attach_backing(c.resource_id, iovecs)
                        .map_err(|_| RESP_ERR_INVALID_RESOURCE_ID)?;
                }
                nodata()
            }
            CMD_RESOURCE_DETACH_BACKING => {
                let (c, _) = parse::<resource_id>(body)?;
                if let Some(image) = self.images.get_mut(&c.resource_id) {
                    image.backing = Backing::default();
                } else {
                    self.renderer
                        .detach_backing(c.resource_id)
                        .map_err(|_| RESP_ERR_INVALID_RESOURCE_ID)?;
                }
                nodata()
            }
            CMD_CTX_CREATE => {
                let (c, _) = parse::<ctx_create>(body)?;
                let length = (c.nlen as usize).min(c.debug_name.len());
                let name = String::from_utf8_lossy(&c.debug_name[..length]).into_owned();
                self.renderer
                    .create_context(hdr.ctx_id, c.context_init, &name)
                    .map_err(|_| RESP_ERR_INVALID_CONTEXT_ID)?;
                self.contexts.insert(hdr.ctx_id);
                nodata()
            }
            CMD_CTX_DESTROY => {
                self.renderer
                    .destroy_context(hdr.ctx_id)
                    .map_err(|_| RESP_ERR_INVALID_CONTEXT_ID)?;
                self.contexts.remove(&hdr.ctx_id);
                nodata()
            }
            CMD_CTX_ATTACH_RESOURCE | CMD_CTX_DETACH_RESOURCE => {
                let (c, _) = parse::<resource_id>(body)?;
                if !self.images.contains_key(&c.resource_id) {
                    let result = if hdr.type_ == CMD_CTX_ATTACH_RESOURCE {
                        self.renderer.attach(hdr.ctx_id, c.resource_id)
                    } else {
                        self.renderer.detach(hdr.ctx_id, c.resource_id)
                    };
                    result.map_err(unspec)?;
                }
                nodata()
            }
            CMD_SUBMIT_3D => {
                let (c, rest) = parse::<cmd_submit>(body)?;
                let size = c.size as usize;
                let fences = c.num_in_fences as usize * 8;
                if rest.len() < size + fences {
                    return Err(RESP_ERR_INVALID_PARAMETER);
                }
                let mut commands = rest[..size].to_vec();
                let fence_ids: Vec<u64> = rest[size..size + fences]
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|id| u64::from_le_bytes(*id))
                    .collect();
                self.renderer
                    .submit(hdr.ctx_id, &mut commands, &fence_ids)
                    .map_err(unspec)?;
                nodata()
            }
            CMD_RESOURCE_CREATE_BLOB => {
                let (c, rest) = parse::<resource_create_blob>(body)?;
                self.is_new(c.resource_id)?;
                if !(1..=REGION).contains(&c.size) {
                    return Err(RESP_ERR_INVALID_PARAMETER);
                }
                if self.blobs.len() == BLOBS {
                    return Err(RESP_ERR_OUT_OF_MEMORY);
                }
                let entries = entries(rest, c.nr_entries)?;
                let iovecs = match c.blob_mem {
                    BLOB_MEM_GUEST | BLOB_MEM_HOST3D_GUEST => Some(iovecs(&entries, memory)?),
                    _ => None,
                };
                let blob = CreateBlob {
                    mem: c.blob_mem,
                    flags: c.blob_flags,
                    id: c.blob_id,
                    size: c.size,
                };
                self.renderer
                    .create_blob(hdr.ctx_id, c.resource_id, blob, iovecs)
                    .map_err(unspec)?;
                self.blobs.insert(
                    c.resource_id,
                    Blob {
                        size: c.size.next_multiple_of(PAGE),
                        memory: None,
                        placed: None,
                        pixels: None,
                    },
                );
                nodata()
            }
            CMD_RESOURCE_MAP_BLOB => {
                let (c, _) = parse::<resource_map_blob>(body)?;
                let blob = self
                    .blobs
                    .get(&c.resource_id)
                    .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                let size = blob.size;
                // Virtualization raises an exception, which ends the app, for a mapping that is not
                // within the region.
                if c.offset > REGION - size {
                    return Err(RESP_ERR_INVALID_PARAMETER);
                }
                let end = c.offset + size;
                let free = self.blobs.values().all(|other| {
                    let placed = other.placed.as_ref();
                    placed.is_none_or(|at| end <= at.offset || at.offset + at.size <= c.offset)
                });
                if blob.placed.is_some() || !free || c.offset % PAGE != 0 {
                    return Err(RESP_ERR_INVALID_PARAMETER);
                }
                let map_info = self.renderer.map_info(c.resource_id).map_err(unspec)?;
                let blob = self
                    .blobs
                    .get_mut(&c.resource_id)
                    .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                let placed = Placed {
                    memory: blob
                        .memory(&mut self.renderer, c.resource_id)
                        .map_err(unspec)?,
                    offset: c.offset,
                    size,
                    refused: Arc::default(),
                };
                self.host
                    .map(blob.placed.insert(placed).clone(), answer.clone());
                let info = resp_map_info {
                    hdr: reply(RESP_OK_MAP_INFO, hdr),
                    map_info: map_info & MAP_CACHE_MASK,
                    padding: 0,
                };
                Ok(info.as_bytes().to_vec())
            }
            CMD_RESOURCE_UNMAP_BLOB => {
                let (c, _) = parse::<resource_id>(body)?;
                let blob = self
                    .blobs
                    .get_mut(&c.resource_id)
                    .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                let placed = blob.placed.take().ok_or(RESP_ERR_INVALID_PARAMETER)?;
                self.host.unmap(placed, answer.clone());
                nodata()
            }
            CMD_UPDATE_CURSOR => {
                let (c, _) = parse::<update_cursor>(body)?;
                let scanout = c.pos.scanout_id as usize;
                if scanout >= self.scanouts.len() {
                    return Err(RESP_ERR_INVALID_SCANOUT_ID);
                }
                let cursor = if c.resource_id == 0 {
                    Cursor::Hidden { scanout }
                } else {
                    Cursor::Image {
                        scanout,
                        hot: (c.hot_x, c.hot_y),
                        pixels: self.cursor_pixels(c.resource_id)?,
                    }
                };
                self.host.cursor(cursor);
                nodata()
            }
            _ => Err(RESP_ERR_UNSPEC),
        }
    }

    /// Refuses an id that no new resource may have.
    fn is_new(&self, resource_id: u32) -> Result<(), u32> {
        let taken = |id| self.images.contains_key(&id) || self.blobs.contains_key(&id);
        if resource_id == 0 || taken(resource_id) {
            return Err(RESP_ERR_INVALID_RESOURCE_ID);
        }
        Ok(())
    }

    /// The cursor image in the 2D resource `resource_id`.
    fn cursor_pixels(&mut self, resource_id: u32) -> Result<Vec<u8>, u32> {
        let row = CURSOR as usize * 4;
        let image = self
            .images
            .get(&resource_id)
            .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
        let stride = image.width as usize * 4;
        Ok((0..CURSOR as usize)
            .flat_map(|y| {
                let start = (y * stride).min(image.pixels.len());
                let end = (start + row.min(stride)).min(image.pixels.len());
                let mut line = image.pixels[start..end].to_vec();
                line.resize(row, 0);
                line
            })
            .collect())
    }

    /// The guest set scanout `index` to show `scanout`.
    fn set_scanout(&mut self, index: u32, scanout: Option<Scanout>) -> Result<(), u32> {
        *self
            .scanouts
            .get_mut(index as usize)
            .ok_or(RESP_ERR_INVALID_SCANOUT_ID)? = scanout;
        Ok(())
    }

    /// Display `index`'s name: `<guest> <index>`, the guest's name shortened to fit the EDID's
    /// 13 bytes.
    fn name(&self, index: u32) -> String {
        let index = format!(" {index}");
        let guest: String = self.guest.chars().take(13 - index.len()).collect();
        format!("{guest}{index}")
    }
}

/// The answer to `request` if it is a cursor move. The Mac's pointer is where the guest's is, so a move needs
/// nothing of the device and doesn't wait behind the renderer's work.
pub fn cursor_move(request: &[u8]) -> Option<Vec<u8>> {
    let (hdr, _) = split::<ctrl_hdr>(request)?;
    (hdr.type_ == CMD_MOVE_CURSOR).then(|| reply(RESP_OK_NODATA, &hdr).as_bytes().to_vec())
}

fn parse<T: zerocopy::FromBytes>(body: &[u8]) -> Result<(T, &[u8]), u32> {
    split::<T>(body).ok_or(RESP_ERR_INVALID_PARAMETER)
}

fn entries(bytes: &[u8], count: u32) -> Result<Vec<mem_entry>, u32> {
    let size = size_of::<mem_entry>();
    let length = count as usize * size;
    if bytes.len() < length {
        return Err(RESP_ERR_INVALID_PARAMETER);
    }
    Ok(bytes[..length]
        .chunks_exact(size)
        .map(|entry| split::<mem_entry>(entry).unwrap().0)
        .collect())
}

fn iovecs(entries: &[mem_entry], memory: &dyn GuestMemory) -> Result<Vec<Region>, u32> {
    entries
        .iter()
        .map(|entry| {
            let len = entry.length as usize;
            let base = memory
                .host(entry.addr, len)
                .ok_or(RESP_ERR_INVALID_PARAMETER)?;
            Ok(Region { base, len })
        })
        .collect()
}

/// Copies the transfer's rectangle from the image's backing into its pixels.
fn transfer<P: Pixels>(
    image: &mut Image<P>,
    c: &transfer_to_host_2d,
    memory: &dyn GuestMemory,
) -> Result<(), u32> {
    let stride = image.width as usize * 4;
    let (x, y, width, height) = (
        c.r.x as usize,
        c.r.y as usize,
        c.r.width as usize,
        c.r.height as usize,
    );
    if x + width > image.width as usize || y + height > image.height as usize {
        return Err(RESP_ERR_INVALID_PARAMETER);
    }
    let row = width * 4;
    for line in 0..height {
        let from = c.offset as usize + line * stride;
        let to = (y + line) * stride + x * 4;
        if !image
            .backing
            .read(from, &mut image.pixels[to..to + row], memory)
        {
            return Err(RESP_ERR_INVALID_PARAMETER);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::mpsc::{self, Receiver, TryRecvError};

    use proptest::prelude::*;
    use zerocopy::FromBytes;

    use super::*;

    /// Guest RAM from address 0.
    struct Ram(Vec<u8>);

    impl GuestMemory for Ram {
        fn host(&self, address: u64, len: usize) -> Option<*mut u8> {
            let range = address as usize..(address as usize).checked_add(len)?;
            Some(self.0.get(range)?.as_ptr().cast_mut())
        }
        fn read(&self, address: u64, into: &mut [u8]) -> bool {
            let start = address as usize;
            let from = (start.checked_add(into.len())).and_then(|end| self.0.get(start..end));
            from.map(|from| into.copy_from_slice(from)).is_some()
        }
    }

    /// The renderer and the Mac: what the device asked of them, and what they hold for it.
    #[derive(Default)]
    struct World {
        calls: Vec<String>,
        /// The frames shown: each one's display, layout and pixels, and whether it is paced.
        shown: Vec<(usize, Layout, Vec<u8>, bool)>,
        held: Vec<Answer>,
        /// What is mapped in the region.
        region: Vec<Placed>,
        /// Every mapping of a blob's memory holds a clone.
        mapping: Arc<()>,
    }

    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<World>>);

    impl Fake {
        fn call(&self, call: String) -> Result<(), Refused> {
            self.0.borrow_mut().calls.push(call);
            Ok(())
        }
        fn calls(&self) -> Vec<String> {
            std::mem::take(&mut self.0.borrow_mut().calls)
        }
    }

    impl Renderer for Fake {
        fn capsets(&self) -> u32 {
            1
        }
        fn capset_info(&self, _: u32) -> Result<(u32, u32, u32), Refused> {
            Err(Refused)
        }
        fn capset(&self, _: u32, _: u32) -> Result<Vec<u8>, Refused> {
            Err(Refused)
        }
        fn create_context(&mut self, ctx_id: u32, _: u32, name: &str) -> Result<(), Refused> {
            self.call(format!("context {ctx_id} {name}"))
        }
        fn destroy_context(&mut self, ctx_id: u32) -> Result<(), Refused> {
            self.call(format!("destroy {ctx_id}"))
        }
        fn submit(&mut self, ctx_id: u32, commands: &mut [u8], f: &[u64]) -> Result<(), Refused> {
            self.call(format!("submit {ctx_id} {commands:?} after {f:?}"))
        }
        fn create_fence(&mut self, fence: Fence, answer: Answer) -> Result<(), Refused> {
            self.0.borrow_mut().held.push(answer);
            self.call(format!("{fence:?}"))
        }
        fn create_blob(
            &mut self,
            _: u32,
            resource_id: u32,
            blob: CreateBlob,
            _: Option<Vec<Region>>,
        ) -> Result<(), Refused> {
            self.call(format!("blob {resource_id} of {}", blob.size))
        }
        fn unref(&mut self, resource_id: u32) -> Result<(), Refused> {
            self.call(format!("unref {resource_id}"))
        }
        fn attach_backing(&mut self, _: u32, _: Vec<Region>) -> Result<(), Refused> {
            Ok(())
        }
        fn detach_backing(&mut self, _: u32) -> Result<(), Refused> {
            Ok(())
        }
        fn attach(&mut self, _: u32, _: u32) -> Result<(), Refused> {
            Ok(())
        }
        fn detach(&mut self, _: u32, _: u32) -> Result<(), Refused> {
            Ok(())
        }
        fn map(&mut self, resource_id: u32, size: u64) -> Result<Mapped, Refused> {
            self.call(format!("map {resource_id} of {size}"))?;
            let mapping = Arc::clone(&self.0.borrow().mapping);
            Ok(Mapped::new(resource_id as u64 * PAGE, mapping))
        }
        fn map_info(&mut self, _: u32) -> Result<u32, Refused> {
            Ok(0)
        }
    }

    impl Pixels for Vec<u8> {
        fn zeroed(len: usize) -> Option<Self> {
            Some(vec![0; len])
        }
        fn host(_: Mapped, len: usize) -> Option<Self> {
            (len <= IMAGES).then(|| vec![0; len])
        }
    }

    impl Host for Fake {
        type Pixels = Vec<u8>;

        fn show(&mut self, index: usize, frame: Frame<'_, Vec<u8>>, paced: bool, answer: Answer) {
            let mut world = self.0.borrow_mut();
            world
                .shown
                .push((index, frame.layout, frame.pixels.clone(), paced));
            world.held.push(answer);
        }
        fn cursor(&mut self, _: Cursor) {}
        fn map(&mut self, placed: Placed, _: Answer) {
            self.0.borrow_mut().region.push(placed);
        }
        fn unmap(&mut self, placed: Placed, answer: Answer) {
            let mut world = self.0.borrow_mut();
            let before = world.region.len();
            world.region.retain(|other| other.offset != placed.offset);
            assert_eq!(world.region.len() + 1, before, "it was mapped");
            world.held.push(answer);
        }
    }

    type Device = Gpu<Fake, Fake>;

    /// A display of 2 by 2 pixels.
    const SMALL: Display = Display {
        pixels: (2, 2),
        millimetres: (1, 1),
        refresh: 60,
    };

    /// A device of guest `dev` with no display plugged in, and its world.
    fn device() -> (Device, Fake) {
        let world = Fake::default();
        (Gpu::new(world.clone(), world.clone(), "dev"), world)
    }

    const RING: u32 = FLAG_FENCE | FLAG_INFO_RING_IDX;

    /// Sends a request of context 1, with fence 5 of ring 1 if its `flags` ask for one, and returns its answer.
    fn send(
        gpu: &mut Device,
        ram: &Ram,
        (type_, flags): (u32, u32),
        body: &[&[u8]],
    ) -> Receiver<Vec<u8>> {
        let hdr = ctrl_hdr {
            type_,
            flags,
            fence_id: 5,
            ctx_id: 1,
            ring_idx: 1,
            ..Default::default()
        };
        let (given, answer) = mpsc::channel();
        let request = [&[hdr.as_bytes()], body].concat().concat();
        gpu.process(
            &request,
            ram,
            Answer::new(move |bytes| drop(given.send(bytes.to_vec()))),
        );
        answer
    }

    /// Sends an unfenced request, and returns its answer, which it has at once.
    fn ask(gpu: &mut Device, type_: u32, body: &[u8]) -> Vec<u8> {
        send(gpu, &Ram((0..64).collect()), (type_, 0), &[body])
            .try_recv()
            .unwrap()
    }

    /// The response type of an answer.
    fn type_of(answer: &[u8]) -> u32 {
        split::<ctrl_hdr>(answer).unwrap().0.type_
    }

    const R: rect = rect {
        x: 0,
        y: 0,
        width: 2,
        height: 2,
    };

    fn id(resource_id: u32) -> resource_id {
        super::resource_id {
            resource_id,
            padding: 0,
        }
    }

    /// The guest makes 2D resource 1 of 2 by 2 pixels, whose pixels are bytes 8 to 24 of its RAM, and shows it on
    /// `scanouts`.
    fn picture(gpu: &mut Device, scanouts: &[u32]) {
        let create = resource_create_2d {
            resource_id: 1,
            format: FORMAT_B8G8R8X8_UNORM,
            width: 2,
            height: 2,
        };
        let backing = resource_attach_backing {
            resource_id: 1,
            nr_entries: 1,
        };
        let entry = mem_entry {
            addr: 8,
            length: 16,
            padding: 0,
        };
        let transfer = transfer_to_host_2d {
            r: R,
            offset: 0,
            resource_id: 1,
            padding: 0,
        };
        let backing = [backing.as_bytes(), entry.as_bytes()].concat();
        let scanouts = scanouts.iter().map(|&scanout_id| set_scanout {
            r: R,
            scanout_id,
            resource_id: 1,
        });
        let mut requests = vec![
            (CMD_RESOURCE_CREATE_2D, create.as_bytes().to_vec()),
            (CMD_RESOURCE_ATTACH_BACKING, backing),
            (CMD_TRANSFER_TO_HOST_2D, transfer.as_bytes().to_vec()),
        ];
        requests.extend(scanouts.map(|scanout| (CMD_SET_SCANOUT, scanout.as_bytes().to_vec())));
        for (type_, body) in requests {
            assert_eq!(type_of(&ask(gpu, type_, &body)), RESP_OK_NODATA);
        }
    }

    /// Flushes resource 1.
    fn flush(gpu: &mut Device, flags: u32) -> Receiver<Vec<u8>> {
        let body = resource_flush {
            r: R,
            resource_id: 1,
            padding: 0,
        };
        send(
            gpu,
            &Ram(vec![]),
            (CMD_RESOURCE_FLUSH, flags),
            &[body.as_bytes()],
        )
    }

    /// What the driver reads of the displays: of each scanout that is enabled its index, its
    /// size from `GET_DISPLAY_INFO`, and its EDID's name, serial number and size from `GET_EDID`.
    fn read(gpu: &mut Device) -> Vec<Read> {
        let info = ask(gpu, CMD_GET_DISPLAY_INFO, &[]);
        let info = resp_display_info::read_from_bytes(&info).unwrap();
        let displays = (0..MAX_SCANOUTS).filter_map(|scanout| {
            let get = get_edid {
                scanout: scanout as u32,
                padding: 0,
            };
            let edid = ask(gpu, CMD_GET_EDID, get.as_bytes());
            let edid = resp_edid::read_from_bytes(&edid).unwrap();
            let mode = info.pmodes[scanout];
            assert_eq!(mode.enabled == 1, edid.size > 0);
            (mode.enabled == 1).then(|| {
                let e = &edid.edid;
                // DisplayID's detailed timing: the width and height, each less one.
                let size = |at: usize| u32::from(u16::from_le_bytes([e[at], e[at + 1]])) + 1;
                let text = |at: usize| {
                    let text = String::from_utf8_lossy(&e[at + 5..at + 18]).into_owned();
                    text.split('\n').next().unwrap().to_owned()
                };
                let edid = (text(72), text(90), (size(140), size(148)));
                (scanout, (mode.r.width, mode.r.height), edid)
            })
        });
        displays.collect()
    }

    type Read = (usize, (u32, u32), (String, String, (u32, u32)));

    #[test]
    fn a_driver_sees_a_display_plugged_in_its_mode_changed_and_unplugged() {
        let (mut gpu, _) = device();
        let on = |pixels| vec![(3, pixels, ("dev 3".to_owned(), "3".to_owned(), pixels))];
        assert_eq!(read(&mut gpu), []);
        let large = Display {
            pixels: (3600, 2338),
            millimetres: (360, 234),
            refresh: 120,
        };
        for (display, seen) in [
            (Some(large), on((3600, 2338))),
            (Some(SMALL), on((2, 2))),
            (None, vec![]),
        ] {
            let config = gpu.display(3, display).unwrap();
            let config = super::config::read_from_bytes(&config).unwrap();
            assert_eq!(config.events_read, EVENT_DISPLAY);
            assert_eq!(read(&mut gpu), seen);
        }
        assert_eq!(gpu.display(MAX_SCANOUTS, Some(SMALL)), None);
    }

    #[test]
    fn a_long_guest_name_is_shortened_to_keep_the_displays_index() {
        let (mut gpu, _) = device();
        gpu.guest = "a-long-guest-name".into();
        assert_eq!(gpu.name(12), "a-long-gue 12");
    }

    #[test]
    fn a_flush_is_answered_once_every_display_has_read_its_frame() {
        let (mut gpu, world) = device();
        gpu.display(0, Some(SMALL)).unwrap();
        gpu.display(2, Some(SMALL)).unwrap();
        // Scanout 1 has no display.
        picture(&mut gpu, &[0, 1, 2]);
        let answer = flush(&mut gpu, FLAG_FENCE);
        let layout = Layout {
            width: 2,
            height: 2,
            stride: 8,
            offset: 0,
        };
        let pixels: Vec<u8> = (8..24).collect();
        let shown = |paced| [0, 2].map(|index| (index, layout, pixels.clone(), paced));
        assert_eq!(world.0.take().shown, shown(false));
        let answer = answer.try_recv().unwrap();
        assert_eq!(type_of(&answer), RESP_OK_NODATA);

        // A driver that accepted `F_FLUSH_REFRESH` has its fenced flushes paced, and only those.
        gpu.negotiated(1 << F_FLUSH_REFRESH);
        let answer = flush(&mut gpu, FLAG_FENCE);
        assert_eq!(world.0.borrow().shown, shown(true));
        for _ in 0..2 {
            assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));
            world.0.borrow_mut().held.pop();
        }
        assert!(answer.try_recv().is_ok());
        world.0.take();
        flush(&mut gpu, 0);
        assert_eq!(world.0.take().shown, shown(false));

        // A resource that is gone shows nowhere.
        ask(&mut gpu, CMD_RESOURCE_UNREF, id(1).as_bytes());
        assert!(flush(&mut gpu, FLAG_FENCE).try_recv().is_ok());
        assert!(world.0.borrow().shown.is_empty());
    }

    #[test]
    fn the_guest_restarts_when_its_firmware_follows_its_kernel() {
        const FIRMWARE: u64 = 0x1_0000_0000;
        const KERNEL: u64 = 0x5_3000_001b;
        let (mut gpu, _) = device();
        let done = || Answer::new(|_| ());
        let mut boots = |drivers: &[u64]| {
            drivers.iter().fold(false, |_, &driver| {
                gpu.reset(done());
                gpu.negotiated(driver)
            })
        };
        assert!(!boots(&[FIRMWARE, KERNEL]), "a boot");
        assert!(!boots(&[KERNEL]), "a kernel after a kernel: kexec");
        assert!(boots(&[FIRMWARE]), "a restart");
        assert!(!boots(&[KERNEL]));
        gpu.unplugged(done());
        assert!(!gpu.negotiated(FIRMWARE), "another machine");
    }

    #[test]
    fn a_display_shows_only_a_layout_that_it_can_copy() {
        const X8: u32 = FORMAT_B8G8R8X8_UNORM;
        let shows = |size, stride, offset, format, len| {
            Layout::new(size, stride, offset, format, len).is_some()
        };
        assert!(shows((2, 2), 8, 0, X8, 16));
        assert!(shows((2, 2), 12, 4, FORMAT_B8G8R8A8_UNORM, 28));
        assert!(shows((8192, 8192), 1 << 15, 0, X8, 1 << 28));
        assert!(!shows((2, 2), 12, 4, X8, 27), "past the resource's end");
        assert!(!shows((2, 2), 4, 0, X8, 16), "rows that overlap");
        assert!(!shows((0, 2), 8, 0, X8, 16));
        assert!(
            !shows((8193, 1), 1 << 16, 0, X8, 1 << 30),
            "wider than a mode"
        );
        assert!(!shows((1 << 30, 1), 0, 0, X8, 1 << 30));
        for format in (0..256).filter(|format| ![X8, FORMAT_B8G8R8A8_UNORM].contains(format)) {
            assert!(!shows((2, 2), 8, 0, format, 16), "format {format}");
        }
    }

    #[test]
    fn a_submission_fenced_on_a_ring_is_answered_by_the_renderer() {
        let (mut gpu, world) = device();
        let submit = cmd_submit {
            size: 2,
            num_in_fences: 1,
        };
        let body: [&[u8]; 3] = [submit.as_bytes(), &[7, 9], &4u64.to_le_bytes()];
        let ram = Ram(vec![]);
        let answer = send(&mut gpu, &ram, (CMD_SUBMIT_3D, RING), &body);
        let ring = Ring {
            ctx_id: 1,
            ring_idx: 1,
        };
        let fence = format!("{:?}", Fence { ring, fence_id: 5 });
        assert_eq!(world.calls(), ["submit 1 [7, 9] after [4]", &fence]);
        assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));
        world.0.take();
        assert_eq!(type_of(&answer.try_recv().unwrap()), RESP_OK_NODATA);
        // One without a ring, or without a fence, is answered when it is submitted.
        for flags in [0, FLAG_FENCE, FLAG_INFO_RING_IDX] {
            assert!(
                send(&mut gpu, &ram, (CMD_SUBMIT_3D, flags), &body)
                    .try_recv()
                    .is_ok()
            );
        }
    }

    /// The guest makes blob `resource_id` of 16 bytes and maps it at page `at`; the map's response type.
    fn blob(gpu: &mut Device, resource_id: u32, at: u64) -> u32 {
        sized(gpu, resource_id, 16, at)
    }

    fn sized(gpu: &mut Device, resource_id: u32, size: u64, at: u64) -> u32 {
        let create = resource_create_blob {
            resource_id,
            // VIRTIO_GPU_BLOB_MEM_HOST3D.
            blob_mem: 2,
            blob_flags: 1,
            nr_entries: 0,
            blob_id: 7,
            size,
        };
        match type_of(&ask(gpu, CMD_RESOURCE_CREATE_BLOB, create.as_bytes())) {
            RESP_OK_NODATA => map(gpu, resource_id, at),
            refused => refused,
        }
    }

    fn map(gpu: &mut Device, resource_id: u32, at: u64) -> u32 {
        let map = resource_map_blob {
            resource_id,
            padding: 0,
            offset: at * PAGE,
        };
        type_of(&ask(gpu, CMD_RESOURCE_MAP_BLOB, map.as_bytes()))
    }

    #[test]
    fn a_blobs_memory_is_mapped_once_and_until_nothing_uses_it() {
        let (mut gpu, world) = device();
        let mapping = Arc::downgrade(&world.0.borrow().mapping);
        let mappings = || mapping.strong_count() - 1;
        assert_eq!(blob(&mut gpu, 3, 2), RESP_OK_MAP_INFO);
        assert_eq!(
            map(&mut gpu, 3, 4),
            RESP_ERR_INVALID_PARAMETER,
            "mapped already"
        );
        assert_eq!(blob(&mut gpu, 3, 6), RESP_ERR_INVALID_RESOURCE_ID);
        assert_eq!(blob(&mut gpu, 4, 2), RESP_ERR_INVALID_PARAMETER, "not free");
        assert_eq!(map(&mut gpu, 4, REGION / PAGE), RESP_ERR_INVALID_PARAMETER);
        assert_eq!(
            world.calls(),
            ["blob 3 of 16", "map 3 of 16384", "blob 4 of 16"]
        );
        {
            let world = world.0.borrow();
            let [placed] = &world.region[..] else {
                panic!("one is mapped")
            };
            let at = (placed.memory.address(), placed.offset, placed.size);
            assert_eq!(at, (3 * PAGE, 2 * PAGE, PAGE));
        }
        let unmap = |gpu: &mut Device, type_| {
            let answer = send(gpu, &Ram(vec![]), (type_, 0), &[id(3).as_bytes()]);
            assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));
            world.0.borrow_mut().held.clear();
            assert_eq!(type_of(&answer.try_recv().unwrap()), RESP_OK_NODATA);
        };
        unmap(&mut gpu, CMD_RESOURCE_UNMAP_BLOB);
        assert_eq!(map(&mut gpu, 3, 5), RESP_OK_MAP_INFO);
        assert_eq!(mappings(), 1);
        // A blob that goes while the guest maps it is unmapped.
        unmap(&mut gpu, CMD_RESOURCE_UNREF);
        assert_eq!(world.calls(), ["unref 3"]);
        assert_eq!(mappings(), 0);
    }

    #[test]
    fn a_blob_has_some_bytes_and_fits_the_region() {
        let (mut gpu, world) = device();
        for size in [0, REGION + 1, u64::MAX] {
            assert_eq!(sized(&mut gpu, 3, size, 0), RESP_ERR_INVALID_PARAMETER);
        }
        assert!(world.calls().is_empty());
        assert_eq!(sized(&mut gpu, 3, REGION - 1, 0), RESP_OK_MAP_INFO);
        assert_eq!(world.0.borrow().region[0].size, REGION);
    }

    #[test]
    fn what_the_resources_hold_together_is_limited() {
        let (mut gpu, _) = device();
        picture(&mut gpu, &[]);
        // A pixel takes a page, and the picture has one.
        let create = |gpu: &mut Device, resource_id, width, height| {
            let create = resource_create_2d {
                resource_id,
                format: FORMAT_B8G8R8X8_UNORM,
                width,
                height,
            };
            type_of(&ask(gpu, CMD_RESOURCE_CREATE_2D, create.as_bytes()))
        };
        // Four large ones, the last of two rows less, leave four pages.
        for (resource_id, less) in [(2, 0), (3, 0), (4, 0), (5, 2)] {
            let made = create(&mut gpu, resource_id, SIDE_MAX, SIDE_MAX - less);
            assert_eq!(made, RESP_OK_NODATA);
        }
        for resource_id in 6..9 {
            assert_eq!(create(&mut gpu, resource_id, 1, 1), RESP_OK_NODATA);
        }
        assert_eq!(create(&mut gpu, 9, 1, 1), RESP_ERR_OUT_OF_MEMORY);

        let first = 10;
        for n in 0..BLOBS {
            let mapped = blob(&mut gpu, first + n as u32, n as u64);
            assert_eq!(mapped, RESP_OK_MAP_INFO);
        }
        let next = first + BLOBS as u32;
        assert_eq!(blob(&mut gpu, next, BLOBS as u64), RESP_ERR_OUT_OF_MEMORY);
        let unref = (CMD_RESOURCE_UNREF, 0);
        send(&mut gpu, &Ram(vec![]), unref, &[id(first).as_bytes()]);
        assert_eq!(blob(&mut gpu, next, 0), RESP_OK_MAP_INFO);
    }

    #[test]
    fn a_reset_leaves_nothing_of_the_last_driver() {
        let (mut gpu, world) = device();
        gpu.display(0, Some(SMALL)).unwrap();
        let context = ctx_create {
            nlen: 1,
            context_init: 0,
            debug_name: [b'a'; 64],
        };
        // The next driver's resources have the ids of the last one's.
        for _ in 0..2 {
            assert!(flush(&mut gpu, 0).try_recv().is_ok());
            assert!(world.0.borrow().shown.is_empty());
            ask(&mut gpu, CMD_CTX_CREATE, context.as_bytes());
            assert_eq!(blob(&mut gpu, 3, 2), RESP_OK_MAP_INFO);
            picture(&mut gpu, &[0]);
            world.calls();

            let (done, unmapped) = mpsc::channel::<()>();
            gpu.reset(Answer::new(move |_| drop(done)));
            assert_eq!(world.calls(), ["destroy 1", "unref 3"]);
            assert_eq!(unmapped.try_recv(), Err(TryRecvError::Empty));
            let world = world.0.take();
            assert!(world.region.is_empty());
            drop(world);
            assert_eq!(unmapped.try_recv(), Err(TryRecvError::Disconnected));
        }
    }

    const COMMANDS: [u32; 22] = [
        CMD_GET_DISPLAY_INFO,
        CMD_GET_EDID,
        CMD_GET_CAPSET_INFO,
        CMD_GET_CAPSET,
        CMD_RESOURCE_CREATE_2D,
        CMD_RESOURCE_UNREF,
        CMD_SET_SCANOUT,
        CMD_SET_SCANOUT_BLOB,
        CMD_RESOURCE_FLUSH,
        CMD_TRANSFER_TO_HOST_2D,
        CMD_RESOURCE_ATTACH_BACKING,
        CMD_RESOURCE_DETACH_BACKING,
        CMD_CTX_CREATE,
        CMD_CTX_DESTROY,
        CMD_CTX_ATTACH_RESOURCE,
        CMD_CTX_DETACH_RESOURCE,
        CMD_SUBMIT_3D,
        CMD_RESOURCE_CREATE_BLOB,
        CMD_RESOURCE_MAP_BLOB,
        CMD_RESOURCE_UNMAP_BLOB,
        CMD_UPDATE_CURSOR,
        // One that the device doesn't have.
        0x0204,
    ];

    /// A word of a request: often a small one, which names what an earlier request made.
    fn word() -> impl Strategy<Value = u32> {
        prop_oneof![
            8 => 0u32..4,
            2 => prop_oneof![Just(8), Just(16), Just(PAGE as u32), Just(SIDE_MAX)],
            1 => any::<u32>(),
        ]
    }

    proptest! {
        /// Whatever a guest sends, the device goes on, and gives each request one answer.
        #[test]
        fn every_request_has_one_answer(
            requests in proptest::collection::vec(
                (
                    proptest::sample::select(&COMMANDS[..]),
                    any::<bool>(),
                    proptest::collection::vec(word(), 0..24),
                    0usize..4,
                ),
                0..48,
            ),
        ) {
            let (mut gpu, world) = device();
            gpu.display(0, Some(SMALL)).unwrap();
            let ram = Ram(vec![7; 4096]);
            let answers: Vec<_> = requests
                .into_iter()
                .map(|(type_, fenced, body, cut)| {
                    let body = body.as_bytes();
                    let body = &body[..body.len().saturating_sub(cut)];
                    let flags = if fenced { RING } else { 0 };
                    send(&mut gpu, &ram, (type_, flags), &[body])
                })
                .collect();
            gpu.reset(Answer::new(|_| ()));
            prop_assert!(world.0.borrow().region.is_empty());
            world.0.take();
            for answer in answers {
                prop_assert!(answer.try_recv().is_ok());
                prop_assert_eq!(answer.try_recv(), Err(TryRecvError::Disconnected));
            }
        }

        /// A resource's bytes are those of its pages, one after the other.
        #[test]
        fn a_backing_reads_as_its_pages_joined(
            pages in proptest::collection::vec((0u64..64, 0u32..9), 0..6),
            offset in 0usize..50,
            len in 0usize..50,
        ) {
            let ram = Ram((0..72).collect());
            let joined: Vec<u8> = pages
                .iter()
                .flat_map(|&(at, length)| at as u8..(at as u8 + length as u8))
                .collect();
            let entries = pages
                .iter()
                .map(|&(addr, length)| mem_entry {
                    addr,
                    length,
                    padding: 0,
                })
                .collect();
            let mut into = vec![0; len];
            let read = Backing::new(entries).read(offset, &mut into, &ram);
            match joined.get(offset..offset + len) {
                Some(bytes) if len > 0 => {
                    prop_assert!(read);
                    prop_assert_eq!(into, bytes);
                }
                _ => prop_assert!(len == 0 || !read),
            }
        }
    }
}
