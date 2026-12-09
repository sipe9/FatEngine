// The material node library (D-031, materials.md): the operations of a layer stack, read from a
// compose program (fe_material::program's layout). Each function matches its counterpart in
// fe_material (Rust), which is the reference: GPU tests hold the two to the same results.
//
// Images are float textures in linear light (normal maps: unit tangent-space XYZ), sampled at
// full resolution, bilinear between texel centres, wrapping at the edges.
#ifndef MATERIAL_NODES_HLSLI
#define MATERIAL_NODES_HLSLI

static const uint MAT_NO_TEXTURE = 0xFFFFFFFFu;
static const uint MAT_HEADER_WORDS = 4;
static const uint MAT_SOURCE_WORDS = 32;
static const uint MAT_LAYER_WORDS = MAT_SOURCE_WORDS + 12;

// A layer record's words after its source.
static const uint MAT_LAYER_OPACITY = MAT_SOURCE_WORDS;
static const uint MAT_LAYER_BLENDS = MAT_SOURCE_WORDS + 1; // base colour, metallic, roughness, occlusion, emissive
static const uint MAT_LAYER_NORMAL = MAT_SOURCE_WORDS + 6;
static const uint MAT_LAYER_MASK_FIRST = MAT_SOURCE_WORDS + 7;
static const uint MAT_LAYER_MASK_COUNT = MAT_SOURCE_WORDS + 8;
static const uint MAT_LAYER_HEIGHT = MAT_SOURCE_WORDS + 9;
static const uint MAT_MASK_WORDS = 12;

static const uint MAT_MASK_TEXTURE = 0;
static const uint MAT_MASK_SOURCE_ALPHA = 1;
static const uint MAT_MASK_CONSTANT = 2;
static const uint MAT_MASK_NOISE = 3;
static const uint MAT_MASK_HEIGHT_BLEND = 4;

// Noise kinds (fe_material::program::noise_code).
static const uint MAT_NOISE_VALUE = 0;
static const uint MAT_NOISE_GRADIENT = 1;
static const uint MAT_NOISE_CELLULAR = 2;

// Blend codes (fe_material::program::blend_code).
static const uint MAT_BLEND_NORMAL = 0;
static const uint MAT_BLEND_MULTIPLY = 1;
static const uint MAT_BLEND_ADD = 2;
static const uint MAT_BLEND_SUBTRACT = 3;
static const uint MAT_BLEND_SCREEN = 4;
static const uint MAT_BLEND_OVERLAY = 5;
static const uint MAT_BLEND_DARKEN = 6;
static const uint MAT_BLEND_LIGHTEN = 7;
static const uint MAT_BLEND_PASS_THROUGH = 8;

static const uint MAT_NORMAL_COMBINE = 0;
static const uint MAT_NORMAL_REPLACE = 1;

// Mask combine codes.
static const uint MAT_COMBINE_MULTIPLY = 0;
static const uint MAT_COMBINE_ADD = 1;
static const uint MAT_COMBINE_SUBTRACT = 2;
static const uint MAT_COMBINE_MAX = 3;

struct MatSurface
{
    float4 base_color; // linear RGB and alpha
    float metallic;
    float roughness;
    float occlusion;
    float3 emissive; // linear RGB, unbounded
    float3 normal; // unit tangent space
    float height; // 0 to 1
};

// A compose program and the bindless SRVs of its texture slots.
// A texture table entry: the descriptor index, and how to read it (fe_render::types
// MAT_TEXTURE_GRAY, MAT_TEXTURE_NORMAL_MAP): cooked textures read back as the CPU evaluator's.
static const uint MAT_TEXTURE_NORMAL_MAP = 0x80000000u;
static const uint MAT_TEXTURE_GRAY = 0x40000000u;
static const uint MAT_TEXTURE_INDEX = 0x3FFFFFFFu;

struct MatProgram
{
    ByteAddressBuffer words;
    ByteAddressBuffer textures; // slot -> descriptor index | read flags
    // UV distance between neighbouring output texels, scaled by the source's tiling: texture
    // reads take the mip whose texels are at least that far apart (a texture of one mip, as the
    // CPU bake reads, is unaffected).
    float footprint;
};

