//! Virtual textures on the GPU (virtual-texturing.md, M5.2: every tile resident).
//!
//! - **Physical caches:** one 2D atlas per pixel format, of 136 × 136-texel slots (a tile with
//!   its borders), at most 120 × 120 slots (16,320 texels across). Its size comes from the
//!   cache budget ([`DEFAULT_CACHE_PER_FORMAT`], per format in v1).
//! - **Page tables:** one `uint` per tile of every tiled level, all virtual textures in one
//!   buffer. An entry names the atlas slot of the tile itself or of its nearest resident
//!   ancestor, and that tile's level ([`crate::types::VT_ENTRY_SLOT_BITS`]); with no resident
//!   tile in the chain it is [`VT_ENTRY_TAIL`] and the shader samples the always-resident mip
//!   tail. Lookups therefore always find valid data.
//! - **Records:** a [`GpuVirtualTexture`] per texture. Materials reference a virtual texture as
//!   [`crate::types::VT_TEXTURE_FLAG`] | its index; `vt_sample` (`VirtualTexture.hlsli`) does
//!   the lookup and samples the atlas with explicit gradients, trilinear across levels.
//!
//! M5.2 reads every tile when a texture is added and uploads them at once (as regular textures
//! upload); when the atlas is full the remaining tiles fall back to their resident ancestors or
//! the tail. Feedback (M5.3) and streaming under the budget (M5.4) replace that.

use std::sync::mpsc;

use fe_asset::texture::{
    PixelFormat, TILE_STRIDE, TextureAsset, mip_extent, tail_level, tile_count, tile_index,
    tiles_across,
};
use fe_rhi::{Format, MemoryKind, QueueKind, Result, TextureLayout, TextureUsage};
use fe_rhi_d3d12::{Descriptor, Device, FOOTPRINT_ALIGNMENT, Footprint, Texture};

use crate::mesh::PageSourceRef;
use crate::types::{GpuVirtualTexture, VT_ENTRY_SLOT_BITS, VT_ENTRY_TAIL};

/// Most slots across an atlas (120 × 136 = 16,320 texels, within D3D12's 16,384).
pub const MAX_ATLAS_ACROSS: u32 = 120;
/// Capacity of the tile request list the material pass writes (`VT_REQUESTS` in
/// `VirtualTexture.hlsli`).
pub const VT_REQUESTS: u32 = 16 * 1024;
/// Default physical cache budget of each format's atlas.
pub const DEFAULT_CACHE_PER_FORMAT: u64 = 64 << 20;
/// Longest wait for a tile read or an atlas upload.
const UPLOAD_TIMEOUT_MS: u32 = 60_000;

/// The physical cache of one pixel format.
#[derive(Debug)]
struct Atlas {
    format: PixelFormat,
    texture: Texture,
    srv: Descriptor,
    across: u32,
    /// Slots not holding a tile, popped from the back.
    free: Vec<u32>,
    /// Whether the texture left its initial layout (it is in `ShaderResource` after uploads).
    initialized: bool,
}

/// One virtual texture.
#[derive(Debug)]
struct Vt {
    format: PixelFormat,
    size: u32,
    tail_level: u32,
    page_table: u32,
    tile_base: u32,
    /// Per tile ([`tile_index`] order): its atlas slot, if resident.
    slots: Vec<Option<u32>>,
    /// The mip tail texture and its view (`None` only in unit tests without a GPU).
    tail: Option<(Texture, Descriptor)>,
    #[allow(dead_code, reason = "streaming reads more tiles from it (M5.4)")]
    tiles: Option<PageSourceRef>,
}

/// Every virtual texture of a scene and their physical caches.
#[derive(Debug)]
pub struct VirtualTextures {
    atlases: Vec<Atlas>,
    textures: Vec<Vt>,
    page_table: Vec<u32>,
    tiles: u32,
    cache_per_format: u64,
    /// Tiles that did not fit their atlas (drawn from coarser data).
    overflow: u64,
    /// The latest feedback read back: the frame that wrote it and its tile ids (sorted,
    /// unique), and whether the list overflowed.
    feedback: Feedback,
}

