//! A virtio-gpu device: Venus contexts and blob resources forwarded to a [`Renderer`], and 2D
//! resources (the guest's dumb buffers) in host memory for the scanout.

use hypervisor_core::log;
use std::any::Any;
use std::collections::{BTreeSet, HashMap};
use std::ops::DerefMut;
use std::sync::Arc;

use zerocopy::IntoBytes;

use crate::virtio_gpu::*;

#[cfg(feature = "gpu")]
mod venus;
#[cfg(feature = "gpu")]
pub use venus::Venus;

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
    pub mem: u32,
    pub flags: u32,
    pub id: u64,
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
    fn capset(&self, id: u32, version: u32) -> Result<Vec<u8>, Refused>;
    fn create_context(&mut self, ctx_id: u32, init: u32, name: &str) -> Result<(), Refused>;
    fn destroy_context(&mut self, ctx_id: u32) -> Result<(), Refused>;
    /// Runs a context's command stream, after the fences `fences` of other contexts.
    fn submit(&mut self, ctx_id: u32, commands: &mut [u8], fences: &[u64]) -> Result<(), Refused>;
    /// Orders `fence` after the work its ring holds; the renderer signals it once that is done.
    fn create_fence(&mut self, fence: Fence) -> Result<(), Refused>;
    fn create_blob(
        &mut self,
        ctx_id: u32,
        resource_id: u32,
        blob: CreateBlob,
        backing: Option<Vec<Region>>,
    ) -> Result<(), Refused>;
    fn unref(&mut self, resource_id: u32) -> Result<(), Refused>;
    fn attach_backing(&mut self, resource_id: u32, backing: Vec<Region>) -> Result<(), Refused>;
    fn detach_backing(&mut self, resource_id: u32) -> Result<(), Refused>;
    /// Gives context `ctx_id` the resource.
    fn attach(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), Refused>;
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

/// A fence timeline: a ring of a context.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Ring {
    pub ctx_id: u32,
    pub ring_idx: u8,
}

/// The longest side of a 2D resource: Linux's virtio-gpu offers no mode beyond it.
pub const SIDE_MAX: u32 = 8192;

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

/// A fence the renderer has signalled.
#[derive(Clone, Copy, Debug)]
pub struct Fence {
    pub ring: Ring,
    pub fence_id: u64,
}

/// Requests waiting for their fence, completed in fence order per ring, and each ring's last
/// signalled fence.
pub struct Fences<T> {
    pending: Vec<(Ring, u64, T)>,
    signalled: HashMap<Ring, u64>,
}

impl<T> Default for Fences<T> {
    fn default() -> Self {
        Fences {
            pending: Vec::new(),
            signalled: HashMap::new(),
        }
    }
}

impl<T> Fences<T> {
    /// Holds `request` until its fence; returns it when the fence has already signalled.
    pub fn push(&mut self, ring: Ring, fence_id: u64, request: T) -> Option<T> {
        if self
            .signalled
            .get(&ring)
            .is_some_and(|&last| fence_id <= last)
        {
            return Some(request);
        }
        self.pending.push((ring, fence_id, request));
        None
    }

    /// Forgets the requests and every ring's last fence, and returns the requests: after a reset
    /// the driver counts its fences anew.
    pub fn reset(&mut self) -> Vec<T> {
        self.signalled.clear();
        std::mem::take(&mut self.pending)
            .into_iter()
            .map(|(_, _, request)| request)
            .collect()
    }

    /// The requests `fence` completes: those on its ring with a fence id up to its own.
    pub fn complete(&mut self, fence: Fence) -> Vec<T> {
        let last = self.signalled.entry(fence.ring).or_default();
        *last = (*last).max(fence.fence_id);
        let (done, pending) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|(ring, id, _)| *ring == fence.ring && *id <= fence.fence_id);
        self.pending = pending;
        done.into_iter().map(|(_, _, request)| request).collect()
    }
}

/// What the request's answer waits for.
pub enum Wait {
    /// Nothing: answer now.
    Now,
    /// The fence.
    Fence(Ring, u64),
    /// Mapping `size` bytes of `memory` at `offset` in the host-visible region; on failure the
    /// answer is `error`.
    Map {
        memory: Mapped,
        offset: u64,
        size: u64,
        error: Vec<u8>,
    },
    /// Unmapping what is mapped at `offset` in the host-visible region.
    Unmap { offset: u64 },
    /// Display `display` copying frame `frame` for the screen: a flush is answered then, so a
    /// driver that waits for the answer reuses no buffer the copy still reads; a `paced` one
    /// (fenced, from a driver that accepted `F_FLUSH_REFRESH`) at the display's first refresh
    /// after that copy.
    Shown {
        display: usize,
        frame: u64,
        paced: bool,
    },
}

/// The answer to a request: the bytes for its writable buffers, and when to give them.
pub struct Reply {
    pub bytes: Vec<u8>,
    pub wait: Wait,
}

/// Memory for a scanout's pixels, which the host may show without copying it.
pub trait Pixels: DerefMut<Target = [u8]> + Sized + 'static {
    /// `len` zeroed bytes; `None` when the host has no memory for them.
    fn zeroed(len: usize) -> Option<Self>;
    /// The first `len` bytes of `memory`; `None` when they cannot be shown from there.
    fn host(memory: Mapped, len: usize) -> Option<Self>;
}

impl Pixels for Vec<u8> {
    fn zeroed(len: usize) -> Option<Self> {
        Some(vec![0; len])
    }

