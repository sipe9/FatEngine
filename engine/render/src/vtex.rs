//! Virtual textures on the GPU (virtual-texturing.md, M5.2–M5.4).
//!
//! - **Physical caches:** one 2D atlas per pixel format, of 136 × 136-texel slots (a tile with
//!   its borders), at most 120 × 120 slots (16,320 texels across). Every atlas has the same
//!   slots (M5.5: a stack's tile takes the same slot in each of its layers' atlases); their
//!   number comes from the cache budget ([`DEFAULT_CACHE_PER_FORMAT`] of BC7 tiles, per format,
//!   `--vt-cache`).
//! - **Stacks** (M5.5): a material's virtual textures of one size, placed together, stream as
//!   one: one tile id space and page table, so feedback asks once per tile for all of them, and
//!   a tile installs once every layer has arrived. A texture alone is a stack of one.
//! - **Page tables:** one `uint` per tile of every tiled level, all virtual textures in one
//!   buffer. An entry names the atlas slot of the tile itself or of its nearest resident
//!   ancestor, and that tile's level ([`crate::types::VT_ENTRY_SLOT_BITS`]); with no resident
//!   tile in the chain it is [`crate::types::VT_ENTRY_TAIL`] and the shader samples the
//!   always-resident mip tail. Lookups therefore always find valid data.
//! - **Records:** a [`GpuVirtualTexture`] per texture. Materials reference a virtual texture as
//!   [`crate::types::VT_TEXTURE_FLAG`] | its index; `vt_sample` (`VirtualTexture.hlsli`) does
//!   the lookup and samples the atlas with explicit gradients, trilinear across levels.
//! - **Feedback** (M5.3): the shading pass reports the tiles it samples; [`take_requests`]
//!   reads them back.
//! - **Streaming** (M5.4): [`crate::vtex_stream::TileStreamer`] turns requests into reads and
//!   installs under the budget; [`VirtualTextures::update`] copies installed tiles into the
//!   atlases (a command list submitted before the frame's, on the same queue) and refreshes the
//!   page table entries that changed.
//!
//! [`take_requests`]: VirtualTextures::take_requests

use std::sync::Arc;

use fe_asset::texture::{
    PixelFormat, TILE_STRIDE, TextureAsset, tail_level, tile_count, tiles_across,
};
use fe_rhi::{Format, MemoryKind, QueueKind, Result, TextureLayout, TextureUsage};
use fe_rhi_d3d12::{Descriptor, Device, FOOTPRINT_ALIGNMENT, Footprint, Texture};

use crate::mesh::PageSourceRef;
use crate::types::{GpuVirtualTexture, VT_ENTRY_TAIL};
use crate::vtex_stream::{Install, TileStreamer, VtStats};

/// Most slots across an atlas (120 × 136 = 16,320 texels, within D3D12's 16,384).
pub const MAX_ATLAS_ACROSS: u32 = 120;
/// Capacity of the tile request list the shading pass writes (`VT_REQUESTS` in
/// `VirtualTexture.hlsli`).
pub const VT_REQUESTS: u32 = 16 * 1024;
/// Default physical cache budget of each format's atlas.
pub const DEFAULT_CACHE_PER_FORMAT: u64 = 64 << 20;
/// Most tiles installed per frame (the upload budget: 64 BC7 tiles are 1.2 MB).
pub const MAX_TILE_INSTALLS: usize = 64;

/// The physical cache of one pixel format.
#[derive(Debug)]
struct Atlas {
    format: PixelFormat,
    texture: Texture,
    srv: Descriptor,
    across: u32,
    /// Whether the texture left its initial layout (it is in `ShaderResource` after uploads).
    initialized: bool,
}

/// One virtual texture.
#[derive(Debug)]
struct Vt {
    atlas: usize,
    size: u32,
    tail_level: u32,
    page_table: u32,
    tile_base: u32,
    /// The mip tail texture and its view (`None` only in unit tests without a GPU).
    tail: Option<(Texture, Descriptor)>,
}

/// Tile requests read back from one frame's shading pass (M5.3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feedback {
    /// The frame that wrote them (the virtual texture frame number).
    pub frame: u32,
    /// Tile ids (a texture's `tile_base` + the tile's index), sorted, each once.
    pub tiles: Vec<u32>,
    /// Entries the shading pass wrote (the stamps make each tile appear once a frame, so this
    /// equals `tiles.len()` unless the list overflowed).
    pub requested: u32,
    /// Requests that did not fit the list.
    pub dropped: u32,
}

/// Every virtual texture of a scene, their physical caches and their streaming.
#[derive(Debug)]
pub struct VirtualTextures {
    atlases: Vec<Atlas>,
    textures: Vec<Vt>,
    page_table: Vec<u32>,
    streamer: TileStreamer,
    cache_per_format: u64,
    /// Slots across every atlas (fixed by the first atlas).
    across: Option<u32>,
    /// Stack key → (stack, first tile id, page table offset, size).
    stacks: std::collections::HashMap<u64, (usize, u32, u32, u32)>,
    feedback: Feedback,
}

