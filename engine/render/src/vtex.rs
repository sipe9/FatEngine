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
//! - **Composed stacks** (D-031 slice 4, materials.md "The texture part"): a material's layer
//!   stack whose tiles the compose kernel (`Engine/Shaders/Compose`) writes on demand, at most
//!   [`MAX_TILE_COMPOSES`] a frame, into uncompressed atlases of their own
//!   ([`COMPOSED_LAYERS`] of [`COMPOSE_FORMAT`], [`DEFAULT_COMPOSE_CACHE_PER_LAYER`] each, so
//!   their own slots). The mip tail is composed whole when the program arrives. A new program
//!   ([`VirtualTextures::set_compose_program`]) recomposes the tail at once and marks the
//!   resident tiles stale: they draw until recomposed in place, requested ones first.
//!
//! [`take_requests`]: VirtualTextures::take_requests

use std::sync::Arc;

use fe_asset::texture::{
    PixelFormat, TILE_BORDER, TILE_SIZE, TILE_STRIDE, TextureAsset, tail_level, tile_count,
    tiles_across,
};
use fe_rhi::{BufferView, Format, MemoryKind, QueueKind, Result, TextureLayout, TextureUsage};
use fe_rhi_d3d12::{
    Buffer, ComputePipeline, Descriptor, Device, FOOTPRINT_ALIGNMENT, Footprint, Texture,
};

use crate::mesh::PageSourceRef;
use crate::types::{COMPOSE_ENCODE, ComposeParams, GpuVirtualTexture, VT_ENTRY_TAIL};
use crate::vtex_stream::{Install, POOL_COMPOSED, POOL_READ, TileStreamer, VtStats};

/// Most slots across an atlas (120 × 136 = 16,320 texels, within D3D12's 16,384).
pub const MAX_ATLAS_ACROSS: u32 = 120;
/// Capacity of the tile request list the shading pass writes (`VT_REQUESTS` in
/// `VirtualTexture.hlsli`).
pub const VT_REQUESTS: u32 = 16 * 1024;
/// Default physical cache budget of each format's atlas.
pub const DEFAULT_CACHE_PER_FORMAT: u64 = 64 << 20;
/// Most tiles installed per frame (the upload budget: 64 BC7 tiles are 1.2 MB).
pub const MAX_TILE_INSTALLS: usize = 64;
/// Layers of a composed stack, in order: base color, occlusion-roughness-metallic, normal and
/// emissive (the compose kernel's outputs).
pub const COMPOSED_LAYERS: usize = 4;
/// The pixel format of composed atlases and tails: linear, signed-free, writable by a compute
/// shader (sRGB formats are not).
pub const COMPOSE_FORMAT: Format = Format::Rgba16Float;
/// Default physical cache budget of each composed layer's atlas (225 slots of 136² texels).
pub const DEFAULT_COMPOSE_CACHE_PER_LAYER: u64 = 32 << 20;
/// Most tiles composed per frame (materials.md: the compose budget).
pub const MAX_TILE_COMPOSES: usize = 32;

/// What an atlas caches: cooked tiles of one pixel format, or one layer of composed tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtlasKey {
    Cooked(PixelFormat),
    Composed(usize),
}

/// The physical cache of one pixel format (or composed layer).
#[derive(Debug)]
struct Atlas {
    key: AtlasKey,
    format: Format,
    texture: Texture,
    srv: Descriptor,
    /// A composed atlas's view for the compose kernel.
    uav: Option<Descriptor>,
    across: u32,
    /// Whether the texture left its initial layout (it is in `ShaderResource` after uploads).
    initialized: bool,
}

/// A composed stack's program on the GPU: its words and its texture table (raw buffers).
#[derive(Debug)]
struct ComposeProgram {
    _words: Buffer,
    words_srv: Descriptor,
    _textures: Buffer,
    textures_srv: Descriptor,
}

/// A composed stack (D-031 slice 4).
#[derive(Debug)]
struct Composed {
    key: u64,
    /// Its stack in the streamer.
    stack: usize,
    size: u32,
    tile_base: u32,
    page_table: u32,
    /// Its layers' virtual textures, by layer.
    layers: [Option<u32>; COMPOSED_LAYERS],
    /// Per layer, a view of each mip of its tail.
    tail_uavs: [Vec<Descriptor>; COMPOSED_LAYERS],
    program: Option<ComposeProgram>,
    /// The tail needs composing (its program is new).
    tail_stale: bool,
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
    compose_cache_per_layer: u64,
    /// Slots across every cooked atlas (fixed by the first one).
    across: Option<u32>,
    /// Slots across every composed atlas (fixed by the first one).
    compose_across: Option<u32>,
    /// Stack key → (stack, first tile id, page table offset, size).
    stacks: std::collections::HashMap<u64, (usize, u32, u32, u32)>,
    composed: Vec<Composed>,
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
            compose_cache_per_layer: DEFAULT_COMPOSE_CACHE_PER_LAYER,
            across: None,
            compose_across: None,
            stacks: std::collections::HashMap::new(),
            composed: Vec::new(),
            feedback: Feedback::default(),
        }
    }
}

