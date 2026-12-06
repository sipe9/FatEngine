// Screen probes (GI v2 step 2, docs/research/gi-v2-design.md; fe_render::screen_probes): one
// probe per 16 x 16 pixel tile on a visible surface, an 8 x 8 octahedral hemisphere of radiance
// about its geometric normal (as AMD's GI-1.0), its irradiance as a 6 x 6 octahedral hemisphere
// (the cells convolved with the cosine), which the gather blends per pixel.
//
// - `vis_screen_probe_place` (Visibility.hlsl) keeps last frame's probe that lands in each tile,
//   or puts a new one on a surface point.
// - `screen_probe_trace` (Scene.hlsl) takes last frame's probe history (re-aimed at its hit
//   points), traces 64 rays guided by it, and blends.
// - `screen_probe_filter` (Scene.hlsl) averages each cell with its neighbours' and convolves the
//   cells into the irradiance map.
//
// Irradiance is a map and not L2 spherical harmonics (GI-1.0's choice): L2's cosine lobe is 12 %
// too strong at 80° from the normal and 9 % of its peak at the horizon, and where the light
// arrives at grazing angles (a wall lit by a small emitter high above it) that made surfaces up
// to 1.6 times too bright. GI-1.0 lights emitters directly (ReSTIR), so its probes carry only the
// smooth indirect light; ours find emitters with their rays.
// - `screen_probe_light` here is the gather's lookup.
//
// Needs `frame` (SceneFrame: gi_screen*) and RadianceCache.hlsli (normal packing, hashes).

static const uint SCREEN_TILE = 16;
static const uint SCREEN_CELLS = 64;
// The irradiance map: texels across, texels in all.
static const uint SCREEN_IRRADIANCE = 6;
static const uint SCREEN_TEXELS = 36;
static const uint SCREEN_PROBES_ON = 1;
static const uint SCREEN_PROBES_HISTORY = 2;
// The distance stored for a cell whose rays miss (metres): far enough that re-aiming it from a
// probe nearby keeps its direction.
static const float SCREEN_SKY = 1e4;
// The gather's probes fit fully at this summed weight (bilinear weights times plane, depth and
// normal agreement); below it the world cache fills in.
static const float SCREEN_FIT = 0.25;

bool screen_probes_on()
{
    return (frame.gi_screen_grid.w & SCREEN_PROBES_ON) != 0;
}

bool screen_probes_history()
{
    return (frame.gi_screen_grid.w & SCREEN_PROBES_HISTORY) != 0;
}

uint screen_probes_frame()
{
    return frame.gi_screen_grid.w >> 8;
}

uint2 screen_tiles()
{
    return frame.gi_screen_grid.xy;
}

RWStructuredBuffer<GpuScreenProbe> screen_probes()
{
    return ResourceDescriptorHeap[frame.gi_screen.x];
}

RWStructuredBuffer<GpuScreenProbe> screen_previous_probes()
{
    return ResourceDescriptorHeap[frame.gi_screen.y];
}

RWStructuredBuffer<float4> screen_cells()
{
    return ResourceDescriptorHeap[frame.gi_screen.z];
}

RWStructuredBuffer<float4> screen_previous_cells()
{
    return ResourceDescriptorHeap[frame.gi_screen.w];
}

RWStructuredBuffer<float4> screen_irradiance()
{
    return ResourceDescriptorHeap[frame.gi_screen_grid.z];
}

// The cells' light's mean directions (world, octahedral 16:16 per cell), this frame's and last
// frame's.
RWStructuredBuffer<uint> screen_directions()
{
    return ResourceDescriptorHeap[frame.gi_screen_directions.x];
}

RWStructuredBuffer<uint> screen_previous_directions()
{
    return ResourceDescriptorHeap[frame.gi_screen_directions.y];
}

// The probes' frame about their normal `n`: tangent, bitangent (Duff et al. 2017, as
// RtHit.hlsli's `rt_basis`; the gather needs the same one as the rays).
void screen_basis(float3 n, out float3 t, out float3 b)
{
    float s = n.z >= 0.0 ? 1.0 : -1.0;
    float a = -1.0 / (s + n.z);
    float k = n.x * n.y * a;
    t = float3(1.0 + s * n.x * n.x * a, s * k, -s * n.x);
    b = float3(k, s + n.y * n.y * a, -n.y);
}