    fn host(_memory: Mapped, _len: usize) -> Option<Self> {
        None
    }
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
            let take = (entry.length as usize - skip).min(into.len() - done);
            if !memory.read(entry.addr + skip as u64, &mut into[done..done + take]) {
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

/// A blob resource: its size, its memory once the renderer has mapped it, its offset in the
/// host-visible region while the guest maps it, and its memory as pixels once a scanout shows it.
struct Blob<P> {
    size: u64,
    memory: Option<Mapped>,
    offset: Option<u64>,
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

/// What a scanout shows: nothing, a 2D resource, or a blob resource's
/// pixels in the layout `SET_SCANOUT_BLOB` gives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scanout {
    None,
    Image(u32),
    Blob {
        resource_id: u32,
        width: u32,
        height: u32,
        stride: u32,
        offset: u32,
    },
}

impl Scanout {
    fn shows(&self, id: u32) -> bool {
        match *self {
            Scanout::None => false,
            Scanout::Image(resource_id) | Scanout::Blob { resource_id, .. } => resource_id == id,
        }
    }
}

/// A 2D resource: 4 bytes per pixel, and the guest pages backing it.
struct Image<P> {
    width: u32,
    height: u32,
    /// Whether a display can show it (`shown`).
    shown: bool,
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

/// A frame of the scanout: 4 bytes per pixel, blue, green, red and alpha or padding, from byte
/// `offset` of `pixels`, rows `stride` bytes apart.
pub struct Frame<'a, P> {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
    pub pixels: &'a P,
}

/// Shows a flushed frame of a scanout.
type Present<P> = Box<dyn FnMut(usize, Frame<'_, P>) -> u64>;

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

pub struct Gpu<R, P: Pixels = Vec<u8>> {
    renderer: R,
    /// The guest's name, by which each display's EDID names it: `<guest> <index>`.
    guest: String,
    /// The display plugged into each scanout, by its mode; `None` where none is.
    displays: [Option<Display>; MAX_SCANOUTS],
    /// The events the configuration space reports (`events_read`) until the driver clears them.
    events: u32,
    images: HashMap<u32, Image<P>>,
    blobs: HashMap<u32, Blob<P>>,
    /// The renderer's contexts.
    contexts: BTreeSet<u32>,
    /// What the guest set each scanout to show.
    scanouts: [Scanout; MAX_SCANOUTS],
    /// Shows each flushed frame of a scanout.
    present: Present<P>,
    /// Shows the guest's pointer.
    cursor: Box<dyn FnMut(Cursor)>,
    /// Whether the driver accepted `F_FLUSH_REFRESH`: its fenced flushes are paced.
    paced: bool,
    /// The features the driver accepted, 0 before it has and after a reset.
    features: u64,
    /// Whether the guest's kernel has let go of the device.
    left: bool,
}

/// The host's page size: the alignment of blob sizes and offsets in the host-visible region.
const PAGE: u64 = 16 << 10;

/// The host-visible region's size: the guest's mapped Vulkan memory at once.
pub const REGION: u64 = 8 << 30;

impl<R: Renderer, P: Pixels> Gpu<R, P> {
    /// A device of guest `guest` with `MAX_SCANOUTS` scanouts and no display plugged in,
    /// forwarding to `renderer`. `present` takes each flushed frame of a display and returns its
    /// number, by which the flush's answer waits for the display (`Wait::Shown`).
    pub fn new(
        renderer: R,
        guest: &str,
        present: impl FnMut(usize, Frame<'_, P>) -> u64 + 'static,
        cursor: impl FnMut(Cursor) + 'static,
    ) -> Gpu<R, P> {
        Gpu {
            renderer,
            guest: guest.to_owned(),
            displays: [None; MAX_SCANOUTS],
            events: 0,
            scanouts: [Scanout::None; MAX_SCANOUTS],
            images: HashMap::new(),
            blobs: HashMap::new(),
            contexts: BTreeSet::new(),
            present: Box::new(present),
            cursor: Box::new(cursor),
            paced: false,
            features: 0,
            left: false,
        }
    }

    /// The driver accepted `features`. Returns whether the guest restarts: its firmware takes the
    /// device that its kernel had.
    pub fn negotiated(&mut self, features: u64) -> bool {
        self.paced = features & 1 << F_FLUSH_REFRESH != 0;
        self.features = features;
        std::mem::take(&mut self.left) && !crate::virtio_gpu::kernel(features)
    }

    /// The driver reset the device: every context and resource is destroyed and no scanout shows
    /// one, as before the driver's first request, and no feature is negotiated. The host unmaps what
    /// it mapped in the host-visible region.
    pub fn reset(&mut self) {
        self.paced = false;
        self.left |= crate::virtio_gpu::kernel(std::mem::take(&mut self.features));
        for ctx_id in std::mem::take(&mut self.contexts) {
            let _ = self.renderer.destroy_context(ctx_id);
        }
        for (resource_id, _) in self.blobs.drain() {
            let _ = self.renderer.unref(resource_id);
        }
        self.images.clear();
        self.scanouts.fill(Scanout::None);
    }

    /// The machine is gone: the next driver is another machine's.
    pub fn unplugged(&mut self) {
        self.reset();
        self.left = false;
    }

    /// Plugs a display of mode `display` into scanout `index`, sets the mode of the one there,
    /// or with `None` unplugs it, and returns the configuration space that tells the guest
    /// (`VIRTIO_GPU_EVENT_DISPLAY`); `None` when `index` is no scanout.
    pub fn display(&mut self, index: usize, display: Option<Display>) -> Option<Vec<u8>> {
        *self.displays.get_mut(index)? = display;
        self.events |= EVENT_DISPLAY;
        Some(self.config())
    }

    /// The driver wrote `events` to `events_clear`: they are no longer reported.
    pub fn clear(&mut self, events: u32) {
        self.events &= !events;
    }

    /// The configuration space's bytes.
    pub fn config(&self) -> Vec<u8> {
        config {
            events_read: self.events,
            num_scanouts: MAX_SCANOUTS as u32,
            num_capsets: self.renderer.capsets(),
            blob_alignment: PAGE as u32,
            ..Default::default()
        }
        .as_bytes()
        .to_vec()
    }

    /// Handles one request from the control or cursor queue.
    pub fn process(&mut self, request: &[u8], memory: &dyn GuestMemory) -> Reply {
        let Some((hdr, body)) = split::<ctrl_hdr>(request) else {
            return now(reply(RESP_ERR_UNSPEC, &ctrl_hdr::default())
                .as_bytes()
                .to_vec());
        };
        let answer = self.command(&hdr, body, memory);
        let ok = |type_| reply(type_, &hdr).as_bytes().to_vec();
        let mut reply = match answer {
            Ok(reply) => reply,
            Err(type_) => {
                log!("gpu: command {:#06x} failed: {type_:#06x}", hdr.type_);
                return now(ok(type_));
            }
        };
        if let Some(fence) = fence(&hdr)
            && matches!(reply.wait, Wait::Now)
            && self.renderer.create_fence(fence).is_ok()
        {
            reply.wait = Wait::Fence(fence.ring, fence.fence_id);
        }
        reply
    }

    /// The command's reply, or the error response type.
    fn command(
        &mut self,
        hdr: &ctrl_hdr,
        body: &[u8],
        memory: &dyn GuestMemory,
    ) -> Result<Reply, u32> {
        let nodata = || Ok(now(reply(RESP_OK_NODATA, hdr).as_bytes().to_vec()));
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
                Ok(now(info.as_bytes().to_vec()))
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
                Ok(now(response.as_bytes().to_vec()))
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
                Ok(now(info.as_bytes().to_vec()))
            }
            CMD_GET_CAPSET => {
                let (c, _) = parse::<get_capset>(body)?;
                let capset = self
                    .renderer
                    .capset(c.capset_id, c.capset_version)
                    .map_err(unspec)?;
                let mut bytes = reply(RESP_OK_CAPSET, hdr).as_bytes().to_vec();
                bytes.extend_from_slice(&capset);
                Ok(now(bytes))
            }
            CMD_RESOURCE_CREATE_2D => {
                let (c, _) = parse::<resource_create_2d>(body)?;
                if c.resource_id == 0 || self.images.contains_key(&c.resource_id) {
                    log!("gpu: 2D resource {} is not new", c.resource_id);
                    return Err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                let size = image_size(c.width, c.height).ok_or(RESP_ERR_INVALID_PARAMETER)?;
                let pixels = P::zeroed(size).ok_or(RESP_ERR_OUT_OF_MEMORY)?;
                self.images.insert(
                    c.resource_id,
                    Image {
                        width: c.width,
                        height: c.height,
                        shown: shown(c.format),
                        pixels,
                        backing: Backing::default(),
                    },
                );
                nodata()
            }
            CMD_RESOURCE_UNREF => {
                let (c, _) = parse::<resource_id>(body)?;
                let mut reply = now(reply(RESP_OK_NODATA, hdr).as_bytes().to_vec());
                if self.images.remove(&c.resource_id).is_none() {
                    let blob = self.blobs.remove(&c.resource_id);
                    self.renderer
                        .unref(c.resource_id)
                        .map_err(|_| RESP_ERR_INVALID_RESOURCE_ID)?;
                    if let Some(offset) = blob.and_then(|blob| blob.offset) {
                        reply.wait = Wait::Unmap { offset };
                    }
                }
                for shown in &mut self.scanouts {
                    if shown.shows(c.resource_id) {
                        *shown = Scanout::None;
                    }
                }
                Ok(reply)
            }
            CMD_SET_SCANOUT => {
                let (c, _) = parse::<set_scanout>(body)?;
                *self
                    .scanouts
                    .get_mut(c.scanout_id as usize)
                    .ok_or(RESP_ERR_INVALID_SCANOUT_ID)? = match c.resource_id {
                    0 => Scanout::None,
                    id => match self.images.get(&id) {
                        Some(image) if image.shown => Scanout::Image(id),
                        Some(_) => return Err(RESP_ERR_INVALID_PARAMETER),
                        None => return Err(RESP_ERR_INVALID_RESOURCE_ID),
                    },
                };
                nodata()
            }
            CMD_SET_SCANOUT_BLOB => {
                let (c, _) = parse::<set_scanout_blob>(body)?;
                let scanout = if c.resource_id == 0 {
                    Scanout::None
                } else {
                    let blob = self
                        .blobs
                        .get_mut(&c.resource_id)
                        .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                    let memory = blob
                        .memory(&mut self.renderer, c.resource_id)
                        .map_err(unspec)?;
                    let end = c.offsets[0] as u64 + c.strides[0] as u64 * c.height as u64;
                    if end > blob.size || c.strides[0] < c.width * 4 || !shown(c.format) {
                        return Err(RESP_ERR_INVALID_PARAMETER);
                    }
                    if blob.pixels.is_none() {
                        let len = blob.size.next_multiple_of(PAGE) as usize;
                        blob.pixels = Some(P::host(memory, len).ok_or(RESP_ERR_UNSPEC)?);
                    }
                    Scanout::Blob {
                        resource_id: c.resource_id,
                        width: c.width,
                        height: c.height,
                        stride: c.strides[0],
                        offset: c.offsets[0],
                    }
                };
                *self
                    .scanouts
                    .get_mut(c.scanout_id as usize)
                    .ok_or(RESP_ERR_INVALID_SCANOUT_ID)? = scanout;
                nodata()
            }
            CMD_RESOURCE_FLUSH => {
                let (c, _) = parse::<resource_flush>(body)?;
                let mut reply = now(reply(RESP_OK_NODATA, hdr).as_bytes().to_vec());
                let paced = self.paced && hdr.flags & FLAG_FENCE != 0;
                for index in 0..self.scanouts.len() {
                    if self.scanouts[index].shows(c.resource_id)
                        && let Some(frame) = self.flushed(index)
                    {
                        reply.wait = Wait::Shown {
                            display: index,
                            frame,
                            paced,
                        };
                    }
                }
                Ok(reply)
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
                        size: c.size,
                        memory: None,
                        offset: None,
                        pixels: None,
                    },
                );
                nodata()
            }
            CMD_RESOURCE_MAP_BLOB => {
                let (c, _) = parse::<resource_map_blob>(body)?;
                let blob = self
                    .blobs
                    .get_mut(&c.resource_id)
                    .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                if blob.offset.is_some() {
                    return Err(RESP_ERR_INVALID_PARAMETER);
                }
                let memory = blob
                    .memory(&mut self.renderer, c.resource_id)
                    .map_err(unspec)?;
                let map_info = self.renderer.map_info(c.resource_id).map_err(unspec)?;
                let size = blob.size.next_multiple_of(PAGE);
                // Virtualization raises an exception, which ends the app, for a mapping that is not
                // within the region.
                if !(PAGE..=REGION).contains(&size) || c.offset > REGION - size {
                    return Err(RESP_ERR_INVALID_PARAMETER);
                }
                if memory.address() % PAGE != 0 || c.offset % PAGE != 0 {
                    log!(
                        "gpu: blob {} at {:#x} or offset {:#x} is not 16 KiB aligned",
                        c.resource_id,
                        memory.address(),
                        c.offset
                    );
                    return Err(RESP_ERR_INVALID_PARAMETER);
                }
                blob.offset = Some(c.offset);
                let info = resp_map_info {
                    hdr: reply(RESP_OK_MAP_INFO, hdr),
                    map_info: map_info & MAP_CACHE_MASK,
                    padding: 0,
                };
                Ok(Reply {
                    bytes: info.as_bytes().to_vec(),
                    wait: Wait::Map {
                        memory,
                        offset: c.offset,
                        size,
                        error: reply(RESP_ERR_UNSPEC, hdr).as_bytes().to_vec(),
                    },
                })
            }
            CMD_RESOURCE_UNMAP_BLOB => {
                let (c, _) = parse::<resource_id>(body)?;
                let blob = self
                    .blobs
                    .get_mut(&c.resource_id)
                    .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                let offset = blob.offset.take().ok_or(RESP_ERR_INVALID_PARAMETER)?;
                Ok(Reply {
                    bytes: reply(RESP_OK_NODATA, hdr).as_bytes().to_vec(),
                    wait: Wait::Unmap { offset },
                })
            }
            CMD_UPDATE_CURSOR | CMD_MOVE_CURSOR => {
                let (c, _) = parse::<update_cursor>(body)?;
                let scanout = c.pos.scanout_id as usize;
                if scanout >= self.scanouts.len() {
                    return Err(RESP_ERR_INVALID_SCANOUT_ID);
                }
                if hdr.type_ == CMD_UPDATE_CURSOR {
                    let cursor = if c.resource_id == 0 {
                        Cursor::Hidden { scanout }
                    } else {
                        Cursor::Image {
                            scanout,
                            hot: (c.hot_x, c.hot_y),
                            pixels: self.cursor_pixels(c.resource_id)?,
                        }
                    };
                    (self.cursor)(cursor);
                }
                nodata()
            }
            _ => Err(RESP_ERR_UNSPEC),
        }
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

    /// Hands a flush of scanout `index` to its display, and returns the frame's number; `None`
    /// when no display is plugged in there.
    fn flushed(&mut self, index: usize) -> Option<u64> {
        let Gpu {
            displays,
            scanouts,
            images,
            blobs,
            present,
            ..
        } = self;
        displays[index]?;
        frame(scanouts[index], images, blobs).map(|frame| present(index, frame))
    }

    /// Display `index`'s name: `<guest> <index>`, the guest's name shortened to fit the EDID's
    /// 13 bytes.
    fn name(&self, index: u32) -> String {
        let index = format!(" {index}");
        let guest: String = self.guest.chars().take(13 - index.len()).collect();
        format!("{guest}{index}")
    }
}

/// The frame `scanout` shows.
fn frame<'a, P: Pixels>(
    scanout: Scanout,
    images: &'a HashMap<u32, Image<P>>,
    blobs: &'a HashMap<u32, Blob<P>>,
) -> Option<Frame<'a, P>> {
    match scanout {
        Scanout::None => None,
        Scanout::Image(id) => images.get(&id).map(|image| Frame {
            width: image.width,
            height: image.height,
            stride: image.width * 4,
            offset: 0,
            pixels: &image.pixels,
        }),
        Scanout::Blob {
            resource_id,
            width,
            height,
            stride,
            offset,
        } => Some(Frame {
            width,
            height,
            stride,
            offset,
            pixels: blobs.get(&resource_id)?.pixels.as_ref()?,
        }),
    }
}

