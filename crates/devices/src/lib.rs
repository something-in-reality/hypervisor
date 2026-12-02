//! Virtio devices the hypervisor implements itself, portable: the device logic, with guest
//! memory, queues and the renderer behind small interfaces.

pub mod gpu;
pub mod virtio_gpu;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("gpu: {0}")]
    Gpu(String),
    #[error("`{path}`: {source}")]
    File {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
}
