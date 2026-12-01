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

bool vsm_enabled() { return frame.vsm.x != 0; }
uint vsm_atlas_pages_across() { return frame.vsm.w; }

// World size of one texel of `level`.
float vsm_texel(uint level)
{
    return frame.vsm_x.w * exp2(float(level)) / VSM_VIRTUAL;
}

// The clipmap level whose texels match the screen footprint of a pixel at `world`.
uint vsm_level(float3 world)
{
    float depth = max(dot(world - frame.camera.xyz, frame.view_forward.xyz), frame.cluster_depth.x);
    float footprint = depth * 2.0 * frame.view_up.w / frame.viewport.y;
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
