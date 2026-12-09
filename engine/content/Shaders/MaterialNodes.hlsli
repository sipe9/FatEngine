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
static const uint MAT_SOURCE_WORDS = 24;
static const uint MAT_LAYER_WORDS = 36;
static const uint MAT_MASK_WORDS = 12;

static const uint MAT_MASK_TEXTURE = 0;
static const uint MAT_MASK_SOURCE_ALPHA = 1;
static const uint MAT_MASK_CONSTANT = 2;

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
};

// A compose program and the bindless SRVs of its texture slots.
struct MatProgram
{
    ByteAddressBuffer words;
    ByteAddressBuffer textures; // slot -> descriptor index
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
    Texture2D<float4> t = ResourceDescriptorHeap[p.textures.Load(slot * 4)];
    uint w, h;
    t.GetDimensions(w, h);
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
    float4 a = t.Load(int3(xa, ya, 0));
    float4 b = t.Load(int3(xb, ya, 0));
    float4 c = t.Load(int3(xa, yb, 0));
    float4 d = t.Load(int3(xb, yb, 0));
    float4 top = a + (b - a) * fx;
    float4 bottom = c + (d - c) * fx;
    return top + (bottom - top) * fy;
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
    float2 tuv = float2(uv.x * mat_float(p, at + 11) + mat_float(p, at + 13),
                        uv.y * mat_float(p, at + 12) + mat_float(p, at + 14));
    uint slot = mat_word(p, at + 15);
    if (slot != MAT_NO_TEXTURE)
    {
        s.base_color *= mat_sample(p, slot, tuv);
    }
    slot = mat_word(p, at + 17);
    if (slot != MAT_NO_TEXTURE)
    {
        float4 t = mat_sample(p, slot, tuv);
        s.roughness *= t.y;
        s.metallic *= t.z;
    }
    slot = mat_word(p, at + 18);
    if (slot != MAT_NO_TEXTURE)
    {
        s.roughness *= mat_sample(p, slot, tuv).x;
    }
    slot = mat_word(p, at + 19);
    if (slot != MAT_NO_TEXTURE)
    {
        s.metallic *= mat_sample(p, slot, tuv).x;
    }
    slot = mat_word(p, at + 20);
    if (slot != MAT_NO_TEXTURE)
    {
        s.occlusion = mat_sample(p, slot, tuv).x;
    }
    slot = mat_word(p, at + 21);
    if (slot != MAT_NO_TEXTURE)
    {
        s.emissive *= mat_sample(p, slot, tuv).xyz;
    }
    slot = mat_word(p, at + 16);
    if (slot != MAT_NO_TEXTURE)
    {
        s.normal = mat_normalize(mat_sample(p, slot, tuv).xyz);
    }
    return s;
}

// How much of the layer at word `layer` shows at `uv`, given its source's value there
// (fe_material::Layer::coverage).
float mat_coverage(MatProgram p, uint layer, float2 uv, MatSurface top)
{
    uint layers = mat_word(p, 1);
    uint first = mat_word(p, layer + 31);
    uint count = mat_word(p, layer + 32);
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
            v = mat_sample(p, mat_word(p, m + 2), tuv)[mat_word(p, m + 3)];
            if (mat_word(p, m + 4) != 0)
            {
                v = 1.0 - v;
            }
            float r0 = mat_float(p, m + 5);
            float r1 = mat_float(p, m + 6);
            float span = r1 - r0;
            v = span > 0.0 ? saturate((v - r0) / span) : (v >= r1 ? 1.0 : 0.0);
        }
        else if (kind == MAT_MASK_SOURCE_ALPHA)
        {
            v = top.base_color.a;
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
    return saturate(mask * mat_float(p, layer + 24));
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
        float a = mat_coverage(p, at, uv, top);
        if (a <= 0.0)
        {
            continue;
        }
        uint base_mode = mat_word(p, at + 25);
        uint emissive_mode = mat_word(p, at + 29);
        [unroll] for (uint i = 0; i < 3; i++)
        {
            s.base_color[i] = saturate(mat_blend(base_mode, s.base_color[i], top.base_color[i], a));
            s.emissive[i] = max(mat_blend(emissive_mode, s.emissive[i], top.emissive[i], a), 0.0);
        }
        s.metallic = saturate(mat_blend(mat_word(p, at + 26), s.metallic, top.metallic, a));
        s.roughness = saturate(mat_blend(mat_word(p, at + 27), s.roughness, top.roughness, a));
        s.occlusion = saturate(mat_blend(mat_word(p, at + 28), s.occlusion, top.occlusion, a));
        uint normal_mode = mat_word(p, at + 30);
        float3 target = normal_mode == MAT_NORMAL_COMBINE ? mat_rnm(s.normal, top.normal)
                      : normal_mode == MAT_NORMAL_REPLACE ? top.normal
                      : s.normal;
        s.normal = mat_normalize(s.normal + (target - s.normal) * a);
    }
    return s;
}

#endif
