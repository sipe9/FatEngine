//! Buffers and textures: placed resources (gpu-allocator) with Enhanced Barrier layouts.
//!
//! Dropping a buffer or texture never frees memory the GPU may still use: the resource and its
//! heap range are retired and released once every queue has passed the work submitted so far.

use std::sync::Arc;

use fe_rhi::{Format, MemoryKind, Result, TextureLayout, TextureUsage};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_UNDEFINED,
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RANGE, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAG_RAYTRACING_ACCELERATION_STRUCTURE,
    D3D12_RESOURCE_FLAGS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    ID3D12Device10, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_BC4_UNORM, DXGI_FORMAT_BC5_UNORM,
    DXGI_FORMAT_BC7_UNORM, DXGI_FORMAT_BC7_UNORM_SRGB, DXGI_FORMAT_R8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_UINT,
    DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};

use crate::device::Shared;
use crate::memory::{Memory, Placed};
use crate::util::{api, set_name};

pub(crate) const fn dxgi_format(format: Format) -> DXGI_FORMAT {
    match format {
        Format::Bgra8Unorm => DXGI_FORMAT_B8G8R8A8_UNORM,
        Format::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
        Format::Rgba8UnormSrgb => DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        Format::R8Unorm => DXGI_FORMAT_R8_UNORM,
        Format::R32Uint => DXGI_FORMAT_R32_UINT,
        Format::Rg32Uint => DXGI_FORMAT_R32G32_UINT,
        Format::R32Float => DXGI_FORMAT_R32_FLOAT,
        Format::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
        Format::Rgba32Float => DXGI_FORMAT_R32G32B32A32_FLOAT,
        Format::Rgba32Uint => windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32A32_UINT,
        Format::Rgb10A2Unorm => {
            windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R10G10B10A2_UNORM
        }
        Format::D32Float => windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT,
        Format::Bc4Unorm => DXGI_FORMAT_BC4_UNORM,
        Format::Bc5Unorm => DXGI_FORMAT_BC5_UNORM,
        Format::Bc7Unorm => DXGI_FORMAT_BC7_UNORM,
        Format::Bc7UnormSrgb => DXGI_FORMAT_BC7_UNORM_SRGB,
    }
}

/// The optimized clear value of a texture (depth buffers clear to [`fe_rhi::DEPTH_CLEAR`]).
pub(crate) fn clear_value(
    format: Format,
    usage: TextureUsage,
) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE> {
    usage
        .depth_stencil
        .then(|| windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE {
            Format: dxgi_format(format),
            Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE_0 {
                DepthStencil: windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VALUE {
                    Depth: fe_rhi::DEPTH_CLEAR,
                    Stencil: 0,
                },
            },
        })
}

/// A resource and its heap range, released when the retirement queue drops it.
#[derive(Debug)]
struct Owned {
    /// Allocated resources own their heap range; aliased ones only keep the resource alive.
    placed: Option<Placed>,
    memory: Option<Arc<Memory>>,
    mapped: bool,
    #[allow(
        dead_code,
        reason = "held so the retired resource is released after the GPU is done"
    )]
    aliased: Option<ID3D12Resource>,
}

impl Drop for Owned {
    fn drop(&mut self) {
        if let (Some(placed), Some(memory)) = (self.placed.take(), &self.memory) {
            if self.mapped {
                let written = D3D12_RANGE { Begin: 0, End: 0 };
                // SAFETY: mapped at creation; nothing reads the mapping any more.
                unsafe { placed.raw().Unmap(0, Some(&raw const written)) };
            }
            memory.free(placed);
        }
    }
}

