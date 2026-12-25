//! GPU descriptors travel through ordinary ROS-Z topics. On Linux, the `gpu`
//! feature transfers allocation FDs over a private, same-user transport socket.
//! Pixel bytes never pass through the socket or message serialization.

use serde::{Deserialize, Serialize};

#[cfg(all(feature = "gpu", target_os = "linux"))]
const MAX_BUFFER_SIZE: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, crate::Message)]
pub struct BufferDescriptor {
    pub endpoint: crate::EndpointGlobalId,
    pub allocation: u64,
    /// Logical byte length, excluding CUDA allocation padding.
    pub size: u64,
}

#[cfg(all(feature = "gpu", target_os = "linux"))]
mod allocation;
#[cfg(all(feature = "gpu", target_os = "linux"))]
mod fd;
#[cfg(all(feature = "gpu", target_os = "linux"))]
mod transport;

#[cfg(all(feature = "gpu", target_os = "linux"))]
pub use allocation::GpuBuffer;
#[cfg(all(feature = "gpu", target_os = "linux"))]
pub use transport::{
    BufferExporter, BufferImporter, ExportedGpuBuffer, PublisherNotFound, WritableGpuBuffer,
};
