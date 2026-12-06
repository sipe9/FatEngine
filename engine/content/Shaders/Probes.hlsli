// Probe GI (M7.3–M7.5, global-illumination.md; fe_render::gi): a clipmap of irradiance probe
// grids around the camera, cascade k's probes spacing · 2^k apart. Each probe stores irradiance
// (lux, octahedral, 8 × 8 texels) and visibility (mean and mean squared distance, 16 × 16; blue
// the share of its rays that hit back faces) in two atlases, each tile with a one-texel border
// copied across the octahedron's edges so bilinear filtering wraps. A probe's storage slot is its
// world cell modulo the grid size (the grids scroll, the probes stay in their slots); slot
// (x, y, z) of cascade k has its tiles at column x + probes.x · y, row z + probes.z · k.
// Irradiance is stored scaled by GI_STORE_SCALE (half floats).
//
// Needs `frame` (SceneFrame: gi*, gi_cascades) and PI (SceneShading.hlsli). Shading reads the
// probes with `gi_light`; Scene.hlsl's `gi_*` entries schedule, trace and update them.

static const uint GI_ON = 1;
static const uint GI_DEBUG = 2;
// The atlases hold the probes from earlier frames (M7.4: ray hits read them for more bounces).
static const uint GI_HISTORY = 4;
// Every probe starts over this frame (the distant light jumped: a cut to another time of day).
static const uint GI_RESTART = 8;
// GpuProbe::flags (fe_render::types): updated this frame; inside geometry.
static const uint GI_PROBE_SCHEDULED = 1;
static const uint GI_PROBE_INACTIVE = 2;
static const uint GI_IRRADIANCE_TEXELS = 8;
static const uint GI_VISIBILITY_TEXELS = 16;
static const uint GI_MAX_RAYS = 256;
static const float GI_STORE_SCALE = 1.0 / 1024.0;
// Probes whose rays hit back faces this often are inside geometry: shading skips them (their
// light is the inside of a wall). Relocation moves them out with the clipmap (M7.5).
static const float GI_INSIDE = 0.25;
// The distance a miss stands for (visibility saturates well before it).
static const float GI_MISS_DISTANCE = 1e4;

bool gi_on()
{
    return (frame.gi.w & GI_ON) != 0;
}

uint3 gi_probe_count()
{
    return frame.gi_probes.xyz;
}

uint gi_probes_per_cascade()
{
    uint3 n = gi_probe_count();
    return n.x * n.y * n.z;
}

uint gi_cascade_count()
{
    return frame.gi_cascades.z;
}

GpuGiCascade gi_cascade(uint k)
{
    StructuredBuffer<GpuGiCascade> cascades = ResourceDescriptorHeap[frame.gi_cascades.x];
    return cascades[frame.gi_cascades.y + k];
}

// A probe's state for reading (shading) and for updating (the GI passes).
GpuProbe gi_probe_state(uint probe)
{
    StructuredBuffer<GpuProbe> states = ResourceDescriptorHeap[frame.gi_cascades.w];
    return states[probe];
}

// The storage slot of a world cell: the cell modulo the grid size (fe_render::gi::storage_coord).
uint3 gi_storage(int3 cell)
{
    int3 n = int3(gi_probe_count());
    return uint3(((cell % n) + n) % n);
}

// The world cell a slot of cascade `c` stands for this frame: the one inside the grid.
int3 gi_slot_cell(GpuGiCascade c, uint3 slot)
{
    int3 n = int3(gi_probe_count());
    return c.origin + (((int3(slot) - c.origin) % n) + n) % n;
}

// Probe `index` among every cascade's probes: its cascade and slot (x fastest, then y, then z).
uint gi_probe_cascade(uint index)
{
    return index / gi_probes_per_cascade();
}

uint3 gi_probe_slot(uint index)
{
    uint3 n = gi_probe_count();
    uint i = index % gi_probes_per_cascade();
    return uint3(i % n.x, (i / n.x) % n.y, i / (n.x * n.y));
}

