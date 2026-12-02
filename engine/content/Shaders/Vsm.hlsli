// Virtual shadow maps for the sun (M6.4, lighting-and-shadows.md; fe_render::scene_gpu).
//
// A clipmap of VSM_LEVELS virtual maps, each VSM_VIRTUAL² texels in VSM_PAGES² pages of
// VSM_PAGE² texels, in the sun's light space (`frame.vsm_x/y/z`: the light's basis, z the
// direction light travels). Level l covers `frame.vsm_x.w · 2^l` metres across, centred on the
// camera and snapped to its page grid. Depth is reversed like the scene's: the distance along z
// to `origin + R` over 2R (R = `frame.vsm_y.w`; the origin is the camera's light-space depth
// snapped to coarse steps, `frame.vsm_z.w` the camera's offset from it), nearer the sun larger,
// cleared to 0. Marking (Shadows.hlsl) and sampling (SceneShading.hlsli) pick levels and pages
// with the same functions, so every page a pixel samples was marked and allocated.
//
// Caching (M6.5): pages keep their contents across frames. A page's contents depend only on its
// absolute position (page coordinates in light space and the depth origin), so the page table is
// indexed by absolute page coordinates wrapped into each level's 128 × 128 (`vsm_table_index`):
// as the camera moves, pages that stay in the clipmap keep their entries, and the slots of pages
// that left are taken by the ones that entered (`vsm_update` notices and frees them).
#pragma once

static const uint VSM_LEVELS = 16;
static const uint VSM_PAGE = 128;
static const uint VSM_PAGES = 128;
static const float VSM_VIRTUAL = 16384.0;
static const uint VSM_VALID = 0x80000000;
// Page table entries: VSM_VALID | VSM_RENDER (rendered this frame) | physical page.
static const uint VSM_RENDER = 0x40000000;
static const uint VSM_SLOT_MASK = 0xFFFF;
// Texels around a sample that sampling may read (PCF and normal offset): marking covers them.
static const float VSM_MARGIN = 3.0;
// Soft shadows (M6.6, SceneShading.hlsli): a penumbra filter has at most SOFT_KERNEL texels of
// radius and steps up to SOFT_LEVELS levels (or mips) coarser for wider penumbrae; the blocker
// search runs one level coarser with SOFT_SEARCH texels of radius. Marking covers all of it.
static const float SOFT_KERNEL = 8.0;
static const float SOFT_SEARCH = 8.0;
static const uint SOFT_LEVELS = 3;
static const float SOFT_MARGIN = SOFT_KERNEL + VSM_MARGIN;

// Soft sun shadows this frame: `tan` of the sun's angular radius.
float vsm_sun_softness() { return frame.soft.x; }

// The widest penumbra a light casts (M6.10): blockers up to SOFT_MAX_DISTANCE metres before the
// receiver for the sun, as near as a tenth of the distance for a local light (a radius times
// SOFT_MAX_RATIO). Marking and filtering use only the coarser levels it needs, so a small light
// (the real sun) marks few pages that dynamic casters invalidate every frame.
static const float SOFT_MAX_DISTANCE = 50.0;
static const float SOFT_MAX_RATIO = 9.0;

// The coarser levels (or mips) a penumbra of up to `max_radius` metres needs over texels of
// `texel` metres: 0 to SOFT_LEVELS.
uint vsm_soft_levels(float max_radius, float texel)
{
    return uint(clamp(ceil(log2(max(max_radius / (SOFT_KERNEL * texel), 1e-6))), 0.0, float(SOFT_LEVELS)));
}

// Sun shadows this frame (local light shadows: `vsm_view_count() > 0`).
bool vsm_enabled() { return (frame.vsm.x & 1) != 0; }
uint vsm_atlas_pages_across() { return frame.vsm.w; }

// World size of one texel of `level`.
float vsm_texel(uint level)
{
    return frame.vsm_x.w * exp2(float(level)) / VSM_VIRTUAL;
}

