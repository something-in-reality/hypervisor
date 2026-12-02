//! A virtio-gpu device: Venus contexts and blob resources through rutabaga_gfx and virglrenderer,
//! and 2D resources (the guest's dumb buffers) in host memory for the scanout.

use std::collections::HashMap;
use std::io::IoSliceMut;
use std::ops::DerefMut;

pub use hypervisor_core::config::Renderer;

use rutabaga_gfx::{
    RUTABAGA_BLOB_MEM_GUEST, RUTABAGA_BLOB_MEM_HOST3D_GUEST, RUTABAGA_CAPSET_VENUS,
    RUTABAGA_CAPSET_VIRGL, RUTABAGA_CAPSET_VIRGL2, RUTABAGA_MAP_CACHE_MASK, ResourceCreate3D,
    ResourceCreateBlob, Rutabaga, RutabagaBuilder, RutabagaComponentType, RutabagaFence,
    RutabagaFenceHandler, RutabagaIovec, Transfer3D, VirglRendererFlags,
};
use zerocopy::IntoBytes;

use crate::Error;
use crate::virtio_gpu::*;

/// Guest RAM as the host sees it.
pub trait GuestMemory {
    /// The host address of the `len` bytes of guest RAM at guest physical `address`, which stay
    /// mapped while the machine runs; `None` when the range is not guest RAM.
    fn host(&self, address: u64, len: usize) -> Option<*mut u8>;
    /// Copies guest RAM at `address` into `into`; `false` when the range is not guest RAM.
    fn read(&self, address: u64, into: &mut [u8]) -> bool;
}

/// A fence timeline: the device's global one, or a context's ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ring {
    Global,
    Context { ctx_id: u32, ring_idx: u8 },
}

impl Ring {
    /// The timeline of a fence: its context's ring where it names one.
    fn of(fence: &RutabagaFence) -> Ring {
        if fence.flags & FLAG_INFO_RING_IDX != 0 {
            Ring::Context {
                ctx_id: fence.ctx_id,
                ring_idx: fence.ring_idx,
            }
        } else {
            Ring::Global
        }
    }
}

/// The longest side of a 2D resource: Linux's virtio-gpu offers no mode beyond it.
pub const SIDE_MAX: u32 = 8192;

/// The bytes of a 2D resource's pixels; `None` for a size no scanout or cursor has.
fn image_size(width: u32, height: u32) -> Option<usize> {
    let sides = 1..=SIDE_MAX;
    (sides.contains(&width) && sides.contains(&height))
        .then(|| width as usize * height as usize * 4)
}

