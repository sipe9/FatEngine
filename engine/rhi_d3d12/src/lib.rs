//! Direct3D 12 RHI backend ([rhi.md](../../../docs/features/rhi.md)).
//!
//! - [`Instance`]: the DXGI factory plus process-wide setup (debug layer, GPU-based validation,
//!   DRED). D3D12 requires that setup before the first device exists, so an instance is
//!   created once per process and later instances reuse its settings.
//! - [`Instance::adapters`] enumerates adapters high-performance first and probes each one's
//!   [`Capabilities`](fe_rhi::Capabilities) against the D-003 baseline.
//! - [`Device`]: the D3D12 device with one graphics, compute and copy [`Queue`] each, every
//!   queue with a timeline fence. Validation messages go to the log and are counted
//!   ([`Device::validation`]); device removal is reported with DRED breadcrumbs.

#![cfg(windows)]

mod caps;
mod command;
mod debug;
mod descriptors;
mod device;
mod memory;
mod pipeline;
mod query;
mod raytracing;
mod resource;
mod swapchain;
mod transient;
mod upload;
mod util;

pub use command::{CommandList, ConstantsError};
pub use descriptors::{
    DepthStencilView, Descriptor, DescriptorUsage, RESOURCE_DESCRIPTORS, RenderTargetView,
    SAMPLER_DESCRIPTORS,
};
pub use device::{Adapter, Device, Instance, Queue};
pub use memory::MemoryReport;
pub use pipeline::{
    CommandSignature, ComputePipeline, GraphicsPipeline, GraphicsPipelineDesc, GraphicsShaders,
    MAX_COLOR_TARGETS, ROOT_CONSTANT_DWORDS,
};
pub use query::TimestampPool;
pub use raytracing::{
    ACCELERATION_STRUCTURE_ALIGNMENT, AccelerationStructureSizes, BlasTriangles,
    COMPACTED_SIZE_BYTES, TlasInstance,
};
pub use resource::{Buffer, FOOTPRINT_ALIGNMENT, Footprint, Texture};
pub use swapchain::{PresentStatus, Swapchain, SwapchainDesc};
pub use transient::TransientHeap;
pub use upload::{UploadRing, UploadSlice};

/// Backend name for logs and reports.
pub const BACKEND: &str = "d3d12";