// The world size of a screen pixel at `world`.
float vsm_footprint(float3 world)
{
    float depth = max(dot(world - frame.camera.xyz, frame.view_forward.xyz), frame.cluster_depth.x);
    return depth * 2.0 * frame.view_up.w / frame.viewport.y;
}

// The clipmap level whose texels match the screen footprint of a pixel at `world`.
uint vsm_level(float3 world)
{
    float footprint = vsm_footprint(world);
    float level = ceil(log2(max(footprint / vsm_texel(0), 1e-6)));
    return uint(clamp(level, 0.0, float(VSM_LEVELS - 1)));
}

// Light-space position relative to the camera (x, y across the map; z along the light).
float3 vsm_light_space(float3 world)
{
    float3 d = world - frame.camera.xyz;
    return float3(dot(d, frame.vsm_x.xyz), dot(d, frame.vsm_y.xyz), dot(d, frame.vsm_z.xyz));
}

// Virtual texel coordinates of a camera-relative light-space position in `level`. The level is
// centred on the camera snapped to its page grid in absolute light space (`frame.vsm_camera`:
// the camera's absolute light-space position), so a position's page stays put as the camera
// moves; the snap adds the camera's offset within its page.
float2 vsm_texel_coords(float3 light, uint level)
{
    float texel = vsm_texel(level);
    float page = texel * VSM_PAGE;
    // The camera's absolute light-space position, wrapped into this level's page.
    float2 camera = float2(frame.vsm_camera.x, frame.vsm_camera.y);
    float2 offset = camera - floor(camera / page) * page;
    return (light.xy + offset) / texel + VSM_VIRTUAL * 0.5;
}

// Light-space depth relative to the cache's depth origin.
float vsm_z(float3 light)
{
    return light.z + frame.vsm_z.w;
}

// Normalized (reversed) depth of a light-space position: 1 nearest the sun.
float vsm_depth(float3 light)
{
    float r = frame.vsm_y.w;
    return (r - vsm_z(light)) / (2.0 * r);
}

// Whether a light-space sphere reaches into the depth range.
bool vsm_in_depth(float3 light, float radius)
{
    return abs(vsm_z(light)) <= frame.vsm_y.w + radius;
}

// Index of a clipmap page (level, page coordinates) in per-page arrays.
uint vsm_page_index(uint level, uint2 page)
{
    return (level * VSM_PAGES + page.y) * VSM_PAGES + page.x;
}

// The absolute page coordinates of `level`'s page (0, 0).
int2 vsm_origin(uint level)
{
    float page = vsm_texel(level) * VSM_PAGE;
    return int2(floor(float2(frame.vsm_camera.x, frame.vsm_camera.y) / page)) - int(VSM_PAGES / 2);
}

// Page table index of page `page` (clipmap coordinates) of `level`: its absolute coordinates
// wrapped into the level.
uint vsm_table_index(uint level, uint2 page)
{
    int2 a = vsm_origin(level) + int2(page);
    return vsm_page_index(level, uint2(a & int(VSM_PAGES - 1)));
}

// Top-left texel of physical page `slot` in the atlas.
uint2 vsm_slot_origin(uint slot)
{
    uint across = vsm_atlas_pages_across();
    return uint2(slot % across, slot / across) * VSM_PAGE;
}

// ---------------------------------------------------------------------------------------------
// Local light shadows (M6.5): a shadowed light has views (`GpuShadowView`; `frame.vsm_local`:
// their SRV over the upload ring, count, first element): a spot light one, a point light six
// cube faces (+X, -X, +Y, -Y, +Z, -Z). Each view is a 4096² virtual map of 128² pages with
// VSM_LOCAL_MIPS mips (32 × 32 pages, 16 × 16, ... 1), its page table entries after the sun's
// (VSM_SUN_PAGES) in view order, its page coordinates x right and y down from the view's NDC.
// Views are perspective, reversed and infinite: depth is `near / w`, `w` the distance along the
// view's axis. They share the physical pages, the atlas and the caching with the sun.