uint mat_word(MatProgram p, uint i)
{
    return p.words.Load(i * 4);
}

float mat_float(MatProgram p, uint i)
{
    return asfloat(p.words.Load(i * 4));
}

uint mat_wrap(int v, uint n)
{
    int m = v % (int)n;
    return (uint)(m < 0 ? m + (int)n : m);
}

// Bilinear sample of the image in `slot` at `uv`, wrapping (fe_material::Image::sample).
float4 mat_sample(MatProgram p, uint slot, float2 uv)
{
    uint entry = p.textures.Load(slot * 4);
    Texture2D<float4> t = ResourceDescriptorHeap[entry & MAT_TEXTURE_INDEX];
    uint w, h, mips;
    t.GetDimensions(0, w, h, mips);
    // The mip whose texel spacing first reaches the footprint.
    float lod = log2(max(p.footprint * (float)max(w, h), 1.0));
    uint mip = min((uint)floor(lod), mips - 1);
    w = max(w >> mip, 1u);
    h = max(h >> mip, 1u);
    float x = uv.x * (float)w - 0.5;
    float y = uv.y * (float)h - 0.5;
    float x0 = floor(x);
    float y0 = floor(y);
    float fx = x - x0;
    float fy = y - y0;
    int ix = (int)x0;
    int iy = (int)y0;
    uint xa = mat_wrap(ix, w);
    uint xb = mat_wrap(ix + 1, w);
    uint ya = mat_wrap(iy, h);
    uint yb = mat_wrap(iy + 1, h);
    float4 a = t.Load(int3(xa, ya, mip));
    float4 b = t.Load(int3(xb, ya, mip));
    float4 c = t.Load(int3(xa, yb, mip));
    float4 d = t.Load(int3(xb, yb, mip));
    float4 top = a + (b - a) * fx;
    float4 bottom = c + (d - c) * fx;
    float4 v = top + (bottom - top) * fy;
    if ((entry & MAT_TEXTURE_GRAY) != 0)
    {
        // One channel (BC4): gray in R, G and B.
        v = float4(v.xxx, 1.0);
    }
    if ((entry & MAT_TEXTURE_NORMAL_MAP) != 0)
    {
        // X and Y in 0 to 1 (BC5): the unit vector.
        float2 xy = v.xy * 2.0 - 1.0;
        v = float4(xy, sqrt(saturate(1.0 - dot(xy, xy))), 1.0);
    }
    return v;
}

// Tileable noise (fe_material::noise).
uint mat_hash(uint x, uint y, uint seed)
{
    uint h = (x * 0x8DA6B343u) ^ (y * 0xD8163841u) ^ (seed * 0xCB1AB31Fu);
    h = (h ^ (h >> 16)) * 0x7FEB352Du;
    h = (h ^ (h >> 15)) * 0x846CA68Bu;
    return h ^ (h >> 16);
}

float mat_unit(uint h)
{
    return (float)(h >> 8) / 16777216.0;
}

float mat_fade(float t)
{
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}

static const float MAT_DIAGONAL = 0.70710677;

float2 mat_gradient(uint h)
{
    switch (h & 7u)
    {
    case 0: return float2(1.0, 0.0);
    case 1: return float2(-1.0, 0.0);
    case 2: return float2(0.0, 1.0);
    case 3: return float2(0.0, -1.0);
    case 4: return float2(MAT_DIAGONAL, MAT_DIAGONAL);
    case 5: return float2(-MAT_DIAGONAL, MAT_DIAGONAL);
    case 6: return float2(MAT_DIAGONAL, -MAT_DIAGONAL);
    default: return float2(-MAT_DIAGONAL, -MAT_DIAGONAL);
    }
}

float mat_corner(uint kind, uint h, float2 f, int dx, int dy)
{
    if (kind == MAT_NOISE_VALUE)
    {
        return mat_unit(h);
    }
    float2 g = mat_gradient(h);
    float n = g.x * (f.x - (float)dx) + g.y * (f.y - (float)dy);
    return n * MAT_DIAGONAL + 0.5;
}

