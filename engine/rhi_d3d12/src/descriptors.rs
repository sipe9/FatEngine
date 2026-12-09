//! Bindless descriptors (rhi.md: bindless model).
//!
//! One shader-visible CBV/SRV/UAV heap and one shader-visible sampler heap for the whole
//! device. Shaders index them directly (SM 6.6 `ResourceDescriptorHeap[i]` /
//! `SamplerDescriptorHeap[i]`) with 32-bit indices passed in root constants or buffers. Render
//! target views live in a CPU-only heap. Freed indices return to their free list only after
//! the GPU has passed all work submitted before the free (deferred, like resources).

use std::sync::{Arc, Mutex};

use fe_rhi::{AddressMode, BufferView, Filter, Format, Result, RhiError};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BUFFER_SRV, D3D12_BUFFER_SRV_FLAG_NONE, D3D12_BUFFER_SRV_FLAG_RAW, D3D12_BUFFER_UAV,
    D3D12_BUFFER_UAV_FLAG_NONE, D3D12_BUFFER_UAV_FLAG_RAW, D3D12_COMPARISON_FUNC_NEVER,
    D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE,
    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
    D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, D3D12_FILTER_MIN_MAG_MIP_LINEAR,
    D3D12_FILTER_MIN_MAG_MIP_POINT, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV,
    D3D12_RENDER_TARGET_VIEW_DESC, D3D12_RENDER_TARGET_VIEW_DESC_0, D3D12_RTV_DIMENSION_TEXTURE2D,
    D3D12_SAMPLER_DESC, D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_SHADER_RESOURCE_VIEW_DESC_0,
    D3D12_SRV_DIMENSION_BUFFER, D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
    D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_TEX2D_RTV, D3D12_TEX2D_SRV, D3D12_TEX2D_UAV,
    D3D12_TEXTURE_ADDRESS_MODE, D3D12_TEXTURE_ADDRESS_MODE_CLAMP, D3D12_TEXTURE_ADDRESS_MODE_WRAP,
    D3D12_UAV_DIMENSION_BUFFER, D3D12_UAV_DIMENSION_TEXTURE2D, D3D12_UNORDERED_ACCESS_VIEW_DESC,
    D3D12_UNORDERED_ACCESS_VIEW_DESC_0, ID3D12DescriptorHeap, ID3D12Device, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN};

use crate::device::{Device, Shared};
use crate::resource::{Buffer, Texture, dxgi_format};
use crate::util::{api, set_name};

/// Bindless resource heap size (SRV/UAV/CBV). Tier 3 binding allows far more; grown when
/// streaming systems need it.
pub const RESOURCE_DESCRIPTORS: u32 = 262_144;
/// Shader-visible sampler heap size (the D3D12 maximum).
pub const SAMPLER_DESCRIPTORS: u32 = 2048;
const RENDER_TARGET_DESCRIPTORS: u32 = 1024;
const DEPTH_STENCIL_DESCRIPTORS: u32 = 256;
/// `D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING`.
const DEFAULT_COMPONENT_MAPPING: u32 = 0x1688;

#[derive(Debug, Default)]
struct FreeList {
    next: u32,
    released: Vec<u32>,
}

/// One descriptor heap with a free-list index allocator.
#[derive(Debug)]
pub(crate) struct DescriptorPool {
    heap: ID3D12DescriptorHeap,
    capacity: u32,
    increment: usize,
    cpu_start: usize,
    free: Mutex<FreeList>,
    name: &'static str,
}

impl DescriptorPool {
    fn new(
        device: &ID3D12Device,
        ty: D3D12_DESCRIPTOR_HEAP_TYPE,
        capacity: u32,
        shader_visible: bool,
        name: &'static str,
    ) -> Result<DescriptorPool> {
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: ty,
            NumDescriptors: capacity,
            Flags: if shader_visible {
                D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
            } else {
                D3D12_DESCRIPTOR_HEAP_FLAG_NONE
            },
            NodeMask: 0,
        };
        // SAFETY: valid device and descriptor.
        let heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&desc) }
            .map_err(api("ID3D12Device::CreateDescriptorHeap"))?;
        set_name(&heap, name);
        // SAFETY: plain queries.
        let (increment, cpu_start) = unsafe {
            (
                device.GetDescriptorHandleIncrementSize(ty) as usize,
                heap.GetCPUDescriptorHandleForHeapStart().ptr,
            )
        };
        Ok(DescriptorPool {
            heap,
            capacity,
            increment,
            cpu_start,
            free: Mutex::new(FreeList::default()),
            name,
        })
    }

    pub(crate) fn heap(&self) -> &ID3D12DescriptorHeap {
        &self.heap
    }

    fn allocate(&self) -> Result<u32> {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = free.released.pop() {
            return Ok(index);
        }
        if free.next >= self.capacity {
            return Err(RhiError::Api {
                call: "descriptor allocation",
                code: 0,
                message: format!("{} is full ({} descriptors)", self.name, self.capacity),
            });
        }
        free.next += 1;
        Ok(free.next - 1)
    }

    fn release(&self, index: u32) {
        self.free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .released
            .push(index);
    }

    pub(crate) fn cpu(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu_start + index as usize * self.increment,
        }
    }

    /// Descriptors currently allocated (including ones waiting for the GPU before reuse).
    fn in_use(&self) -> u32 {
        let free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        free.next - free.released.len() as u32
    }
}