uint gi_probe_index(uint k, uint3 slot)
{
    uint3 n = gi_probe_count();
    return k * gi_probes_per_cascade() + slot.x + n.x * (slot.y + n.y * slot.z);
}

// A probe's tile in the atlases (column, row).
uint2 gi_probe_tile(uint k, uint3 slot)
{
    uint3 n = gi_probe_count();
    return uint2(slot.x + n.x * slot.y, slot.z + n.z * k);
}

uint2 gi_tile_of(uint index)
{
    return gi_probe_tile(gi_probe_cascade(index), gi_probe_slot(index));
}

// Where a probe is: its world cell, moved by relocation if its state holds this cell (a slot whose
// state holds another cell has just entered the grid: no offset yet).
float3 gi_probe_world(GpuGiCascade c, int3 cell, GpuProbe state)
{
    float3 p = float3(cell) * c.spacing;
    return all(state.cell == cell) ? p + state.offset : p;
}

// Probe `index`'s cascade, world cell and position this frame.
float3 gi_probe_position(uint index)
{
    GpuGiCascade c = gi_cascade(gi_probe_cascade(index));
    int3 cell = gi_slot_cell(c, gi_probe_slot(index));
    return gi_probe_world(c, cell, gi_probe_state(index));
}

// A unit direction's point on the octahedral square [-1, 1]² (fe_render::gi::oct_encode).
float2 gi_oct_encode(float3 d)
{
    d /= abs(d.x) + abs(d.y) + abs(d.z);
    float2 e = d.xy;
    if (d.z < 0.0)
    {
        e = (1.0 - abs(d.yx)) * select(d.xy >= 0.0, 1.0, -1.0);
    }
    return e;
}

float3 gi_oct_decode(float2 e)
{
    float3 d = float3(e, 1.0 - abs(e.x) - abs(e.y));
    if (d.z < 0.0)
    {
        d.xy = (1.0 - abs(d.yx)) * select(d.xy >= 0.0, 1.0, -1.0);
    }
    return normalize(d);
}

// The interior texel (tile coordinates, 1 to `texels`) a tile texel holds: itself inside, the
// texel across the octahedron's edge on the border (fe_render::gi::border_source).
uint2 gi_border_source(uint2 texel, uint texels)
{
    uint last = texels + 1;
    bool edge_x = texel.x == 0 || texel.x == last;
    bool edge_y = texel.y == 0 || texel.y == last;
    if (edge_x && edge_y)
    {
        return uint2(texel.x == 0 ? texels : 1, texel.y == 0 ? texels : 1);
    }
    if (edge_y)
    {
        return uint2(last - texel.x, texel.y == 0 ? 1 : texels);
    }
    if (edge_x)
    {
        return uint2(texel.x == 0 ? 1 : texels, last - texel.y);
    }
    return texel;
}

// The direction an interior texel's centre stands for.
float3 gi_texel_direction(uint2 texel, uint texels)
{
    return gi_oct_decode((float2(texel - 1) + 0.5) / float(texels) * 2.0 - 1.0);
}

// Where direction `d` of the probe whose tile is `tile` is in an atlas of `texels` tiles
// (texture coordinates).
float2 gi_atlas_uv_oct(uint2 tile, float2 e, uint texels, float2 atlas_size)
{
    float2 texel = float2(tile * (texels + 2)) + 1.0 + (e * 0.5 + 0.5) * float(texels);
    return texel / atlas_size;
}

float2 gi_atlas_uv(uint2 tile, float3 d, uint texels, float2 atlas_size)
{
    return gi_atlas_uv_oct(tile, gi_oct_encode(d), texels, atlas_size);
}