// The cell size every plane test uses at `p` (metres): about 8 pixels' footprint there (GI-1.0's
// adaptive cell size).
float screen_cell_size(float3 p)
{
    return distance(frame.camera.xyz, p) * frame.gi_screen_params.x;
}

// The hemisphere direction (z up) at `uv` in [0, 1]^2 of the octahedral hemisphere map: the
// square turned 45° onto the octahedron's upper half.
float3 screen_hemi_point(float2 uv)
{
    float2 p = uv * 2.0 - 1.0;
    float2 d = float2(p.x + p.y, p.x - p.y) * 0.5;
    return float3(d, 1.0 - abs(d.x) - abs(d.y));
}

float3 screen_hemi_direction(float2 uv)
{
    return normalize(screen_hemi_point(uv));
}

// The map's `uv` for direction `d` (z >= 0).
float2 screen_hemi_uv(float3 d)
{
    float2 p = d.xy / (abs(d.x) + abs(d.y) + d.z);
    return float2(p.x + p.y, p.x - p.y) * 0.5 + 0.5;
}

// The cell of `uv` (0 to 63, row by row).
uint screen_cell(float2 uv)
{
    uint2 c = min(uint2(max(uv, 0.0) * 8.0), 7u);
    return c.y * 8 + c.x;
}

// The centre of cell `c` in the map.
float2 screen_cell_uv(uint c)
{
    return (float2(c % 8, c / 8) + 0.5) / 8.0;
}

// The solid angle around `uv` relative to other points of the map: the octahedron's face seen
// from its centre (dω ∝ dA / r³).
float screen_cell_weight(float2 uv)
{
    float r = length(screen_hemi_point(uv));
    return 1.0 / (r * r * r);
}

// The direction of irradiance texel `i` (0 to 35, row by row) in the probe's frame.
float3 screen_texel_direction(uint i)
{
    return screen_hemi_direction((float2(i % SCREEN_IRRADIANCE, i / SCREEN_IRRADIANCE) + 0.5) / float(SCREEN_IRRADIANCE));
}

// Probe `index`'s irradiance facing `d` (world; lux, unexposed), the probe's frame `t`, `b`,
// `n`: the map holds the cosine-weighted mean radiance (bilinear between texels, directions below
// its horizon taken at the horizon), times the irradiance light from every direction of the
// probe's hemisphere alike would give, π (1 + cos θ) / 2 at θ from its normal.
float3 screen_probe_irradiance(RWStructuredBuffer<float4> irradiance, uint index, float3 t, float3 b, float3 n, float3 d)
{
    float3 local = float3(dot(d, t), dot(d, b), max(dot(d, n), 0.0));
    float l1 = abs(local.x) + abs(local.y) + local.z;
    float2 uv = l1 > 0.0 ? screen_hemi_uv(local) : float2(0.5, 0.5);
    float2 f = clamp(uv * float(SCREEN_IRRADIANCE) - 0.5, 0.0, float(SCREEN_IRRADIANCE - 1));
    uint2 i0 = uint2(f);
    uint2 i1 = min(i0 + 1, SCREEN_IRRADIANCE - 1);
    float2 w = f - float2(i0);
    uint first = index * SCREEN_TEXELS;
    float3 e00 = irradiance[first + i0.y * SCREEN_IRRADIANCE + i0.x].rgb;
    float3 e10 = irradiance[first + i0.y * SCREEN_IRRADIANCE + i1.x].rgb;
    float3 e01 = irradiance[first + i1.y * SCREEN_IRRADIANCE + i0.x].rgb;
    float3 e11 = irradiance[first + i1.y * SCREEN_IRRADIANCE + i1.x].rgb;
    return lerp(lerp(e00, e10, w.x), lerp(e01, e11, w.x), w.y) * (0.5 * PI * (1.0 + dot(d, n)));
}

// One probe's weight for a visible surface point `p` (geometric normal `geometric`, view depth
// `depth`, cell size `cell`): 0 past the cell size from the point's plane or facing away, else
// (depth similarity × normal agreement)^8 (GI-1.0's interpolation weights).
float screen_probe_weight(GpuScreenProbe q, float3 qn, float3 p, float3 geometric, float depth, float cell)
{
    if (q.depth <= 0.0 || abs(dot(q.position - p, geometric)) > cell)
    {
        return 0.0;
    }
    float w = saturate(1.0 - abs(q.depth - depth) / max(depth, 1e-4)) * max(dot(geometric, qn), 0.0);
    w *= w;
    w *= w;
    return w * w;
}

