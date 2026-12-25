//! Venus through rutabaga_gfx and virglrenderer: the renderer of the Mac's virtio-gpu device.

use magma_gpu::util::{Handle, MAGMA_MAP_ACCESS_RW, MemoryMapping};
use rutabaga_gfx::{
    RUTABAGA_CAPSET_VENUS, ResourceCreateBlob, Rutabaga, RutabagaBuilder, RutabagaComponentType,
    RutabagaError, RutabagaFence, RutabagaFenceHandler, RutabagaIovec,
};
use std::sync::{Arc, Mutex};

use super::fences::Fences;
use super::{Answer, CreateBlob, Fence, Mapped, Refused, Region, Renderer, Ring};
use crate::Error;
use crate::virtio_gpu::{FLAG_FENCE, FLAG_INFO_RING_IDX};
use hypervisor_core::log;

/// virglrenderer's Venus, in its render server: a process of its own with one worker process per
/// context, so a fault in the Vulkan driver ends that context alone.
pub struct Venus {
    renderer: Rutabaga,
    /// The answers that wait for a fence, which each context's ring thread signals.
    fences: Arc<Mutex<Fences<Answer>>>,
}

impl Venus {
    pub fn new() -> Result<Venus, Error> {
        let fences = Arc::<Mutex<Fences<Answer>>>::default();
        let signalled = Arc::clone(&fences);
        let handler = RutabagaFenceHandler::new(move |fence: RutabagaFence| {
            signalled.lock().unwrap().signal(Fence {
                ring: Ring {
                    ctx_id: fence.ctx_id,
                    ring_idx: fence.ring_idx,
                },
                fence_id: fence.fence_id,
            });
        });
        // The builder asks virglrenderer for its sync thread and for fences as they signal, and
        // for Venus alone, as the one capset named.
        RutabagaBuilder::new(1 << RUTABAGA_CAPSET_VENUS, handler)
            .set_default_component(RutabagaComponentType::VirglRenderer)
            .set_use_render_server(true)
            .build()
            .map(|renderer| Venus { renderer, fences })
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
        self.renderer.get_num_capsets()
    }

    fn capset_info(&self, index: u32) -> Result<(u32, u32, u32), Refused> {
        self.renderer.get_capset_info(index).map_err(refused)
    }

    fn capset(&self, id: u32, version: u32) -> Result<Vec<u8>, Refused> {
        self.renderer.get_capset(id, version).map_err(refused)
    }

    fn create_context(&mut self, ctx_id: u32, init: u32, name: &str) -> Result<(), Refused> {
        self.renderer
            .create_context(ctx_id, init, Some(name))
            .map_err(refused)
    }

    fn destroy_context(&mut self, ctx_id: u32) -> Result<(), Refused> {
        let gone = self.renderer.destroy_context(ctx_id).map_err(refused);
        self.fences.lock().unwrap().end(ctx_id);
        gone
    }

    fn submit(&mut self, ctx_id: u32, commands: &mut [u8], fences: &[u64]) -> Result<(), Refused> {
        self.renderer
            .submit_command(ctx_id, commands, fences)
            .map_err(refused)
    }

    fn create_fence(&mut self, fence: Fence, answer: Answer) -> Result<(), Refused> {
        self.renderer
            .create_fence(RutabagaFence {
                flags: FLAG_FENCE | FLAG_INFO_RING_IDX,
                fence_id: fence.fence_id,
                ctx_id: fence.ring.ctx_id,
                ring_idx: fence.ring.ring_idx,
            })
            .map_err(refused)?;
        self.fences.lock().unwrap().hold(fence, answer);
        Ok(())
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
        self.renderer
            .resource_create_blob(ctx_id, resource_id, blob, backing.map(iovecs), None)
            .map_err(refused)
    }

    fn unref(&mut self, resource_id: u32) -> Result<(), Refused> {
        self.renderer.unref_resource(resource_id).map_err(refused)
    }

    fn attach_backing(&mut self, resource_id: u32, backing: Vec<Region>) -> Result<(), Refused> {
        self.renderer
            .attach_backing(resource_id, iovecs(backing))
            .map_err(refused)
    }

    fn detach_backing(&mut self, resource_id: u32) -> Result<(), Refused> {
        self.renderer.detach_backing(resource_id).map_err(refused)
    }

    fn attach(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), Refused> {
        self.renderer
            .context_attach_resource(ctx_id, resource_id)
            .map_err(refused)
    }

    fn detach(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), Refused> {
        self.renderer
            .context_detach_resource(ctx_id, resource_id)
            .map_err(refused)
    }

    fn map(&mut self, resource_id: u32, size: u64) -> Result<Mapped, Refused> {
        let memory = self.renderer.export_blob(resource_id).map_err(refused)?;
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
        self.renderer.map_info(resource_id).map_err(refused)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::Duration;

    use rutabaga_gfx::RUTABAGA_CAPSET_VENUS;

    use super::Venus;
    use crate::gpu::{Answer, Fence, Renderer, Ring};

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

    /// Requests wait for a fence across the processes, and none waits for a dead worker: what a stopped one holds
    /// is let go of within a second of its death, and what comes after it at once.
    #[test]
    fn a_dead_workers_fences_retire() {
        let mut venus = Venus::new().unwrap();
        assert_eq!(venus.capsets(), 1);
        let (id, version, size) = venus.capset_info(0).unwrap();
        assert_eq!(id, RUTABAGA_CAPSET_VENUS);
        assert_eq!(venus.capset(id, version).unwrap().len(), size as usize);

        let ring = Ring {
            ctx_id: 1,
            ring_idx: 0,
        };
        let (sender, answers) = mpsc::channel();
        let mut fence = |venus: &mut Venus, fence_id| {
            let sender = sender.clone();
            let answer = Answer::new(move |_| sender.send(fence_id).unwrap());
            venus.create_fence(Fence { ring, fence_id }, answer).is_ok()
        };
        let answered = |within| answers.recv_timeout(Duration::from_millis(within));
        venus.create_context(ring.ctx_id, id, "test").unwrap();
        let worker = child(child(std::process::id()));

        assert!(fence(&mut venus, 7));
        assert_eq!(answered(10_000), Ok(7));

        signal("-STOP", worker);
        assert!(fence(&mut venus, 8));
        assert!(answered(300).is_err());
        signal("-KILL", worker);
        assert_eq!(answered(1000), Ok(8));

        fence(&mut venus, 9);
        assert_eq!(answered(1000), Ok(9));
    }
}
