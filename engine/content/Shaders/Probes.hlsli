// Probe GI (M7.3, M7.4, global-illumination.md; fe_render::gi): one cascade of irradiance probes
// on a grid around the camera. Each probe stores irradiance (lux, octahedral, 8 × 8 texels) and
// visibility (mean and mean squared distance, 16 × 16; blue the share of its rays that hit back
// faces) in two atlases, each tile with a one-texel border copied across the octahedron's edges
// so bilinear filtering wraps; probe (x, y, z) has its tiles at column x + probes.x · y, row z.
// Irradiance is stored scaled by GI_STORE_SCALE (half floats).
//
// Needs `frame` (SceneFrame: gi, gi_origin, gi_probes, gi_update, gi_params, gi_rotation*) and
// PI (SceneShading.hlsli). Shading reads the probes with `gi_light`; Scene.hlsl's `gi_*` entries
// trace and update them.

static const uint GI_ON = 1;
static const uint GI_DEBUG = 2;
// The atlases hold the probes from earlier frames (M7.4: ray hits read them for more bounces).
static const uint GI_HISTORY = 4;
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

// Probe `index` (x fastest, then y, then z) as grid coordinates.
uint3 gi_probe_coord(uint index)
{
    uint3 n = gi_probe_count();
    return uint3(index % n.x, (index / n.x) % n.y, index / (n.x * n.y));
}

float3 gi_probe_position(uint3 coord)
{
    return frame.gi_origin.xyz + float3(coord) * frame.gi_origin.w;
}

// A probe's tile in the atlases (column, row).
uint2 gi_probe_tile(uint3 coord)
{
    return uint2(coord.x + gi_probe_count().x * coord.y, coord.z);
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

// Where direction `d` of the probe at `coord` is in an atlas of `texels` tiles (texture
// coordinates).
float2 gi_atlas_uv(uint3 coord, float3 d, uint texels, float2 atlas_size)
{
    float2 e = gi_oct_encode(d);
    float2 texel = float2(gi_probe_tile(coord) * (texels + 2)) + 1.0 + (e * 0.5 + 0.5) * float(texels);
    return texel / atlas_size;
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
// and the specular one (along the reflection), and how much the grid covers the point (1 a cell
// inside the grid, fading to 0 at its edge, where the caller uses the sky's light).
struct GiLight
{
    float3 diffuse;
    float3 specular;
    float coverage;
};

// How much the grid covers the point `p` biased as `gi_light` does: 1 a cell inside the grid,
// fading to 0 at its edge.
float gi_coverage(float3 p, float3 geometric, float3 v)
{
    float spacing = frame.gi_origin.w;
    float3 biased = p + (geometric * frame.gi_params.z + v * frame.gi_params.w) * spacing;
    float3 grid = (biased - frame.gi_origin.xyz) / spacing;
    float3 inside = min(grid, float3(gi_probe_count() - 1) - grid);
    return saturate(min(inside.x, min(inside.y, inside.z)));
}

// The eight probes around `p` (DDGI, Majercik et al. 2019): the point is biased off the surface
// along the geometric normal and towards the viewer `v`; each probe is weighted trilinearly, by
// the direction to it against the normal `n` (wrapped, so probes behind still count a little),
// and by visibility: Chebyshev's bound on the chance that the probe sees the point, from the mean
// and mean squared distance the probe sees in that direction. Small weights are crushed (light
// from probes behind walls). Probes inside geometry count for nothing; if all eight are, the
// point is not covered.
GiLight gi_light(float3 p, float3 geometric, float3 n, float3 v, float3 r)
{
    GiLight o;
    o.diffuse = 0.0;
    o.specular = 0.0;
    o.coverage = 0.0;
    float spacing = frame.gi_origin.w;
    uint3 count = gi_probe_count();
    float3 biased = p + (geometric * frame.gi_params.z + v * frame.gi_params.w) * spacing;
    float3 grid = (biased - frame.gi_origin.xyz) / spacing;
    float3 inside = min(grid, float3(count - 1) - grid);
    o.coverage = saturate(min(inside.x, min(inside.y, inside.z)));
    if (o.coverage <= 0.0)
    {
        return o;
    }
    int3 base = clamp(int3(floor(grid)), 0, int3(count) - 2);
    float3 alpha = saturate(grid - float3(base));
    Texture2D<float4> irradiance = ResourceDescriptorHeap[frame.gi.x];
    Texture2D<float4> visibility = ResourceDescriptorHeap[frame.gi.y];
    SamplerState linear_clamp = SamplerDescriptorHeap[frame.gi.z];
    float2 irradiance_size = float2(count.x * count.y, count.z) * (GI_IRRADIANCE_TEXELS + 2);
    float2 visibility_size = float2(count.x * count.y, count.z) * (GI_VISIBILITY_TEXELS + 2);
    float total = 0.0;
    for (uint i = 0; i < 8; i++)
    {
        uint3 offset = uint3(i, i >> 1, i >> 2) & 1;
        uint3 coord = uint3(base) + offset;
        float3 probe = gi_probe_position(coord);
        float3 corner = lerp(1.0 - alpha, alpha, float3(offset));
        float trilinear = corner.x * corner.y * corner.z;
        float3 to_probe = normalize(probe - p);
        float wrap = (dot(to_probe, n) + 1.0) * 0.5;
        float weight = wrap * wrap + 0.2;
        float3 from_probe = biased - probe;
        float distance = length(from_probe);
        float3 dir = distance > 0.0 ? from_probe / distance : float3(0.0, 0.0, 1.0);
        float3 moments = visibility.SampleLevel(linear_clamp, gi_atlas_uv(coord, dir, GI_VISIBILITY_TEXELS, visibility_size), 0).rgb;
        if (moments.z >= GI_INSIDE)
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
        o.diffuse += weight * irradiance.SampleLevel(linear_clamp, gi_atlas_uv(coord, n, GI_IRRADIANCE_TEXELS, irradiance_size), 0).rgb;
        o.specular += weight * irradiance.SampleLevel(linear_clamp, gi_atlas_uv(coord, r, GI_IRRADIANCE_TEXELS, irradiance_size), 0).rgb;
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
