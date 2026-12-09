# Virtual Texturing

| | |
|---|---|
| **Status** | In progress (M5): cooked virtual textures, tiles in a streamed tile section (M5.1); the runtime with every tile resident: atlases, page tables, `vt_sample` in material shading (M5.2); feedback of the tiles each frame samples (M5.3); streaming under a cache budget with LRU eviction and parent fallback (M5.4); stacks: a material's virtual textures stream as one (M5.5); debug views and counters (M5.6); the `VTGallery` exit demo (M5.7). v1 done; RVT for terrain is M8 |
| **Milestone** | M5 (streaming VT) · M8 (runtime VT for terrain/decals) |
| **Crates** | `fe_vtex` (runtime), texture processor in `fe_cook` |
| **Depends on** | [Renderer](renderer.md) (visibility buffer, material shading), [Runtime I/O](runtime-io-and-packaging.md) |
| **Tests** | [TESTING.md → Virtual texturing](../TESTING.md#virtual-texturing) |

## Goals
- **Streaming Virtual Texturing (SVT):** texture memory is a fixed physical cache, no matter how much texture data the world contains. Only the tiles visible on screen, at the mip levels needed, are resident.
- **Runtime Virtual Texturing (RVT):** tiles generated on the GPU and cached. Used for terrain layer blending, decals baked into terrain, and large procedural surfaces.
- No visible holes. The lowest mips are always resident, and quality improves as more data streams in.
- Support UDIMs and very large virtual textures (up to 256K × 256K texels per virtual texture).

## Non-goals (v1)
- Hardware tiled/reserved resources (D-010; may be revisited per platform).
- Virtual textures for UI or small textures. Those use regular bindless textures.

## Design

### Layout
- **Tile size:** 128 × 128 texels + 4-texel border (136 × 136 physical). The border gives correct bilinear and anisotropic filtering at tile edges.
- **Page table:** per virtual texture, a mip-chained indirection texture (or a packed page table atlas) that maps virtual tile → physical cache coordinate + mip.
- **Physical caches:** one texture array/atlas per **format layer group**. A VT "stack" (e.g. BaseColor BC7 + Normal BC5 + ORM BC7) shares one page table, and every layer is loaded at the same tile.
- **Lowest mips** (e.g. the top ≤ 8 levels or ≤ 64 KiB per VT) are packed into an always-resident mip tail.

### Feedback
- During material shading (from the visibility buffer), each pixel writes the `(vt_id, tile_x, tile_y, mip)` it wants into a **feedback buffer** at reduced resolution (e.g. 1/16 of the pixels, with a rotating dither pattern across frames).
- A GPU compaction pass deduplicates requests in a hash set before readback.
- The CPU reads the data back 1–2 frames later and builds the request list. Priority comes from mip delta and pixel coverage.

### Streaming and update
- Tiles are stored in cooked packages **already block-compressed** (BCn) with GDeflate on top, so the GPU decompresses them and they can go straight into the physical cache (DirectStorage).
- **LRU** cache with per-frame upload and eviction budgets, to avoid hitches.
- The page table is updated by a compute pass after uploads land. Parent-mip fallback is written for missing tiles, so lookups always find valid data.
- When the cache is under pressure, a global mip bias adjusts residency automatically.

### Sampling
- Shader-side `vt_sample(stack, uv, ddx, ddy)`: page table lookup → physical UV → hardware sample. Anisotropic filtering works within the borders.
- Trilinear filtering: two lookups across mips (or a stochastic mip choice resolved by TAA). The choice depends on the quality tier.

### Implemented (M5.1: cooked virtual textures)
- **Setting:** `virtual_texture: true` in a texture's `.ftex` settings (kept on reimport). v1 virtual textures are square, a power of two and at least 256 texels across; anything else fails to cook with a message. The format follows the usual rules (BC7 / BC7 sRGB / BC5 / BC4).
- **Cooked form** (`.ctex` v2, `fe_asset::texture::VirtualTexture`):
  - Every level larger than one tile is cut into 128 × 128 tiles stored as 136 × 136 texels: a 4-texel border on each side copied from the neighbouring texels, **wrapping around the texture's edges** (materials repeat their textures), so bilinear and anisotropic filtering at a tile edge reads what it would in the full texture.
  - Each tile is block-compressed on its own with the D-026 encoder (136 is a multiple of 4), on all cores, in a fixed order: the bytes do not depend on thread timing.
  - Tiles are GDeflate streams in a **tile section** after the payload, level 0 first, each level row by row (`tile_index`), checked by size and hash on read.
  - **Mip tail:** the levels that fit in one tile (128 × 128 and smaller) are encoded whole and kept in `TextureAsset::mips`, always resident. A 16K texture has 7 tiled levels (21,845 tiles) and an 8-level tail.
- **Streams, generalized:** the M4.6 page-section machinery moved to `fe_asset::stream` (`StreamedPage`, `PageSource`, `build_section`, `check_section`). `fe_io::vgeo_pages::FilePages::for_texture` reads tiles in place through the I/O scheduler, `SectionPages::for_texture` from the section the decoder keeps (editor builds).
- **Container:** `fe_cook::pak` stores virtual textures uncompressed, like streamed meshes, so their tiles are read at an offset into the chunk.
- **Verified:** border texels equal the neighbouring tile's interior and wrap at the edges; the tail equals the same levels of the texture cooked regular; tiles and section are deterministic; a BC7 sRGB tile decodes (with `bcdec_rs`, tests only) within RMSE 1.5 and 12 codes of its source; a cooked virtual texture comes back identical from the DDC; tiles read in place from a container chunk and from memory equal the originals.

### Implemented (M5.2: runtime, every tile resident)
- **Physical caches** (`fe_render::vtex`): one 2D atlas per pixel format of 136 × 136 slots, sized from a budget per format (64 MiB by default: 60 × 60 BC7 slots, 85 × 85 BC4), at most 120 × 120 slots (16,320 texels, within D3D12's limit). A 2D atlas per format instead of an array keeps the shader to one texture and one sample; 14,400 slots (236 MB of BC7) is enough for v1.
- **Page table:** one `uint` per tile of every tiled level, all virtual textures in one GPU buffer, level 0 first. An entry is the atlas slot (bits 0..24) and the level (bits 24..28) of the tile itself or of its **nearest resident ancestor**; with nothing resident in the chain it is `VT_ENTRY_TAIL` and the shader samples the mip tail. A lookup always finds valid data. `page_entries` builds them on the CPU (unit tested).
- **Records:** a `GpuVirtualTexture` per texture (size, tail level, page table offset, tail and atlas views, atlas slots across, tile base for feedback). Materials keep their texture fields; a virtual texture is `VT_TEXTURE_FLAG` | its record index, so every material path supports it without new fields. Both tables are GPU buffers with persistent views passed in `SceneFrame::vt`; every pass that samples materials declares them, so the render graph orders their copies before the reads.
- **Sampling** (`VirtualTexture.hlsli`, called by `sample_material` for flagged indices, on the forward path, the visibility material pass and alpha-tested raster):
  - The level comes from the UV gradients with the hardware's anisotropic rule, the ratio capped at **8:1**: the 4-texel border bounds the filter footprint within a tile, and the atlas gradients are clamped to it.
  - **Trilinear:** two tiled levels are sampled and blended; from the tail level on, the tail texture is sampled with the original gradients, so the hardware filters it exactly as a regular texture.
  - Pixel shaders now pass `ddx`/`ddy` of their UVs, taken in uniform control flow; virtual textures always sample with explicit gradients.
- **Loading:** `fe_game` gives a virtual texture its tile source (in place through the I/O scheduler when packaged, from the tile section in memory otherwise). M5.2 reads every tile when the texture is added (coarsest levels first) and uploads them into the atlas at once (`CommandList::copy_buffer_to_texture_at`, `Footprint::region`); tiles that do not fit fall back to their resident ancestors or the tail. A virtual texture added without a source draws its tail.
- **Verified** (`tools/gpu_tests/tests/vtex.rs`, WARP): a 1024² texture cooked virtual (84 tiles, all resident) and regular, on a floor seen low and close: up close the frames match to rounding (mean difference 0.02 of 255, largest 2) on both the visibility and forward paths, while the tail alone differs by 9.2 (so the test discriminates); at grazing angles the 8:1 cap shows (mean 0.55, largest about 40). The helmet's 4096² color map cooked virtual renders like the regular one in SampleGame (mean 0.02), and the packaged build (tiles read in place from `.fpak`) gives the same frame as editor-standalone, pixel for pixel.

### Implemented (M5.3: feedback)
- **Where:** the visibility path's material pass (`vis_shade`), and since M5.4 the forward path's pixel shader too. Each calls `vt_feedback_begin`, which turns feedback on for one pixel in 16: a 4 × 4 pattern whose phase moves every frame, so every pixel reports once in 16 frames. Alpha-tested raster samples without feedback.
- **What:** `vt_sample` records the finer of the two levels it blends (the tile under the UV at that level); nothing at or beyond the tail. Streaming brings a tile's ancestors with it (M5.4), so the coarser level need not be requested.
- **Deduplication:** instead of a GPU hash set and a compaction pass, a **stamp per tile** of every virtual texture (`InterlockedExchange` of the frame number): a tile enters the request list once per frame, as M4.6's page requests do. The list holds 16,384 tile ids (count first); requests past it are counted as dropped.
- **Readback:** the list is copied to a readback buffer per frame slot (`vt-feedback` pass) and read when the slot comes around (two frames later); `VirtualTextures::feedback` keeps the latest frame's sorted tile ids, and `locate` maps an id to its texture, level and tile. `render.vt_requests` counts them.
- **Verified** (`tools/gpu_tests/tests/vtex.rs`, WARP): a 1024² virtual texture on a wall seen head on and tilted; over 16 frames the union of requests equals a CPU reference that casts a ray through every pixel centre and applies the same level rule (8 tiles on one level, and 12 on three), and each frame's list has every tile once. Unit: lists are deduplicated, bounded, ids out of range are ignored, and ids locate their tile.

### Implemented (M5.4: streaming)
- **Streamer** (`fe_render::vtex_stream::TileStreamer`, CPU only, unit tested):
  - A requested tile and **its ancestors up to the tail** are marked used by that frame; the absent ones are queued **coarsest first**, so the stand-in improves as soon as anything lands and the page table always has a chain to fall back on.
  - At most 64 reads in flight through each texture's tile source (in place through the I/O scheduler when packaged, from memory in editor builds) and at most **64 installs per frame** (the upload budget: 1.2 MB of BC7).
  - A tile goes to a free slot of its format's atlas, else replaces the **least recently used tile the latest requests did not touch**; if every slot holds a touched tile the read is dropped (counted) and asked for again. The mip tail is never evicted (it is not in the atlas).
  - Page table entries are rebuilt for the textures whose residency changed.
- **Uploads:** installed tiles are copied into the atlas by a small command list submitted while the frame is prepared, on the graphics queue: it runs after the frames before (which may sample the slots it overwrites) and before the frame being prepared. The upload buffer retires itself when the GPU is done with it.
- **Feedback on both paths:** the forward path reports from its pixel shader too, and the feedback frame number is the virtual texture's own (`SceneFrame::vt.z`), so streaming does not depend on the scene path. A `vt-clear` pass zeroes the request list and `vt-feedback` copies it to the readback on either path.
- **Budget:** `--vt-cache <MiB>` (or `SceneRenderer::set_vt_cache`) sets each format's atlas (64 MiB by default); settle-before-capture (`--gpu-capture-on-exit`, `--screenshot-on-exit`) waits for virtual textures too.
- **Verified** (`vtex.rs`, WARP): with a 16-slot cache against a 1024² texture's 84 tiles and four close views with hard cuts, no frame is further from the regular-texture reference than the tail-only stand-in (no holes, no wrong tiles), each view converges to the reference (mean below 0.2) within 3 frames of its cut, resident tiles never exceed the slots, and the views evict each other (40 loads, 24 evictions). The M5.2 parity test now streams and reaches the same frames. Unit: ancestors load coarse first, LRU never evicts a touched tile, a full atlas drops reads, failed reads leave tiles absent, and page table entries stay valid through 200 frames of random requests. In SampleGame, the helmet's 4096² color map as a virtual texture with a 1 MiB cache (49 slots) streams and settles in 4 frames, matching the full-cache frame.

### Implemented (M5.5: stacks)
- **What a stack is:** the virtual textures of one material that have the same size, placed together (`fe_game` adds a material's not-yet-added virtual textures as `Scene::add_virtual_stack`). A texture already in the scene through another material keeps its own stack; a texture alone is a stack of one.
- **Composed stacks** (materials slice 4, [materials.md](materials.md#implemented-slice-4-first-part-composed-tiles-in-the-renderer-2026-12-09)) have a second slot space: four RGBA16F atlases with their own budget, filled by the compose kernel instead of reads.
- **One slot space:** every format's atlas has the same slots (their number comes from the budget in BC7 tiles; smaller formats' atlases use less memory), and a stack's tile takes the same slot in each of its layers' atlases. The doc's design called this "every layer is loaded at the same tile".
- **One page table, one request:** the layers share the stack's tile ids and page table entries, so the per-tile stamps fold their feedback into one request per tile, and lookups are the same for every layer. Each layer keeps its own record (its atlas and its tail), so the shader is unchanged.
- **Loading:** a tile reads every layer (through each layer's source) and installs once all have arrived; if any fails the tile stays absent. A stack streams only if every layer has a source; otherwise it draws its tails.
- **Verified** (`vtex.rs`, WARP): a material with a BC7 sRGB base color and a BC4 occlusion map, 1024² each, stacked, in two atlases sharing 16 slots: the stack counts its 84 tiles once, feedback stays in its one id range, and through four views with hard cuts no frame is worse than the tail stand-ins and each converges to the regular-texture reference (40 loads, 24 evictions). Unit: stacks of layers in different atlases keep valid entries through random request sequences.
- **Hot reload** adds a reloaded texture on its own (its old stack keeps streaming the other layers).

### Implemented (M5.6: debug views, counters)
- **Debug views** (visibility path, `--vt-debug mip|residency`, `DebugView::VtMip` / `VtResidency`): the first virtual texture a pixel samples records the level it wants and the level it used.
  - `mip`: the wanted level in the level colours (red for mip 0 … white beyond), gray without a virtual texture.
  - `residency`: green when the wanted level is resident; yellow, orange, red when the stand-in is 1, 2, 3+ levels coarser; dark red when only the tail stands in.
- **Counters:** `engine_stats.vt_streaming` (tiles, resident, slots, queued, in flight, missing, settled, loads, evictions, failures, drops) and `render.vt_*` stats; perf reports gain `vt_streaming` (catch-ups as runs of frames whose read-back feedback found tiles missing, and the counters over the run).
- **Verified** (`vtex.rs`): after a cut the residency view is the tail's dark red on over 90% of the floor; once streaming settles over 95% is green.

### Implemented (M5.7: the `VTGallery` exit demo)
- **Content:** `projects/SampleGame/SourceArt/VTGallery/make_gallery.py` generates four 8192² panels (a colour per 128-texel tile, a cell grid, a frame every 1024 texels, so a wrong tile shows) and an 8192² occlusion map, as indexed and gray PNGs of about 0.4 MB each, plus a glTF hall (12 × 48 × 8 m) whose surfaces repeat them. `fe import --virtual-texture on` (new) marks every texture that can be virtual; the floor's base colour and occlusion become a stack. About 455 MB of tiles, 13 MB cooked on disk (GDeflate); the first cook of the five textures takes 18 s.
- **16K textures** are not in the demo: the texture processor holds an image as linear float RGBA (16 bytes a texel, 4.3 GB for 16K), and the image decoder's default limit stops it first. Cooking them needs stripe-wise processing (STATUS open items).
- **Camera:** SampleGame's `vt_camera`: four still shots (down the hall, close to a wall, down at the floor, a high corner), a hard cut every 2 seconds.
- **Eviction fix:** feedback reports a pixel once in 16 frames, so a tile the latest frame did not report may still be in view; tiles requested in the last 16 frames are no longer evicted (the read is dropped instead). Without it a 64 MiB cache thrashed (11,420 evictions in 18 s against a working set that fits).
- **Measured** (`fe perf run`, packaged, RTX 5080, 2560 × 1440, 32 MiB per format: 1,764 slots in each of two atlases, about 50 MB against 455 MB of tiles): feedback and update passes 0.0045 ms (target ≤ 0.3 ms; the feedback writes inside the material pass are not timed apart, the whole pass is 0.22 ms); streaming catch-up after a cut up to 36 frames (editor build: 21; with a 64 MiB cache, where nothing is evicted, 16). About 16 frames is the floor while feedback covers each pixel once in 16 frames. No frame shows a hole: coarser levels and the tail stand in.
- **Golden:** `vtgallery` (WARP, the first still shot) passes packaged, and editor-standalone (tiles from memory) gives the same image as packaged (tiles read in place from `.fpak`).

### Runtime VT (RVT)
- Tiles are rendered on demand by compute or raster passes (terrain layer blend, decals, splines) into an RVT cache, using the same page table and feedback machinery.
- Cached tiles are invalidated when terrain or decal edits overlap them.

## Performance targets (v1)
- Physical cache ≤ 512 MiB at high quality (1440p), with no visible holes after camera cuts (fallback mips).
- Feedback, compaction and update together ≤ 0.3 ms GPU per frame.

## Work breakdown
1. Cooker: tile splitting with borders, BCn encoding per tile, mip tail packing
2. Runtime: page table + physical cache + sampling function, with all tiles resident (no streaming yet)
3. Feedback buffer + compaction + readback
4. Streaming with DirectStorage + LRU + budgets
5. VT stacks (multi-layer) + material integration
6. Debug views (residency, mip, requests)
7. RVT for terrain (with [terrain.md](terrain.md))

## Open questions
- ~~Which BCn encoder should the cooker use?~~ Resolved by D-026: `texture-compressor` (pure Rust, scalar build), chosen by a quality/speed/determinism bake-off in M3.3. VT tiles reuse the same encoder per tile.
- Should we use one global page table atlas or one page table per VT? A global atlas reduces bindless indirections but complicates allocation.
