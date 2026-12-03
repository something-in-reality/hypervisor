//! Venus through rutabaga_gfx and virglrenderer: the renderer of the Mac's virtio-gpu device.

use rutabaga_gfx::{
    RUTABAGA_CAPSET_VENUS, ResourceCreateBlob, Rutabaga, RutabagaBuilder, RutabagaComponentType,
    RutabagaFence, RutabagaFenceHandler, RutabagaIovec,
};

use super::{CreateBlob, Fence, Refused, Region, Renderer, Ring};
use crate::Error;
use crate::virtio_gpu::{FLAG_FENCE, FLAG_INFO_RING_IDX};

/// virglrenderer's Venus, in its render server: a process of its own with one worker process per
/// context, so a fault in the Vulkan driver ends that context alone.
pub struct Venus(Rutabaga);

impl Venus {
    /// The renderer; `fence` is called, from each context's ring thread, for each fence that
    /// retires.
    pub fn new(fence: impl Fn(Fence) + Send + Sync + 'static) -> Result<Venus, Error> {
        let handler = RutabagaFenceHandler::new(move |f: RutabagaFence| {
            fence(Fence {
                ring: Ring {
                    ctx_id: f.ctx_id,
                    ring_idx: f.ring_idx,
                },
                fence_id: f.fence_id,
            });
        });
        // The builder asks virglrenderer for its sync thread and for fences as they signal, and
        // for Venus alone, as the one capset named.
        RutabagaBuilder::new(1 << RUTABAGA_CAPSET_VENUS, handler)
            .set_default_component(RutabagaComponentType::VirglRenderer)
            .set_use_render_server(true)
            .build()
            .map(Venus)
            .map_err(|error| Error::Gpu(format!("rutabaga: {error}")))
    }
}

fn iovecs(regions: Vec<Region>) -> Vec<RutabagaIovec> {
    regions
        .into_iter()
        .map(|region| RutabagaIovec {
            base: region.base.cast(),
            len: region.len,
        })
        .collect()
}

impl Renderer for Venus {
    fn capsets(&self) -> u32 {
        self.0.get_num_capsets()
    }

    fn capset_info(&self, index: u32) -> Result<(u32, u32, u32), Refused> {
        self.0.get_capset_info(index).map_err(|_| Refused)
    }

    fn capset(&self, id: u32, version: u32) -> Result<Vec<u8>, Refused> {
        self.0.get_capset(id, version).map_err(|_| Refused)
    }

    fn create_context(&mut self, ctx_id: u32, init: u32, name: &str) -> Result<(), Refused> {
        self.0
            .create_context(ctx_id, init, Some(name))
            .map_err(|_| Refused)
    }

    fn destroy_context(&mut self, ctx_id: u32) -> Result<(), Refused> {
        self.0.destroy_context(ctx_id).map_err(|_| Refused)
    }

    fn submit(&mut self, ctx_id: u32, commands: &mut [u8], fences: &[u64]) -> Result<(), Refused> {
        self.0
            .submit_command(ctx_id, commands, fences)
            .map_err(|_| Refused)
    }

    fn create_fence(&mut self, fence: Fence) -> Result<(), Refused> {
        self.0
            .create_fence(RutabagaFence {
                flags: FLAG_FENCE | FLAG_INFO_RING_IDX,
                fence_id: fence.fence_id,
                ctx_id: fence.ring.ctx_id,
                ring_idx: fence.ring.ring_idx,
            })
            .map_err(|_| Refused)
    }

    fn create_blob(
        &mut self,
        ctx_id: u32,
        resource_id: u32,
        blob: CreateBlob,
        backing: Option<Vec<Region>>,
    ) -> Result<(), Refused> {
        let blob = ResourceCreateBlob {
            blob_mem: blob.mem,
            blob_flags: blob.flags,
            blob_id: blob.id,
            size: blob.size,
        };
        self.0
            .resource_create_blob(ctx_id, resource_id, blob, backing.map(iovecs), None)
            .map_err(|_| Refused)
    }

    fn unref(&mut self, resource_id: u32) -> Result<(), Refused> {
        self.0.unref_resource(resource_id).map_err(|_| Refused)
    }

    fn attach_backing(&mut self, resource_id: u32, backing: Vec<Region>) -> Result<(), Refused> {
        self.0
            .attach_backing(resource_id, iovecs(backing))
            .map_err(|_| Refused)
    }

    fn detach_backing(&mut self, resource_id: u32) -> Result<(), Refused> {
        self.0.detach_backing(resource_id).map_err(|_| Refused)
    }

    fn attach(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), Refused> {
        self.0
            .context_attach_resource(ctx_id, resource_id)
            .map_err(|_| Refused)
    }

    fn detach(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), Refused> {
        self.0
            .context_detach_resource(ctx_id, resource_id)
            .map_err(|_| Refused)
    }

    /// Where virglrenderer maps the shm behind a blob's Vulkan memory on the Mac; elsewhere blobs
    /// are exported as descriptors, which this device does not map.
    #[cfg(target_os = "macos")]
    fn map(&mut self, resource_id: u32) -> Result<u64, Refused> {
        self.0
            .map(resource_id)
            .map(|mapping| mapping.ptr)
            .map_err(|_| Refused)
    }

    #[cfg(not(target_os = "macos"))]
    fn map(&mut self, _: u32) -> Result<u64, Refused> {
        Err(Refused)
    }

    fn map_info(&mut self, resource_id: u32) -> Result<u32, Refused> {
        self.0.map_info(resource_id).map_err(|_| Refused)
    }
}