// Adds probe `index`'s light at weight `w` (diffuse facing `n`, specular facing `r`).
void screen_probe_add(inout GiLight o, RWStructuredBuffer<float4> irradiance, uint index, float3 qn, float3 n, float3 r, float w)
{
    float3 qt;
    float3 qb;
    screen_basis(qn, qt, qb);
    o.diffuse += w * screen_probe_irradiance(irradiance, index, qt, qb, qn, n);
    o.specular += w * screen_probe_irradiance(irradiance, index, qt, qb, qn, r);
}

// The screen probes' light at a visible surface point `p` (geometric normal `geometric`, facing
// the camera; shading normal `n`, reflection `r`) seen at `pixel` (full resolution, centre) at
// view depth `depth`: the four probes of the tiles around the pixel, bilinear, each weighted by
// `screen_probe_weight` (GI-1.0's interpolation, without its relaxed fallback, which leaks).
// Where those fit poorly (a pixel on a surface its tiles' probes are not on, by an edge), the 12
// tiles around them join, fading with distance and faded in as the four's fit drops (a cheap
// form of GI-1.0's search for the nearest probes). `fit`: the summed weight, how far the result
// can be trusted (SCREEN_FIT: fully).
GiLight screen_probe_light(float3 p, float3 geometric, float3 n, float3 r, float2 pixel, float depth, out float fit)
{
    GiLight o;
    o.diffuse = 0.0;
    o.specular = 0.0;
    o.coverage = 1.0;
    fit = 0.0;
    uint2 tiles = screen_tiles();
    float2 f = pixel / float(SCREEN_TILE) - 0.5;
    int2 base = int2(floor(f));
    float2 t = f - float2(base);
    float cell = screen_cell_size(p);
    RWStructuredBuffer<GpuScreenProbe> probes = screen_probes();
    RWStructuredBuffer<float4> irradiance = screen_irradiance();
    [unroll]
    for (uint k = 0; k < 4; k++)
    {
        uint2 corner = uint2(k & 1, k >> 1);
        int2 tile = base + int2(corner);
        float bilinear = (corner.x == 1 ? t.x : 1.0 - t.x) * (corner.y == 1 ? t.y : 1.0 - t.y);
        if (any(tile < 0) || any(tile >= int2(tiles)) || bilinear <= 0.0)
        {
            continue;
        }
        uint index = uint(tile.y) * tiles.x + uint(tile.x);
        GpuScreenProbe q = probes[index];
        float3 qn = cache_unpack_normal(q.normal);
        float w = screen_probe_weight(q, qn, p, geometric, depth, cell) * bilinear;
        if (w > 0.0)
        {
            screen_probe_add(o, irradiance, index, qn, n, r, w);
            fit += w;
        }
    }
    if (fit < SCREEN_FIT)
    {
        float need = 1.0 - fit / SCREEN_FIT;
        for (uint k = 0; k < 16; k++)
        {
            int2 offset = int2(k & 3, k >> 2) - 1;
            if (all(offset >= 0) && all(offset <= 1))
            {
                continue;
            }
            int2 tile = base + offset;
            if (any(tile < 0) || any(tile >= int2(tiles)))
            {
                continue;
            }
            // Distance in tiles from the pixel to the tile's centre: 1 to about 2.9.
            float d = length(float2(offset) - t);
            float falloff = saturate(1.5 - 0.5 * d);
            uint index = uint(tile.y) * tiles.x + uint(tile.x);
            GpuScreenProbe q = probes[index];
            float3 qn = cache_unpack_normal(q.normal);
            float w = screen_probe_weight(q, qn, p, geometric, depth, cell) * falloff * need * 0.25;
            if (w > 0.0)
            {
                screen_probe_add(o, irradiance, index, qn, n, r, w);
                fit += w;
            }
        }
    }
    if (fit > 0.0)
    {
        o.diffuse /= fit;
        o.specular /= fit;
    }
    return o;
}