// Ray `i` of this frame's rays: a spherical Fibonacci point turned by the frame's rotation
// (fe_render::gi::ray_direction).
float3 gi_ray_direction(uint i)
{
    float n = float(frame.gi_probes.w);
    float phi = 2.0 * PI * frac(float(i) * 0.618034);
    float cos_theta = 1.0 - (2.0 * float(i) + 1.0) / n;
    float sin_theta = sqrt(max(0.0, 1.0 - cos_theta * cos_theta));
    float3 d = float3(cos(phi) * sin_theta, sin(phi) * sin_theta, cos_theta);
    float3x3 rotation = float3x3(frame.gi_rotation0.xyz, frame.gi_rotation1.xyz, frame.gi_rotation2.xyz);
    return mul(rotation, d);
}

// The probes' light at a surface point: irradiance (lux) for the diffuse lobe (along the normal)
// and the specular one (along the reflection), and how much the clipmap covers the point (1
// inside the finest cascade that reaches it, fading to 0 past the coarsest one's edge, where the
// caller uses the sky's light).
struct GiLight
{
    float3 diffuse;
    float3 specular;
    float coverage;
};

// How much cascade `c` covers the point `p` biased as `gi_light` does (in its own spacings): 1 a
// cell inside its grid, fading to 0 at its edge.
float gi_cascade_coverage(GpuGiCascade c, float3 p, float3 geometric, float3 v)
{
    float3 biased = p + (geometric * frame.gi_params.z + v * frame.gi_params.w) * c.spacing;
    float3 grid = biased / c.spacing - float3(c.origin);
    float3 inside = min(grid, float3(gi_probe_count() - 1) - grid);
    return saturate(min(inside.x, min(inside.y, inside.z)));
}

// How much the clipmap covers the point: the cascades' coverage together.
float gi_coverage(float3 p, float3 geometric, float3 v)
{
    float open = 1.0;
    for (uint k = 0; k < gi_cascade_count() && open > 0.0; k++)
    {
        open *= 1.0 - gi_cascade_coverage(gi_cascade(k), p, geometric, v);
    }
    return 1.0 - open;
}