/// The device's descriptor heaps.
#[derive(Debug)]
pub(crate) struct Descriptors {
    pub(crate) resources: Arc<DescriptorPool>,
    pub(crate) samplers: Arc<DescriptorPool>,
    pub(crate) render_targets: Arc<DescriptorPool>,
    pub(crate) depth_stencils: Arc<DescriptorPool>,
}

impl Descriptors {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Descriptors> {
        Ok(Descriptors {
            resources: Arc::new(DescriptorPool::new(
                device,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                RESOURCE_DESCRIPTORS,
                true,
                "fe.descriptors.resources",
            )?),
            samplers: Arc::new(DescriptorPool::new(
                device,
                D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                SAMPLER_DESCRIPTORS,
                true,
                "fe.descriptors.samplers",
            )?),
            render_targets: Arc::new(DescriptorPool::new(
                device,
                D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                RENDER_TARGET_DESCRIPTORS,
                false,
                "fe.descriptors.rtv",
            )?),
            depth_stencils: Arc::new(DescriptorPool::new(
                device,
                windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                DEPTH_STENCIL_DESCRIPTORS,
                false,
                "fe.descriptors.dsv",
            )?),
        })
    }
}

/// Returns an index to its pool when the retirement queue drops it.
#[derive(Debug)]
struct Release {
    index: u32,
    pool: Arc<DescriptorPool>,
}

impl Drop for Release {
    fn drop(&mut self) {
        self.pool.release(self.index);
    }
}

/// A descriptor. For resource and sampler descriptors, [`Descriptor::index`] is what shaders
/// use (`ResourceDescriptorHeap[index]`). Dropping it frees the slot once the GPU is done.
#[derive(Debug)]
pub struct Descriptor {
    index: u32,
    pool: Arc<DescriptorPool>,
    shared: Arc<Shared>,
}

impl Descriptor {
    /// Bindless index into the heap.
    pub fn index(&self) -> u32 {
        self.index
    }

    pub(crate) fn cpu(&self) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        self.pool.cpu(self.index)
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        self.shared.retire(Release {
            index: self.index,
            pool: Arc::clone(&self.pool),
        });
    }
}

/// A render target view (CPU-only heap) and the size of the texture it views.
#[derive(Debug)]
pub struct RenderTargetView {
    pub(crate) descriptor: Descriptor,
    pub(crate) size: (u32, u32),
    pub(crate) format: Format,
}

impl RenderTargetView {
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn format(&self) -> Format {
        self.format
    }
}

/// A depth-stencil view (CPU-only heap) and the size of the texture it views.
#[derive(Debug)]
pub struct DepthStencilView {
    pub(crate) descriptor: Descriptor,
    pub(crate) size: (u32, u32),
}

impl DepthStencilView {
    pub fn size(&self) -> (u32, u32) {
        self.size
    }
}

/// Descriptor heap usage (diagnostics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DescriptorUsage {
    pub resources: u32,
    pub samplers: u32,
    pub render_targets: u32,
}

fn texel_count(buffer: &Buffer, stride: u32) -> Result<u32> {
    let count = buffer.size() / u64::from(stride.max(1));
    u32::try_from(count).map_err(|_| RhiError::Api {
        call: "buffer view",
        code: 0,
        message: format!("{} elements exceed a view's range", count),
    })
}

fn not_storage(what: &str) -> RhiError {
    RhiError::Api {
        call: "unordered access view",
        code: 0,
        message: format!("{what} was not created for shader writes"),
    }
}

impl Device {
    fn descriptor(&self, pool: &Arc<DescriptorPool>) -> Result<Descriptor> {
        Ok(Descriptor {
            index: pool.allocate()?,
            pool: Arc::clone(pool),
            shared: Arc::clone(&self.shared),
        })
    }

