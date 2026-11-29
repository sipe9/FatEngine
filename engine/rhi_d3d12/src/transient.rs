//! Transient memory for render graph resources: heaps whose ranges are shared (aliased) by
//! resources with disjoint lifetimes within a frame (rhi.md: placed resources make transient
//! aliasing possible).

use std::sync::Arc;

use fe_rhi::{Format, HeapCategory, MemoryKind, Requirements, Result, TextureUsage};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_LAYOUT_UNDEFINED, D3D12_MIP_REGION, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DESC1,
    ID3D12Resource,
};

use crate::device::{Device, Shared};
use crate::memory::{HeapRange, Memory};
use crate::resource::{Buffer, BufferKind, Texture, buffer_desc, clear_value, texture_desc};
use crate::util::{api, set_name};

fn category(desc: &D3D12_RESOURCE_DESC) -> HeapCategory {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    };
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        HeapCategory::Buffer
    } else if (desc.Flags
        & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL))
        .0
        != 0
    {
        HeapCategory::RenderTarget
    } else {
        HeapCategory::Texture
    }
}

fn desc1(desc: &D3D12_RESOURCE_DESC) -> D3D12_RESOURCE_DESC1 {
    D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    }
}

/// GPU memory for aliased transient resources. Dropping it releases the range once the GPU
/// is done (the resources placed in it must be dropped first or at the same time).
#[derive(Debug)]
pub struct TransientHeap {
    range: Option<HeapRange>,
    memory: Arc<Memory>,
    shared: Arc<Shared>,
    size: u64,
    category: HeapCategory,
}

/// Frees a heap range when the retirement queue drops it.
#[derive(Debug)]
struct ReleaseRange {
    range: Option<HeapRange>,
    memory: Arc<Memory>,
}

impl Drop for ReleaseRange {
    fn drop(&mut self) {
        if let Some(range) = self.range.take() {
            self.memory.free_range(range);
        }
    }
}

impl TransientHeap {
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn category(&self) -> HeapCategory {
        self.category
    }
}

impl Drop for TransientHeap {
    fn drop(&mut self) {
        self.shared.retire(ReleaseRange {
            range: self.range.take(),
            memory: Arc::clone(&self.memory),
        });
    }
}

impl Device {
    fn requirements(&self, desc: &D3D12_RESOURCE_DESC) -> Requirements {
        // SAFETY: valid descriptor; plain query.
        let info = unsafe {
            self.raw
                .GetResourceAllocationInfo(0, std::slice::from_ref(desc))
        };
        Requirements {
            size: info.SizeInBytes,
            alignment: info.Alignment,
            category: category(desc),
        }
    }

    /// Placement size, alignment and heap category of a GPU-local buffer.
    pub fn buffer_requirements(&self, size: u64) -> Requirements {
        self.requirements(&buffer_desc(size, BufferKind::Memory(MemoryKind::Gpu)).0)
    }

    /// Placement size, alignment and heap category of a 2D texture.
    pub fn texture_requirements(
        &self,
        width: u32,
        height: u32,
        format: Format,
        usage: TextureUsage,
    ) -> Requirements {
        self.requirements(&texture_desc(width, height, format, usage))
    }

    /// Heap memory of `size` bytes for aliased resources of `category`.
    pub fn create_transient_heap(
        &self,
        size: u64,
        category: HeapCategory,
        name: &str,
    ) -> Result<TransientHeap> {
        let range = self.memory.allocate_range(size, category, name)?;
        Ok(TransientHeap {
            range: Some(range),
            memory: Arc::clone(&self.memory),
            shared: Arc::clone(&self.shared),
            size,
            category,
        })
    }

    fn create_placed(
        &self,
        heap: &TransientHeap,
        offset: u64,
        desc: &D3D12_RESOURCE_DESC,
        clear: Option<windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE>,
        name: &str,
    ) -> Result<ID3D12Resource> {
        let range = heap.range.as_ref().expect("live heap");
        let mut resource: Option<ID3D12Resource> = None;
        let desc1 = desc1(desc);
        // SAFETY: the heap range outlives every resource placed in it (retirement order); the
        // resource starts undefined, so its first use must be a discarding (aliasing) barrier.
        let created = unsafe {
            self.raw10.CreatePlacedResource2(
                range.heap(),
                range.offset() + offset,
                &desc1,
                D3D12_BARRIER_LAYOUT_UNDEFINED,
                clear.as_ref().map(std::ptr::from_ref),
                None,
                &mut resource,
            )
        };
        self.removal_aware(created.map_err(api("ID3D12Device10::CreatePlacedResource2")))?;
        let resource = resource.ok_or_else(|| fe_rhi::RhiError::Api {
            call: "ID3D12Device10::CreatePlacedResource2",
            code: 0,
            message: "no resource".to_owned(),
        })?;
        set_name(&resource, name);
        Ok(resource)
    }

    /// A GPU-local buffer placed at `offset` in `heap`, sharing memory with other resources
    /// whose lifetimes do not overlap. Its first use in a frame needs an aliasing barrier.
    pub fn create_aliased_buffer(
        &self,
        heap: &TransientHeap,
        offset: u64,
        size: u64,
        name: &str,
    ) -> Result<Buffer> {
        let (desc, _) = buffer_desc(size, BufferKind::Memory(MemoryKind::Gpu));
        let raw = self.create_placed(heap, offset, &desc, None, name)?;
        Ok(Buffer::aliased(&self.shared, raw, desc.Width))
    }

    /// A 2D texture placed at `offset` in `heap` (see [`Device::create_aliased_buffer`]).
    #[allow(
        clippy::too_many_arguments,
        reason = "a texture description plus its placement"
    )]
    pub fn create_aliased_texture(
        &self,
        heap: &TransientHeap,
        offset: u64,
        width: u32,
        height: u32,
        format: Format,
        usage: TextureUsage,
        name: &str,
    ) -> Result<Texture> {
        let desc = texture_desc(width, height, format, usage);
        let raw = self.create_placed(heap, offset, &desc, clear_value(format, usage), name)?;
        Ok(Texture::aliased(
            &self.shared,
            raw,
            width,
            height,
            format,
            usage,
        ))
    }
}