// The eight probes of cascade `k` around `p` (DDGI, Majercik et al. 2019): the point is biased off
// the surface along the geometric normal and towards the viewer `v`; each probe is weighted
// trilinearly, by the direction to it against the normal `n` (wrapped, so probes behind still
// count a little), and by visibility: Chebyshev's bound on the chance that the probe sees the
// point, from the mean and mean squared distance the probe sees in that direction. Small weights
// are crushed (light from probes behind walls). Probes inside geometry count for nothing; if all
// eight are, the cascade does not cover the point.
GiLight gi_cascade_light(uint k, float3 p, float3 geometric, float3 n, float3 v, float3 r)
{
    GiLight o;
    o.diffuse = 0.0;
    o.specular = 0.0;
    GpuGiCascade c = gi_cascade(k);
    o.coverage = gi_cascade_coverage(c, p, geometric, v);
    if (o.coverage <= 0.0)
    {
        return o;
    }
    uint3 count = gi_probe_count();
    float spacing = c.spacing;
    float3 biased = p + (geometric * frame.gi_params.z + v * frame.gi_params.w) * spacing;
    float3 grid = biased / spacing - float3(c.origin);
    int3 base = clamp(int3(floor(grid)), 0, int3(count) - 2);
    float3 alpha = saturate(grid - float3(base));
    Texture2D<float4> irradiance = ResourceDescriptorHeap[frame.gi.x];
    Texture2D<float4> visibility = ResourceDescriptorHeap[frame.gi.y];
    SamplerState linear_clamp = SamplerDescriptorHeap[frame.gi.z];
    float2 irradiance_size = float2(count.x * count.y, count.z * gi_cascade_count()) * (GI_IRRADIANCE_TEXELS + 2);
    float2 visibility_size = float2(count.x * count.y, count.z * gi_cascade_count()) * (GI_VISIBILITY_TEXELS + 2);
    // Per cascade, not per probe: the base cell's storage slot (each corner's wraps by one at
    // most) and the octahedral points of the normal and the reflection.
    uint3 base_slot = gi_storage(c.origin + base);
    float2 oct_n = gi_oct_encode(n);
    float2 oct_r = gi_oct_encode(r);
    float total = 0.0;
    [loop]
    for (uint i = 0; i < 8; i++)
    {
        uint3 offset = uint3(i, i >> 1, i >> 2) & 1;
        int3 cell = c.origin + base + int3(offset);
        uint3 slot = base_slot + offset;
        slot = select(slot >= count, slot - count, slot);
        uint index = gi_probe_index(k, slot);
        uint2 tile = gi_probe_tile(k, slot);
        GpuProbe state = gi_probe_state(index);
        float3 probe = gi_probe_world(c, cell, state);
        float3 corner = lerp(1.0 - alpha, alpha, float3(offset));
        float trilinear = corner.x * corner.y * corner.z;
        float3 to_probe = normalize(probe - p);
        float wrap = (dot(to_probe, n) + 1.0) * 0.5;
        float weight = wrap * wrap + 0.2;
        float3 from_probe = biased - probe;
        float distance = length(from_probe);
        float3 dir = distance > 0.0 ? from_probe / distance : float3(0.0, 0.0, 1.0);
        float3 moments = visibility.SampleLevel(linear_clamp, gi_atlas_uv(tile, dir, GI_VISIBILITY_TEXELS, visibility_size), 0).rgb;
        // Inside geometry (inactive), or not updated since it entered the grid: no light.
        if (moments.z >= GI_INSIDE || any(state.cell != cell) || state.updates == 0)
        {
            continue;
        }
        if (distance > moments.x)
        {
            float variance = abs(moments.x * moments.x - moments.y);
            float d = distance - moments.x;
            float chebyshev = variance / (variance + d * d);
            weight *= max(0.05, chebyshev * chebyshev * chebyshev);
        }
        weight = max(weight, 1e-6);
        const float crush = 0.2;
        if (weight < crush)
        {
            weight *= weight * weight / (crush * crush);
        }
        weight *= trilinear;
        o.diffuse += weight * irradiance.SampleLevel(linear_clamp, gi_atlas_uv_oct(tile, oct_n, GI_IRRADIANCE_TEXELS, irradiance_size), 0).rgb;
        o.specular += weight * irradiance.SampleLevel(linear_clamp, gi_atlas_uv_oct(tile, oct_r, GI_IRRADIANCE_TEXELS, irradiance_size), 0).rgb;
        total += weight;
    }
    if (total <= 0.0)
    {
        o.coverage = 0.0;
        return o;
    }
    float scale = 1.0 / (total * GI_STORE_SCALE);
    o.diffuse *= scale;
    o.specular *= scale;
    return o;
}

#include <Engine/Shaders/RadianceCache.hlsli>
#include <Engine/Shaders/ScreenProbes.hlsli>

// The clipmap's light at a point: the finest cascade that covers it, blended into the next one
// over its edge cell (and past the coarsest one's edge into the caller's sky). With the world
// radiance cache on (GI v2), the cache's light instead.
GiLight gi_light(float3 p, float3 geometric, float3 n, float3 v, float3 r)
{
    if (cache_on())
    {
        return cache_light(p, geometric, n, r);
    }
    GiLight o;
    o.diffuse = 0.0;
    o.specular = 0.0;
    float open = 1.0;
    for (uint k = 0; k < gi_cascade_count() && open > 0.0; k++)
    {
        GiLight g = gi_cascade_light(k, p, geometric, n, v, r);
        float w = open * g.coverage;
        o.diffuse += g.diffuse * w;
        o.specular += g.specular * w;
        open -= w;
    }
    o.coverage = 1.0 - open;
    if (o.coverage > 0.0)
    {
        o.diffuse /= o.coverage;
        o.specular /= o.coverage;
    }
    return o;
}