/// The scanout of a cursor move in `request`, and its answer: moves need none of the device's
/// state, so they are answered without waiting behind the renderer's work.
pub fn cursor_move(request: &[u8]) -> Option<(usize, Vec<u8>)> {
    let (hdr, body) = split::<ctrl_hdr>(request)?;
    if hdr.type_ != CMD_MOVE_CURSOR {
        return None;
    }
    let (c, _) = split::<update_cursor>(body)?;
    let scanout = c.pos.scanout_id as usize;
    Some((scanout, reply(RESP_OK_NODATA, &hdr).as_bytes().to_vec()))
}

fn now(bytes: Vec<u8>) -> Reply {
    Reply {
        bytes,
        wait: Wait::Now,
    }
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
    use super::*;
    use zerocopy::FromBytes;

    /// Guest RAM of `size` bytes at address 0, byte `i` holding `i as u8`.
    struct Ram(Vec<u8>);

    impl GuestMemory for Ram {
        fn host(&self, _address: u64, _len: usize) -> Option<*mut u8> {
            None
        }
        fn read(&self, address: u64, into: &mut [u8]) -> bool {
            let start = address as usize;
            let Some(from) = self.0.get(start..start + into.len()) else {
                return false;
            };
            into.copy_from_slice(from);
            true
        }
    }

    /// A renderer that records the calls it takes and refuses fences when told to. Each mapping
    /// it makes holds a clone of `mapping`.
    #[derive(Default)]
    struct Recorded {
        calls: Vec<String>,
        mapping: Arc<()>,
        no_fences: bool,
    }

    impl Recorded {
        fn call(&mut self, call: String) -> Result<(), Refused> {
            self.calls.push(call);
            Ok(())
        }
    }

    impl Renderer for Recorded {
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
        fn create_fence(&mut self, fence: Fence) -> Result<(), Refused> {
            if self.no_fences {
                return Err(Refused);
            }
            self.call(format!("fence {}", fence.fence_id))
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
            Err(Refused)
        }
        fn detach_backing(&mut self, _: u32) -> Result<(), Refused> {
            Err(Refused)
        }
        fn attach(&mut self, _: u32, _: u32) -> Result<(), Refused> {
            Err(Refused)
        }
        fn detach(&mut self, _: u32, _: u32) -> Result<(), Refused> {
            Err(Refused)
        }
        fn map(&mut self, resource_id: u32, size: u64) -> Result<Mapped, Refused> {
            self.call(format!("map {resource_id} of {size}"))?;
            let mapping = Arc::clone(&self.mapping);
            Ok(Mapped::new(resource_id as u64 * PAGE, mapping))
        }
        fn map_info(&mut self, _: u32) -> Result<u32, Refused> {
            Ok(0)
        }
    }

    /// The frames a device presented: each one's scanout, size and pixels.
    type Shown = std::rc::Rc<std::cell::RefCell<Vec<(usize, u32, u32, Vec<u8>)>>>;

    /// A display of 2 by 2 pixels.
    const SMALL: Display = Display {
        pixels: (2, 2),
        millimetres: (1, 1),
        refresh: 60,
    };

    /// A device of guest `dev` on `renderer` with display 0 plugged in, and the frames it
    /// presents.
    fn device(renderer: Recorded) -> (Gpu<Recorded>, Shown) {
        let (mut gpu, shown) = unplugged(renderer);
        gpu.display(0, Some(SMALL)).unwrap();
        gpu.clear(EVENT_DISPLAY);
        (gpu, shown)
    }

    /// A device of guest `dev` on `renderer` with no display plugged in, and the frames it
    /// presents.
    fn unplugged(renderer: Recorded) -> (Gpu<Recorded>, Shown) {
        let shown = Shown::default();
        let present = {
            let shown = shown.clone();
            move |index, frame: Frame<'_, Vec<u8>>| {
                let mut shown = shown.borrow_mut();
                shown.push((index, frame.width, frame.height, frame.pixels.clone()));
                shown.len() as u64
            }
        };
        (Gpu::new(renderer, "dev", present, |_| {}), shown)
    }

    /// A request: its header, then the bytes of `body`.
    fn request(type_: u32, flags: u32, ctx_id: u32, body: &[&[u8]]) -> Vec<u8> {
        let hdr = ctrl_hdr {
            type_,
            flags,
            fence_id: 5,
            ctx_id,
            ring_idx: 1,
            ..Default::default()
        };
        let mut bytes = hdr.as_bytes().to_vec();
        for part in body {
            bytes.extend_from_slice(part);
        }
        bytes
    }

    /// The response type of a reply.
    fn answered(reply: &Reply) -> u32 {
        split::<ctrl_hdr>(&reply.bytes).unwrap().0.type_
    }

    /// What the driver reads of the displays: `events_read`, then each scanout's enabled flag and
    /// size from `GET_DISPLAY_INFO`, and its EDID's size, name and size in pixels from `GET_EDID`.
    fn read(gpu: &mut Gpu<Recorded>, config: &[u8]) -> (u32, Vec<Read>) {
        let ram = Ram(Vec::new());
        let events = super::config::read_from_bytes(config).unwrap().events_read;
        let info = gpu.process(&request(CMD_GET_DISPLAY_INFO, 0, 0, &[]), &ram);
        let info = resp_display_info::read_from_bytes(&info.bytes).unwrap();
        let displays = (0..MAX_SCANOUTS as u32)
            .map(|scanout| {
                let get = get_edid {
                    scanout,
                    padding: 0,
                };
                let edid = gpu.process(&request(CMD_GET_EDID, 0, 0, &[get.as_bytes()]), &ram);
                let edid = resp_edid::read_from_bytes(&edid.bytes).unwrap();
                let e = &edid.edid;
                // DisplayID's detailed timing: the width and height, each less one.
                let size = |at: usize| u32::from(u16::from_le_bytes([e[at], e[at + 1]])) + 1;
                let mode = info.pmodes[scanout as usize];
                Read {
                    enabled: mode.enabled == 1,
                    info: (mode.r.width, mode.r.height),
                    edid: (edid.size > 0).then(|| {
                        let text = |at: usize| {
                            let text = String::from_utf8_lossy(&e[at + 5..at + 18]).into_owned();
                            text.split('\n').next().unwrap().to_owned()
                        };
                        (text(72), text(90), (size(140), size(148)))
                    }),
                }
            })
            .collect();
        (events, displays)
    }

    /// A scanout as the driver reads it: enabled or not, its size in the display info, and its
    /// EDID's name, serial number and size.
    #[derive(Clone, Debug, PartialEq)]
    struct Read {
        enabled: bool,
        info: (u32, u32),
        edid: Option<(String, String, (u32, u32))>,
    }

    const OFF: Read = Read {
        enabled: false,
        info: (0, 0),
        edid: None,
    };

    /// Scanout `index` showing a display of `pixels`, the others off.
    fn on(index: usize, pixels: (u32, u32)) -> Vec<Read> {
        (0..MAX_SCANOUTS)
            .map(|scanout| {
                if scanout != index {
                    return OFF;
                }
                Read {
                    enabled: true,
                    info: pixels,
                    edid: Some((format!("dev {index}"), index.to_string(), pixels)),
                }
            })
            .collect()
    }

    #[test]
    fn a_driver_sees_a_display_plugged_in_its_mode_changed_and_unplugged() {
        let (mut gpu, _) = unplugged(Recorded::default());
        let config = gpu.config();
        assert_eq!(
            super::config::read_from_bytes(&config)
                .unwrap()
                .num_scanouts,
            16
        );
        let off: Vec<Read> = (0..MAX_SCANOUTS).map(|_| OFF).collect();
        assert_eq!(read(&mut gpu, &config), (0, off.clone()));
        let large = Display {
            pixels: (3600, 2338),
            millimetres: (360, 234),
            refresh: 120,
        };
        let plugged = gpu.display(3, Some(large)).unwrap();
        assert_eq!(
            read(&mut gpu, &plugged),
            (EVENT_DISPLAY, on(3, (3600, 2338)))
        );
        // The driver writes the event to `events_clear` once it has read the displays.
        gpu.clear(EVENT_DISPLAY);
        let cleared = gpu.config();
        assert_eq!(read(&mut gpu, &cleared).0, 0);
        let changed = gpu.display(3, Some(SMALL)).unwrap();
        assert_eq!(read(&mut gpu, &changed), (EVENT_DISPLAY, on(3, (2, 2))));
        gpu.clear(EVENT_DISPLAY);
        let unplugged = gpu.display(3, None).unwrap();
        assert_eq!(read(&mut gpu, &unplugged), (EVENT_DISPLAY, off));
        assert_eq!(gpu.display(MAX_SCANOUTS, Some(SMALL)), None);
        let get = get_edid {
            scanout: MAX_SCANOUTS as u32,
            padding: 0,
        };
        let ram = Ram(Vec::new());
        let edid = gpu.process(&request(CMD_GET_EDID, 0, 0, &[get.as_bytes()]), &ram);
        assert_eq!(answered(&edid), RESP_ERR_INVALID_SCANOUT_ID);
    }

    #[test]
    fn a_long_guest_name_is_shortened_to_keep_the_displays_index() {
        let (mut gpu, _) = unplugged(Recorded::default());
        gpu.guest = "a-long-guest-name".into();
        assert_eq!(gpu.name(12), "a-long-gue 12");
    }

    #[test]
    fn a_flush_to_a_display_that_is_off_is_answered_and_shows_nothing() {
        let ram = Ram(Vec::new());
        let (mut gpu, shown) = device(Recorded::default());
        let r = rect {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
        let create = resource_create_2d {
            resource_id: 1,
            format: FORMAT_B8G8R8X8_UNORM,
            width: 2,
            height: 2,
        };
        let scanout = set_scanout {
            r,
            scanout_id: 0,
            resource_id: 1,
        };
        let flush_body = resource_flush {
            r,
            resource_id: 1,
            padding: 0,
        };
        for request in [
            request(CMD_RESOURCE_CREATE_2D, 0, 0, &[create.as_bytes()]),
            request(CMD_SET_SCANOUT, 0, 0, &[scanout.as_bytes()]),
        ] {
            assert_eq!(answered(&gpu.process(&request, &ram)), RESP_OK_NODATA);
        }
        let flush = request(CMD_RESOURCE_FLUSH, FLAG_FENCE, 0, &[flush_body.as_bytes()]);
        gpu.display(0, None).unwrap();
        let reply = gpu.process(&flush, &ram);
        assert_eq!(answered(&reply), RESP_OK_NODATA);
        assert!(matches!(reply.wait, Wait::Now));
        assert!(shown.borrow().is_empty());
        // Plugged in again, the scanout the guest set shows.
        gpu.display(0, Some(SMALL)).unwrap();
        assert!(matches!(
            gpu.process(&flush, &ram).wait,
            Wait::Shown {
                display: 0,
                frame: 1,
                paced: false
            }
        ));
        // A driver that accepted `F_FLUSH_REFRESH` has its fenced flushes paced, and only those,
        // until it resets the device.
        gpu.negotiated(1 << F_FLUSH_REFRESH);
        assert!(matches!(
            gpu.process(&flush, &ram).wait,
            Wait::Shown { paced: true, .. }
        ));
        let unfenced = request(CMD_RESOURCE_FLUSH, 0, 0, &[flush_body.as_bytes()]);
        assert!(matches!(
            gpu.process(&unfenced, &ram).wait,
            Wait::Shown { paced: false, .. }
        ));
        gpu.reset();
        gpu.negotiated(1 << F_EDID);
        assert!(!gpu.paced);
    }

    #[test]
    fn the_guest_restarts_when_its_firmware_follows_its_kernel() {
        const FIRMWARE: u64 = 0x1_0000_0000;
        const KERNEL: u64 = 0x5_3000_001b;
        let (mut gpu, _) = device(Recorded::default());
        let mut boots = |drivers: &[u64]| {
            drivers.iter().fold(false, |_, &driver| {
                gpu.reset();
                gpu.negotiated(driver)
            })
        };
        assert!(!boots(&[FIRMWARE, KERNEL]), "a boot");
        assert!(!boots(&[KERNEL]), "a kernel after a kernel: kexec");
        assert!(boots(&[FIRMWARE]), "a restart");
        assert!(!boots(&[KERNEL]));
        gpu.unplugged();
        assert!(!gpu.negotiated(FIRMWARE), "another machine");
    }

    #[test]
    fn a_2d_resource_is_shown_from_its_backing_until_it_is_unreferenced() {
        let ram = Ram((0..64).collect());
        let (mut gpu, shown) = device(Recorded::default());
        let r = rect {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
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
            r,
            offset: 0,
            resource_id: 1,
            padding: 0,
        };
        let scanout = set_scanout {
            r,
            scanout_id: 0,
            resource_id: 1,
        };
        let flush = resource_flush {
            r,
            resource_id: 1,
            padding: 0,
        };
        let id = resource_id {
            resource_id: 1,
            padding: 0,
        };
        let setup = [
            request(CMD_RESOURCE_CREATE_2D, 0, 0, &[create.as_bytes()]),
            request(
                CMD_RESOURCE_ATTACH_BACKING,
                0,
                0,
                &[backing.as_bytes(), entry.as_bytes()],
            ),
            request(CMD_TRANSFER_TO_HOST_2D, 0, 0, &[transfer.as_bytes()]),
            request(CMD_SET_SCANOUT, 0, 0, &[scanout.as_bytes()]),
        ];
        for request in setup {
            assert_eq!(answered(&gpu.process(&request, &ram)), RESP_OK_NODATA);
        }
        let flush = request(CMD_RESOURCE_FLUSH, FLAG_FENCE, 0, &[flush.as_bytes()]);
        let reply = gpu.process(&flush, &ram);
        // The flush waits for its frame, not for a fence: the device's own work names no ring.
        assert!(matches!(
            reply.wait,
            Wait::Shown {
                display: 0,
                frame: 1,
                paced: false
            }
        ));
        assert_eq!(*shown.borrow(), [(0, 2, 2, (8..24).collect())]);
        let unref = request(CMD_RESOURCE_UNREF, 0, 0, &[id.as_bytes()]);
        assert_eq!(answered(&gpu.process(&unref, &ram)), RESP_OK_NODATA);
        assert!(matches!(gpu.process(&flush, &ram).wait, Wait::Now));
        assert_eq!(shown.borrow().len(), 1);
        // The renderer never saw the 2D resource.
        assert!(gpu.renderer.calls.is_empty());
    }

    #[test]
    fn a_scanout_shows_only_pixels_in_the_presenters_byte_order() {
        let formats = [
            (FORMAT_B8G8R8A8_UNORM, RESP_OK_NODATA),
            (FORMAT_B8G8R8X8_UNORM, RESP_OK_NODATA),
            (FORMAT_A8R8G8B8_UNORM, RESP_ERR_INVALID_PARAMETER),
            (FORMAT_X8R8G8B8_UNORM, RESP_ERR_INVALID_PARAMETER),
            (FORMAT_R8G8B8A8_UNORM, RESP_ERR_INVALID_PARAMETER),
            (FORMAT_X8B8G8R8_UNORM, RESP_ERR_INVALID_PARAMETER),
            (FORMAT_A8B8G8R8_UNORM, RESP_ERR_INVALID_PARAMETER),
            (FORMAT_R8G8B8X8_UNORM, RESP_ERR_INVALID_PARAMETER),
        ];
        let r = rect {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
        for (format, answer) in formats {
            let (mut gpu, _) = device(Recorded::default());
            let create = resource_create_2d {
                resource_id: 1,
                format,
                width: 2,
                height: 2,
            };
            let scanout = set_scanout {
                r,
                scanout_id: 0,
                resource_id: 1,
            };
            let ram = Ram(Vec::new());
            let create = request(CMD_RESOURCE_CREATE_2D, 0, 0, &[create.as_bytes()]);
            assert_eq!(answered(&gpu.process(&create, &ram)), RESP_OK_NODATA);
            let scanout = request(CMD_SET_SCANOUT, 0, 0, &[scanout.as_bytes()]);
            assert_eq!(
                answered(&gpu.process(&scanout, &ram)),
                answer,
                "format {format}"
            );
        }
    }

    #[test]
    fn a_submission_fenced_on_a_ring_waits_for_the_renderer() {
        let ram = Ram(Vec::new());
        let submit = cmd_submit {
            size: 2,
            num_in_fences: 1,
        };
        let ring = FLAG_FENCE | FLAG_INFO_RING_IDX;
        let request = request(
            CMD_SUBMIT_3D,
            ring,
            3,
            &[submit.as_bytes(), &[7, 9], &4u64.to_le_bytes()],
        );
        let (mut gpu, _) = device(Recorded::default());
        let reply = gpu.process(&request, &ram);
        let on = Ring {
            ctx_id: 3,
            ring_idx: 1,
        };
        assert!(matches!(reply.wait, Wait::Fence(ring, 5) if ring == on));
        assert_eq!(gpu.renderer.calls, ["submit 3 [7, 9] after [4]", "fence 5"]);
        // A renderer that takes no fence has done the work when it returns.
        let (mut gpu, _) = device(Recorded {
            no_fences: true,
            ..Default::default()
        });
        assert!(matches!(gpu.process(&request, &ram).wait, Wait::Now));
    }

    #[test]
    fn a_blobs_memory_is_mapped_once_and_until_nothing_uses_it() {
        let (mut gpu, _) = device(Recorded::default());
        let ram = Ram(vec![]);
        let mapping = Arc::downgrade(&gpu.renderer.mapping);
        let mappings = || mapping.strong_count() - 1;
        let create = resource_create_blob {
            resource_id: 3,
            // VIRTIO_GPU_BLOB_MEM_HOST3D.
            blob_mem: 2,
            blob_flags: 0,
            nr_entries: 0,
            blob_id: 7,
            size: 16,
        };
        let map = resource_map_blob {
            resource_id: 3,
            padding: 0,
            offset: 2 * PAGE,
        };
        let blob = resource_id {
            resource_id: 3,
            padding: 0,
        };
        let mut ask = |type_, body: &[u8]| gpu.process(&request(type_, 0, 1, &[body]), &ram);
        let created = ask(CMD_RESOURCE_CREATE_BLOB, create.as_bytes());
        assert_eq!(answered(&created), RESP_OK_NODATA);

        for offset in [REGION, REGION - PAGE + 1, u64::MAX] {
            let beyond = resource_map_blob { offset, ..map };
            let refused = ask(CMD_RESOURCE_MAP_BLOB, beyond.as_bytes());
            assert_eq!(answered(&refused), RESP_ERR_INVALID_PARAMETER);
        }
        let first = ask(CMD_RESOURCE_MAP_BLOB, map.as_bytes());
        assert_eq!(answered(&first), RESP_OK_MAP_INFO);
        let again = ask(CMD_RESOURCE_MAP_BLOB, map.as_bytes());
        assert_eq!(answered(&again), RESP_ERR_INVALID_PARAMETER);
        let unmapped = ask(CMD_RESOURCE_UNMAP_BLOB, blob.as_bytes());
        assert!(matches!(unmapped.wait, Wait::Unmap { offset } if offset == 2 * PAGE));
        let mapped = ask(CMD_RESOURCE_MAP_BLOB, map.as_bytes());
        // A blob that goes while the guest maps it is unmapped.
        let gone = ask(CMD_RESOURCE_UNREF, blob.as_bytes());
        assert!(matches!(gone.wait, Wait::Unmap { offset } if offset == 2 * PAGE));
        assert_eq!(
            gpu.renderer.calls,
            ["blob 3 of 16", "map 3 of 16", "unref 3"]
        );

        let Wait::Map {
            memory,
            offset,
            size,
            ..
        } = mapped.wait
        else {
            panic!("a mapping is made before its answer");
        };
        assert_eq!((memory.address(), offset, size), (3 * PAGE, 2 * PAGE, PAGE));
        drop(first);
        assert_eq!(mappings(), 1, "the host still maps it");
        drop(memory);
        assert_eq!(mappings(), 0);
    }

    #[test]
    fn a_reset_destroys_every_context_and_resource() {
        let ram = Ram(vec![]);
        let (mut gpu, _) = device(Recorded::default());
        let context = ctx_create {
            nlen: 1,
            context_init: 0,
            debug_name: {
                let mut name = [0; 64];
                name[0] = b'a';
                name
            },
        };
        let blob = resource_create_blob {
            resource_id: 3,
            blob_mem: 2,
            blob_flags: 1,
            nr_entries: 0,
            blob_id: 7,
            size: 16,
        };
        let map = resource_map_blob {
            resource_id: 3,
            padding: 0,
            offset: 2 * PAGE,
        };
        let image = resource_create_2d {
            resource_id: 2,
            format: FORMAT_B8G8R8X8_UNORM,
            width: 2,
            height: 2,
        };
        let setup = [
            request(CMD_CTX_CREATE, 0, 1, &[context.as_bytes()]),
            request(CMD_CTX_CREATE, 0, 4, &[context.as_bytes()]),
            request(CMD_CTX_DESTROY, 0, 4, &[]),
            request(CMD_RESOURCE_CREATE_BLOB, 0, 1, &[blob.as_bytes()]),
            request(CMD_RESOURCE_MAP_BLOB, 0, 1, &[map.as_bytes()]),
            request(CMD_RESOURCE_CREATE_2D, 0, 0, &[image.as_bytes()]),
        ];
        for request in &setup {
            assert!(answered(&gpu.process(request, &ram)) < RESP_ERR_UNSPEC);
        }
        gpu.renderer.calls.clear();

        gpu.reset();
        assert_eq!(gpu.renderer.calls, ["destroy 1", "unref 3"]);
        // The next driver's first resources have the ids the last one's had.
        gpu.renderer.calls.clear();
        for request in &setup {
            assert!(answered(&gpu.process(request, &ram)) < RESP_ERR_UNSPEC);
        }
    }

    #[test]
    fn fences_are_counted_anew_after_a_reset() {
        let ring = Ring {
            ctx_id: 1,
            ring_idx: 1,
        };
        let mut fences = Fences::default();
        assert_eq!(fences.push(ring, 9, 'a'), None);
        assert_eq!(fences.complete(Fence { ring, fence_id: 9 }), ['a']);
        assert_eq!(fences.push(ring, 10, 'b'), None);
        assert_eq!(fences.reset(), ['b']);
        // Fence 2 of the next driver waits, though the last driver's fence 9 signalled.
        assert_eq!(fences.push(ring, 2, 'c'), None);
        assert_eq!(fences.complete(Fence { ring, fence_id: 2 }), ['c']);
    }

    #[test]
    fn a_command_the_device_does_not_have_is_refused() {
        let (mut gpu, _) = device(Recorded::default());
        let reply = gpu.process(
            &request(CMD_RESOURCE_CREATE_3D, 0, 1, &[&[0; 64]]),
            &Ram(vec![]),
        );
        assert_eq!(answered(&reply), RESP_ERR_UNSPEC);
        assert!(matches!(reply.wait, Wait::Now));
    }

    #[test]
    fn backing_reads_across_pages() {
        let ram = Ram((0..=255).cycle().take(64).collect());
        let entry = |addr, length| mem_entry {
            addr,
            length,
            padding: 0,
        };
        // The resource's 12 bytes: RAM 40..44, 8..12, 20..24.
        let backing = Backing::new(vec![entry(40, 4), entry(8, 4), entry(20, 4)]);
        let mut into = [0; 6];
        assert!(backing.read(3, &mut into, &ram));
        assert_eq!(into, [43, 8, 9, 10, 11, 20]);
        assert!(!backing.read(10, &mut into, &ram));
    }

    #[test]
    fn a_2d_resource_is_no_larger_than_a_mode() {
        assert_eq!(image_size(64, 64), Some(64 * 64 * 4));
        assert_eq!(image_size(SIDE_MAX, SIDE_MAX), Some(1 << 28));
        assert_eq!(image_size(0, 64), None);
        assert_eq!(image_size(SIDE_MAX + 1, 1), None);
        assert_eq!(image_size(u32::MAX, u32::MAX), None);
    }

    #[test]
    fn a_command_fenced_on_a_ring_has_a_fence_there() {
        let hdr = |flags, ctx_id, ring_idx| ctrl_hdr {
            flags,
            fence_id: 7,
            ctx_id,
            ring_idx,
            ..Default::default()
        };
        assert!(fence(&hdr(0, 1, 0)).is_none());
        assert!(fence(&hdr(FLAG_INFO_RING_IDX, 1, 0)).is_none());
        // The device's own commands are fenced without a ring.
        assert!(fence(&hdr(FLAG_FENCE, 0, 0)).is_none());
        let ring = fence(&hdr(FLAG_FENCE | FLAG_INFO_RING_IDX, 3, 2)).unwrap();
        let context = Ring {
            ctx_id: 3,
            ring_idx: 2,
        };
        assert_eq!((ring.ring, ring.fence_id), (context, 7));
    }

    #[test]
    fn a_fence_completes_its_ring_up_to_its_id() {
        let ring = Ring {
            ctx_id: 1,
            ring_idx: 1,
        };
        let other = Ring {
            ctx_id: 2,
            ring_idx: 0,
        };
        let mut fences = Fences::default();
        assert_eq!(fences.push(ring, 1, "a"), None);
        assert_eq!(fences.push(ring, 3, "b"), None);
        assert_eq!(fences.push(other, 2, "c"), None);
        assert_eq!(fences.complete(Fence { ring, fence_id: 2 }), vec!["a"]);
        assert_eq!(fences.complete(Fence { ring, fence_id: 3 }), vec!["b"]);
        let fence = Fence {
            ring: other,
            fence_id: 9,
        };
        assert_eq!(fences.complete(fence), vec!["c"]);
        // A fence that signals before its request is held answers the request at once.
        assert_eq!(fences.push(ring, 3, "d"), Some("d"));
    }
}
