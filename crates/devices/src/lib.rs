//! Virtio devices the hypervisor implements itself, portable: the device logic, with guest
//! memory, queues and the renderer behind small interfaces.

pub mod gpu;
mod virtio_gpu;
