//! GPU memory: placed resources suballocated from heaps by `gpu-allocator` (D-004).

use std::sync::Mutex;

use fe_rhi::{HeapCategory, MemoryKind, Result, RhiError};
use gpu_allocator::MemoryLocation;
use gpu_allocator::d3d12::{
    Allocation, AllocationCreateDesc, Allocator, AllocatorCreateDesc, ID3D12DeviceVersion,
    ResourceCategory, ResourceCreateDesc, ResourceStateOrBarrierLayout, ResourceType,
};
use windows::Win32::Graphics::Direct3D12::ID3D12Heap;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_LAYOUT, D3D12_RESOURCE_DESC, ID3D12Device10, ID3D12Resource,
};

/// Usage in bytes of the device's heaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryReport {
    /// Bytes in live allocations.
    pub allocated: u64,
    /// Bytes reserved in heaps (allocated + free space in blocks).
    pub reserved: u64,
}

/// The device's resource allocator.
pub(crate) struct Memory {
    allocator: Mutex<Allocator>,
}

impl std::fmt::Debug for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Memory").finish_non_exhaustive()
    }
}

/// A placed resource and the heap range it lives in.
#[derive(Debug)]
pub(crate) struct Placed {
    pub(crate) resource: gpu_allocator::d3d12::Resource,
}

impl Placed {
    pub(crate) fn raw(&self) -> &ID3D12Resource {
        self.resource.resource()
    }
}

/// A raw heap range for placing several (aliased) resources.
#[derive(Debug)]
pub(crate) struct HeapRange {
    allocation: Allocation,
}

impl HeapRange {
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        // SAFETY: resources placed on this heap are released before the range is freed (the
        // transient heap retires its range after them).
        unsafe { self.allocation.heap() }
    }

    pub(crate) fn offset(&self) -> u64 {
        self.allocation.offset()
    }
}

const fn location(memory: MemoryKind) -> MemoryLocation {
    match memory {
        MemoryKind::Gpu => MemoryLocation::GpuOnly,
        MemoryKind::Upload => MemoryLocation::CpuToGpu,
        MemoryKind::Readback => MemoryLocation::GpuToCpu,
    }
}

impl Memory {
    pub(crate) fn new(device: &ID3D12Device10) -> Result<Memory> {
        let allocator = Allocator::new(&AllocatorCreateDesc {
            device: ID3D12DeviceVersion::Device10(device.clone()),
            debug_settings: Default::default(),
            allocation_sizes: Default::default(),
        })
        .map_err(|e| RhiError::Api {
            call: "gpu_allocator::Allocator::new",
            code: 0,
            message: e.to_string(),
        })?;
        Ok(Memory {
            allocator: Mutex::new(allocator),
        })
    }

    pub(crate) fn create(
        &self,
        desc: &D3D12_RESOURCE_DESC,
        memory: MemoryKind,
        layout: D3D12_BARRIER_LAYOUT,
        clear: Option<&windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE>,
        name: &str,
    ) -> Result<Placed> {
        let category = ResourceCategory::from(desc);
        let mut allocator = self.allocator.lock().unwrap_or_else(|e| e.into_inner());
        let resource = allocator
            .create_resource(&ResourceCreateDesc {
                name,
                memory_location: location(memory),
                resource_category: category,
                resource_desc: desc,
                castable_formats: &[],
                clear_value: clear,
                initial_state_or_layout: ResourceStateOrBarrierLayout::BarrierLayout(layout),
                resource_type: &ResourceType::Placed,
            })
            .map_err(|e| RhiError::Api {
                call: "gpu_allocator::Allocator::create_resource",
                code: 0,
                message: format!("'{name}': {e}"),
            })?;
        Ok(Placed { resource })
    }

    /// A raw 64 KiB-aligned range of GPU-local heap memory.
    pub(crate) fn allocate_range(
        &self,
        size: u64,
        category: HeapCategory,
        name: &str,
    ) -> Result<HeapRange> {
        let resource_category = match category {
            HeapCategory::Buffer => ResourceCategory::Buffer,
            HeapCategory::RenderTarget => ResourceCategory::RtvDsvTexture,
            HeapCategory::Texture => ResourceCategory::OtherTexture,
        };
        let mut allocator = self.allocator.lock().unwrap_or_else(|e| e.into_inner());
        let allocation = allocator
            .allocate(&AllocationCreateDesc {
                name,
                location: MemoryLocation::GpuOnly,
                size: size.max(1),
                alignment: 65_536,
                resource_category,
            })
            .map_err(|e| RhiError::Api {
                call: "gpu_allocator::Allocator::allocate",
                code: 0,
                message: format!("'{name}': {e}"),
            })?;
        Ok(HeapRange { allocation })
    }

    pub(crate) fn free_range(&self, range: HeapRange) {
        let mut allocator = self.allocator.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = allocator.free(range.allocation) {
            tracing::error!("GPU memory free failed: {e}");
        }
    }

    /// Frees a resource and its heap range. Only once the GPU no longer uses it.
    pub(crate) fn free(&self, placed: Placed) {
        let mut allocator = self.allocator.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = allocator.free_resource(placed.resource) {
            tracing::error!("GPU memory free failed: {e}");
        }
    }

    pub(crate) fn report(&self) -> MemoryReport {
        let allocator = self.allocator.lock().unwrap_or_else(|e| e.into_inner());
        let report = allocator.generate_report();
        MemoryReport {
            allocated: report.total_allocated_bytes,
            reserved: report.total_capacity_bytes,
        }
    }
}
