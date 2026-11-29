//! Command lists: pooled allocators per queue, Enhanced Barriers and copies.

use std::mem::ManuallyDrop;

use fe_rhi::{QueueKind, TextureLayout};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_ACCESS, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_ACCESS_COPY_SOURCE,
    D3D12_BARRIER_ACCESS_NO_ACCESS, D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0,
    D3D12_BARRIER_LAYOUT, D3D12_BARRIER_LAYOUT_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_SOURCE,
    D3D12_BARRIER_LAYOUT_PRESENT, D3D12_BARRIER_LAYOUT_UNDEFINED, D3D12_BARRIER_SUBRESOURCE_RANGE,
    D3D12_BARRIER_SYNC, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_SYNC_NONE,
    D3D12_BARRIER_TYPE_TEXTURE, D3D12_TEXTURE_BARRIER, D3D12_TEXTURE_BARRIER_FLAG_NONE,
    D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    ID3D12CommandAllocator, ID3D12GraphicsCommandList7, ID3D12Resource,
};

use crate::resource::{Buffer, Footprint, Texture};

/// (sync, access, layout) of a texture in `layout`, on either side of a barrier.
const fn barrier_state(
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

/// A command list being recorded. Get one from [`crate::Device::command_list`] and hand it
/// back with [`crate::Device::submit`].
#[derive(Debug)]
pub struct CommandList {
    pub(crate) kind: QueueKind,
    pub(crate) allocator: ID3D12CommandAllocator,
    pub(crate) list: ID3D12GraphicsCommandList7,
}

impl CommandList {
    pub fn kind(&self) -> QueueKind {
        self.kind
    }

    pub fn raw(&self) -> &ID3D12GraphicsCommandList7 {
        &self.list
    }

    /// Transitions a whole texture between layouts (Enhanced Barriers).
    pub fn texture_barrier(&mut self, texture: &Texture, from: TextureLayout, to: TextureLayout) {
        let (sync_before, access_before, layout_before) = barrier_state(from);
        let (sync_after, access_after, layout_after) = barrier_state(to);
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
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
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

    /// Copies a buffer laid out per `footprint` (see [`crate::Device::footprint`]) into a
    /// texture in `CopyDest` layout.
    pub fn copy_buffer_to_texture(&mut self, src: &Buffer, footprint: &Footprint, dst: &Texture) {
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: used only for the call below, within the borrow.
            pResource: unsafe { borrowed(dst.raw()) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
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
                .CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None)
        };
    }

    /// Copies a texture in `CopySource` layout into a buffer laid out per `footprint`.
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
                SubresourceIndex: 0,
            },
        };
        // SAFETY: valid locations; the texture is in CopySource layout (caller).
        unsafe {
            self.list
                .CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None)
        };
    }

    /// Copies `size` bytes between buffers (offsets 0). Upload sources and readback
    /// destinations need no barriers; GPU-local buffers must be synchronized by the caller.
    pub fn copy_buffer(&mut self, dst: &Buffer, src: &Buffer, size: u64) {
        debug_assert!(size <= dst.size() && size <= src.size());
        // SAFETY: valid buffers, range within both (debug-checked).
        unsafe { self.list.CopyBufferRegion(dst.raw(), 0, src.raw(), 0, size) };
    }

    /// Copies a whole texture (same size and format) from `CopySource` to `CopyDest`.
    pub fn copy_texture(&mut self, dst: &Texture, src: &Texture) {
        debug_assert_eq!(dst.size(), src.size());
        // SAFETY: both resources are valid and in the right layouts (caller).
        unsafe { self.list.CopyResource(dst.raw(), src.raw()) };
    }
}