/// Descriptor and memory kind of a buffer.
pub(crate) fn buffer_desc(size: u64, kind: BufferKind) -> (D3D12_RESOURCE_DESC, MemoryKind) {
    let (memory_kind, flags) = match kind {
        // GPU-local buffers are writable from shaders (UAV).
        BufferKind::Memory(MemoryKind::Gpu) => {
            (MemoryKind::Gpu, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        }
        BufferKind::Memory(m) => (m, D3D12_RESOURCE_FLAG_NONE),
        BufferKind::AccelerationStructure => (
            MemoryKind::Gpu,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                | D3D12_RESOURCE_FLAG_RAYTRACING_ACCELERATION_STRUCTURE,
        ),
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
    };
    (desc, memory_kind)
}

/// Descriptor of a single-mip 2D texture.
pub(crate) fn texture_desc(
    width: u32,
    height: u32,
    format: Format,
    usage: TextureUsage,
) -> D3D12_RESOURCE_DESC {
    texture_desc_mips(width, height, 1, format, usage)
}

/// Descriptor of a 2D texture with `mip_levels` mips.
pub(crate) fn texture_desc_mips(
    width: u32,
    height: u32,
    mip_levels: u32,
    format: Format,
    usage: TextureUsage,
) -> D3D12_RESOURCE_DESC {
    let mut flags = D3D12_RESOURCE_FLAGS(0);
    if usage.render_target {
        flags |= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    }
    if usage.storage {
        flags |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    }
    let mut dxgi = dxgi_format(format);
    if usage.depth_stencil {
        flags |= windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        if usage.sampled {
            // Typeless, so it can be viewed as depth (DSV) and as R32_FLOAT (SRV).
            dxgi = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS;
        } else {
            flags |= windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
        }
    }
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(width.max(1)),
        Height: height.max(1),
        DepthOrArraySize: 1,
        MipLevels: mip_levels.clamp(1, u32::from(u16::MAX)) as u16,
        Format: dxgi,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
    }
}

/// What kind of buffer to create.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BufferKind {
    Memory(MemoryKind),
    /// GPU-local acceleration structure storage (results of BLAS/TLAS builds).
    AccelerationStructure,
}

/// A buffer. Upload and readback buffers stay mapped for their whole life.
#[derive(Debug)]
pub struct Buffer {
    raw: ID3D12Resource,
    owned: Option<Owned>,
    shared: Arc<Shared>,
    size: u64,
    memory: MemoryKind,
    gpu_address: u64,
    /// CPU address of the mapping (null for GPU-local buffers).
    mapped: *mut u8,
}

// SAFETY: the resource is thread-safe COM; the mapping is plain memory owned by the buffer and
// only reachable through `&self` (read) / `&mut self` (write).
unsafe impl Send for Buffer {}
// SAFETY: as above.
unsafe impl Sync for Buffer {}

impl Buffer {
    pub(crate) fn create(
        shared: &Arc<Shared>,
        memory: &Arc<Memory>,
        size: u64,
        kind: BufferKind,
        name: &str,
    ) -> Result<Buffer> {
        let (desc, memory_kind) = buffer_desc(size, kind);
        let size = desc.Width;
        let placed = memory.create(
            &desc,
            memory_kind,
            D3D12_BARRIER_LAYOUT_UNDEFINED,
            None,
            name,
        )?;
        let raw = placed.raw().clone();
        set_name(&raw, name);
        let mapped: *mut u8 = if memory_kind == MemoryKind::Gpu {
            std::ptr::null_mut()
        } else {
            let mut ptr = std::ptr::null_mut();
            // Upload: the CPU reads nothing (empty read range). Readback: everything.
            let read = D3D12_RANGE { Begin: 0, End: 0 };
            let read_range = (memory_kind == MemoryKind::Upload).then_some(&raw const read);
            // SAFETY: a CPU-visible buffer; `ptr` receives the mapping, unmapped when retired.
            let result = unsafe { raw.Map(0, read_range, Some(&mut ptr)) };
            if let Err(e) = result {
                memory.free(placed);
                return Err(api("ID3D12Resource::Map")(e));
            }
            ptr.cast()
        };
        // SAFETY: plain query on a buffer resource.
        let gpu_address = unsafe { raw.GetGPUVirtualAddress() };
        Ok(Buffer {
            raw,
            owned: Some(Owned {
                placed: Some(placed),
                memory: Some(Arc::clone(memory)),
                mapped: !mapped.is_null(),
                aliased: None,
            }),
            shared: Arc::clone(shared),
            size,
            memory: memory_kind,
            gpu_address,
            mapped,
        })
    }

    /// A GPU-local buffer placed in shared (aliased) transient memory.
    pub(crate) fn aliased(shared: &Arc<Shared>, raw: ID3D12Resource, size: u64) -> Buffer {
        // SAFETY: plain query on a buffer resource.
        let gpu_address = unsafe { raw.GetGPUVirtualAddress() };
        Buffer {
            owned: Some(Owned {
                placed: None,
                memory: None,
                mapped: false,
                aliased: Some(raw.clone()),
            }),
            raw,
            shared: Arc::clone(shared),
            size,
            memory: MemoryKind::Gpu,
            gpu_address,
            mapped: std::ptr::null_mut(),
        }
    }