impl Default for VirtualTextures {
    fn default() -> VirtualTextures {
        VirtualTextures {
            atlases: Vec::new(),
            textures: Vec::new(),
            page_table: Vec::new(),
            streamer: TileStreamer::default(),
            cache_per_format: DEFAULT_CACHE_PER_FORMAT,
            across: None,
            stacks: std::collections::HashMap::new(),
            feedback: Feedback::default(),
        }
    }
}

/// Slots across an atlas for `budget` bytes of `format` tiles.
fn atlas_across(format: PixelFormat, budget: u64) -> u32 {
    let tile = format.image_size(TILE_STRIDE, TILE_STRIDE) as u64;
    let slots = (budget / tile).max(1);
    (slots as f64)
        .sqrt()
        .floor()
        .clamp(1.0, f64::from(MAX_ATLAS_ACROSS)) as u32
}

impl VirtualTextures {
    /// Sets the physical cache budget of each format's atlas (bytes). Applies to atlases made
    /// afterwards.
    pub fn set_cache_per_format(&mut self, bytes: u64) {
        self.cache_per_format = bytes;
    }

    /// Virtual textures added so far.
    pub fn len(&self) -> usize {
        self.textures.len()
    }

    pub fn is_empty(&self) -> bool {
        self.textures.is_empty()
    }

    /// Tiles of every virtual texture (the size of the stamp buffer feedback uses).
    pub fn tile_total(&self) -> u32 {
        self.streamer.tile_total()
    }

    /// Streaming counters.
    pub fn stats(&self) -> VtStats {
        self.streamer.stats()
    }

    /// The latest feedback read back.
    pub fn feedback(&self) -> &Feedback {
        &self.feedback
    }

    /// Takes a request list read back from the frame numbered `frame` (the count, then ids)
    /// and queues what it asks for.
    pub(crate) fn take_requests(&mut self, frame: u32, words: &[u32]) {
        let count = words.first().copied().unwrap_or(0);
        let stored = count.min(VT_REQUESTS) as usize;
        let total = self.tile_total();
        let mut tiles: Vec<u32> = words
            .get(1..1 + stored)
            .unwrap_or_default()
            .iter()
            .copied()
            .filter(|&t| t < total)
            .collect();
        tiles.sort_unstable();
        tiles.dedup();
        fe_core::stat_set!("render.vt_requests", tiles.len() as i64);
        self.streamer.requests(frame, &tiles);
        self.feedback = Feedback {
            frame,
            tiles,
            requested: stored as u32,
            dropped: count.saturating_sub(VT_REQUESTS),
        };
    }

    /// Which texture, level and tile a tile id names (tests, debug views).
    pub fn locate(&self, id: u32) -> Option<(usize, u32, u32, u32)> {
        let (index, t) = self
            .textures
            .iter()
            .enumerate()
            .find(|(_, t)| id >= t.tile_base && id < t.tile_base + tile_count(t.size) as u32)?;
        let mut local = id - t.tile_base;
        for level in 0..t.tail_level {
            let n = tiles_across(t.size, level);
            if local < n * n {
                return Some((index, level, local % n, local / n));
            }
            local -= n * n;
        }
        None
    }

    /// Adds virtual texture `asset` (its mip tail already uploaded as `tail`, viewed by
    /// `tail_srv`); its tiles stream from `tiles` as feedback asks for them, with the other
    /// textures of stack `stack` if it has one (same size). Returns its index in the virtual
    /// texture table.
    pub(crate) fn add(
        &mut self,
        device: &Device,
        asset: &TextureAsset,
        tiles: Option<&PageSourceRef>,
        stack: Option<u64>,
        tail: Texture,
        tail_srv: Descriptor,
    ) -> Result<u32> {
        let size = asset.width;
        let atlas = self.atlas(device, asset.format)?;
        let source = tiles.map(|t| Arc::clone(&t.0));
        let joined = stack
            .and_then(|key| self.stacks.get(&key).copied())
            .filter(|&(_, _, _, stack_size)| stack_size == size);
        let (tile_base, page_table) = match joined {
            Some((index, first, page_table, _)) => {
                self.streamer.add_layer(index, atlas, source);
                (first, page_table)
            }
            None => {
                let (index, first) = self.streamer.add_stack(size);
                self.streamer.add_layer(index, atlas, source);
                let page_table = self.page_table.len() as u32;
                self.page_table
                    .extend(std::iter::repeat_n(VT_ENTRY_TAIL, tile_count(size)));
                if let Some(key) = stack {
                    self.stacks.insert(key, (index, first, page_table, size));
                }
                (first, page_table)
            }
        };
        let index = self.textures.len() as u32;
        self.textures.push(Vt {
            atlas,
            size,
            tail_level: tail_level(size),
            page_table,
            tile_base,
            tail: Some((tail, tail_srv)),
        });
        Ok(index)
    }