    /// A shader-readable view of `buffer` (`ByteAddressBuffer` / `StructuredBuffer<T>`).
    pub fn create_buffer_srv(&self, buffer: &Buffer, view: BufferView) -> Result<Descriptor> {
        let descriptor = self.descriptor(&self.descriptors.resources)?;
        let (format, stride, flags) = match view {
            BufferView::Raw => (DXGI_FORMAT_R32_TYPELESS, 4, D3D12_BUFFER_SRV_FLAG_RAW),
            BufferView::Structured { stride } => {
                (DXGI_FORMAT_UNKNOWN, stride, D3D12_BUFFER_SRV_FLAG_NONE)
            }
        };
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: DEFAULT_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: texel_count(buffer, stride)?,
                    StructureByteStride: if matches!(view, BufferView::Raw) {
                        0
                    } else {
                        stride
                    },
                    Flags: flags,
                },
            },
        };
        // SAFETY: valid resource, descriptor and destination handle in our heap.
        unsafe {
            self.raw
                .CreateShaderResourceView(buffer.raw(), Some(&desc), descriptor.cpu());
        }
        Ok(descriptor)
    }

    /// A shader-writable view of a GPU-local `buffer` (`RWByteAddressBuffer` /
    /// `RWStructuredBuffer<T>`).
    pub fn create_buffer_uav(&self, buffer: &Buffer, view: BufferView) -> Result<Descriptor> {
        if buffer.memory() != fe_rhi::MemoryKind::Gpu {
            return Err(not_storage("a CPU-visible buffer"));
        }
        let descriptor = self.descriptor(&self.descriptors.resources)?;
        let (format, stride, flags) = match view {
            BufferView::Raw => (DXGI_FORMAT_R32_TYPELESS, 4, D3D12_BUFFER_UAV_FLAG_RAW),
            BufferView::Structured { stride } => {
                (DXGI_FORMAT_UNKNOWN, stride, D3D12_BUFFER_UAV_FLAG_NONE)
            }
        };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: texel_count(buffer, stride)?,
                    StructureByteStride: if matches!(view, BufferView::Raw) {
                        0
                    } else {
                        stride
                    },
                    CounterOffsetInBytes: 0,
                    Flags: flags,
                },
            },
        };
        // SAFETY: valid resource, descriptor and destination handle in our heap.
        unsafe {
            self.raw.CreateUnorderedAccessView(
                buffer.raw(),
                None::<&ID3D12Resource>,
                Some(&desc),
                descriptor.cpu(),
            );
        }
        Ok(descriptor)
    }

    /// A shader-readable view of a 2D texture (`Texture2D<T>`).
    pub fn create_texture_srv(&self, texture: &Texture) -> Result<Descriptor> {
        let descriptor = self.descriptor(&self.descriptors.resources)?;
        let format = match texture.format() {
            // Depth is read as its value.
            fe_rhi::Format::D32Float => {
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_FLOAT
            }
            other => dxgi_format(other),
        };
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: DEFAULT_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: texture.mip_levels(),
                    PlaneSlice: 0,
                    ResourceMinLODClamp: 0.0,
                },
            },
        };
        // SAFETY: valid resource, descriptor and destination handle in our heap.
        unsafe {
            self.raw
                .CreateShaderResourceView(texture.raw(), Some(&desc), descriptor.cpu());
        }
        Ok(descriptor)
    }

    /// A shader-writable view of a storage texture (`RWTexture2D<T>`).
    pub fn create_texture_uav(&self, texture: &Texture) -> Result<Descriptor> {
        self.create_texture_uav_mip(texture, 0)
    }

    /// A shader-writable view of mip `mip` of a storage texture (`RWTexture2D<T>`).
    pub fn create_texture_uav_mip(&self, texture: &Texture, mip: u32) -> Result<Descriptor> {
        if !texture.usage().storage {
            return Err(not_storage("the texture"));
        }
        if mip >= texture.mip_levels() {
            return Err(RhiError::Api {
                call: "unordered access view",
                code: 0,
                message: format!("mip {mip} of a texture of {} mips", texture.mip_levels()),
            });
        }
        let descriptor = self.descriptor(&self.descriptors.resources)?;
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: dxgi_format(texture.format()),
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV {
                    MipSlice: mip,
                    PlaneSlice: 0,
                },
            },
        };
        // SAFETY: valid resource, descriptor and destination handle in our heap.
        unsafe {
            self.raw.CreateUnorderedAccessView(
                texture.raw(),
                None::<&ID3D12Resource>,
                Some(&desc),
                descriptor.cpu(),
            );
        }
        Ok(descriptor)
    }

    /// A ray-query-readable view of a top-level acceleration structure
    /// (`RaytracingAccelerationStructure`).
    pub fn create_acceleration_structure_srv(&self, tlas: &Buffer) -> Result<Descriptor> {
        let descriptor = self.descriptor(&self.descriptors.resources)?;
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
            Shader4ComponentMapping: DEFAULT_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                    Location: tlas.gpu_address(),
                },
            },
        };
        // SAFETY: acceleration structure views take no resource, only the GPU address.
        unsafe {
            self.raw.CreateShaderResourceView(
                None::<&ID3D12Resource>,
                Some(&desc),
                descriptor.cpu(),
            );
        }
        Ok(descriptor)
    }

    /// A sampler in the bindless sampler heap (`SamplerDescriptorHeap[index]`).
    pub fn create_sampler(&self, filter: Filter, address: AddressMode) -> Result<Descriptor> {
        let descriptor = self.descriptor(&self.descriptors.samplers)?;
        let mode: D3D12_TEXTURE_ADDRESS_MODE = match address {
            AddressMode::Wrap => D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressMode::Clamp => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        };
        let desc = D3D12_SAMPLER_DESC {
            Filter: match filter {
                Filter::Point => D3D12_FILTER_MIN_MAG_MIP_POINT,
                Filter::Linear => D3D12_FILTER_MIN_MAG_MIP_LINEAR,
                Filter::Anisotropic => {
                    windows::Win32::Graphics::Direct3D12::D3D12_FILTER_ANISOTROPIC
                }
            },
            AddressU: mode,
            AddressV: mode,
            AddressW: mode,
            MipLODBias: 0.0,
            MaxAnisotropy: if filter == Filter::Anisotropic { 16 } else { 1 },
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
        };
        // SAFETY: valid descriptor and destination handle in our heap.
        unsafe { self.raw.CreateSampler(&desc, descriptor.cpu()) };
        Ok(descriptor)
    }

    /// A render target view of a texture created with `render_target` usage.
    pub fn create_render_target_view(&self, texture: &Texture) -> Result<RenderTargetView> {
        if !texture.usage().render_target {
            return Err(RhiError::Api {
                call: "render target view",
                code: 0,
                message: "the texture was not created as a render target".to_owned(),
            });
        }
        let descriptor = self.descriptor(&self.descriptors.render_targets)?;
        let desc = D3D12_RENDER_TARGET_VIEW_DESC {
            Format: dxgi_format(texture.format()),
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_RTV {
                    MipSlice: 0,
                    PlaneSlice: 0,
                },
            },
        };
        // SAFETY: valid resource, descriptor and destination handle in our heap.
        unsafe {
            self.raw
                .CreateRenderTargetView(texture.raw(), Some(&desc), descriptor.cpu());
        }
        Ok(RenderTargetView {
            descriptor,
            size: texture.size(),
            format: texture.format(),
        })
    }

    /// A depth-stencil view of a texture created with `depth_stencil` usage.
    pub fn create_depth_stencil_view(&self, texture: &Texture) -> Result<DepthStencilView> {
        if !texture.usage().depth_stencil {
            return Err(RhiError::Api {
                call: "depth stencil view",
                code: 0,
                message: "the texture was not created as a depth buffer".to_owned(),
            });
        }
        let descriptor = self.descriptor(&self.descriptors.depth_stencils)?;
        let desc = windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: dxgi_format(texture.format()),
            ViewDimension: windows::Win32::Graphics::Direct3D12::D3D12_DSV_DIMENSION_TEXTURE2D,
            Flags: windows::Win32::Graphics::Direct3D12::D3D12_DSV_FLAG_NONE,
            Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                Texture2D: windows::Win32::Graphics::Direct3D12::D3D12_TEX2D_DSV { MipSlice: 0 },
            },
        };
        // SAFETY: valid resource, descriptor and destination handle in our heap.
        unsafe {
            self.raw
                .CreateDepthStencilView(texture.raw(), Some(&desc), descriptor.cpu());
        }
        Ok(DepthStencilView {
            descriptor,
            size: texture.size(),
        })
    }

    /// Descriptors in use per heap (diagnostics, leak tests).
    pub fn descriptor_usage(&self) -> DescriptorUsage {
        DescriptorUsage {
            resources: self.descriptors.resources.in_use(),
            samplers: self.descriptors.samplers.in_use(),
            render_targets: self.descriptors.render_targets.in_use(),
        }
    }
}
