# Virtual Texturing

| | |
|---|---|
| **Status** | Not started |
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
