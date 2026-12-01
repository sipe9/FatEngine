// Virtual texture sampling (virtual-texturing.md, M5.2). Needs `frame` (SceneFrame: `vt.x` the
// GpuVirtualTexture table, `vt.y` the page table, `sampler`) and the generated GPU types.
//
// A virtual texture's levels below `tail_level` are tiles of 128 texels (+ a 4-texel border) in
// its format's atlas; the page table entry of a tile names its slot, or the slot of its nearest
// resident ancestor and that ancestor's level, or VT_ENTRY_TAIL. The tail (the levels that fit
// one tile) is a regular texture with mips. Sampling is trilinear across levels, anisotropic
// within a tile up to VT_MAX_ANISO (the border bounds the footprint).
#pragma once

static const uint VT_TEXTURE_FLAG = 0x80000000;
static const uint VT_ENTRY_TAIL = 0xFFFFFFFF;
static const uint VT_ENTRY_SLOT_BITS = 24;
static const uint VT_TILE = 128;
static const uint VT_BORDER = 4;
static const uint VT_STRIDE = 136;
// Within a tile the filter footprint must stay inside the 4-texel border: at most 8 texels
// along the major axis at the sampled level, so 8:1 anisotropy.
static const float VT_MAX_ANISO = 8.0;

// Page table element of level `level`'s first tile, counted from a texture's first entry: the
// finer levels before it are squares of (tiles0 >> l)^2 tiles, which sum to
// (tiles0^2 - n^2) * 4 / 3 with n = tiles0 >> level (powers of two).
uint vt_level_offset(uint tiles0, uint level)
{
    uint n = tiles0 >> level;
    return (tiles0 * tiles0 - n * n) * 4 / 3;
}

// The level the sample needs: the hardware's anisotropic rule, with the ratio capped at
// VT_MAX_ANISO (log2 of the footprint along the minor axis, in mip-0 texels).
float vt_lod(float2 dx_texels, float2 dy_texels)
{
    float lx = length(dx_texels);
    float ly = length(dy_texels);
    float major = max(lx, ly);
    float minor = max(min(lx, ly), 1e-8);
    float ratio = min(major / minor, VT_MAX_ANISO);
    return log2(max(major / ratio, 1e-8));
}

// Level `level` (a tiled level) of `vt` at `uv`, gradients `dx`/`dy` in UV units.
float4 vt_sample_level(GpuVirtualTexture vt, uint level, float2 uv, float2 dx, float2 dy)
{
    StructuredBuffer<uint> pages = ResourceDescriptorHeap[frame.vt.y];
    SamplerState s = SamplerDescriptorHeap[frame.sampler];
    uint tiles0 = vt.size / VT_TILE;
    uint n = tiles0 >> level;
    float2 wrapped = frac(uv);
    uint2 tile = min(uint2(wrapped * n), uint2(n - 1, n - 1));
    uint entry = pages[vt.page_table + vt_level_offset(tiles0, level) + tile.y * n + tile.x];
    if (entry == VT_ENTRY_TAIL)
    {
        // Nothing resident in the chain: the tail's largest level.
        Texture2D<float4> tail = ResourceDescriptorHeap[vt.tail_texture];
        return tail.SampleLevel(s, uv, 0.0);
    }
    uint slot = entry & ((1u << VT_ENTRY_SLOT_BITS) - 1);
    uint e = entry >> VT_ENTRY_SLOT_BITS;
    // The resident tile is at level e (the requested one or an ancestor).
    float level_size = (float)(vt.size >> e);
    uint2 tile_e = tile >> (e - level);
    float2 in_tile = wrapped * level_size - float2(tile_e * VT_TILE);
    uint2 origin = uint2(slot % vt.atlas_across, slot / vt.atlas_across) * VT_STRIDE + VT_BORDER;
    float2 atlas_uv = (float2(origin) + in_tile) * vt.atlas_inv_size;
    // Gradients in atlas UV, clamped so the footprint stays within the border.
    float scale = level_size * vt.atlas_inv_size;
    float2 gx = dx * scale;
    float2 gy = dy * scale;
    float limit = 2.0 * VT_BORDER * vt.atlas_inv_size;
    gx *= min(1.0, limit / max(length(gx), 1e-12));
    gy *= min(1.0, limit / max(length(gy), 1e-12));
    Texture2D<float4> atlas = ResourceDescriptorHeap[vt.atlas];
    return atlas.SampleGrad(s, atlas_uv, gx, gy);
}

// Samples virtual texture `index` (a material texture field without VT_TEXTURE_FLAG).
float4 vt_sample(uint index, float2 uv, float2 dx, float2 dy)
{
    StructuredBuffer<GpuVirtualTexture> table = ResourceDescriptorHeap[frame.vt.x];
    GpuVirtualTexture vt = table[index];
    float lod = vt_lod(dx * vt.size, dy * vt.size);
    Texture2D<float4> tail = ResourceDescriptorHeap[vt.tail_texture];
    SamplerState s = SamplerDescriptorHeap[frame.sampler];
    if (lod >= (float)vt.tail_level)
    {
        // The tail is a regular texture whose mip 0 is level tail_level: the hardware's own
        // trilinear and anisotropic filtering, as for a regular texture.
        return tail.SampleGrad(s, uv, dx, dy);
    }
    lod = max(lod, 0.0);
    uint m0 = (uint)lod;
    float t = lod - (float)m0;
    float4 a = vt_sample_level(vt, m0, uv, dx, dy);
    if (t <= 0.0)
    {
        return a;
    }
    float4 b = m0 + 1 < vt.tail_level ? vt_sample_level(vt, m0 + 1, uv, dx, dy)
                                      : tail.SampleLevel(s, uv, 0.0);
    return lerp(a, b, t);
}
