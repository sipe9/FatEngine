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

// The gather's lookup for a pixel at world position `p` (geometric normal `geometric`, shading
// normal `n`, reflection `r`) at screen position `pixel` (full resolution) and view depth
// `depth`: the probes of the 3 x 3 tiles around it, each weighted by a smooth kernel of its
// screen distance from the pixel (1.5 tiles' radius, (1 - d²/R²)²) times GI-1.0's fit (nothing
// past the cell size from the pixel's plane, else depth similarity times normal agreement to
// the 8th). The kernel follows each probe's own pixel, not its tile's centre: probes keep their
// world positions and slide across tiles as the camera turns, and bilinear weights on the tile
// grid made each one's light jump a tile whenever it crossed into the next (dots all over a
// turning view). `fit` is the share of the kernel's weight the probes that fit carry (1: all
// of it); under SCREEN_FIT the probes of the 5 x 5 tiles join with a 2.5-tile kernel, as much
// as is missing. `near_fit` is the fit before them.
GiLight screen_probe_light(float3 p, float3 geometric, float3 n, float3 r, float2 pixel, float depth, out float fit, out float near_fit)
{
    GiLight o;
    o.diffuse = 0.0;
    o.specular = 0.0;
    o.coverage = 1.0;
    uint2 tiles = screen_tiles();
    int2 tile = int2(floor(pixel / float(SCREEN_TILE)));
    float cell = screen_cell_size(p);
    RWStructuredBuffer<GpuScreenProbe> probes = screen_probes();
    RWStructuredBuffer<float4> irradiance = screen_irradiance();
    const float near_radius = 1.5 * float(SCREEN_TILE);
    const float far_radius = 2.5 * float(SCREEN_TILE);
    float spatial = 0.0;
    float weights = 0.0;
    for (uint k = 0; k < 9; k++)
    {
        int2 t = tile + int2(int(k % 3) - 1, int(k / 3) - 1);
        if (any(t < 0) || any(t >= int2(tiles)))
        {
            continue;
        }
        uint index = uint(t.y) * tiles.x + uint(t.x);
        GpuScreenProbe q = probes[index];
        if (q.depth <= 0.0)
        {
            continue;
        }
        float2 at = float2(q.pixel & 0xFFFF, q.pixel >> 16) + 0.5;
        float d2 = dot(pixel - at, pixel - at) / (near_radius * near_radius);
        if (d2 >= 1.0)
        {
            continue;
        }
        float kernel = (1.0 - d2) * (1.0 - d2);
        spatial += kernel;
        float3 qn = cache_unpack_normal(q.normal);
        float w = screen_probe_weight(q, qn, p, geometric, depth, cell) * kernel;
        if (w > 0.0)
        {
            screen_probe_add(o, irradiance, index, qn, n, r, w);
            weights += w;
        }
    }
    // The kernel's weight where every probe around fits: about 1.5 to 3 with a probe a tile; at
    // least 1, so that one far probe alone is not a full fit.
    float full = max(spatial, 1.0);
    fit = weights / full;
    near_fit = fit;
    if (fit < SCREEN_FIT)
    {
        float need = 1.0 - fit / SCREEN_FIT;
        for (uint k = 0; k < 25; k++)
        {
            int2 offset = int2(int(k % 5) - 2, int(k / 5) - 2);
            if (all(abs(offset) <= 1))
            {
                continue;
            }
            int2 t = tile + offset;
            if (any(t < 0) || any(t >= int2(tiles)))
            {
                continue;
            }
            uint index = uint(t.y) * tiles.x + uint(t.x);
            GpuScreenProbe q = probes[index];
            if (q.depth <= 0.0)
            {
                continue;
            }
            float2 at = float2(q.pixel & 0xFFFF, q.pixel >> 16) + 0.5;
            float d2 = dot(pixel - at, pixel - at) / (far_radius * far_radius);
            if (d2 >= 1.0)
            {
                continue;
            }
            float3 qn = cache_unpack_normal(q.normal);
            float w = screen_probe_weight(q, qn, p, geometric, depth, cell) * (1.0 - d2) * (1.0 - d2) * need * 0.25;
            if (w > 0.0)
            {
                screen_probe_add(o, irradiance, index, qn, n, r, w);
                weights += w;
            }
        }
        fit = weights / full;
    }
    if (weights > 0.0)
    {
        o.diffuse /= weights;
        o.specular /= weights;
    }
    return o;
}

// The screen probe debug view's colour at full-resolution pixel `px`: a probe within 3 pixels
// as a dot by its history (red: started this frame, orange: under 8 frames, yellow: under
// 24, green: older); else where the four probes around the pixel fit (gray), where the ring
// around them was needed (magenta), or where the world cache fills in (blue, by how much).
float3 screen_probe_debug(int2 px, float near_fit, float fit)
{
    uint2 tiles = screen_tiles();
    int2 tile = px / int(SCREEN_TILE);
    for (uint k = 0; k < 9; k++)
    {
        int2 t = tile + int2(int(k % 3) - 1, int(k / 3) - 1);
        if (any(t < 0) || any(t >= int2(tiles)))
        {
            continue;
        }
        GpuScreenProbe q = screen_probes()[uint(t.y) * tiles.x + uint(t.x)];
        int2 at = int2(q.pixel & 0xFFFF, q.pixel >> 16);
        if (q.depth > 0.0 && dot(float2(px - at), float2(px - at)) <= 9.0)
        {
            uint started = uint(frame.gi_screen_params.z) + 1;
            return q.history <= started ? float3(1.0, 0.05, 0.05)
                : q.history < 8 ? float3(1.0, 0.5, 0.05)
                : q.history < 24 ? float3(0.95, 0.9, 0.1)
                : float3(0.1, 0.85, 0.2);
        }
    }
    float3 gray = float3(0.55, 0.55, 0.55);
    float3 magenta = float3(0.8, 0.3, 0.8);
    float3 blue = float3(0.15, 0.3, 1.0);
    float3 c = near_fit >= SCREEN_FIT ? gray : magenta;
    return lerp(blue, c, saturate(fit / SCREEN_FIT));
}