static const uint VSM_SUN_PAGES = VSM_LEVELS * VSM_PAGES * VSM_PAGES;
static const uint VSM_LOCAL_MIPS = 6;
static const uint VSM_LOCAL_PAGES = 32;
static const float VSM_LOCAL_RES = 4096.0;
static const uint VSM_VIEW_PAGES = 1365;
// fe_render::types::MAX_SHADOW_VIEWS.
static const uint VSM_MAX_VIEWS = 64;
static const uint VSM_TABLE_ENTRIES = VSM_SUN_PAGES + VSM_MAX_VIEWS * VSM_VIEW_PAGES;
static const uint NO_SHADOW = 0xFFFFFFFF;
// GpuShadowView::flags.
static const uint VIEW_RESET = 1;

uint vsm_view_count() { return frame.vsm_local.y; }

GpuShadowView vsm_view(uint view)
{
    StructuredBuffer<GpuShadowView> views = ResourceDescriptorHeap[frame.vsm_local.x];
    return views[frame.vsm_local.z + view];
}

uint vsm_mip_pages(uint mip) { return VSM_LOCAL_PAGES >> mip; }
float vsm_mip_res(uint mip) { return VSM_LOCAL_RES / float(1u << mip); }

// The first page of `mip` among a view's pages.
uint vsm_mip_offset(uint mip)
{
    uint offset = 0;
    for (uint m = 0; m < mip; m++)
    {
        uint n = vsm_mip_pages(m);
        offset += n * n;
    }
    return offset;
}

// Page table index (also the page's id) of a local view's page.
uint vsm_local_index(uint view, uint mip, uint2 page)
{
    return VSM_SUN_PAGES + view * VSM_VIEW_PAGES + vsm_mip_offset(mip) + page.y * vsm_mip_pages(mip) + page.x;
}

void vsm_local_page(uint index, out uint view, out uint mip, out uint2 page)
{
    uint i = index - VSM_SUN_PAGES;
    view = i / VSM_VIEW_PAGES;
    uint k = i % VSM_VIEW_PAGES;
    mip = 0;
    while (mip + 1 < VSM_LOCAL_MIPS && k >= vsm_mip_pages(mip) * vsm_mip_pages(mip))
    {
        k -= vsm_mip_pages(mip) * vsm_mip_pages(mip);
        mip++;
    }
    uint n = vsm_mip_pages(mip);
    page = uint2(k % n, k / n);
}

// The view of `light` that `world` falls in (a point light: the cube face of the major axis),
// or NO_SHADOW.
uint vsm_light_view(GpuLight light, float3 world)
{
    if (light.shadow == NO_SHADOW)
    {
        return NO_SHADOW;
    }
    if (light.kind == 1)
    {
        return light.shadow;
    }
    float3 d = world - light.position;
    float3 a = abs(d);
    uint face = (a.x >= a.y && a.x >= a.z) ? (d.x >= 0.0 ? 0 : 1)
        : (a.y >= a.z ? (d.y >= 0.0 ? 2 : 3) : (d.z >= 0.0 ? 4 : 5));
    return light.shadow + face;
}

float4 vsm_view_clip(GpuShadowView v, float3 world)
{
    return mul(v.view_projection, float4(world, 1.0));
}

// Texel coordinates in `mip` of a clip position (x right, y down).
float2 vsm_view_texel(float4 clip, uint mip)
{
    float2 ndc = clip.xy / clip.w;
    return float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) * vsm_mip_res(mip);
}

// World size of a mip-0 texel at distance `d` along the view's axis.
float vsm_view_texel0(GpuShadowView v, float d)
{
    return d * 2.0 * v.forward.w / VSM_LOCAL_RES;
}

// The mip whose texels match a screen footprint at distance `d` along the view's axis.
uint vsm_view_mip(GpuShadowView v, float d, float footprint)
{
    float mip = ceil(log2(max(footprint / vsm_view_texel0(v, d), 1e-6)));
    return uint(clamp(mip, 0.0, float(VSM_LOCAL_MIPS - 1)));
}

// Distance of a world position along the view's axis.
float vsm_view_distance(GpuShadowView v, float3 world)
{
    return dot(world - v.position.xyz, v.forward.xyz);
}