// One octave at `uv` with `period` cells per UV unit, in [0, 1] (fe_material::noise::octave).
float mat_octave(uint kind, float2 uv, uint2 period, uint seed)
{
    float2 q = float2(uv.x * (float)period.x, uv.y * (float)period.y);
    float2 cell = floor(q);
    float2 f = q - cell;
    int cx = (int)cell.x;
    int cy = (int)cell.y;
    if (kind == MAT_NOISE_CELLULAR)
    {
        float nearest = 2.0;
        for (int dy = -1; dy <= 1; dy++)
        {
            for (int dx = -1; dx <= 1; dx++)
            {
                uint h = mat_hash(mat_wrap(cx + dx, period.x), mat_wrap(cy + dy, period.y), seed);
                float2 pt = float2((float)dx + mat_unit(h), (float)dy + mat_unit(mat_hash(h, 0x68E31DA4u, seed)));
                float2 d = pt - f;
                nearest = min(nearest, d.x * d.x + d.y * d.y);
            }
        }
        return min(sqrt(nearest), 1.0);
    }
    uint x0 = mat_wrap(cx, period.x);
    uint x1 = mat_wrap(cx + 1, period.x);
    uint y0 = mat_wrap(cy, period.y);
    uint y1 = mat_wrap(cy + 1, period.y);
    float c00 = mat_corner(kind, mat_hash(x0, y0, seed), f, 0, 0);
    float c10 = mat_corner(kind, mat_hash(x1, y0, seed), f, 1, 0);
    float c01 = mat_corner(kind, mat_hash(x0, y1, seed), f, 0, 1);
    float c11 = mat_corner(kind, mat_hash(x1, y1, seed), f, 1, 1);
    float u = mat_fade(f.x);
    float v = mat_fade(f.y);
    float top = c00 + (c10 - c00) * u;
    float bottom = c01 + (c11 - c01) * u;
    return saturate(top + (bottom - top) * v);
}

// Fractal noise in [0, 1] (fe_material::Noise::evaluate).
float mat_noise(uint kind, float2 uv, uint2 period, uint octaves, float gain, uint seed)
{
    float sum = 0.0;
    float total = 0.0;
    float amplitude = 1.0;
    for (uint o = 0; o < max(octaves, 1u); o++)
    {
        sum += amplitude * mat_octave(kind, uv, period, seed + o);
        total += amplitude;
        amplitude *= gain;
        period *= 2u;
    }
    return total > 0.0 ? sum / total : 0.0;
}

// `v`, optionally inverted, remapped by `range` (fe_material::remap).
float mat_remap(float v, bool invert, float r0, float r1)
{
    if (invert)
    {
        v = 1.0 - v;
    }
    float span = r1 - r0;
    return span > 0.0 ? saturate((v - r0) / span) : (v >= r1 ? 1.0 : 0.0);
}

float3 mat_normalize(float3 v)
{
    float len = sqrt(v.x * v.x + v.y * v.y + v.z * v.z);
    return len > 1e-12 ? v / len : float3(0.0, 0.0, 1.0);
}

// `below` blended with `layer` by `mode`, mixed by `a` (fe_material::blend).
float mat_blend(uint mode, float below, float layer, float a)
{
    float blended;
    switch (mode)
    {
    case MAT_BLEND_MULTIPLY: blended = below * layer; break;
    case MAT_BLEND_ADD: blended = below + layer; break;
    case MAT_BLEND_SUBTRACT: blended = below - layer; break;
    case MAT_BLEND_SCREEN: blended = 1.0 - (1.0 - below) * (1.0 - layer); break;
    case MAT_BLEND_OVERLAY:
        blended = below < 0.5 ? 2.0 * below * layer : 1.0 - 2.0 * (1.0 - below) * (1.0 - layer);
        break;
    case MAT_BLEND_DARKEN: blended = min(below, layer); break;
    case MAT_BLEND_LIGHTEN: blended = max(below, layer); break;
    case MAT_BLEND_PASS_THROUGH: return below;
    default: blended = layer; break;
    }
    return below + (blended - below) * a;
}

// Reoriented normal mapping: `detail` on top of `base` (fe_material::rnm).
float3 mat_rnm(float3 base, float3 detail)
{
    float3 t = float3(base.xy, base.z + 1.0);
    float3 u = float3(-detail.xy, detail.z);
    float d = (t.x * u.x + t.y * u.y + t.z * u.z) / t.z;
    return mat_normalize(t * d - u);
}

