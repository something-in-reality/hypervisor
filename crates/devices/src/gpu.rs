//! A virtio-gpu device: Venus contexts and blob resources through rutabaga_gfx and virglrenderer,
//! and 2D resources (the guest's dumb buffers) in host memory for the scanout.

use std::collections::HashMap;
use std::fs;
use std::ops::DerefMut;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rutabaga_gfx::{
    RUTABAGA_BLOB_MEM_GUEST, RUTABAGA_BLOB_MEM_HOST3D_GUEST, RUTABAGA_CAPSET_VENUS,
    RUTABAGA_MAP_CACHE_MASK, ResourceCreateBlob, Rutabaga, RutabagaBuilder, RutabagaComponentType,
    RutabagaFence, RutabagaFenceHandler, RutabagaIovec,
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

/// A fence the renderer has signalled.
#[derive(Clone, Copy, Debug)]
pub struct Fence {
    pub ring: Ring,
    pub fence_id: u64,
}

/// Requests waiting for their fence, completed in fence order per ring.
pub struct Fences<T> {
    pending: Vec<(Ring, u64, T)>,
}

impl<T> Default for Fences<T> {
    fn default() -> Self {
        Fences {
            pending: Vec::new(),
        }
    }
}

impl<T> Fences<T> {
    pub fn push(&mut self, ring: Ring, fence_id: u64, request: T) {
        self.pending.push((ring, fence_id, request));
    }

    /// The requests `fence` completes: those on its ring with a fence id up to its own.
    pub fn complete(&mut self, fence: Fence) -> Vec<T> {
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
}

/// The answer to a request: the bytes for its writable buffers, and when to give them.
pub struct Reply {
    pub bytes: Vec<u8>,
    pub wait: Wait,
}

/// Memory for a 2D resource's pixels, which the host may show without copying it.
pub trait Pixels: DerefMut<Target = [u8]> + 'static {
    /// `len` zeroed bytes.
    fn zeroed(len: usize) -> Self;
}

impl Pixels for Vec<u8> {
    fn zeroed(len: usize) -> Self {
        vec![0; len]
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

/// A 2D resource: 4 bytes per pixel, and the guest pages backing it.
struct Image<P> {
    width: u32,
    height: u32,
    format: u32,
    pixels: P,
    backing: Backing,
}

/// The scanout's size in pixels, and its panel's in millimetres.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Display {
    pub pixels: (u32, u32),
    pub millimetres: (u32, u32),
}

/// A frame of the scanout: 4 bytes per pixel, rows `width * 4` bytes apart, in the virtio-gpu
/// `format` the guest chose.
pub struct Frame<'a, P> {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub pixels: &'a P,
}

/// Flush counts of the scanouts and transfer times of the 2D resources, reported every 5 s.
struct Stats {
    since: Instant,
    flushes: u32,
    transfers: u32,
    transfer: Duration,
    transfer_max: Duration,
}

/// Shows a flushed frame of a scanout.
type Present<P> = Box<dyn FnMut(usize, Frame<'_, P>)>;

pub struct Gpu<P: Pixels = Vec<u8>> {
    rutabaga: Rutabaga,
    /// The scanouts' sizes.
    displays: Vec<Display>,
    images: HashMap<u32, Image<P>>,
    /// Blob resources: their size, and their offset in the host-visible region while mapped.
    blobs: HashMap<u32, (u64, Option<u64>)>,
    /// The resource each scanout shows, 0 for none.
    scanouts: Vec<u32>,
    stats: Stats,
    /// When `<capture>/capture` exists at a flush of scanout 0, the frame is written to
    /// `<capture>/scanout.png` and the file removed.
    capture: Option<PathBuf>,
    /// Shows each flushed frame of a scanout.
    present: Present<P>,
}

/// The host's page size: the alignment of blob sizes and offsets in the host-visible region.
const PAGE: u64 = 16 << 10;

impl<P: Pixels> Gpu<P> {
    /// A device with one scanout per display and the Venus capset. `present` shows each flushed
    /// frame of a scanout; `fence` is called, from the renderer's threads, for each signalled
    /// fence.
    pub fn new(
        displays: Vec<Display>,
        capture: Option<PathBuf>,
        present: impl FnMut(usize, Frame<'_, P>) + 'static,
        fence: impl Fn(Fence) + Send + Sync + 'static,
    ) -> Result<Gpu<P>, Error> {
        let handler = RutabagaFenceHandler::new(move |f: RutabagaFence| {
            let ring = if f.flags & FLAG_INFO_RING_IDX != 0 {
                Ring::Context {
                    ctx_id: f.ctx_id,
                    ring_idx: f.ring_idx,
                }
            } else {
                Ring::Global
            };
            fence(Fence {
                ring,
                fence_id: f.fence_id,
            });
        });
        let rutabaga = RutabagaBuilder::new(
            RutabagaComponentType::VirglRenderer,
            0,
            1 << RUTABAGA_CAPSET_VENUS,
        )
        .build(handler, None)
        .map_err(|error| Error::Gpu(format!("rutabaga: {error}")))?;
        Ok(Gpu {
            rutabaga,
            scanouts: vec![0; displays.len()],
            displays,
            images: HashMap::new(),
            blobs: HashMap::new(),
            stats: Stats {
                since: Instant::now(),
                flushes: 0,
                transfers: 0,
                transfer: Duration::ZERO,
                transfer_max: Duration::ZERO,
            },
            capture,
            present: Box::new(present),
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
        if hdr.flags & FLAG_FENCE != 0
            && hdr.flags & FLAG_INFO_RING_IDX != 0
            && hdr.ctx_id != 0
            && matches!(reply.wait, Wait::Now)
        {
            let fence = RutabagaFence {
                flags: hdr.flags,
                fence_id: hdr.fence_id,
                ctx_id: hdr.ctx_id,
                ring_idx: hdr.ring_idx,
            };
            if self.rutabaga.create_fence(fence).is_ok() {
                reply.wait = Wait::Fence(
                    Ring::Context {
                        ctx_id: hdr.ctx_id,
                        ring_idx: hdr.ring_idx,
                    },
                    hdr.fence_id,
                );
            }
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
                    size: 128,
                    padding: 0,
                    edid: [0; 1024],
                };
                response.edid[..128].copy_from_slice(&edid(display.pixels, display.millimetres));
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
                let size = c.width as usize * c.height as usize * 4;
                if c.resource_id == 0 || self.images.contains_key(&c.resource_id) {
                    return Err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                self.images.insert(
                    c.resource_id,
                    Image {
                        width: c.width,
                        height: c.height,
                        format: c.format,
                        pixels: P::zeroed(size),
                        backing: Backing::default(),
                    },
                );
                nodata()
            }
            CMD_RESOURCE_UNREF => {
                let (c, _) = parse::<resource_id>(body)?;
                if self.images.remove(&c.resource_id).is_none() {
                    self.blobs.remove(&c.resource_id);
                    self.rutabaga
                        .unref_resource(c.resource_id)
                        .map_err(|_| RESP_ERR_INVALID_RESOURCE_ID)?;
                }
                for shown in &mut self.scanouts {
                    if *shown == c.resource_id {
                        *shown = 0;
                    }
                }
                nodata()
            }
            CMD_SET_SCANOUT => {
                let (c, _) = parse::<set_scanout>(body)?;
                *self
                    .scanouts
                    .get_mut(c.scanout_id as usize)
                    .ok_or(RESP_ERR_INVALID_SCANOUT_ID)? = c.resource_id;
                nodata()
            }
            CMD_RESOURCE_FLUSH => {
                let (c, _) = parse::<resource_flush>(body)?;
                for index in 0..self.scanouts.len() {
                    if self.scanouts[index] == c.resource_id {
                        self.flushed(index);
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
                let start = Instant::now();
                transfer(image, &c, memory)?;
                let took = start.elapsed();
                self.stats.transfers += 1;
                self.stats.transfer += took;
                self.stats.transfer_max = self.stats.transfer_max.max(took);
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
                self.blobs.insert(c.resource_id, (c.size, None));
                nodata()
            }
            CMD_RESOURCE_MAP_BLOB => {
                let (c, _) = parse::<resource_map_blob>(body)?;
                let (size, _) = *self
                    .blobs
                    .get(&c.resource_id)
                    .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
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
                self.blobs.insert(c.resource_id, (size, Some(c.offset)));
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
                let (size, offset) = self
                    .blobs
                    .get_mut(&c.resource_id)
                    .ok_or(RESP_ERR_INVALID_RESOURCE_ID)?;
                let offset = offset.take().ok_or(RESP_ERR_INVALID_PARAMETER)?;
                Ok(Reply {
                    bytes: reply(RESP_OK_NODATA, hdr).as_bytes().to_vec(),
                    wait: Wait::Unmap {
                        offset,
                        size: size.next_multiple_of(PAGE),
                    },
                })
            }
            CMD_UPDATE_CURSOR | CMD_MOVE_CURSOR => nodata(),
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

    /// Shows a flush of scanout `index`, counts it, reports every 5 s, and captures scanout 0's
    /// frame when asked.
    fn flushed(&mut self, index: usize) {
        if let Some(image) = self.images.get(&self.scanouts[index]) {
            (self.present)(
                index,
                Frame {
                    width: image.width,
                    height: image.height,
                    format: image.format,
                    pixels: &image.pixels,
                },
            );
        }
        let stats = &mut self.stats;
        stats.flushes += 1;
        let elapsed = stats.since.elapsed();
        if elapsed >= Duration::from_secs(5) {
            let mean = stats.transfer.as_secs_f64() * 1e3 / stats.transfers.max(1) as f64;
            eprintln!(
                "gpu: {} flushes in {:.1} s ({:.1}/s), transfer to host {mean:.2} ms mean, {:.2} ms max",
                stats.flushes,
                elapsed.as_secs_f64(),
                stats.flushes as f64 / elapsed.as_secs_f64(),
                stats.transfer_max.as_secs_f64() * 1e3,
            );
            *stats = Stats {
                since: Instant::now(),
                flushes: 0,
                transfers: 0,
                transfer: Duration::ZERO,
                transfer_max: Duration::ZERO,
            };
        }
        let Some(directory) = self.capture.as_ref().filter(|_| index == 0) else {
            return;
        };
        let request = directory.join("capture");
        if fs::remove_file(&request).is_ok()
            && let Some(image) = self.images.get(&self.scanouts[0])
            && let Err(error) = png(image, &directory.join("scanout.png"))
        {
            eprintln!("gpu: capture: {error}");
        }
    }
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

/// Writes the image as an RGBA PNG.
fn png<P: Pixels>(image: &Image<P>, path: &Path) -> Result<(), Error> {
    let file = fs::File::create(path).map_err(|source| Error::File {
        path: path.to_owned(),
        source,
    })?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let rgba: Vec<u8> = image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| match image.format {
            FORMAT_B8G8R8A8_UNORM | FORMAT_B8G8R8X8_UNORM => [p[2], p[1], p[0], 255],
            FORMAT_A8R8G8B8_UNORM | FORMAT_X8R8G8B8_UNORM => [p[1], p[2], p[3], 255],
            FORMAT_A8B8G8R8_UNORM | FORMAT_X8B8G8R8_UNORM => [p[3], p[2], p[1], 255],
            _ => [p[0], p[1], p[2], 255],
        })
        .collect();
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&rgba))
        .map_err(|error| Error::Gpu(format!("png `{}`: {error}", path.display())))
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
    fn a_fence_completes_its_ring_up_to_its_id() {
        let ring = Ring::Context {
            ctx_id: 1,
            ring_idx: 1,
        };
        let mut fences = Fences::default();
        fences.push(ring, 1, "a");
        fences.push(ring, 3, "b");
        fences.push(Ring::Global, 2, "c");
        assert_eq!(fences.complete(Fence { ring, fence_id: 2 }), vec!["a"]);
        assert_eq!(fences.complete(Fence { ring, fence_id: 3 }), vec!["b"]);
        let global = Fence {
            ring: Ring::Global,
            fence_id: 9,
        };
        assert_eq!(fences.complete(global), vec!["c"]);
    }
}