    pub fn raw(&self) -> &ID3D12Resource {
        &self.raw
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn memory(&self) -> MemoryKind {
        self.memory
    }

    /// GPU virtual address (root descriptors, indirect arguments, acceleration structures).
    pub fn gpu_address(&self) -> u64 {
        self.gpu_address
    }

    /// The mapped bytes of an upload buffer, for writing. Do not write while the GPU may still
    /// read this range (wait for the fence of the work that used it).
    ///
    /// # Panics
    /// If the buffer is not an upload buffer.
    pub fn upload_mut(&mut self) -> &mut [u8] {
        assert_eq!(self.memory, MemoryKind::Upload, "not an upload buffer");
        // SAFETY: `mapped` covers `size` bytes for the buffer's life; `&mut self` is exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.mapped, self.size as usize) }
    }

    /// The mapped bytes of a readback buffer. Read only after the fence of the work that wrote
    /// it has completed.
    ///
    /// # Panics
    /// If the buffer is not a readback buffer.
    pub fn readback(&self) -> &[u8] {
        assert_eq!(self.memory, MemoryKind::Readback, "not a readback buffer");
        // SAFETY: `mapped` covers `size` bytes for the buffer's life.
        unsafe { std::slice::from_raw_parts(self.mapped, self.size as usize) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        if let Some(owned) = self.owned.take() {
            self.shared.retire(owned);
        }
    }
}

/// A 2D texture (single slice; one or more mips).
#[derive(Debug)]
pub struct Texture {
    raw: ID3D12Resource,
    /// `None` for textures the engine does not own (swapchain images): released immediately.
    owned: Option<(Owned, Arc<Shared>)>,
    width: u32,
    height: u32,
    mip_levels: u32,
    format: Format,
    usage: TextureUsage,
    initial_layout: TextureLayout,
}

impl Texture {
    pub(crate) fn create_2d(
        shared: &Arc<Shared>,
        memory: &Arc<Memory>,
        (width, height, mip_levels): (u32, u32, u32),
        format: Format,
        usage: TextureUsage,
        name: &str,
    ) -> Result<Texture> {
        let (width, height) = (width.max(1), height.max(1));
        let mip_levels = mip_levels.max(1);
        let desc = texture_desc_mips(width, height, mip_levels, format, usage);
        // Placed render-target / UAV textures must be initialized by a discarding barrier
        // before first use, so they start undefined; copy/sample-only textures start common.
        let (layout, initial_layout) =
            if usage.render_target || usage.storage || usage.depth_stencil {
                (D3D12_BARRIER_LAYOUT_UNDEFINED, TextureLayout::Undefined)
            } else {
                (D3D12_BARRIER_LAYOUT_COMMON, TextureLayout::Present)
            };
        let clear = clear_value(format, usage);
        let placed = memory.create(&desc, MemoryKind::Gpu, layout, clear.as_ref(), name)?;
        let raw = placed.raw().clone();
        set_name(&raw, name);
        Ok(Texture {
            raw,
            owned: Some((
                Owned {
                    placed: Some(placed),
                    memory: Some(Arc::clone(memory)),
                    mapped: false,
                    aliased: None,
                },
                Arc::clone(shared),
            )),
            width,
            height,
            mip_levels,
            format,
            usage,
            initial_layout,
        })
    }

    /// A texture placed in shared (aliased) transient memory; starts `Undefined`.
    pub(crate) fn aliased(
        shared: &Arc<Shared>,
        raw: ID3D12Resource,
        width: u32,
        height: u32,
        format: Format,
        usage: TextureUsage,
    ) -> Texture {
        Texture {
            owned: Some((
                Owned {
                    placed: None,
                    memory: None,
                    mapped: false,
                    aliased: Some(raw.clone()),
                },
                Arc::clone(shared),
            )),
            raw,
            width,
            height,
            mip_levels: 1,
            format,
            usage,
            initial_layout: TextureLayout::Undefined,
        }
    }

    /// Wraps a resource the engine does not own (swapchain images).
    pub(crate) fn wrap(raw: ID3D12Resource, width: u32, height: u32, format: Format) -> Texture {
        Texture {
            raw,
            owned: None,
            width,
            height,
            mip_levels: 1,
            format,
            usage: TextureUsage {
                render_target: true,
                ..TextureUsage::default()
            },
            initial_layout: TextureLayout::Present,
        }
    }

    pub fn raw(&self) -> &ID3D12Resource {
        &self.raw
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Mips, from the full-size mip 0 down.
    pub fn mip_levels(&self) -> u32 {
        self.mip_levels
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn usage(&self) -> TextureUsage {
        self.usage
    }

    /// Layout of a new texture: `Undefined` for render-target/storage textures (the first
    /// barrier discards), `Present` (common) otherwise.
    pub fn initial_layout(&self) -> TextureLayout {
        self.initial_layout
    }
}

impl Drop for Texture {
    fn drop(&mut self) {
        if let Some((owned, shared)) = self.owned.take() {
            shared.retire(owned);
        }
    }
}

/// Layout of a texture's pixels in a buffer, as the GPU copies them (rows 256-byte aligned).
#[derive(Debug, Clone, Copy)]
pub struct Footprint {
    pub(crate) raw: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    /// The texture mip (subresource) the footprint describes.
    pub mip: u32,
    /// Bytes from one row to the next in the buffer.
    pub row_pitch: u32,
    pub rows: u32,
    /// Meaningful bytes per row (a row of texels, or of 4×4 blocks).
    pub row_bytes: u32,
    /// Buffer size needed.
    pub total_bytes: u64,
}

/// Alignment of a footprint's offset in its buffer (D3D12 texture data placement).
pub const FOOTPRINT_ALIGNMENT: u64 = 512;

impl Footprint {
    /// The same layout starting `offset` bytes into the buffer (a multiple of
    /// [`FOOTPRINT_ALIGNMENT`]), to copy several mips from one buffer.
    pub fn at(mut self, offset: u64) -> Footprint {
        assert!(
            offset.is_multiple_of(FOOTPRINT_ALIGNMENT),
            "footprint offset {offset} is not {FOOTPRINT_ALIGNMENT}-byte aligned"
        );
        self.raw.Offset = offset;
        self
    }

    /// Byte offset of the footprint in its buffer.
    pub fn offset(&self) -> u64 {
        self.raw.Offset
    }

    /// The copy layout of a `width` × `height` region of mip 0 of a `format` texture (a
    /// multiple of 4 for block-compressed formats), at offset 0: rows of texels or of 4×4
    /// blocks, each starting on a 256-byte boundary. Used with
    /// [`crate::CommandList::copy_buffer_to_texture_at`] (virtual texture tiles into an atlas).
    pub fn region(format: Format, width: u32, height: u32) -> Footprint {
        let (row_bytes, rows) = if format.is_block_compressed() {
            assert!(
                width.is_multiple_of(4) && height.is_multiple_of(4),
                "a {width}x{height} region of a block-compressed format"
            );
            (width / 4 * format.bytes_per_element(), height / 4)
        } else {
            (width * format.bytes_per_element(), height)
        };
        let row_pitch = row_bytes.next_multiple_of(256);
        Footprint {
            raw: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: windows::Win32::Graphics::Direct3D12::D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: dxgi_format(format),
                    Width: width,
                    Height: height,
                    Depth: 1,
                    RowPitch: row_pitch,
                },
            },
            mip: 0,
            row_pitch,
            rows,
            row_bytes,
            total_bytes: u64::from(row_pitch) * u64::from(rows - 1) + u64::from(row_bytes),
        }
    }
}

pub(crate) fn footprint(device: &ID3D12Device10, texture: &Texture) -> Footprint {
    footprint_mip(device, texture, 0)
}

/// The copy layout of mip `mip` (block-compressed formats: rows of 4×4 blocks).
pub(crate) fn footprint_mip(device: &ID3D12Device10, texture: &Texture, mip: u32) -> Footprint {
    assert!(
        mip < texture.mip_levels,
        "mip {mip} of a {}-mip texture",
        texture.mip_levels
    );
    // SAFETY: plain query on a valid resource.
    let desc = unsafe { texture.raw.GetDesc() };
    let mut layout = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut rows = 0u32;
    let mut row_bytes = 0u64;
    let mut total = 0u64;
    // SAFETY: valid descriptor and out-pointers for exactly one subresource.
    unsafe {
        device.GetCopyableFootprints(
            &desc,
            mip,
            1,
            0,
            Some(&mut layout),
            Some(&mut rows),
            Some(&mut row_bytes),
            Some(&mut total),
        );
    }
    Footprint {
        raw: layout,
        mip,
        row_pitch: layout.Footprint.RowPitch,
        rows,
        row_bytes: row_bytes as u32,
        total_bytes: total,
    }
}