// Cosine and sine of k × 22.5° (fe_material::hex::ROTATIONS).
static const float2 MAT_ROTATIONS[16] = {
    float2(1.0, 0.0), float2(0.9238795, 0.38268343), float2(0.70710677, 0.70710677),
    float2(0.38268343, 0.9238795), float2(0.0, 1.0), float2(-0.38268343, 0.9238795),
    float2(-0.70710677, 0.70710677), float2(-0.9238795, 0.38268343), float2(-1.0, 0.0),
    float2(-0.9238795, -0.38268343), float2(-0.70710677, -0.70710677),
    float2(-0.38268343, -0.9238795), float2(0.0, -1.0), float2(0.38268343, -0.9238795),
    float2(0.70710677, -0.70710677), float2(0.9238795, -0.38268343),
};

// The three reads of a hex-tiled texture set (fe_material::hex::HexRead).
struct MatHex
{
    float2 uv[3];
    float2 rotation[3];
    float weight[3];
};

// The hex reads of the source record at word `at` at `uv` (fe_material::HexTiling::reads).
MatHex mat_hex_reads(MatProgram p, uint at, float2 uv)
{
    uint2 cells = uint2(mat_word(p, at + 24), mat_word(p, at + 25));
    uint sharpness = max(mat_word(p, at + 26), 1u);
    bool rotate = mat_word(p, at + 27) != 0;
    uint seed = mat_word(p, at + 28);
    float2 scale = float2(mat_float(p, at + 11), mat_float(p, at + 12));
    float2 offset = float2(mat_float(p, at + 13), mat_float(p, at + 14));
    float2 cf = float2((float)cells.x, (float)cells.y);
    float2 q = float2(uv.x * cf.x, uv.y * cf.y);
    float2 c = floor(q);
    float2 f = q - c;
    int cx = (int)c.x;
    int cy = (int)c.y;
    int2 corners[3];
    float w[3];
    if (f.x + f.y < 1.0)
    {
        corners[0] = int2(0, 0); corners[1] = int2(1, 0); corners[2] = int2(0, 1);
        w[0] = 1.0 - f.x - f.y; w[1] = f.x; w[2] = f.y;
    }
    else
    {
        corners[0] = int2(1, 1); corners[1] = int2(0, 1); corners[2] = int2(1, 0);
        w[0] = f.x + f.y - 1.0; w[1] = 1.0 - f.x; w[2] = 1.0 - f.y;
    }
    float powered[3];
    [unroll] for (uint i = 0; i < 3; i++)
    {
        float b = max(w[i], 0.0);
        float pw = b;
        for (uint k = 1; k < sharpness; k++)
        {
            pw *= b;
        }
        powered[i] = pw;
    }
    float total = powered[0] + powered[1] + powered[2];
    MatHex hx;
    [unroll] for (uint j = 0; j < 3; j++)
    {
        int dx = corners[j].x;
        int dy = corners[j].y;
        uint h = mat_hash(mat_wrap(cx + dx, cells.x), mat_wrap(cy + dy, cells.y), seed);
        float2 r = rotate ? MAT_ROTATIONS[h & 15u] : float2(1.0, 0.0);
        float2 o = float2(mat_unit(h), mat_unit(mat_hash(h, 0x2F7A1C35u, seed)));
        float2 d = float2((f.x - (float)dx) / cf.x * scale.x, (f.y - (float)dy) / cf.y * scale.y);
        hx.uv[j] = float2(r.x * d.x - r.y * d.y + o.x + offset.x, r.y * d.x + r.x * d.y + o.y + offset.y);
        hx.rotation[j] = r;
        hx.weight[j] = powered[j] / total;
    }
    return hx;
}

// A texture set's read of `slot`: one sample at `tuv`, or the hex reads' blend.
float4 mat_read(MatProgram p, uint slot, float2 tuv, bool hexed, MatHex hx)
{
    if (!hexed)
    {
        return mat_sample(p, slot, tuv);
    }
    float4 sum = 0.0;
    [unroll] for (uint i = 0; i < 3; i++)
    {
        sum += hx.weight[i] * mat_sample(p, slot, hx.uv[i]);
    }
    return sum;
}

