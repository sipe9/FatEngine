//! Command lists: pooled allocators per queue, Enhanced Barriers, pipelines and root
//! constants, draws/dispatches, copies, PIX events and timestamps.

use std::mem::ManuallyDrop;

use fe_gpu_types::{GpuStruct, bytes_of};
use fe_rhi::{BufferAccess, QueueKind, TextureLayout};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_ACCESS, D3D12_BARRIER_ACCESS_CONSTANT_BUFFER, D3D12_BARRIER_ACCESS_COPY_DEST,
    D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT,
    D3D12_BARRIER_ACCESS_NO_ACCESS, D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
    D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
    D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0,
    D3D12_BARRIER_LAYOUT, D3D12_BARRIER_LAYOUT_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_SOURCE,
    D3D12_BARRIER_LAYOUT_PRESENT, D3D12_BARRIER_LAYOUT_RENDER_TARGET,
    D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_UNDEFINED,
    D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, D3D12_BARRIER_SUBRESOURCE_RANGE, D3D12_BARRIER_SYNC,
    D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_ALL_SHADING,
    D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE, D3D12_BARRIER_SYNC_COPY,
    D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
    D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO,
    D3D12_BARRIER_SYNC_EXECUTE_INDIRECT, D3D12_BARRIER_SYNC_NONE, D3D12_BARRIER_SYNC_RENDER_TARGET,
    D3D12_BARRIER_TYPE_BUFFER, D3D12_BARRIER_TYPE_TEXTURE, D3D12_BUFFER_BARRIER,
    D3D12_QUERY_TYPE_TIMESTAMP, D3D12_TEXTURE_BARRIER, D3D12_TEXTURE_BARRIER_FLAG_DISCARD,
    D3D12_TEXTURE_BARRIER_FLAG_NONE, D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    D3D12_VIEWPORT, ID3D12CommandAllocator, ID3D12GraphicsCommandList7, ID3D12Resource,
};

use crate::descriptors::RenderTargetView;
use crate::device::OpenList;
use crate::pipeline::{
    ComputePipeline, GraphicsPipeline, ROOT_CONSTANT_DWORDS, ROOT_CONSTANTS, ROOT_FRAME_CBV,
};
use crate::query::TimestampPool;
use crate::resource::{Buffer, Footprint, Texture};
use crate::util::wide;

/// (sync, access, layout) of a texture in `layout`, on either side of a barrier.
const fn texture_state(
    layout: TextureLayout,
) -> (
    D3D12_BARRIER_SYNC,
    D3D12_BARRIER_ACCESS,
    D3D12_BARRIER_LAYOUT,
) {
    match layout {
        TextureLayout::Undefined => (
            D3D12_BARRIER_SYNC_NONE,
            D3D12_BARRIER_ACCESS_NO_ACCESS,
            D3D12_BARRIER_LAYOUT_UNDEFINED,
        ),
        TextureLayout::Present => (
            D3D12_BARRIER_SYNC_NONE,
            D3D12_BARRIER_ACCESS_NO_ACCESS,
            D3D12_BARRIER_LAYOUT_PRESENT,
        ),
        TextureLayout::CopySource => (
            D3D12_BARRIER_SYNC_COPY,
            D3D12_BARRIER_ACCESS_COPY_SOURCE,
            D3D12_BARRIER_LAYOUT_COPY_SOURCE,
        ),
        TextureLayout::CopyDest => (
            D3D12_BARRIER_SYNC_COPY,
            D3D12_BARRIER_ACCESS_COPY_DEST,
            D3D12_BARRIER_LAYOUT_COPY_DEST,
        ),
        TextureLayout::RenderTarget => (
            D3D12_BARRIER_SYNC_RENDER_TARGET,
            D3D12_BARRIER_ACCESS_RENDER_TARGET,
            D3D12_BARRIER_LAYOUT_RENDER_TARGET,
        ),
        TextureLayout::ShaderResource => (
            D3D12_BARRIER_SYNC_ALL_SHADING,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
        ),
        TextureLayout::UnorderedAccess => (
            D3D12_BARRIER_SYNC_ALL_SHADING,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
        ),
        TextureLayout::DepthWrite => (
            windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_DEPTH_STENCIL,
            windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE,
            windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
        ),
    }
}