/// Tile requests read back from one frame's material pass (M5.3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feedback {
    /// The frame that wrote them (the streaming frame number).
    pub frame: u32,
    /// Tile ids (a texture's `tile_base` + the tile's index), sorted, each once.
    pub tiles: Vec<u32>,
    /// Entries the material pass wrote (the stamps make each tile appear once a frame, so this
    /// equals `tiles.len()` unless the list overflowed).
    pub requested: u32,
    /// Requests that did not fit the list.
    pub dropped: u32,
}

impl Default for VirtualTextures {
    fn default() -> VirtualTextures {
        VirtualTextures {
            atlases: Vec::new(),
            textures: Vec::new(),
            page_table: Vec::new(),
            tiles: 0,
            cache_per_format: DEFAULT_CACHE_PER_FORMAT,
            overflow: 0,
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

/// The page table entries of a texture (`size` texels across, tail at `tail`) whose tile `i`
/// sits in `slots[i]`: each tile's own slot, else its nearest resident ancestor's, else
/// [`VT_ENTRY_TAIL`].
pub fn page_entries(size: u32, tail: u32, slots: &[Option<u32>]) -> Vec<u32> {
    let mut out = Vec::with_capacity(slots.len());
    for level in 0..tail {
        let n = tiles_across(size, level);
        for y in 0..n {
            for x in 0..n {
                let entry = (level..tail)
                    .find_map(|e| {
                        let shift = e - level;
                        slots[tile_index(size, e, x >> shift, y >> shift)]
                            .map(|slot| slot | (e << VT_ENTRY_SLOT_BITS))
                    })
                    .unwrap_or(VT_ENTRY_TAIL);
                out.push(entry);
            }
        }
    }
    out
}

impl VirtualTextures {
    /// Sets the physical cache budget of each format's atlas (bytes). Applies to atlases
    /// created afterwards.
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

    /// Tiles that did not fit in their atlas.
    pub fn overflow(&self) -> u64 {
        self.overflow
    }

    /// Tiles of every virtual texture (the size of the stamp buffer feedback uses).
    pub fn tile_total(&self) -> u32 {
        self.tiles
    }

    /// The latest feedback read back.
    pub fn feedback(&self) -> &Feedback {
        &self.feedback
    }

    /// Takes a request list read back from the frame numbered `frame`: the count, then ids.
    pub(crate) fn take_requests(&mut self, frame: u32, words: &[u32]) {
        let count = words.first().copied().unwrap_or(0);
        let stored = count.min(VT_REQUESTS) as usize;
        let mut tiles: Vec<u32> = words
            .get(1..1 + stored)
            .unwrap_or_default()
            .iter()
            .copied()
            .filter(|&t| t < self.tiles)
            .collect();
        tiles.sort_unstable();
        tiles.dedup();
        fe_core::stat_set!("render.vt_requests", tiles.len() as i64);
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
            .find(|(_, t)| id >= t.tile_base && id < t.tile_base + t.slots.len() as u32)?;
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

    /// Resident tiles in every atlas.
    pub fn resident(&self) -> usize {
        self.textures
            .iter()
            .map(|t| t.slots.iter().filter(|s| s.is_some()).count())
            .sum()
    }

    /// Adds virtual texture `asset` (its mip tail already uploaded as `tail`, viewed by
    /// `tail_srv`): reads its tiles from `tiles` into its format's atlas. Returns its index in
    /// the virtual texture table.
    pub(crate) fn add(
        &mut self,
        device: &Device,
        asset: &TextureAsset,
        tiles: Option<&PageSourceRef>,
        tail: Texture,
        tail_srv: Descriptor,
    ) -> Result<u32> {
        fe_core::profile_scope!("add virtual texture", asset.name);
        let size = asset.width;
        let tail_level = tail_level(size);
        let count = tile_count(size);
        let atlas = self.atlas(device, asset.format)?;
        let mut slots: Vec<Option<u32>> = vec![None; count];
        if let Some(source) = tiles {
            // Coarsest levels first, so a full atlas keeps them (finer tiles fall back to
            // them).
            let order: Vec<usize> = (0..tail_level)
                .rev()
                .flat_map(|level| {
                    let first = tile_index(size, level, 0, 0);
                    first..first + tiles_across(size, level).pow(2) as usize
                })
                .collect();
            let mut placed = Vec::new();
            for &tile in &order {
                match self.atlases[atlas].free.pop() {
                    Some(slot) => {
                        slots[tile] = Some(slot);
                        placed.push((tile, slot));
                    }
                    None => self.overflow += 1,
                }
            }
            let bytes = read_tiles(source, placed.iter().map(|p| p.0 as u32))?;
            upload_tiles(
                device,
                &mut self.atlases[atlas],
                asset,
                placed.iter().map(|p| p.1).zip(bytes),
            )?;
        }
        if !self.atlases[atlas].initialized {
            upload_tiles(device, &mut self.atlases[atlas], asset, std::iter::empty())?;
        }
        let page_table = self.page_table.len() as u32;
        self.page_table
            .extend(page_entries(size, tail_level, &slots));
        let index = self.textures.len() as u32;
        self.textures.push(Vt {
            format: asset.format,
            size,
            tail_level,
            page_table,
            tile_base: self.tiles,
            slots,
            tail: Some((tail, tail_srv)),
            tiles: tiles.cloned(),
        });
        self.tiles += count as u32;
        Ok(index)
    }

    /// The atlas of `format`, created on first use.
    fn atlas(&mut self, device: &Device, format: PixelFormat) -> Result<usize> {
        if let Some(i) = self.atlases.iter().position(|a| a.format == format) {
            return Ok(i);
        }
        let across = atlas_across(format, self.cache_per_format);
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
        let slots = across * across;
        tracing::debug!(?format, across, slots, "virtual texture atlas");
        self.atlases.push(Atlas {
            format,
            texture,
            srv,
            across,
            free: (0..slots).rev().collect(),
            initialized: false,
        });
        Ok(self.atlases.len() - 1)
    }

    /// The table the shaders read (at least one element: zero-element views are invalid).
    pub(crate) fn records(&self) -> Vec<GpuVirtualTexture> {
        let mut out: Vec<GpuVirtualTexture> = self
            .textures
            .iter()
            .map(|t| {
                let atlas = self
                    .atlases
                    .iter()
                    .find(|a| a.format == t.format)
                    .expect("every texture has its atlas");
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

/// Reads `tiles` through `source` (all requested at once; reads may complete on any thread),
/// in order.
fn read_tiles(source: &PageSourceRef, tiles: impl Iterator<Item = u32>) -> Result<Vec<Vec<u8>>> {
    let (sender, receiver) = mpsc::channel();
    let mut count = 0;
    for (i, tile) in tiles.enumerate() {
        let sender = sender.clone();
        source.0.read(
            tile,
            Box::new(move |r| {
                let _ = sender.send((i, r));
            }),
        );
        count += 1;
    }
    drop(sender);
    let mut out: Vec<Option<Vec<u8>>> = vec![None; count];
    for _ in 0..count {
        let (i, result) = receiver
            .recv_timeout(std::time::Duration::from_millis(u64::from(
                UPLOAD_TIMEOUT_MS,
            )))
            .map_err(|_| invalid("a virtual texture tile read did not complete".into()))?;
        out[i] = Some(result.map_err(invalid)?);
    }
    Ok(out
        .into_iter()
        .map(|t| t.expect("every read completed"))
        .collect())
}

fn invalid(message: String) -> fe_rhi::RhiError {
    fe_rhi::RhiError::Api {
        call: "virtual texture",
        code: 0,
        message,
    }
}

/// Copies `tiles` (slot, bytes) into `atlas` and leaves it in `ShaderResource` layout (waits
/// for the copy).
fn upload_tiles(
    device: &Device,
    atlas: &mut Atlas,
    asset: &TextureAsset,
    tiles: impl Iterator<Item = (u32, Vec<u8>)>,
) -> Result<()> {
    let format = rhi_format(atlas.format);
    let footprint = Footprint::region(format, TILE_STRIDE, TILE_STRIDE);
    let tiles: Vec<(u32, Vec<u8>)> = tiles.collect();
    let stride = footprint.total_bytes.next_multiple_of(FOOTPRINT_ALIGNMENT);
    let mut upload = device.create_buffer(
        (stride * tiles.len() as u64).max(FOOTPRINT_ALIGNMENT),
        MemoryKind::Upload,
        &format!("fe.vt.{}.upload", asset.name),
    )?;
    {
        let bytes = upload.upload_mut();
        let row = footprint.row_bytes as usize;
        for (k, (_, data)) in tiles.iter().enumerate() {
            if data.len() != row * footprint.rows as usize {
                return Err(invalid(format!(
                    "virtual texture '{}': a tile has {} bytes, expected {}",
                    asset.name,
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
    let done = device.submit(cmd)?;
    device.wait(QueueKind::Graphics, done, UPLOAD_TIMEOUT_MS)?;
    atlas.initialized = true;
    Ok(())
}

/// Size of level `level` of a virtual texture `size` texels across (tests, debug).
pub fn level_extent(size: u32, level: u32) -> u32 {
    mip_extent(size, size, level).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_point_at_the_tile_or_its_nearest_resident_ancestor() {
        // 512²: level 0 has 4 x 4 tiles (0..16), level 1 2 x 2 (16..20), tail at 2.
        let mut slots = vec![None; tile_count(512)];
        slots[tile_index(512, 1, 0, 0)] = Some(7);
        slots[tile_index(512, 0, 1, 1)] = Some(3);
        let e = page_entries(512, 2, &slots);
        assert_eq!(e.len(), 20);
        let slot_level = |entry: u32| (entry & ((1 << VT_ENTRY_SLOT_BITS) - 1), entry >> 24);
        // Tile (1, 1) of level 0 is resident.
        assert_eq!(slot_level(e[tile_index(512, 0, 1, 1)]), (3, 0));
        // Its neighbours in the same parent fall back to level 1's tile (0, 0).
        assert_eq!(slot_level(e[tile_index(512, 0, 0, 0)]), (7, 1));
        assert_eq!(slot_level(e[tile_index(512, 0, 1, 0)]), (7, 1));
        // Under a non-resident parent: the tail.
        assert_eq!(e[tile_index(512, 0, 2, 2)], VT_ENTRY_TAIL);
        assert_eq!(e[tile_index(512, 1, 1, 0)], VT_ENTRY_TAIL);
        assert_eq!(slot_level(e[tile_index(512, 1, 0, 0)]), (7, 1));
    }

    #[test]
    fn request_lists_are_deduplicated_bounded_and_located() {
        let mut vt = VirtualTextures::default();
        // Two textures' worth of tile ids, without GPU resources: 512² (20 tiles) then 256²
        // (4 tiles).
        for (size, base) in [(512u32, 0u32), (256, 20)] {
            vt.tiles += tile_count(size) as u32;
            vt.textures.push(Vt {
                format: PixelFormat::Bc4,
                size,
                tail_level: tail_level(size),
                page_table: 0,
                tile_base: base,
                slots: vec![None; tile_count(size)],
                tail: None,
                tiles: None,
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
        assert_eq!(level_extent(16384, 7), 128);
    }
}