// How sharply the gathered light's upsampling turns away from a texel whose surface lies at
// another depth (relative depth difference; the gather's texels are half resolution), and from
// one whose normal turns away from the pixel's (the eighth power of their cosine: across a
// right-angled crease, where depth is continuous, a texel counts for nothing).
static const float GI_GATHER_DEPTH_SHARPNESS = 20.0;

// A unit normal in 32 bits (the gather's normal texture): 10 bits an axis, [-1, 1] as 0 to 1022.
// Unpacking is a few integer operations (shading reads four).
uint gi_pack_normal(float3 n)
{
    uint3 q = uint3(round(saturate(n * 0.5 + 0.5) * 1022.0));
    return q.x | (q.y << 10) | (q.z << 20);
}

float3 gi_unpack_normal(uint packed)
{
    return float3(uint3(packed, packed >> 10, packed >> 20) & 1023) * (2.0 / 1022.0) - 1.0;
}

// The probes' light the gather pass (M7.9, `vis_gi_gather`) left around full-resolution pixel
// position `pixel` showing `world` with geometric normal `geometric` (the visibility path). The
// gather runs at half resolution, texel i for the 2 x 2 pixels from 2i (at the nearest of them;
// view depth in the specular texture's w, 0 where all four are background; its normal in the
// normal texture): the four texels around the pixel bilinearly, each weighted down as its depth
// departs from this pixel's and as its normal turns away, or where none fits the best of them.
// The textures hold the diffuse lobe's irradiance with the coverage and the specular lobe's,
// scaled by `GI_STORE_SCALE` like the atlas.
GiLight gi_gathered(float2 pixel, float3 world, float3 geometric)
{
    Texture2D<float4> diffuse = ResourceDescriptorHeap[frame.gi_gather.x];
    Texture2D<float4> specular = ResourceDescriptorHeap[frame.gi_gather.y];
    Texture2D<uint> normals = ResourceDescriptorHeap[frame.gi_gather_normal.x];
    float depth = view_depth(world);
    float2 f = (pixel - 0.5) * 0.5;
    int2 i0 = int2(floor(f));
    float2 t = f - float2(i0);
    int2 last = int2((uint2(frame.viewport.xy) + 1) / 2) - 1;
    float4 sum_d = 0.0;
    float3 sum_s = 0.0;
    float weight = 0.0;
    float4 best_d = 0.0;
    float3 best_s = 0.0;
    float best = 1e30;
    [unroll]
    for (uint k = 0; k < 4; k++)
    {
        int2 o = int2(k & 1, k >> 1);
        int3 at = int3(clamp(i0 + o, 0, last), 0);
        float4 d = diffuse.Load(at);
        float4 sp = specular.Load(at);
        float gap = sp.w > 0.0 ? abs(sp.w - depth) / depth : 1e30;
        float facing = saturate(dot(gi_unpack_normal(normals.Load(at)), geometric));
        float facing2 = facing * facing;
        float facing4 = facing2 * facing2;
        float w = (o.x ? t.x : 1.0 - t.x) * (o.y ? t.y : 1.0 - t.y)
            * saturate(1.0 - gap * GI_GATHER_DEPTH_SHARPNESS) * (facing4 * facing4);
        sum_d += d * w;
        sum_s += sp.rgb * w;
        weight += w;
        // The best fit where none fits: nearest in depth, then in direction.
        float misfit = gap * GI_GATHER_DEPTH_SHARPNESS + (1.0 - facing);
        if (misfit < best)
        {
            best = misfit;
            best_d = d;
            best_s = sp.rgb;
        }
    }
    if (weight > 1e-3)
    {
        sum_d /= weight;
        sum_s /= weight;
    }
    else
    {
        sum_d = best_d;
        sum_s = best_s;
    }
    GiLight o;
    o.diffuse = sum_d.rgb * (1.0 / GI_STORE_SCALE);
    o.specular = sum_s * (1.0 / GI_STORE_SCALE);
    o.coverage = sum_d.a;
    return o;
}
