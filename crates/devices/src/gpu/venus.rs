//! Venus through rutabaga_gfx and virglrenderer: the renderer of the Mac's virtio-gpu device.

use magma_gpu::util::{Handle, MAGMA_MAP_ACCESS_RW, MemoryMapping};
use rutabaga_gfx::{
    RUTABAGA_CAPSET_VENUS, ResourceCreateBlob, Rutabaga, RutabagaBuilder, RutabagaComponentType,
    RutabagaError, RutabagaFence, RutabagaFenceHandler, RutabagaIovec,
};

use super::{CreateBlob, Fence, Mapped, Refused, Region, Renderer, Ring};
use crate::Error;
use crate::virtio_gpu::{FLAG_FENCE, FLAG_INFO_RING_IDX};
use hypervisor_core::log;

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

/// Logs the renderer's error and refuses the call.
fn refused(error: RutabagaError) -> Refused {
    log!("gpu: renderer: {error}");
    Refused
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
        self.0.get_capset_info(index).map_err(refused)
    }

    fn capset(&self, id: u32, version: u32) -> Result<Vec<u8>, Refused> {
        self.0.get_capset(id, version).map_err(refused)
    }

    fn create_context(&mut self, ctx_id: u32, init: u32, name: &str) -> Result<(), Refused> {
        self.0
            .create_context(ctx_id, init, Some(name))
            .map_err(refused)
    }

    fn destroy_context(&mut self, ctx_id: u32) -> Result<(), Refused> {
        self.0.destroy_context(ctx_id).map_err(refused)
    }

    fn submit(&mut self, ctx_id: u32, commands: &mut [u8], fences: &[u64]) -> Result<(), Refused> {
        self.0
            .submit_command(ctx_id, commands, fences)
            .map_err(refused)
    }

    fn create_fence(&mut self, fence: Fence) -> Result<(), Refused> {
        self.0
            .create_fence(RutabagaFence {
                flags: FLAG_FENCE | FLAG_INFO_RING_IDX,
                fence_id: fence.fence_id,
                ctx_id: fence.ring.ctx_id,
                ring_idx: fence.ring.ring_idx,
            })
            .map_err(refused)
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
            .map_err(refused)
    }

    fn unref(&mut self, resource_id: u32) -> Result<(), Refused> {
        self.0.unref_resource(resource_id).map_err(refused)
    }

    fn attach_backing(&mut self, resource_id: u32, backing: Vec<Region>) -> Result<(), Refused> {
        self.0
            .attach_backing(resource_id, iovecs(backing))
            .map_err(refused)
    }

    fn detach_backing(&mut self, resource_id: u32) -> Result<(), Refused> {
        self.0.detach_backing(resource_id).map_err(refused)
    }

    fn attach(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), Refused> {
        self.0
            .context_attach_resource(ctx_id, resource_id)
            .map_err(refused)
    }

    fn detach(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), Refused> {
        self.0
            .context_detach_resource(ctx_id, resource_id)
            .map_err(refused)
    }

    fn map(&mut self, resource_id: u32, size: u64) -> Result<Mapped, Refused> {
        let memory = self.0.export_blob(resource_id).map_err(refused)?;
        let mapping = Handle::try_from(memory).and_then(|memory| {
            MemoryMapping::from_safe_descriptor(
                memory.os_handle,
                size as usize,
                MAGMA_MAP_ACCESS_RW,
            )
        });
        let mapping = mapping.map_err(|error| refused(error.into()))?;
        Ok(Mapped::new(mapping.as_raw_mapping().ptr, mapping))
    }

    fn map_info(&mut self, resource_id: u32) -> Result<u32, Refused> {
        self.0.map_info(resource_id).map_err(refused)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::Duration;

    use rutabaga_gfx::RUTABAGA_CAPSET_VENUS;

    use super::Venus;
    use crate::gpu::{Fence, Renderer, Ring};

    /// The one child process of `parent`.
    fn child(parent: u32) -> u32 {
        let output = Command::new("/usr/bin/pgrep")
            .args(["-P", &parent.to_string()])
            .output()
            .unwrap();
        let children: Vec<u32> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|pid| pid.parse().unwrap())
            .collect();
        assert_eq!(children.len(), 1, "children of {parent}: {children:?}");
        children[0]
    }

    fn signal(name: &str, pid: u32) {
        let status = Command::new("/bin/kill")
            .args([name, &pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// The render server and a context's worker: Venus's capset, a fence the worker retires
    /// across processes, and the fences of a worker that dies. A fence a stopped worker holds
    /// retires within a second of the worker's death, and one created after it retires or is
    /// refused: no request waits for a dead worker.
    #[test]
    fn a_dead_workers_fences_retire() {
        let (sender, fences) = mpsc::channel();
        let mut venus = Venus::new(move |fence: Fence| sender.send(fence).unwrap()).unwrap();

        assert_eq!(venus.capsets(), 1);
        let (id, version, size) = venus.capset_info(0).unwrap();
        assert_eq!(id, RUTABAGA_CAPSET_VENUS);
        assert_eq!(venus.capset(id, version).unwrap().len(), size as usize);

        let ring = Ring {
            ctx_id: 1,
            ring_idx: 0,
        };
        let fence = |fence_id| Fence { ring, fence_id };
        let retired = |within| {
            fences
                .recv_timeout(Duration::from_millis(within))
                .map(|fence| (fence.ring, fence.fence_id))
        };
        venus.create_context(ring.ctx_id, id, "test").unwrap();
        let worker = child(child(std::process::id()));

        venus.create_fence(fence(7)).unwrap();
        assert_eq!(retired(10_000), Ok((ring, 7)));

        signal("-STOP", worker);
        venus.create_fence(fence(8)).unwrap();
        assert!(retired(300).is_err());
        signal("-KILL", worker);
        assert_eq!(retired(1000), Ok((ring, 8)));

        if venus.create_fence(fence(9)).is_ok() {
            assert_eq!(retired(1000), Ok((ring, 9)));
        }
    }
}
