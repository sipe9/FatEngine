//! Buffers and textures (committed resources, Enhanced Barriers layouts).

use crate::util::{api, set_name};
use fe_rhi::{Format, MemoryKind, Result, RhiError};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_LAYOUT, D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_UNDEFINED,
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE, D3D12_HEAP_TYPE_DEFAULT,
    D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD, D3D12_MIP_REGION,
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RANGE, D3D12_RESOURCE_DESC1,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN, ID3D12Device10, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};

pub(crate) const fn dxgi_format(format: Format) -> DXGI_FORMAT {
    match format {
        Format::Bgra8Unorm => DXGI_FORMAT_B8G8R8A8_UNORM,
        Format::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
    }
}

fn heap(kind: D3D12_HEAP_TYPE) -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: kind,
        ..Default::default()
    }
}

/// A buffer. Upload and readback buffers stay mapped for their whole life.
#[derive(Debug)]
pub struct Buffer {
    raw: ID3D12Resource,
    size: u64,
    memory: MemoryKind,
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
        device: &ID3D12Device10,
        size: u64,
        memory: MemoryKind,
        name: &str,
    ) -> Result<Buffer> {
        let size = size.max(1);
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            // GPU-local buffers are writable from shaders (UAV); views come with M2.4.
            Flags: if memory == MemoryKind::Gpu {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
        };
        let heap_type = match memory {
            MemoryKind::Gpu => D3D12_HEAP_TYPE_DEFAULT,
            MemoryKind::Upload => D3D12_HEAP_TYPE_UPLOAD,
            MemoryKind::Readback => D3D12_HEAP_TYPE_READBACK,
        };
        let raw = create_committed(device, heap_type, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED)?;
        set_name(&raw, name);
        let mapped = if memory == MemoryKind::Gpu {
            std::ptr::null_mut()
        } else {
            let mut ptr = std::ptr::null_mut();
            // Upload: the CPU reads nothing (empty read range). Readback: everything.
            let read = D3D12_RANGE { Begin: 0, End: 0 };
            let read_range = (memory == MemoryKind::Upload).then_some(&raw const read);
            // SAFETY: a CPU-visible buffer; `ptr` receives the mapping, unmapped in Drop.
            unsafe { raw.Map(0, read_range, Some(&mut ptr)) }
                .map_err(api("ID3D12Resource::Map"))?;
            ptr.cast()
        };
        Ok(Buffer {
            raw,
            size,
            memory,
            mapped,
        })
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

    /// GPU virtual address (root descriptors, indirect arguments).
    pub fn gpu_address(&self) -> u64 {
        // SAFETY: plain query on a buffer resource.
        unsafe { self.raw.GetGPUVirtualAddress() }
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
        if !self.mapped.is_null() {
            let written = D3D12_RANGE { Begin: 0, End: 0 };
            // SAFETY: mapped in `create`; nothing uses the mapping after this.
            unsafe { self.raw.Unmap(0, Some(&raw const written)) };
        }
    }
}

/// A 2D texture (single mip, single slice for now).
#[derive(Debug)]
pub struct Texture {
    raw: ID3D12Resource,
    width: u32,
    height: u32,
    format: Format,
}

impl Texture {
    pub(crate) fn create_2d(
        device: &ID3D12Device10,
        width: u32,
        height: u32,
        format: Format,
        name: &str,
    ) -> Result<Texture> {
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(width.max(1)),
            Height: height.max(1),
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: dxgi_format(format),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
        };
        let raw = create_committed(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            &desc,
            D3D12_BARRIER_LAYOUT_COMMON,
        )?;
        set_name(&raw, name);
        Ok(Texture {
            raw,
            width: width.max(1),
            height: height.max(1),
            format,
        })
    }

    /// Wraps an existing resource (swapchain images).
    pub(crate) fn wrap(raw: ID3D12Resource, width: u32, height: u32, format: Format) -> Texture {
        Texture {
            raw,
            width,
            height,
            format,
        }
    }

    pub fn raw(&self) -> &ID3D12Resource {
        &self.raw
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn format(&self) -> Format {
        self.format
    }
}

/// Layout of a texture's pixels in a buffer, as the GPU copies them (rows 256-byte aligned).
#[derive(Debug, Clone, Copy)]
pub struct Footprint {
    pub(crate) raw: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    /// Bytes from one row to the next in the buffer.
    pub row_pitch: u32,
    pub rows: u32,
    /// Meaningful bytes per row (`width * bytes_per_pixel`).
    pub row_bytes: u32,
    /// Buffer size needed.
    pub total_bytes: u64,
}

pub(crate) fn footprint(device: &ID3D12Device10, texture: &Texture) -> Footprint {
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
            0,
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
        row_pitch: layout.Footprint.RowPitch,
        rows,
        row_bytes: row_bytes as u32,
        total_bytes: total,
    }
}

fn create_committed(
    device: &ID3D12Device10,
    heap_type: D3D12_HEAP_TYPE,
    desc: &D3D12_RESOURCE_DESC1,
    layout: D3D12_BARRIER_LAYOUT,
) -> Result<ID3D12Resource> {
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: valid heap properties and descriptor; out-parameter resource.
    unsafe {
        device.CreateCommittedResource3(
            &heap(heap_type),
            D3D12_HEAP_FLAG_NONE,
            desc,
            layout,
            None,
            None,
            None,
            &mut resource,
        )
    }
    .map_err(api("ID3D12Device10::CreateCommittedResource3"))?;
    resource.ok_or_else(|| RhiError::Api {
        call: "ID3D12Device10::CreateCommittedResource3",
        code: 0,
        message: "no resource returned".to_owned(),
    })
}