    /// The atlas of `format`, made on first use.
    fn atlas(&mut self, device: &Device, format: PixelFormat) -> Result<usize> {
        if let Some(i) = self.atlases.iter().position(|a| a.format == format) {
            return Ok(i);
        }
        let across = *self
            .across
            .get_or_insert_with(|| atlas_across(PixelFormat::Bc7, self.cache_per_format));
        let texels = across * TILE_STRIDE;
        let texture = device.create_texture_mips(
            texels,
            texels,
            1,
            rhi_format(format),
            TextureUsage {
                sampled: true,
                ..TextureUsage::default()
            },
            &format!("fe.vt.atlas.{format:?}"),
        )?;
        let srv = device.create_texture_srv(&texture)?;
        tracing::debug!(
            ?format,
            across,
            slots = across * across,
            "virtual texture atlas"
        );
        let mut atlas = Atlas {
            format,
            texture,
            srv,
            across,
            initialized: false,
        };
        // Into `ShaderResource`, so it can be sampled before any tile lands.
        submit_tiles(device, &mut atlas, Vec::new())?;
        self.atlases.push(atlas);
        self.streamer.set_slots(across * across);
        Ok(self.atlases.len() - 1)
    }

    /// Streams: starts reads, installs what completed (copied into the atlases by a command
    /// list submitted now, before the frame's) and refreshes the page table entries.
    pub(crate) fn update(&mut self, device: &Device) -> Result<()> {
        let installs = self.streamer.update(MAX_TILE_INSTALLS);
        if !installs.is_empty() {
            let mut by_atlas: Vec<Vec<(u32, Vec<u8>)>> =
                (0..self.atlases.len()).map(|_| Vec::new()).collect();
            for Install { slot, layers } in installs {
                for (atlas, bytes) in layers {
                    by_atlas[atlas].push((slot, bytes));
                }
            }
            for (atlas, tiles) in self.atlases.iter_mut().zip(by_atlas) {
                if !tiles.is_empty() {
                    submit_tiles(device, atlas, tiles)?;
                }
            }
        }
        for (stack, entries) in self.streamer.take_dirty() {
            // Every layer of the stack shares its page table; any one names where it is.
            let first = self.streamer.stack_first(stack);
            if let Some(t) = self.textures.iter().find(|t| t.tile_base == first) {
                let start = t.page_table as usize;
                self.page_table[start..start + entries.len()].copy_from_slice(&entries);
            }
        }
        let stats = self.streamer.stats();
        fe_core::stat_set!("render.vt_tiles_resident", i64::from(stats.resident));
        fe_core::stat_set!("render.vt_tiles_missing", i64::from(stats.missing));
        fe_core::stat_set!("render.vt_tile_loads", stats.loads as i64);
        fe_core::stat_set!("render.vt_tile_evictions", stats.evictions as i64);
        Ok(())
    }

    /// The table the shaders read (at least one element: zero-element views are invalid).
    pub(crate) fn records(&self) -> Vec<GpuVirtualTexture> {
        let mut out: Vec<GpuVirtualTexture> = self
            .textures
            .iter()
            .map(|t| {
                let atlas = &self.atlases[t.atlas];
                GpuVirtualTexture {
                    size: t.size,
                    tail_level: t.tail_level,
                    page_table: t.page_table,
                    tail_texture: t.tail.as_ref().map_or(0, |(_, srv)| srv.index()),
                    atlas: atlas.srv.index(),
                    atlas_across: atlas.across,
                    atlas_inv_size: 1.0 / (atlas.across * TILE_STRIDE) as f32,
                    tile_base: t.tile_base,
                }
            })
            .collect();
        if out.is_empty() {
            out.push(GpuVirtualTexture::default());
        }
        out
    }

    /// Every page table entry (at least one).
    pub(crate) fn page_table(&self) -> Vec<u32> {
        let mut out = self.page_table.clone();
        if out.is_empty() {
            out.push(VT_ENTRY_TAIL);
        }
        out
    }
}

const fn rhi_format(format: PixelFormat) -> Format {
    match format {
        PixelFormat::Rgba8 => Format::Rgba8Unorm,
        PixelFormat::Rgba8Srgb => Format::Rgba8UnormSrgb,
        PixelFormat::Bc4 => Format::Bc4Unorm,
        PixelFormat::Bc5 => Format::Bc5Unorm,
        PixelFormat::Bc7 => Format::Bc7Unorm,
        PixelFormat::Bc7Srgb => Format::Bc7UnormSrgb,
    }
}

