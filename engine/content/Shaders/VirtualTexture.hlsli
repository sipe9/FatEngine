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
// Capacity of the tile request list (fe_render::vtex::VT_REQUESTS).
static const uint VT_REQUESTS = 16384;

// Feedback (M5.3): a pass that samples materials sets these per thread (the visibility
// material pass does, for one pixel in 16 on a pattern that shifts every frame); vt_sample
// then records the tile it needs. Off by default.
static bool g_vt_feedback = false;
static uint g_vt_stamps = 0;
static uint g_vt_requests = 0;
static uint g_vt_frame = 0;

// Debug views (M5.6): the first virtual texture a thread samples records the level it wants
// and the level it used (the same, a resident ancestor's, or the tail's).
static bool g_vt_debug_valid = false;
static uint g_vt_wanted = 0;
static uint g_vt_used = 0;
// The tail stood in for a tiled level (nothing resident in the chain).
static bool g_vt_tail_fallback = false;

// Ray hits (M7.2, RtHit.hlsli): sample from the mip tail only (no tiles, no feedback).
static bool g_vt_tail_only = false;

void vt_debug_record(uint wanted, uint used, bool tail_fallback)
{
    if (!g_vt_debug_valid)
    {
        g_vt_debug_valid = true;
        g_vt_wanted = wanted;
        g_vt_used = used;
        g_vt_tail_fallback = tail_fallback;
    }
}

// Turns feedback on for pixel `pixel` of frame `frame` if it is on this frame's 1-in-16
// pattern (every pixel is once in 16 frames).
void vt_feedback_begin(uint2 pixel, uint frame, uint stamps, uint requests)
{
    uint phase = frame & 15;
    g_vt_feedback = ((pixel.x & 3) == (phase & 3)) && ((pixel.y & 3) == (phase >> 2));
    g_vt_stamps = stamps;
    g_vt_requests = requests;
    g_vt_frame = frame;
}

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
        vt_debug_record(level, vt.tail_level, true);
        Texture2D<float4> tail = ResourceDescriptorHeap[vt.tail_texture];
        return tail.SampleLevel(s, uv, 0.0);
    }
    uint slot = entry & ((1u << VT_ENTRY_SLOT_BITS) - 1);
    uint e = entry >> VT_ENTRY_SLOT_BITS;
    vt_debug_record(level, e, false);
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

// Records that tile (`uv`, level `level`) of `vt` is wanted, once per frame per tile (a stamp
// per tile), into the request list. Only with feedback on (vt_feedback_begin).
void vt_request(GpuVirtualTexture vt, uint level, float2 uv)
{
    if (!g_vt_feedback)
    {
        return;
    }
    uint tiles0 = vt.size / VT_TILE;
    uint n = tiles0 >> level;
    uint2 tile = min(uint2(frac(uv) * n), uint2(n - 1, n - 1));
    uint id = vt.tile_base + vt_level_offset(tiles0, level) + tile.y * n + tile.x;
    RWStructuredBuffer<uint> stamps = ResourceDescriptorHeap[g_vt_stamps];
    uint previous;
    InterlockedExchange(stamps[id], g_vt_frame, previous);
    if (previous != g_vt_frame)
    {
        RWStructuredBuffer<uint> requests = ResourceDescriptorHeap[g_vt_requests];
        uint at;
        InterlockedAdd(requests[0], 1, at);
        if (at < VT_REQUESTS)
        {
            requests[at + 1] = id;
        }
    }
}

// Samples virtual texture `index` (a material texture field without VT_TEXTURE_FLAG).
float4 vt_sample(uint index, float2 uv, float2 dx, float2 dy)
{
    StructuredBuffer<GpuVirtualTexture> table = ResourceDescriptorHeap[frame.vt.x];
    GpuVirtualTexture vt = table[index];
    float lod = vt_lod(dx * vt.size, dy * vt.size);
    Texture2D<float4> tail = ResourceDescriptorHeap[vt.tail_texture];
    SamplerState s = SamplerDescriptorHeap[frame.sampler];
    if (g_vt_tail_only || lod >= (float)vt.tail_level)
    {
        // The tail is a regular texture whose mip 0 is level tail_level: the hardware's own
        // trilinear and anisotropic filtering, as for a regular texture.
        vt_debug_record(vt.tail_level, vt.tail_level, false);
        return tail.SampleGrad(s, uv, dx, dy);
    }
    lod = max(lod, 0.0);
    uint m0 = (uint)lod;
    // The finer of the two levels blended; streaming brings its ancestors with it (M5.4).
    vt_request(vt, m0, uv);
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