/// The fence a command asks for with `FLAG_FENCE`, on its context's ring or the global one: the
/// command is answered when the renderer signals it, once the GPU has done the command's work.
fn fence(hdr: &ctrl_hdr) -> Option<RutabagaFence> {
    (hdr.flags & FLAG_FENCE != 0).then_some(RutabagaFence {
        flags: hdr.flags,
        fence_id: hdr.fence_id,
        ctx_id: hdr.ctx_id,
        ring_idx: hdr.ring_idx,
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
    /// Mapping `size` bytes of host memory at `address` at `offset` in the host-visible region;
    /// on failure the answer is `error`.
    Map {
        address: usize,
        offset: u64,
        size: u64,
        error: Vec<u8>,
    },
    /// Unmapping `size` bytes at `offset` in the host-visible region.
    Unmap { offset: u64, size: u64 },
    /// Display `display` taking frame `frame` for the screen: a flush is answered then, which
    /// paces the guest to the display.
    Shown { display: usize, frame: u64 },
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
    /// The `len` bytes of host memory at `address`, which the renderer keeps while the blob
    /// resource they back lives; `None` when they cannot be shown from there.
    fn host(address: u64, len: usize) -> Option<Self>;
    /// The renderer's texture of the 3D resource `resource_id` as a scanout of `width` by
    /// `height` pixels; `None` when it has none to show.
    fn texture(resource_id: u32, width: u32, height: u32) -> Option<Self>;
}

impl Pixels for Vec<u8> {
    fn zeroed(len: usize) -> Option<Self> {
        Some(vec![0; len])
    }

    fn host(_address: u64, _len: usize) -> Option<Self> {
        None
    }

    fn texture(_resource_id: u32, _width: u32, _height: u32) -> Option<Self> {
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

/// A blob resource: its size, its offset in the host-visible region while mapped, and its host
/// memory once a scanout shows it.
struct Blob<P> {
    size: u64,
    offset: Option<u64>,
    pixels: Option<P>,
}

/// What a scanout shows: nothing, a 2D resource, a 3D resource's texture, or a blob resource's
/// pixels in the layout `SET_SCANOUT_BLOB` gives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scanout {
    None,
    Image(u32),
    Texture {
        resource_id: u32,
        width: u32,
        height: u32,
    },
    Blob {
        resource_id: u32,
        width: u32,
        height: u32,
        format: u32,
        stride: u32,
        offset: u32,
    },
}

impl Scanout {
    fn shows(&self, id: u32) -> bool {
        match *self {
            Scanout::None => false,
            Scanout::Image(resource_id)
            | Scanout::Texture { resource_id, .. }
            | Scanout::Blob { resource_id, .. } => resource_id == id,
        }
    }
}

/// A 2D resource: 4 bytes per pixel, and the guest pages backing it.
struct Image<P> {
    width: u32,
    height: u32,
    format: u32,
    pixels: P,
    backing: Backing,
}

/// The scanout's size in pixels, its panel's in millimetres, and the panel's refresh rate in
/// hertz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Display {
    pub pixels: (u32, u32),
    pub millimetres: (u32, u32),
    pub refresh: u32,
}

/// A frame of the scanout: 4 bytes per pixel in the virtio-gpu `format` the guest chose, from
/// byte `offset` of `pixels`, rows `stride` bytes apart.
pub struct Frame<'a, P> {
    pub width: u32,
    pub height: u32,
    pub format: u32,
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

pub struct Gpu<P: Pixels = Vec<u8>> {
    rutabaga: Rutabaga,
    /// The scanouts' sizes.
    displays: Vec<Display>,
    images: HashMap<u32, Image<P>>,
    blobs: HashMap<u32, Blob<P>>,
    /// 3D resources' textures, once a scanout shows them.
    textures: HashMap<u32, P>,
    scanouts: Vec<Scanout>,
    /// Shows each flushed frame of a scanout.
    present: Present<P>,
    /// Shows the guest's pointer.
    cursor: Box<dyn FnMut(Cursor)>,
}

/// virglrenderer shares its resources' textures natively (`VIRGL_RENDERER_NATIVE_SHARE_TEXTURE`):
/// Metal textures on macOS.
const NATIVE_SHARE_TEXTURE: u32 = 1 << 12;

/// The host's page size: the alignment of blob sizes and offsets in the host-visible region.
const PAGE: u64 = 16 << 10;

impl<P: Pixels> Gpu<P> {
    /// A device with one scanout per display, offering the guest `renderer`'s capsets. `present` takes each flushed
    /// frame of a scanout and returns its number, by which the flush's answer waits for the
    /// display (`Wait::Shown`); `fence` is called, from the renderer's threads, for each
    /// signalled fence.
    pub fn new(
        displays: Vec<Display>,
        renderer: Renderer,
        present: impl FnMut(usize, Frame<'_, P>) -> u64 + 'static,
        cursor: impl FnMut(Cursor) + 'static,
        fence: impl Fn(Fence) + Send + Sync + 'static,
    ) -> Result<Gpu<P>, Error> {
        let handler = RutabagaFenceHandler::new(move |f: RutabagaFence| {
            fence(Fence {
                ring: Ring::of(&f),
                fence_id: f.fence_id,
            });
        });
        // virgl (OpenGL ES on ANGLE, its resources' textures shared as Metal textures) and
        // Venus, in virglrenderer's render server (a process of its own, one worker process per
        // context, so a fault in the Vulkan driver ends the context alone); a thread of the
        // renderer signals fences as they retire.
        let flags = VirglRendererFlags::new()
            .use_virgl(true)
            .use_egl(true)
            .use_gles(true)
            .use_surfaceless(true)
            .use_venus(true)
            .use_render_server(true)
            .use_thread_sync(true)
            .use_async_fence_cb(true);
        let rutabaga = RutabagaBuilder::new(
            RutabagaComponentType::VirglRenderer,
            i32::from(flags) as u32 | NATIVE_SHARE_TEXTURE,
            match renderer {
                Renderer::Virgl => 1 << RUTABAGA_CAPSET_VIRGL | 1 << RUTABAGA_CAPSET_VIRGL2,
                Renderer::Venus => 1 << RUTABAGA_CAPSET_VENUS,
            },
        )
        .build(handler, None)
        .map_err(|error| Error::Gpu(format!("rutabaga: {error}")))?;
        Ok(Gpu {
            rutabaga,
            scanouts: vec![Scanout::None; displays.len()],
            displays,
            images: HashMap::new(),
            blobs: HashMap::new(),
            textures: HashMap::new(),
            present: Box::new(present),
            cursor: Box::new(cursor),
        })
    }

    /// Sets scanout `index`'s size and returns the configuration space that tells the guest
    /// (`VIRTIO_GPU_EVENT_DISPLAY`).
    pub fn resize(&mut self, index: usize, display: Display) -> Vec<u8> {
        if let Some(slot) = self.displays.get_mut(index) {
            *slot = display;
        }
        let mut bytes = self.config();
        bytes[..4].copy_from_slice(&EVENT_DISPLAY.to_le_bytes());
        bytes
    }

    /// Does the renderer's work that waits for its own thread, when its poll descriptor is
    /// readable: reading the query results a fence is ordered after.
    pub fn poll(&self) {
        self.rutabaga.event_poll();
    }

    /// The configuration space's bytes.
    pub fn config(&self) -> Vec<u8> {
        config {
            num_scanouts: self.displays.len() as u32,
            num_capsets: self.rutabaga.get_num_capsets(),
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
                eprintln!("gpu: command {:#06x} failed: {type_:#06x}", hdr.type_);
                return now(ok(type_));
            }
        };
        if let Some(fence) = fence(&hdr)
            && matches!(reply.wait, Wait::Now)
            && self.rutabaga.create_fence(fence).is_ok()
        {
            reply.wait = Wait::Fence(Ring::of(&fence), fence.fence_id);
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
                    size: 256,
                    padding: 0,
                    edid: [0; 1024],
                };
                response.edid[..256].copy_from_slice(&edid(
                    display.pixels,
                    display.millimetres,
                    display.refresh,
                ));
                Ok(now(response.as_bytes().to_vec()))
            }
            CMD_GET_CAPSET_INFO => {
                let (c, _) = parse::<get_capset_info>(body)?;
                let (capset_id, version, size) = self
                    .rutabaga
                    .get_capset_info(c.capset_index)
                    .map_err(unspec)?;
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
                    .rutabaga
                    .get_capset(c.capset_id, c.capset_version)
                    .map_err(unspec)?;
                let mut bytes = reply(RESP_OK_CAPSET, hdr).as_bytes().to_vec();
                bytes.extend_from_slice(&capset);
                Ok(now(bytes))
            }
            CMD_RESOURCE_CREATE_2D => {
                let (c, _) = parse::<resource_create_2d>(body)?;
                if c.resource_id == 0 || self.images.contains_key(&c.resource_id) {
                    return Err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                let size = image_size(c.width, c.height).ok_or(RESP_ERR_INVALID_PARAMETER)?;
                let pixels = P::zeroed(size).ok_or(RESP_ERR_OUT_OF_MEMORY)?;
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
                    self.blobs.remove(&c.resource_id);
                    self.textures.remove(&c.resource_id);
                    self.rutabaga
                        .unref_resource(c.resource_id)
                        .map_err(|_| RESP_ERR_INVALID_RESOURCE_ID)?;
                }
                for shown in &mut self.scanouts {
                    if shown.shows(c.resource_id) {
                        *shown = Scanout::None;
                    }
                }
                nodata()
            }
            CMD_SET_SCANOUT => {
                let (c, _) = parse::<set_scanout>(body)?;
                *self
                    .scanouts
                    .get_mut(c.scanout_id as usize)
                    .ok_or(RESP_ERR_INVALID_SCANOUT_ID)? = match c.resource_id {
                    0 => Scanout::None,
                    id if self.images.contains_key(&id) => Scanout::Image(id),
                    id => {
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            self.textures.entry(id)
                        {
                            let texture = P::texture(id, c.r.width, c.r.height);
                            entry.insert(texture.ok_or(RESP_ERR_INVALID_RESOURCE_ID)?);
                        }
                        Scanout::Texture {
                            resource_id: id,
                            width: c.r.width,
                            height: c.r.height,
                        }
                    }
                };
                nodata()
            }
            CMD_SET_SCANOUT_BLOB => {
                let (c, _) = parse::<set_scanout_blob>(body)?;
                let scanout = if c.resource_id == 0 {
                    Scanout::None
                } else {
                    let address = self.map_ptr(c.resource_id)?;
                    let blob = self
                        .blobs
                        .get_mut(&c.resource_id)
                        .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                    let end = c.offsets[0] as u64 + c.strides[0] as u64 * c.height as u64;
                    if end > blob.size || c.strides[0] < c.width * 4 {
                        return Err(RESP_ERR_INVALID_PARAMETER);
                    }
                    if blob.pixels.is_none() {
                        let len = blob.size.next_multiple_of(PAGE) as usize;
                        blob.pixels = Some(P::host(address, len).ok_or(RESP_ERR_UNSPEC)?);
                    }
                    Scanout::Blob {
                        resource_id: c.resource_id,
                        width: c.width,
                        height: c.height,
                        format: c.format,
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
                for index in 0..self.scanouts.len() {
                    if self.scanouts[index].shows(c.resource_id)
                        && let Some(frame) = self.flushed(index)
                    {
                        reply.wait = Wait::Shown {
                            display: index,
                            frame,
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
            CMD_RESOURCE_CREATE_3D => {
                let (c, _) = parse::<resource_create_3d>(body)?;
                self.rutabaga
                    .resource_create_3d(
                        c.resource_id,
                        ResourceCreate3D {
                            target: c.target,
                            format: c.format,
                            bind: c.bind,
                            width: c.width,
                            height: c.height,
                            depth: c.depth,
                            array_size: c.array_size,
                            last_level: c.last_level,
                            nr_samples: c.nr_samples,
                            flags: c.flags,
                        },
                    )
                    .map_err(|_| RESP_ERR_INVALID_RESOURCE_ID)?;
                nodata()
            }
            CMD_TRANSFER_TO_HOST_3D | CMD_TRANSFER_FROM_HOST_3D => {
                let (c, _) = parse::<transfer_host_3d>(body)?;
                let transfer = Transfer3D {
                    x: c.b.x,
                    y: c.b.y,
                    z: c.b.z,
                    w: c.b.w,
                    h: c.b.h,
                    d: c.b.d,
                    level: c.level,
                    stride: c.stride,
                    layer_stride: c.layer_stride,
                    offset: c.offset,
                };
                let result = if hdr.type_ == CMD_TRANSFER_TO_HOST_3D {
                    self.rutabaga
                        .transfer_write(hdr.ctx_id, c.resource_id, transfer)
                } else {
                    self.rutabaga
                        .transfer_read(hdr.ctx_id, c.resource_id, transfer, None)
                };
                result.map_err(unspec)?;
                nodata()
            }
            CMD_RESOURCE_ATTACH_BACKING => {
                let (c, rest) = parse::<resource_attach_backing>(body)?;
                let entries = entries(rest, c.nr_entries)?;
                if let Some(image) = self.images.get_mut(&c.resource_id) {
                    image.backing = Backing::new(entries);
                } else {
                    let iovecs = iovecs(&entries, memory)?;
                    self.rutabaga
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
                    self.rutabaga
                        .detach_backing(c.resource_id)
                        .map_err(|_| RESP_ERR_INVALID_RESOURCE_ID)?;
                }
                nodata()
            }
            CMD_CTX_CREATE => {
                let (c, _) = parse::<ctx_create>(body)?;
                let length = (c.nlen as usize).min(c.debug_name.len());
                let name = String::from_utf8_lossy(&c.debug_name[..length]).into_owned();
                self.rutabaga
                    .create_context(hdr.ctx_id, c.context_init, Some(&name))
                    .map_err(|_| RESP_ERR_INVALID_CONTEXT_ID)?;
                nodata()
            }
            CMD_CTX_DESTROY => {
                self.rutabaga
                    .destroy_context(hdr.ctx_id)
                    .map_err(|_| RESP_ERR_INVALID_CONTEXT_ID)?;
                nodata()
            }
            CMD_CTX_ATTACH_RESOURCE | CMD_CTX_DETACH_RESOURCE => {
                let (c, _) = parse::<resource_id>(body)?;
                if !self.images.contains_key(&c.resource_id) {
                    let result = if hdr.type_ == CMD_CTX_ATTACH_RESOURCE {
                        self.rutabaga
                            .context_attach_resource(hdr.ctx_id, c.resource_id)
                    } else {
                        self.rutabaga
                            .context_detach_resource(hdr.ctx_id, c.resource_id)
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
                self.rutabaga
                    .submit_command(hdr.ctx_id, &mut commands, &fence_ids)
                    .map_err(unspec)?;
                nodata()
            }
            CMD_RESOURCE_CREATE_BLOB => {
                let (c, rest) = parse::<resource_create_blob>(body)?;
                let entries = entries(rest, c.nr_entries)?;
                let iovecs = match c.blob_mem {
                    RUTABAGA_BLOB_MEM_GUEST | RUTABAGA_BLOB_MEM_HOST3D_GUEST => {
                        Some(iovecs(&entries, memory)?)
                    }
                    _ => None,
                };
                self.rutabaga
                    .resource_create_blob(
                        hdr.ctx_id,
                        c.resource_id,
                        ResourceCreateBlob {
                            blob_mem: c.blob_mem,
                            blob_flags: c.blob_flags,
                            blob_id: c.blob_id,
                            size: c.size,
                        },
                        iovecs,
                        None,
                    )
                    .map_err(unspec)?;
                self.blobs.insert(
                    c.resource_id,
                    Blob {
                        size: c.size,
                        offset: None,
                        pixels: None,
                    },
                );
                nodata()
            }
            CMD_RESOURCE_MAP_BLOB => {
                let (c, _) = parse::<resource_map_blob>(body)?;
                let size = self
                    .blobs
                    .get(&c.resource_id)
                    .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?
                    .size;
                let address = self.map_ptr(c.resource_id)?;
                let map_info = self.rutabaga.map_info(c.resource_id).map_err(unspec)?;
                let size = size.next_multiple_of(PAGE);
                if address % PAGE != 0 || c.offset % PAGE != 0 {
                    eprintln!(
                        "gpu: blob {} at {address:#x} or offset {:#x} is not 16 KiB aligned",
                        c.resource_id, c.offset
                    );
                    return Err(RESP_ERR_INVALID_PARAMETER);
                }
                if let Some(blob) = self.blobs.get_mut(&c.resource_id) {
                    blob.offset = Some(c.offset);
                }
                let info = resp_map_info {
                    hdr: reply(RESP_OK_MAP_INFO, hdr),
                    map_info: map_info & RUTABAGA_MAP_CACHE_MASK,
                    padding: 0,
                };
                Ok(Reply {
                    bytes: info.as_bytes().to_vec(),
                    wait: Wait::Map {
                        address: address as usize,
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
                    wait: Wait::Unmap {
                        offset,
                        size: blob.size.next_multiple_of(PAGE),
                    },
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

    /// The host address of a blob's memory: virglrenderer's macOS export of host-visible Vulkan
    /// memory.
    #[cfg(target_os = "macos")]
    fn map_ptr(&self, resource_id: u32) -> Result<u64, u32> {
        self.rutabaga
            .map_ptr(resource_id)
            .map_err(|_| RESP_ERR_UNSPEC)
    }

    /// Elsewhere blobs are exported as descriptors, which this device does not map.
    #[cfg(not(target_os = "macos"))]
    fn map_ptr(&self, _resource_id: u32) -> Result<u64, u32> {
        Err(RESP_ERR_UNSPEC)
    }

    /// The cursor image in resource `resource_id`: a 2D resource's pixels, or a 3D resource's
    /// read back from the renderer.
    fn cursor_pixels(&mut self, resource_id: u32) -> Result<Vec<u8>, u32> {
        let row = CURSOR as usize * 4;
        if let Some(image) = self.images.get(&resource_id) {
            let stride = image.width as usize * 4;
            return Ok((0..CURSOR as usize)
                .flat_map(|y| {
                    let start = (y * stride).min(image.pixels.len());
                    let end = (start + row.min(stride)).min(image.pixels.len());
                    let mut line = image.pixels[start..end].to_vec();
                    line.resize(row, 0);
                    line
                })
                .collect());
        }
        let mut pixels = vec![0; row * CURSOR as usize];
        let transfer = Transfer3D {
            x: 0,
            y: 0,
            z: 0,
            w: CURSOR,
            h: CURSOR,
            d: 1,
            level: 0,
            stride: row as u32,
            layer_stride: 0,
            offset: 0,
        };
        self.rutabaga
            .transfer_read(0, resource_id, transfer, Some(IoSliceMut::new(&mut pixels)))
            .map_err(|_| RESP_ERR_INVALID_RESOURCE_ID)?;
        Ok(pixels)
    }

    /// Hands a flush of scanout `index` to the display, and returns the frame's number.
    fn flushed(&mut self, index: usize) -> Option<u64> {
        let Gpu {
            scanouts,
            images,
            blobs,
            textures,
            present,
            ..
        } = self;
        frame(scanouts[index], images, blobs, textures).map(|frame| present(index, frame))
    }
}

/// The frame `scanout` shows.
fn frame<'a, P: Pixels>(
    scanout: Scanout,
    images: &'a HashMap<u32, Image<P>>,
    blobs: &'a HashMap<u32, Blob<P>>,
    textures: &'a HashMap<u32, P>,
) -> Option<Frame<'a, P>> {
    match scanout {
        Scanout::None => None,
        Scanout::Texture {
            resource_id,
            width,
            height,
        } => Some(Frame {
            width,
            height,
            format: FORMAT_B8G8R8A8_UNORM,
            stride: 0,
            offset: 0,
            pixels: textures.get(&resource_id)?,
        }),
        Scanout::Image(id) => images.get(&id).map(|image| Frame {
            width: image.width,
            height: image.height,
            format: image.format,
            stride: image.width * 4,
            offset: 0,
            pixels: &image.pixels,
        }),
        Scanout::Blob {
            resource_id,
            width,
            height,
            format,
            stride,
            offset,
        } => Some(Frame {
            width,
            height,
            format,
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

fn iovecs(entries: &[mem_entry], memory: &dyn GuestMemory) -> Result<Vec<RutabagaIovec>, u32> {
    entries
        .iter()
        .map(|entry| {
            let len = entry.length as usize;
            let base = memory
                .host(entry.addr, len)
                .ok_or(RESP_ERR_INVALID_PARAMETER)?;
            Ok(RutabagaIovec {
                base: base.cast(),
                len,
            })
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
    fn every_fenced_command_has_a_fence_on_its_ring() {
        let hdr = |flags, ctx_id, ring_idx| ctrl_hdr {
            flags,
            fence_id: 7,
            ctx_id,
            ring_idx,
            ..Default::default()
        };
        assert!(fence(&hdr(0, 1, 0)).is_none());
        // virgl's commands, and the device's own, are fenced on the global ring.
        for ctx_id in [0, 1] {
            let global = fence(&hdr(FLAG_FENCE, ctx_id, 0)).unwrap();
            assert_eq!((Ring::of(&global), global.fence_id), (Ring::Global, 7));
        }
        let ring = fence(&hdr(FLAG_FENCE | FLAG_INFO_RING_IDX, 3, 2)).unwrap();
        let context = Ring::Context {
            ctx_id: 3,
            ring_idx: 2,
        };
        assert_eq!(Ring::of(&ring), context);
    }

    #[test]
    fn a_fence_completes_its_ring_up_to_its_id() {
        let ring = Ring::Context {
            ctx_id: 1,
            ring_idx: 1,
        };
        let mut fences = Fences::default();
        assert_eq!(fences.push(ring, 1, "a"), None);
        assert_eq!(fences.push(ring, 3, "b"), None);
        assert_eq!(fences.push(Ring::Global, 2, "c"), None);
        assert_eq!(fences.complete(Fence { ring, fence_id: 2 }), vec!["a"]);
        assert_eq!(fences.complete(Fence { ring, fence_id: 3 }), vec!["b"]);
        let global = Fence {
            ring: Ring::Global,
            fence_id: 9,
        };
        assert_eq!(fences.complete(global), vec!["c"]);
        // A fence that signals before its request is held answers the request at once.
        assert_eq!(fences.push(ring, 3, "d"), Some("d"));
    }
}