fn invalid(message: String) -> fe_rhi::RhiError {
    fe_rhi::RhiError::Api {
        call: "virtual texture",
        code: 0,
        message,
    }
}

/// Copies `tiles` (slot, bytes) into `atlas`, leaving it in `ShaderResource` layout: a command
/// list submitted on the graphics queue now, so it runs after the frames submitted before and
/// before the frame being prepared. The upload buffer lives until the GPU is done with it.
fn submit_tiles(device: &Device, atlas: &mut Atlas, tiles: Vec<(u32, Vec<u8>)>) -> Result<()> {
    let format = rhi_format(atlas.format);
    let footprint = Footprint::region(format, TILE_STRIDE, TILE_STRIDE);
    let stride = footprint.total_bytes.next_multiple_of(FOOTPRINT_ALIGNMENT);
    let mut upload = device.create_buffer(
        (stride * tiles.len() as u64).max(FOOTPRINT_ALIGNMENT),
        MemoryKind::Upload,
        "fe.vt.tile_upload",
    )?;
    {
        let bytes = upload.upload_mut();
        let row = footprint.row_bytes as usize;
        for (k, (_, data)) in tiles.iter().enumerate() {
            if data.len() != row * footprint.rows as usize {
                return Err(invalid(format!(
                    "a {:?} tile has {} bytes, expected {}",
                    atlas.format,
                    data.len(),
                    row * footprint.rows as usize
                )));
            }
            for (r, src) in data.chunks_exact(row).enumerate() {
                let at = k * stride as usize + r * footprint.row_pitch as usize;
                bytes[at..at + row].copy_from_slice(src);
            }
        }
    }
    let mut cmd = device.command_list(QueueKind::Graphics)?;
    let from = if atlas.initialized {
        TextureLayout::ShaderResource
    } else {
        atlas.texture.initial_layout()
    };
    cmd.texture_barrier(&atlas.texture, from, TextureLayout::CopyDest);
    for (k, (slot, _)) in tiles.iter().enumerate() {
        let (x, y) = (slot % atlas.across, slot / atlas.across);
        cmd.copy_buffer_to_texture_at(
            &upload,
            &footprint.at(k as u64 * stride),
            &atlas.texture,
            x * TILE_STRIDE,
            y * TILE_STRIDE,
        );
    }
    cmd.texture_barrier(
        &atlas.texture,
        TextureLayout::CopyDest,
        TextureLayout::ShaderResource,
    );
    device.submit(cmd)?;
    device.retire(upload);
    atlas.initialized = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_lists_are_deduplicated_bounded_and_located() {
        let mut vt = VirtualTextures::default();
        // Two textures' tile ids without GPU resources: 512² (20 tiles) then 256² (4 tiles).
        vt.streamer.set_slots(4);
        let atlas = 0;
        for size in [512u32, 256] {
            let tile_base = vt.streamer.add_texture(size, atlas, None);
            vt.textures.push(Vt {
                atlas,
                size,
                tail_level: tail_level(size),
                page_table: 0,
                tile_base,
                tail: None,
            });
        }
        // Count 5: ids out of range (99) are ignored, duplicates folded.
        vt.take_requests(7, &[5, 21, 3, 99, 3, 17]);
        let f = vt.feedback();
        assert_eq!(f.frame, 7);
        assert_eq!(f.tiles, [3, 17, 21]);
        assert_eq!((f.requested, f.dropped), (5, 0));
        // An overflowed list keeps what fits and counts the rest.
        let mut words = vec![VT_REQUESTS + 10];
        words.extend((0..VT_REQUESTS).map(|i| i % 24));
        vt.take_requests(8, &words);
        assert_eq!(vt.feedback().tiles.len(), 24);
        assert_eq!(vt.feedback().dropped, 10);
        // Ids name a texture, level and tile.
        assert_eq!(vt.locate(0), Some((0, 0, 0, 0)));
        assert_eq!(vt.locate(17), Some((0, 1, 1, 0)));
        assert_eq!(vt.locate(21), Some((1, 0, 1, 0)));
        assert_eq!(vt.locate(24), None);
    }

    #[test]
    fn atlases_follow_the_budget_and_the_size_limit() {
        // BC7: 18,496 bytes a tile; 64 MiB holds 3,628, a 60 x 60 atlas.
        assert_eq!(atlas_across(PixelFormat::Bc7, 64 << 20), 60);
        // BC4 tiles are half as large.
        assert_eq!(atlas_across(PixelFormat::Bc4, 64 << 20), 85);
        assert_eq!(atlas_across(PixelFormat::Bc7, 4 << 30), MAX_ATLAS_ACROSS);
        assert_eq!(atlas_across(PixelFormat::Bc7, 1), 1);
    }
}
