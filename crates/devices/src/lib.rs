//! Virtio devices the hypervisor implements itself, portable: the device logic, with guest
//! memory and queues behind small interfaces.

#[cfg(feature = "gpu")]
pub mod gpu;
#[cfg(feature = "gpu")]
pub mod virtio_gpu;

#[cfg(feature = "gpu")]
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