/// (sync, access) of a buffer in `access`, on either side of a barrier.
fn buffer_state(access: BufferAccess) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS) {
    match access {
        BufferAccess::None => (D3D12_BARRIER_SYNC_NONE, D3D12_BARRIER_ACCESS_NO_ACCESS),
        BufferAccess::CopySource => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_SOURCE),
        BufferAccess::CopyDest => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_DEST),
        BufferAccess::ShaderRead => (
            D3D12_BARRIER_SYNC_ALL_SHADING,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER,
        ),
        BufferAccess::UnorderedAccess => (
            D3D12_BARRIER_SYNC_ALL_SHADING,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        ),
        BufferAccess::IndirectArgument => (
            D3D12_BARRIER_SYNC_EXECUTE_INDIRECT,
            D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT,
        ),
        BufferAccess::IndexBuffer => (
            windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_INDEX_INPUT,
            windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_ACCESS_INDEX_BUFFER,
        ),
        BufferAccess::AccelerationStructureWrite => (
            D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
                | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
            D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
        ),
        BufferAccess::AccelerationStructureRead => (
            D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
                | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
                | D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO
                | D3D12_BARRIER_SYNC_ALL_SHADING,
            D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
        ),
        BufferAccess::AccelerationStructurePostbuild => (
            D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        ),
        BufferAccess::AccelerationStructureScratch => (
            D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        ),
    }
}

/// A borrowed resource pointer for D3D12 structs that hold one without owning a reference.
///
/// # Safety
/// The returned value must not be dropped as an owned interface and must not outlive
/// `resource` (callers keep it inside a struct passed to an API call within the borrow).
unsafe fn borrowed(resource: &ID3D12Resource) -> ManuallyDrop<Option<ID3D12Resource>> {
    // SAFETY: bit-copies the interface pointer without AddRef; `ManuallyDrop` prevents the
    // matching Release (caller contract).
    unsafe { std::mem::transmute_copy(resource) }
}

/// Which pipeline type root constants go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bound {
    Compute,
    Graphics,
}

/// Root constants could not be set from a struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstantsError(pub String);

/// A command list being recorded. Get one from [`crate::Device::command_list`] and hand it
/// back with [`crate::Device::submit`]. Graphics and compute lists come with the bindless
/// descriptor heaps and the universal root signature bound.
#[derive(Debug)]
pub struct CommandList {
    pub(crate) kind: QueueKind,
    pub(crate) allocator: ID3D12CommandAllocator,
    pub(crate) list: ID3D12GraphicsCommandList7,
    bound: Option<Bound>,
    /// Keeps objects dropped during recording alive until this list's work is done.
    open: OpenList,
}

impl CommandList {
    pub(crate) fn new(
        kind: QueueKind,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList7,
        open: OpenList,
    ) -> CommandList {
        CommandList {
            kind,
            allocator,
            list,
            bound: None,
            open,
        }
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        QueueKind,
        ID3D12CommandAllocator,
        ID3D12GraphicsCommandList7,
        OpenList,
    ) {
        (self.kind, self.allocator, self.list, self.open)
    }

    pub fn kind(&self) -> QueueKind {
        self.kind
    }

    pub fn raw(&self) -> &ID3D12GraphicsCommandList7 {
        &self.list
    }