// The source record at word `at`, evaluated at `uv` (fe_material::Source::evaluate).
MatSurface mat_source(MatProgram p, uint at, float2 uv)
{
    MatSurface s;
    s.base_color = float4(mat_float(p, at + 1), mat_float(p, at + 2), mat_float(p, at + 3), mat_float(p, at + 4));
    s.metallic = mat_float(p, at + 5);
    s.roughness = mat_float(p, at + 6);
    s.occlusion = mat_float(p, at + 7);
    s.emissive = float3(mat_float(p, at + 8), mat_float(p, at + 9), mat_float(p, at + 10));
    s.normal = float3(0.0, 0.0, 1.0);
    s.height = mat_float(p, at + 22);
    float2 tuv = float2(uv.x * mat_float(p, at + 11) + mat_float(p, at + 13),
                        uv.y * mat_float(p, at + 12) + mat_float(p, at + 14));
    bool hexed = mat_word(p, at) != 0 && mat_word(p, at + 24) != 0;
    p.footprint *= max(abs(mat_float(p, at + 11)), abs(mat_float(p, at + 12)));
    MatHex hx = (MatHex)0;
    if (hexed)
    {
        hx = mat_hex_reads(p, at, uv);
    }
    uint slot = mat_word(p, at + 15);
    if (slot != MAT_NO_TEXTURE)
    {
        s.base_color *= mat_read(p, slot, tuv, hexed, hx);
    }
    slot = mat_word(p, at + 17);
    if (slot != MAT_NO_TEXTURE)
    {
        float4 t = mat_read(p, slot, tuv, hexed, hx);
        s.roughness *= t.y;
        s.metallic *= t.z;
    }
    slot = mat_word(p, at + 18);
    if (slot != MAT_NO_TEXTURE)
    {
        s.roughness *= mat_read(p, slot, tuv, hexed, hx).x;
    }
    slot = mat_word(p, at + 19);
    if (slot != MAT_NO_TEXTURE)
    {
        s.metallic *= mat_read(p, slot, tuv, hexed, hx).x;
    }
    slot = mat_word(p, at + 20);
    if (slot != MAT_NO_TEXTURE)
    {
        s.occlusion = mat_read(p, slot, tuv, hexed, hx).x;
    }
    slot = mat_word(p, at + 21);
    if (slot != MAT_NO_TEXTURE)
    {
        s.emissive *= mat_read(p, slot, tuv, hexed, hx).xyz;
    }
    slot = mat_word(p, at + 16);
    if (slot != MAT_NO_TEXTURE)
    {
        if (!hexed)
        {
            s.normal = mat_normalize(mat_sample(p, slot, tuv).xyz);
        }
        else
        {
            float3 sum = 0.0;
            [unroll] for (uint i = 0; i < 3; i++)
            {
                float3 n = mat_sample(p, slot, hx.uv[i]).xyz;
                float2 r = hx.rotation[i];
                sum += hx.weight[i] * float3(r.x * n.x + r.y * n.y, r.x * n.y - r.y * n.x, n.z);
            }
            s.normal = mat_normalize(sum);
        }
    }
    slot = mat_word(p, at + 23);
    if (slot != MAT_NO_TEXTURE)
    {
        s.height = saturate(s.height * mat_read(p, slot, tuv, hexed, hx).x);
    }
    else if (mat_word(p, at) != 0)
    {
        s.height = 0.0; // a texture set without a height texture stands at 0
    }
    return s;
}