/// Slots across an atlas for `budget` bytes of `format` tiles.
fn atlas_across(format: PixelFormat, budget: u64) -> u32 {
    slots_across(format.image_size(TILE_STRIDE, TILE_STRIDE) as u64, budget)
}

/// Slots across an atlas for `budget` bytes of tiles of `tile` bytes.
fn slots_across(tile: u64, budget: u64) -> u32 {
    let slots = (budget / tile.max(1)).max(1);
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

    /// Sets the physical cache budget of each composed layer's atlas (bytes). Applies to
    /// atlases made afterwards.
    pub fn set_compose_cache_per_layer(&mut self, bytes: u64) {
        self.compose_cache_per_layer = bytes;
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
        let atlas = self.atlas(device, AtlasKey::Cooked(asset.format))?;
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

    /// The atlas of `key`, made on first use.
    fn atlas(&mut self, device: &Device, key: AtlasKey) -> Result<usize> {
        if let Some(i) = self.atlases.iter().position(|a| a.key == key) {
            return Ok(i);
        }
        let (format, across, pool, storage) = match key {
            AtlasKey::Cooked(format) => {
                let across = *self
                    .across
                    .get_or_insert_with(|| atlas_across(PixelFormat::Bc7, self.cache_per_format));
                (rhi_format(format), across, POOL_READ, false)
            }
            AtlasKey::Composed(_) => {
                let tile = COMPOSE_FORMAT.image_size(TILE_STRIDE, TILE_STRIDE);
                let across = *self
                    .compose_across
                    .get_or_insert_with(|| slots_across(tile, self.compose_cache_per_layer));
                (COMPOSE_FORMAT, across, POOL_COMPOSED, true)
            }
        };
        let texels = across * TILE_STRIDE;
        let texture = device.create_texture_mips(
            texels,
            texels,
            1,
            format,
            TextureUsage {
                sampled: true,
                storage,
                ..TextureUsage::default()
            },
            &format!("fe.vt.atlas.{key:?}"),
        )?;
        let srv = device.create_texture_srv(&texture)?;
        let uav = if storage {
            Some(device.create_texture_uav(&texture)?)
        } else {
            None
        };
        tracing::debug!(
            ?key,
            across,
            slots = across * across,
            "virtual texture atlas"
        );
        let mut atlas = Atlas {
            key,
            format,
            texture,
            srv,
            uav,
            across,
            initialized: false,
        };
        // Into `ShaderResource`, so it can be sampled before any tile lands.
        submit_tiles(device, &mut atlas, Vec::new())?;
        self.atlases.push(atlas);
        self.streamer.set_slots(pool, across * across);
        Ok(self.atlases.len() - 1)
    }

    /// Adds layer `layer` (of [`COMPOSED_LAYERS`]) of the composed stack `key`, `size` texels
    /// across (a power of two; every layer the same); returns its index in the virtual texture
    /// table. Its tiles compose once the stack has every layer and a program
    /// ([`VirtualTextures::set_compose_program`]).
    pub(crate) fn add_composed(
        &mut self,
        device: &Device,
        key: u64,
        layer: usize,
        size: u32,
    ) -> Result<u32> {
        if layer >= COMPOSED_LAYERS || !size.is_power_of_two() {
            return Err(invalid(format!(
                "a composed stack's layer {layer} of {size} texels across"
            )));
        }
        let atlas = self.atlas(device, AtlasKey::Composed(layer))?;
        let c = match self.composed.iter().position(|c| c.key == key) {
            Some(c) => c,
            None => {
                let (stack, tile_base) = self.streamer.add_composed_stack(size);
                let page_table = self.page_table.len() as u32;
                self.page_table
                    .extend(std::iter::repeat_n(VT_ENTRY_TAIL, tile_count(size)));
                self.composed.push(Composed {
                    key,
                    stack,
                    size,
                    tile_base,
                    page_table,
                    layers: [None; COMPOSED_LAYERS],
                    tail_uavs: Default::default(),
                    program: None,
                    tail_stale: true,
                });
                self.composed.len() - 1
            }
        };
        let (stack, tile_base, page_table) = {
            let c = &self.composed[c];
            if c.size != size || c.layers[layer].is_some() {
                return Err(invalid(format!(
                    "composed stack {key}: layer {layer} again, or of another size ({size} for {})",
                    c.size
                )));
            }
            (c.stack, c.tile_base, c.page_table)
        };
        self.streamer.add_layer(stack, atlas, None);
        // The tail: the levels that fit one tile, composed whole.
        let tail = tail_level(size);
        let tail_size = size >> tail;
        let mips = tail_size.ilog2() + 1;
        let texture = device.create_texture_mips(
            tail_size,
            tail_size,
            mips,
            COMPOSE_FORMAT,
            TextureUsage {
                sampled: true,
                storage: true,
                ..TextureUsage::default()
            },
            &format!("fe.vt.composed_tail.{layer}"),
        )?;
        let srv = device.create_texture_srv(&texture)?;
        let uavs = (0..mips)
            .map(|m| device.create_texture_uav_mip(&texture, m))
            .collect::<Result<Vec<_>>>()?;
        // Sampled (as zeros) until composed.
        let mut cmd = device.command_list(QueueKind::Graphics)?;
        cmd.texture_barrier(
            &texture,
            texture.initial_layout(),
            TextureLayout::ShaderResource,
        );
        device.submit(cmd)?;
        let index = self.textures.len() as u32;
        self.textures.push(Vt {
            atlas,
            size,
            tail_level: tail,
            page_table,
            tile_base,
            tail: Some((texture, srv)),
        });
        let c = &mut self.composed[c];
        c.layers[layer] = Some(index);
        c.tail_uavs[layer] = uavs;
        Ok(index)
    }

    /// Sets the program of composed stack `key` (after all its layers): its words
    /// (`fe_material::program`) and the bindless SRV index of each texture slot. The first
    /// program starts its composing; a new one recomposes the tail and marks resident tiles
    /// stale (they draw until recomposed, requested ones first).
    pub(crate) fn set_compose_program(
        &mut self,
        device: &Device,
        key: u64,
        words: &[u32],
        textures: &[u32],
    ) -> Result<()> {
        let Some(c) = self.composed.iter_mut().find(|c| c.key == key) else {
            return Err(invalid(format!("no composed stack {key}")));
        };
        if c.layers.iter().any(Option::is_none) {
            return Err(invalid(format!(
                "composed stack {key} has a program before all its layers"
            )));
        }
        let raw = |values: &[u32], name: &str| -> Result<(Buffer, Descriptor)> {
            let bytes: Vec<u8> = values.iter().flat_map(|w| w.to_le_bytes()).collect();
            let mut buffer =
                device.create_buffer((bytes.len() as u64).max(16), MemoryKind::Upload, name)?;
            buffer.upload_mut()[..bytes.len()].copy_from_slice(&bytes);
            let srv = device.create_buffer_srv(&buffer, BufferView::Raw)?;
            Ok((buffer, srv))
        };
        let (words, words_srv) = raw(words, "fe.vt.compose_program")?;
        let (textures, textures_srv) = raw(textures, "fe.vt.compose_textures")?;
        let program = ComposeProgram {
            _words: words,
            words_srv,
            _textures: textures,
            textures_srv,
        };
        match c.program.replace(program) {
            // Compose command lists already submitted may still read the old one.
            Some(old) => {
                device.retire(old);
                self.streamer.restale(c.stack);
            }
            None => self.streamer.set_ready(c.stack),
        }
        c.tail_stale = true;
        Ok(())
    }

    /// Streams: starts reads, installs what completed (copied into the atlases by a command
    /// list submitted now, before the frame's), composes tails and tiles with `compose` (none
    /// without it) and refreshes the page table entries.
    pub(crate) fn update(
        &mut self,
        device: &Device,
        compose: Option<&ComputePipeline>,
    ) -> Result<()> {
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
        if let Some(pipeline) = compose {
            self.compose(device, pipeline)?;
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
        fe_core::stat_set!("render.vt_tile_composes", stats.composes as i64);
        fe_core::stat_set!("render.vt_tiles_stale", i64::from(stats.stale));
        Ok(())
    }

    /// Composes stale tails and up to [`MAX_TILE_COMPOSES`] tiles: a command list submitted
    /// now, before the frame's.
    fn compose(&mut self, device: &Device, pipeline: &ComputePipeline) -> Result<()> {
        let tails: Vec<usize> = (0..self.composed.len())
            .filter(|&i| self.composed[i].tail_stale && self.composed[i].program.is_some())
            .collect();
        let jobs = self.streamer.compose(MAX_TILE_COMPOSES);
        if tails.is_empty() && jobs.is_empty() {
            return Ok(());
        }
        let constants = |e: fe_rhi_d3d12::ConstantsError| invalid(format!("{e:?}"));
        let mut cmd = device.command_list(QueueKind::Graphics)?;
        cmd.begin_event("vt-compose");
        cmd.set_compute_pipeline(pipeline);
        for &i in &tails {
            let c = &self.composed[i];
            let program = c.program.as_ref().expect("filtered");
            let textures: Vec<&Texture> = c
                .layers
                .iter()
                .map(|l| {
                    let vt = &self.textures[l.expect("every layer") as usize];
                    &vt.tail.as_ref().expect("a composed tail").0
                })
                .collect();
            for t in &textures {
                cmd.texture_barrier(
                    t,
                    TextureLayout::ShaderResource,
                    TextureLayout::UnorderedAccess,
                );
            }
            let tail_size = c.size >> tail_level(c.size);
            for (mip, base_uav) in c.tail_uavs[0].iter().enumerate() {
                let s = (tail_size >> mip).max(1);
                let uav = |layer: usize| c.tail_uavs[layer][mip].index();
                cmd.set_constants(&ComposeParams {
                    program: program.words_srv.index(),
                    textures: program.textures_srv.index(),
                    base_color: base_uav.index(),
                    orm: uav(1),
                    normal: uav(2),
                    emissive: uav(3),
                    size: [s, s],
                    origin: [0, 0],
                    count: [s, s],
                    dst: [0, 0],
                    flags: COMPOSE_ENCODE,
                })
                .map_err(constants)?;
                cmd.dispatch(s.div_ceil(8), s.div_ceil(8), 1);
            }
            for t in &textures {
                cmd.texture_barrier(
                    t,
                    TextureLayout::UnorderedAccess,
                    TextureLayout::ShaderResource,
                );
            }
        }
        if !jobs.is_empty() {
            let atlases: Vec<&Atlas> = (0..COMPOSED_LAYERS)
                .map(|layer| {
                    self.atlases
                        .iter()
                        .find(|a| a.key == AtlasKey::Composed(layer))
                        .ok_or_else(|| invalid(format!("no composed atlas of layer {layer}")))
                })
                .collect::<Result<_>>()?;
            for a in &atlases {
                cmd.texture_barrier(
                    &a.texture,
                    TextureLayout::ShaderResource,
                    TextureLayout::UnorderedAccess,
                );
            }
            let uav = |layer: usize| atlases[layer].uav.as_ref().map_or(0, Descriptor::index);
            let across = atlases[0].across;
            for job in &jobs {
                let Some(c) = self.composed.iter().find(|c| c.stack == job.stack) else {
                    continue;
                };
                let Some(program) = &c.program else {
                    continue;
                };
                // The tile with its border: texels from 4 before its corner, wrapping.
                let s = c.size >> job.level;
                let start = |t: u32| (t * TILE_SIZE + s - TILE_BORDER) % s;
                cmd.set_constants(&ComposeParams {
                    program: program.words_srv.index(),
                    textures: program.textures_srv.index(),
                    base_color: uav(0),
                    orm: uav(1),
                    normal: uav(2),
                    emissive: uav(3),
                    size: [s, s],
                    origin: [start(job.x), start(job.y)],
                    count: [TILE_STRIDE, TILE_STRIDE],
                    dst: [
                        (job.slot % across) * TILE_STRIDE,
                        (job.slot / across) * TILE_STRIDE,
                    ],
                    flags: COMPOSE_ENCODE,
                })
                .map_err(constants)?;
                cmd.dispatch(TILE_STRIDE.div_ceil(8), TILE_STRIDE.div_ceil(8), 1);
            }
            for a in &atlases {
                cmd.texture_barrier(
                    &a.texture,
                    TextureLayout::UnorderedAccess,
                    TextureLayout::ShaderResource,
                );
            }
        }
        cmd.end_event();
        device.submit(cmd)?;
        for i in tails {
            self.composed[i].tail_stale = false;
        }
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
    let format = atlas.format;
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
        vt.streamer.set_slots(POOL_READ, 4);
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