    /// Transitions a whole texture between layouts (Enhanced Barriers). From `Undefined` the
    /// previous contents are discarded (required for first use of render targets).
    pub fn texture_barrier(&mut self, texture: &Texture, from: TextureLayout, to: TextureLayout) {
        let (sync_before, access_before, layout_before) = texture_state(from);
        let (sync_after, access_after, layout_after) = texture_state(to);
        let barrier = D3D12_TEXTURE_BARRIER {
            SyncBefore: sync_before,
            SyncAfter: sync_after,
            AccessBefore: access_before,
            AccessAfter: access_after,
            LayoutBefore: layout_before,
            LayoutAfter: layout_after,
            // SAFETY: the struct lives only for the Barrier call below, within the borrow.
            pResource: unsafe { borrowed(texture.raw()) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE {
                IndexOrFirstMipLevel: 0xFFFF_FFFF, // all subresources
                ..Default::default()
            },
            Flags: if from == TextureLayout::Undefined {
                D3D12_TEXTURE_BARRIER_FLAG_DISCARD
            } else {
                D3D12_TEXTURE_BARRIER_FLAG_NONE
            },
        };
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pTextureBarriers: &raw const barrier,
            },
        };
        // SAFETY: a recording list; `barrier` outlives the call.
        unsafe { self.list.Barrier(&[group]) };
    }

    /// First use of an aliased (transient) texture: waits for all earlier GPU work (the
    /// previous occupant of the memory), discards the old contents and enters `to`.
    pub fn texture_barrier_aliased(&mut self, texture: &Texture, to: TextureLayout) {
        let (sync_after, access_after, layout_after) = texture_state(to);
        let barrier = D3D12_TEXTURE_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: sync_after,
            AccessBefore: D3D12_BARRIER_ACCESS_NO_ACCESS,
            AccessAfter: access_after,
            LayoutBefore: D3D12_BARRIER_LAYOUT_UNDEFINED,
            LayoutAfter: layout_after,
            // SAFETY: the struct lives only for the Barrier call below, within the borrow.
            pResource: unsafe { borrowed(texture.raw()) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE {
                IndexOrFirstMipLevel: 0xFFFF_FFFF,
                ..Default::default()
            },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_DISCARD,
        };
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pTextureBarriers: &raw const barrier,
            },
        };
        // SAFETY: a recording list; `barrier` outlives the call.
        unsafe { self.list.Barrier(&[group]) };
    }

    /// First use of an aliased (transient) buffer: waits for all earlier GPU work, then
    /// enters `to`.
    pub fn buffer_barrier_aliased(&mut self, buffer: &Buffer, to: BufferAccess) {
        let (sync_after, access_after) = buffer_state(to);
        let barrier = D3D12_BUFFER_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: sync_after,
            AccessBefore: D3D12_BARRIER_ACCESS_NO_ACCESS,
            AccessAfter: access_after,
            // SAFETY: the struct lives only for the Barrier call below, within the borrow.
            pResource: unsafe { borrowed(buffer.raw()) },
            Offset: 0,
            Size: u64::MAX,
        };
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pBufferBarriers: &raw const barrier,
            },
        };
        // SAFETY: a recording list; `barrier` outlives the call.
        unsafe { self.list.Barrier(&[group]) };
    }

    /// Synchronizes a whole buffer between two kinds of access (Enhanced Barriers). Use
    /// `UnorderedAccess → UnorderedAccess` between dependent shader writes.
    pub fn buffer_barrier(&mut self, buffer: &Buffer, from: BufferAccess, to: BufferAccess) {
        let (sync_before, access_before) = buffer_state(from);
        let (sync_after, access_after) = buffer_state(to);
        let barrier = D3D12_BUFFER_BARRIER {
            SyncBefore: sync_before,
            SyncAfter: sync_after,
            AccessBefore: access_before,
            AccessAfter: access_after,
            // SAFETY: the struct lives only for the Barrier call below, within the borrow.
            pResource: unsafe { borrowed(buffer.raw()) },
            Offset: 0,
            Size: u64::MAX,
        };
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pBufferBarriers: &raw const barrier,
            },
        };
        // SAFETY: a recording list; `barrier` outlives the call.
        unsafe { self.list.Barrier(&[group]) };
    }

    pub fn set_compute_pipeline(&mut self, pipeline: &ComputePipeline) {
        // SAFETY: recording list; the pipeline uses the bound universal root signature.
        unsafe { self.list.SetPipelineState(pipeline.raw()) };
        self.bound = Some(Bound::Compute);
    }

    pub fn set_graphics_pipeline(&mut self, pipeline: &GraphicsPipeline) {
        // SAFETY: as above.
        unsafe {
            self.list.SetPipelineState(pipeline.raw());
            if !pipeline.is_mesh() {
                self.list
                    .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            }
        }
        self.bound = Some(Bound::Graphics);
    }

    /// Sets the root constants (`ConstantBuffer<T> : register(b0)`) of the bound pipeline type
    /// from raw 32-bit values.
    ///
    /// # Panics
    /// More than [`ROOT_CONSTANT_DWORDS`] values, or no pipeline bound.
    pub fn set_constants_raw(&mut self, values: &[u32]) {
        assert!(
            values.len() <= ROOT_CONSTANT_DWORDS as usize,
            "{} root constants exceed the {ROOT_CONSTANT_DWORDS} available",
            values.len()
        );
        let bound = self
            .bound
            .expect("bind a pipeline before setting constants");
        // SAFETY: recording list; `values` outlives the call and fits the root parameter.
        unsafe {
            match bound {
                Bound::Compute => self.list.SetComputeRoot32BitConstants(
                    ROOT_CONSTANTS,
                    values.len() as u32,
                    values.as_ptr().cast(),
                    0,
                ),
                Bound::Graphics => self.list.SetGraphicsRoot32BitConstants(
                    ROOT_CONSTANTS,
                    values.len() as u32,
                    values.as_ptr().cast(),
                    0,
                ),
            }
        }
    }

    /// Sets the root constants from a GPU struct, checking that its structured-buffer layout
    /// is also valid constant-buffer layout (size, no vector across a 16-byte boundary).
    pub fn set_constants<T: GpuStruct>(&mut self, value: &T) -> Result<(), ConstantsError> {
        fe_gpu_types::check_constant_buffer_layout::<T>(ROOT_CONSTANT_DWORDS as usize * 4)
            .map_err(ConstantsError)?;
        let bytes = bytes_of(std::slice::from_ref(value));
        let words: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|w| u32::from_le_bytes(*w))
            .collect();
        self.set_constants_raw(&words);
        Ok(())
    }

    /// Binds per-frame constants (`ConstantBuffer<T> : register(b1)`), 256-byte aligned.
    pub fn set_frame_constants(&mut self, gpu_address: u64) {
        let bound = self
            .bound
            .expect("bind a pipeline before setting constants");
        // SAFETY: recording list; the address points at live constant data.
        unsafe {
            match bound {
                Bound::Compute => self
                    .list
                    .SetComputeRootConstantBufferView(ROOT_FRAME_CBV, gpu_address),
                Bound::Graphics => self
                    .list
                    .SetGraphicsRootConstantBufferView(ROOT_FRAME_CBV, gpu_address),
            }
        }
    }

    pub fn dispatch(&mut self, x: u32, y: u32, z: u32) {
        // SAFETY: recording list with a compute pipeline bound.
        unsafe { self.list.Dispatch(x, y, z) };
    }

    /// Binds `size` bytes of `buffer` from `offset` as the index buffer of indexed draws (the
    /// buffer is in `IndexBuffer` access).
    pub fn set_index_buffer(
        &mut self,
        buffer: &Buffer,
        offset: u64,
        size: u32,
        format: fe_rhi::IndexFormat,
    ) {
        let view = windows::Win32::Graphics::Direct3D12::D3D12_INDEX_BUFFER_VIEW {
            BufferLocation: buffer.gpu_address() + offset,
            SizeInBytes: size,
            Format: match format {
                fe_rhi::IndexFormat::U16 => {
                    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT
                }
                fe_rhi::IndexFormat::U32 => {
                    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT
                }
            },
        };
        // SAFETY: a recording graphics list; the view lies inside the buffer (caller).
        unsafe { self.list.IASetIndexBuffer(Some(&raw const view)) };
    }

    /// Draws `vertices` vertices × `instances` instances (vertex pulling; no vertex buffers).
    pub fn draw(&mut self, vertices: u32, instances: u32) {
        // SAFETY: recording list with a vertex graphics pipeline and render targets bound.
        unsafe { self.list.DrawInstanced(vertices, instances, 0, 0) };
    }

    /// Up to `max_commands` draws from `args` (at `offset`; layout of the signature). With
    /// `count`, the GPU-written `u32` there limits the number of draws. Indexed signatures
    /// need an index buffer bound ([`CommandList::set_index_buffer`]).
    pub fn draw_indirect(
        &mut self,
        signature: &crate::pipeline::CommandSignature,
        max_commands: u32,
        args: &Buffer,
        offset: u64,
        count: Option<(&Buffer, u64)>,
    ) {
        // SAFETY: recording list with a vertex graphics pipeline and targets bound; the
        // buffers are in IndirectArgument access (caller), the signature matches the root
        // signature bound at list creation.
        unsafe {
            self.list.ExecuteIndirect(
                signature.raw(),
                max_commands,
                args.raw(),
                offset,
                count.map(|(b, _)| b.raw()),
                count.map_or(0, |(_, o)| o),
            );
        }
    }

    pub fn dispatch_mesh(&mut self, x: u32, y: u32, z: u32) {
        // SAFETY: recording list with a mesh pipeline and render targets bound.
        unsafe { self.list.DispatchMesh(x, y, z) };
    }

    /// Binds render targets (in `RenderTarget` layout), optionally clears them, and sets the
    /// viewport and scissor to the first target's size.
    pub fn begin_render(&mut self, targets: &[&RenderTargetView], clear: Option<[f32; 4]>) {
        self.begin_render_depth(targets, clear, None, None);
    }

    /// Rasterization without render targets or depth (pixel shaders write UAVs only, like the
    /// visibility buffer): sets the viewport and scissor to `size`.
    pub fn begin_render_size(&mut self, size: (u32, u32)) {
        // SAFETY: recording list; no views are bound.
        unsafe {
            self.list.OMSetRenderTargets(0, None, false, None);
            self.list.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: size.0 as f32,
                Height: size.1 as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            self.list.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: size.0 as i32,
                bottom: size.1 as i32,
            }]);
        }
    }

    /// [`CommandList::begin_render`] with a depth buffer (in `DepthWrite` layout), optionally
    /// cleared to `clear_depth`. With no color targets, the viewport follows the depth buffer.
    pub fn begin_render_depth(
        &mut self,
        targets: &[&RenderTargetView],
        clear: Option<[f32; 4]>,
        depth: Option<&crate::descriptors::DepthStencilView>,
        clear_depth: Option<f32>,
    ) {
        let handles: Vec<_> = targets.iter().map(|t| t.descriptor.cpu()).collect();
        let (width, height) = targets
            .first()
            .map(|t| t.size)
            .or(depth.map(|d| d.size))
            .unwrap_or((1, 1));
        let depth_handle = depth.map(|d| d.descriptor.cpu());
        // SAFETY: recording list; handles are live views; slices outlive the calls.
        unsafe {
            self.list.OMSetRenderTargets(
                handles.len() as u32,
                (!handles.is_empty()).then_some(handles.as_ptr()),
                false,
                depth_handle.as_ref().map(std::ptr::from_ref),
            );
            if let Some(color) = clear {
                for handle in &handles {
                    self.list.ClearRenderTargetView(*handle, &color, None);
                }
            }
            if let (Some(handle), Some(value)) = (depth_handle, clear_depth) {
                self.list.ClearDepthStencilView(
                    handle,
                    windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAG_DEPTH,
                    value,
                    0,
                    None,
                );
            }
            self.list.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: width as f32,
                Height: height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            self.list.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            }]);
        }
    }

    /// Opens a named region for PIX, RenderDoc and DRED breadcrumbs (close with
    /// [`CommandList::end_event`]).
    pub fn begin_event(&mut self, name: &str) {
        let text = wide(name);
        // SAFETY: metadata 0 (PIX_EVENT_UNICODE_VERSION) = NUL-terminated UTF-16 payload of
        // the given byte size; the buffer outlives the call.
        unsafe {
            self.list
                .BeginEvent(0, Some(text.as_ptr().cast()), (text.len() * 2) as u32);
        }
    }

    pub fn end_event(&mut self) {
        // SAFETY: closes the region opened by `begin_event`.
        unsafe { self.list.EndEvent() };
    }

    /// Writes a GPU timestamp into query `index` of `pool`.
    pub fn write_timestamp(&mut self, pool: &TimestampPool, index: u32) {
        debug_assert!(index < pool.count());
        // SAFETY: recording list; valid heap and index.
        unsafe {
            self.list
                .EndQuery(&pool.heap, D3D12_QUERY_TYPE_TIMESTAMP, index);
        }
    }

    /// Copies timestamps `first..first + count` into the pool's readback buffer.
    pub fn resolve_timestamps(&mut self, pool: &TimestampPool, first: u32, count: u32) {
        debug_assert!(first + count <= pool.count());
        // SAFETY: recording list; destination offset is 8-byte aligned and in range.
        unsafe {
            self.list.ResolveQueryData(
                &pool.heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                first,
                count,
                pool.readback.raw(),
                u64::from(first) * 8,
            );
        }
    }

    /// Copies a buffer laid out per `footprint` (see [`crate::Device::footprint`]) into a
    /// texture in `CopyDest` layout.
    /// Copies buffer data laid out per `footprint` into mip `footprint.mip` of `dst`.
    pub fn copy_buffer_to_texture(&mut self, src: &Buffer, footprint: &Footprint, dst: &Texture) {
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: used only for the call below, within the borrow.
            pResource: unsafe { borrowed(dst.raw()) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: footprint.mip,
            },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { borrowed(src.raw()) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint.raw,
            },
        };
        // SAFETY: valid locations; the texture is in CopyDest layout (caller).
        unsafe {
            self.list
                .CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
        }
    }

    /// Copies buffer data laid out per `footprint` (a region, see [`Footprint::region`]) into
    /// mip `footprint.mip` of `dst` with its top-left corner at texel (`x`, `y`) (multiples of
    /// 4 for block-compressed formats).
    pub fn copy_buffer_to_texture_at(
        &mut self,
        src: &Buffer,
        footprint: &Footprint,
        dst: &Texture,
        x: u32,
        y: u32,
    ) {
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: used only for the call below, within the borrow.
            pResource: unsafe { borrowed(dst.raw()) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: footprint.mip,
            },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { borrowed(src.raw()) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint.raw,
            },
        };
        // SAFETY: valid locations; the region lies within the texture and it is in CopyDest
        // layout (caller).
        unsafe {
            self.list
                .CopyTextureRegion(&dst_loc, x, y, 0, &src_loc, None);
        }
    }

    /// Copies mip `footprint.mip` of a texture in `CopySource` layout into a buffer laid out
    /// per `footprint`.
    pub fn copy_texture_to_buffer(&mut self, src: &Texture, dst: &Buffer, footprint: &Footprint) {
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: used only for the call below, within the borrow.
            pResource: unsafe { borrowed(dst.raw()) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint.raw,
            },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { borrowed(src.raw()) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: footprint.mip,
            },
        };
        // SAFETY: valid locations; the texture is in CopySource layout (caller).
        unsafe {
            self.list
                .CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
        }
    }

    /// Copies `size` bytes between buffers (offsets 0). Upload sources and readback
    /// destinations need no barriers; GPU-local buffers must be synchronized by the caller.
    pub fn copy_buffer(&mut self, dst: &Buffer, src: &Buffer, size: u64) {
        self.copy_buffer_region(dst, 0, src, 0, size);
    }

    /// Copies `size` bytes from `src` at `src_offset` to `dst` at `dst_offset`.
    pub fn copy_buffer_region(
        &mut self,
        dst: &Buffer,
        dst_offset: u64,
        src: &Buffer,
        src_offset: u64,
        size: u64,
    ) {
        debug_assert!(dst_offset + size <= dst.size() && src_offset + size <= src.size());
        // SAFETY: valid buffers, ranges within both (debug-checked).
        unsafe {
            self.list
                .CopyBufferRegion(dst.raw(), dst_offset, src.raw(), src_offset, size);
        }
    }

    /// Copies a whole texture (same size and format) from `CopySource` to `CopyDest`.
    pub fn copy_texture(&mut self, dst: &Texture, src: &Texture) {
        debug_assert_eq!(dst.size(), src.size());
        // SAFETY: both resources are valid and in the right layouts (caller).
        unsafe { self.list.CopyResource(dst.raw(), src.raw()) };
    }
}