// How much of the layer at word `layer` shows at `uv`, given its source's value there and the
// surface below it (fe_material::Layer::coverage).
float mat_coverage(MatProgram p, uint layer, float2 uv, MatSurface top, MatSurface below)
{
    uint layers = mat_word(p, 1);
    uint first = mat_word(p, layer + MAT_LAYER_MASK_FIRST);
    uint count = mat_word(p, layer + MAT_LAYER_MASK_COUNT);
    uint masks = MAT_HEADER_WORDS + MAT_SOURCE_WORDS + layers * MAT_LAYER_WORDS;
    float mask = 1.0;
    for (uint i = 0; i < count; i++)
    {
        uint m = masks + (first + i) * MAT_MASK_WORDS;
        uint kind = mat_word(p, m);
        float v;
        if (kind == MAT_MASK_TEXTURE)
        {
            float2 tuv = float2(uv.x * mat_float(p, m + 7) + mat_float(p, m + 9),
                                uv.y * mat_float(p, m + 8) + mat_float(p, m + 10));
            MatProgram q = p;
            q.footprint *= max(abs(mat_float(p, m + 7)), abs(mat_float(p, m + 8)));
            v = mat_sample(q, mat_word(p, m + 2), tuv)[mat_word(p, m + 3)];
            v = mat_remap(v, mat_word(p, m + 4) != 0, mat_float(p, m + 5), mat_float(p, m + 6));
        }
        else if (kind == MAT_MASK_SOURCE_ALPHA)
        {
            v = top.base_color.a;
        }
        else if (kind == MAT_MASK_NOISE)
        {
            v = mat_noise(mat_word(p, m + 2), uv, uint2(mat_word(p, m + 7), mat_word(p, m + 8)),
                          mat_word(p, m + 3), mat_float(p, m + 9), mat_word(p, m + 10));
            v = mat_remap(v, mat_word(p, m + 4) != 0, mat_float(p, m + 5), mat_float(p, m + 6));
        }
        else if (kind == MAT_MASK_HEIGHT_BLEND)
        {
            v = saturate((top.height + mat_float(p, m + 6) - below.height) * mat_float(p, m + 5) + 0.5);
        }
        else
        {
            v = mat_float(p, m + 5);
        }
        switch (mat_word(p, m + 1))
        {
        case MAT_COMBINE_MULTIPLY: mask = mask * v; break;
        case MAT_COMBINE_ADD: mask = mask + v; break;
        case MAT_COMBINE_SUBTRACT: mask = mask - v; break;
        case MAT_COMBINE_MAX: mask = max(mask, v); break;
        default: mask = min(mask, v); break;
        }
        mask = saturate(mask);
    }
    return saturate(mask * mat_float(p, layer + MAT_LAYER_OPACITY));
}

// The stack at `uv` (fe_material::Stack::evaluate).
MatSurface mat_evaluate(MatProgram p, float2 uv)
{
    MatSurface s = mat_source(p, MAT_HEADER_WORDS, uv);
    uint layers = mat_word(p, 1);
    for (uint l = 0; l < layers; l++)
    {
        uint at = MAT_HEADER_WORDS + MAT_SOURCE_WORDS + l * MAT_LAYER_WORDS;
        MatSurface top = mat_source(p, at, uv);
        float a = mat_coverage(p, at, uv, top, s);
        if (a <= 0.0)
        {
            continue;
        }
        uint base_mode = mat_word(p, at + MAT_LAYER_BLENDS);
        uint emissive_mode = mat_word(p, at + MAT_LAYER_BLENDS + 4);
        [unroll] for (uint i = 0; i < 3; i++)
        {
            s.base_color[i] = saturate(mat_blend(base_mode, s.base_color[i], top.base_color[i], a));
            s.emissive[i] = max(mat_blend(emissive_mode, s.emissive[i], top.emissive[i], a), 0.0);
        }
        s.metallic = saturate(mat_blend(mat_word(p, at + MAT_LAYER_BLENDS + 1), s.metallic, top.metallic, a));
        s.roughness = saturate(mat_blend(mat_word(p, at + MAT_LAYER_BLENDS + 2), s.roughness, top.roughness, a));
        s.occlusion = saturate(mat_blend(mat_word(p, at + MAT_LAYER_BLENDS + 3), s.occlusion, top.occlusion, a));
        s.height = saturate(mat_blend(mat_word(p, at + MAT_LAYER_HEIGHT), s.height, top.height, a));
        uint normal_mode = mat_word(p, at + MAT_LAYER_NORMAL);
        float3 target = normal_mode == MAT_NORMAL_COMBINE ? mat_rnm(s.normal, top.normal)
                      : normal_mode == MAT_NORMAL_REPLACE ? top.normal
                      : s.normal;
        s.normal = mat_normalize(s.normal + (target - s.normal) * a);
    }
    return s;
}

#endif
