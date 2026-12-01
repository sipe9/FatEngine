// Material evaluation and physical shading shared by the forward scene path (Scene.hlsl) and the
// visibility buffer's material pass (Visibility.hlsl). Needs `frame` (SceneFrame, b1) and the
// generated GPU types.
#pragma once

#include "VirtualTexture.hlsli"
#include "Vsm.hlsli"

static const uint NO_TEXTURE = 0xFFFFFFFF;
static const float PI = 3.14159265358979;

// Texture coordinates and their screen-space derivatives (pixel shaders fill them with
// ddx/ddy up front, in uniform control flow: virtual textures sample with explicit gradients).
struct SurfaceUv
{
    float2 uv;
    float2 dx;
    float2 dy;
};

// GRAD: sample regular textures with explicit derivatives (compute); otherwise implicit (pixel
// shaders). Virtual textures (VT_TEXTURE_FLAG) always use the explicit ones.
template<bool GRAD>
float4 sample_material(uint texture, SurfaceUv uv)
{
    if ((texture & VT_TEXTURE_FLAG) != 0)
    {
        return vt_sample(texture & ~VT_TEXTURE_FLAG, uv.uv, uv.dx, uv.dy);
    }
    Texture2D<float4> t = ResourceDescriptorHeap[texture];
    SamplerState s = SamplerDescriptorHeap[frame.sampler];
    if (GRAD)
    {
        return t.SampleGrad(s, uv.uv, uv.dx, uv.dy);
    }
    return t.Sample(s, uv.uv);
}

// The base color (alpha in a) of material `m` tinted by `tint` (alpha tests use it).
template<bool GRAD>
float4 material_base(GpuMaterial m, float3 tint, SurfaceUv uv)
{
    float4 base = m.base_color * float4(tint, 1.0);
    if (m.base_color_texture != NO_TEXTURE)
    {
        base *= sample_material<GRAD>(m.base_color_texture, uv);
    }
    return base;
}

// ---------------------------------------------------------------------------------------------
// Physical lighting (M6.1, lighting-and-shadows.md; fe_render::lighting): the sun (lux), local
// lights (candela, from lumens), a uniform sky (nits), shaded with the reference path tracer's
// standard material (ReferenceBsdf.hlsl) and written pre-exposed.

static const float INV_PI = 0.318309886183791;
static const float SHADE_MIN_ROUGHNESS = 0.02;
static const uint LIGHTING_ENERGY_COMPENSATION = 1;
// Geometric specular antialiasing (Tokuyoshi & Kaplanyan 2019, as Filament): the screen-space
// variance of the normal widens the lobe, up to this much α².
static const float SPECULAR_AA_VARIANCE = 0.15;
static const float SPECULAR_AA_THRESHOLD = 0.2;

// Schlick with the glTF specular factor: F = f0 + (f90 - f0) (1 - c)^5.
float3 schlick_f(float3 f0, float3 f90, float c)
{
    float m = saturate(1.0 - c);
    float m2 = m * m;
    return f0 + (f90 - f0) * (m2 * m2 * m);
}

float ggx_distribution(float n_dot_h, float a2)
{
    float d = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / (PI * d * d);
}

// Height-correlated Smith G2 / (4 N.V N.L).
float smith_visibility(float n_dot_v, float n_dot_l, float a2)
{
    float gv = n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    float gl = n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return 0.5 / (gv + gl);
}

// The BRDF lookup table (fe_render::lighting::dfg_table), bilinear: x, y the GGX albedo split by
// Fresnel (f0 x + f90 y), z the Fresnel share a Lambertian lobe loses to a uniform sky.
float3 dfg_lookup(float n_dot_v, float roughness)
{
    StructuredBuffer<float4> table = ResourceDescriptorHeap[frame.dfg.x];
    uint n = frame.dfg.y;
    float2 at = float2(saturate(n_dot_v), saturate(roughness)) * float(n - 1);
    uint2 lo = min(uint2(at), uint2(n - 2, n - 2));
    float2 f = at - float2(lo);
    float3 a = lerp(table[lo.y * n + lo.x].xyz, table[lo.y * n + lo.x + 1].xyz, f.x);
    float3 b = lerp(table[(lo.y + 1) * n + lo.x].xyz, table[(lo.y + 1) * n + lo.x + 1].xyz, f.x);
    return lerp(a, b, f.y);
}

struct ShadingSurface
{
    float3 n;
    float3 v;
    float n_dot_v;
    float3 diffuse;
    float3 f0;
    float3 f90;
    float a2;
    // Multiple-scattering energy compensation of the specular lobe.
    float3 compensation;
};

// ---------------------------------------------------------------------------------------------
// Clustered lights (M6.3): froxels of CLUSTER_TILE² pixels × CLUSTER_SLICES depth slices,
// logarithmic in view depth from the near plane to the far plane. `light_cull` (Scene.hlsl)
// writes each froxel's (offset, count) into the light index list every frame.

static const uint CLUSTER_TILE = 32;
static const uint CLUSTER_SLICES = 32;

// View depth (along the camera's forward axis) of a world position.
float view_depth(float3 world)
{
    return dot(world - frame.camera.xyz, frame.view_forward.xyz);
}

uint cluster_slice(float depth)
{
    float near = frame.cluster_depth.x;
    float s = log(max(depth, near) / near) * frame.cluster_depth.y;
    return min(uint(max(s, 0.0)), CLUSTER_SLICES - 1);
}

// The froxel of a pixel (position in pixels) at a world position.
uint cluster_index(float2 pixel, float3 world)
{
    uint2 tiles = frame.clusters.zw;
    uint2 tile = min(uint2(pixel) / CLUSTER_TILE, tiles - 1);
    return (cluster_slice(view_depth(world)) * tiles.y + tile.y) * tiles.x + tile.x;
}

// The froxel's lights: offset into the index list, count.
uint2 cluster_lights(uint cluster)
{
    StructuredBuffer<uint2> records = ResourceDescriptorHeap[frame.clusters.x];
    return records[cluster];
}

// ---------------------------------------------------------------------------------------------
// Shadows (M6.4, local lights M6.5): the virtual shadow maps' atlas (`Texture2D<float>` depth)
// and page table of this frame; `atlas` NO_TEXTURE: none (the forward path).

struct SunShadow
{
    uint atlas;
    uint pages;
};

// Normal offset and depth bias, in texels of the sampled level.
static const float VSM_NORMAL_OFFSET = 1.5;
static const float VSM_DEPTH_BIAS = 1.0;

// The sun's visibility at `world` (unit `normal` for the offset): a 3 × 3 percentage-closer
// filter in the clipmap level the pixel marked, or the first coarser level whose pages it finds
// when a tap misses (a full pool); lit when none has them.
float sun_visibility(SunShadow shadow, float3 world, float3 normal)
{
    if (!vsm_enabled() || shadow.atlas == NO_TEXTURE)
    {
        return 1.0;
    }
    Texture2D<float> atlas = ResourceDescriptorHeap[shadow.atlas];
    StructuredBuffer<uint> table = ResourceDescriptorHeap[shadow.pages];
    for (uint level = vsm_level(world); level < VSM_LEVELS; level++)
    {
        float texel = vsm_texel(level);
        float3 light = vsm_light_space(world + normal * (texel * VSM_NORMAL_OFFSET));
        float2 t = vsm_texel_coords(light, level);
        float depth = vsm_depth(light) + texel * VSM_DEPTH_BIAS / (2.0 * frame.vsm_y.w);
        float lit = 0.0;
        bool complete = true;
        for (int dy = -1; dy <= 1 && complete; dy++)
        {
            for (int dx = -1; dx <= 1; dx++)
            {
                float2 tap = t + float2(dx, dy);
                int2 page = int2(floor(tap / VSM_PAGE));
                if (any(page < 0) || any(page >= int(VSM_PAGES)))
                {
                    complete = false;
                    break;
                }
                uint entry = table[vsm_table_index(level, uint2(page))];
                if ((entry & VSM_VALID) == 0)
                {
                    complete = false;
                    break;
                }
                uint2 inside = min(uint2(tap - float2(page) * VSM_PAGE), uint2(VSM_PAGE - 1, VSM_PAGE - 1));
                float stored = atlas.Load(int3(vsm_slot_origin(entry & VSM_SLOT_MASK) + inside, 0));
                lit += depth >= stored ? 1.0 : 0.0;
            }
        }
        if (complete)
        {
            return lit / 9.0;
        }
    }
    return 1.0;
}

// Reflected luminance per unit of illuminance arriving from `l` (f · cos).
float3 direct_light(ShadingSurface s, float3 l)
{
    float n_dot_l = dot(s.n, l);
    if (n_dot_l <= 0.0)
    {
        return 0.0;
    }
    float3 h = normalize(l + s.v);
    float3 f = schlick_f(s.f0, s.f90, saturate(dot(s.v, h)));
    float specular = ggx_distribution(saturate(dot(s.n, h)), s.a2) * smith_visibility(s.n_dot_v, n_dot_l, s.a2);
    return (f * specular * s.compensation + (1.0 - f) * s.diffuse * INV_PI) * n_dot_l;
}

// A shadowed local light's visibility at `world` (M6.5): a 3 × 3 percentage-closer filter in the
// view and mip the pixel marked, or the first coarser mip whose pages it finds; lit without.
float local_visibility(SunShadow shadow, GpuLight light, float3 world, float3 normal)
{
    uint view = vsm_light_view(light, world);
    if (shadow.atlas == NO_TEXTURE || view >= vsm_view_count())
    {
        return 1.0;
    }
    GpuShadowView v = vsm_view(view);
    float d = vsm_view_distance(v, world);
    if (d <= v.position.w)
    {
        return 1.0;
    }
    Texture2D<float> atlas = ResourceDescriptorHeap[shadow.atlas];
    StructuredBuffer<uint> table = ResourceDescriptorHeap[shadow.pages];
    for (uint mip = vsm_view_mip(v, d, vsm_footprint(world)); mip < VSM_LOCAL_MIPS; mip++)
    {
        float texel = vsm_view_texel0(v, d) * float(1u << mip);
        float4 clip = vsm_view_clip(v, world + normal * (texel * VSM_NORMAL_OFFSET));
        if (clip.w <= v.position.w)
        {
            return 1.0;
        }
        float2 t = vsm_view_texel(clip, mip);
        // Reversed depth, biased towards the light.
        float depth = v.position.w / max(clip.w - texel * VSM_DEPTH_BIAS, v.position.w);
        float res = vsm_mip_res(mip);
        float lit = 0.0;
        bool complete = true;
        for (int dy = -1; dy <= 1 && complete; dy++)
        {
            for (int dx = -1; dx <= 1; dx++)
            {
                // Taps stay on the face (a cube face's edge reads its own border).
                float2 tap = clamp(t + float2(dx, dy), 0.5, res - 0.5);
                uint2 page = uint2(tap / VSM_PAGE);
                uint entry = table[vsm_local_index(view, mip, page)];
                if ((entry & VSM_VALID) == 0)
                {
                    complete = false;
                    break;
                }
                uint2 inside = min(uint2(tap - float2(page) * VSM_PAGE), uint2(VSM_PAGE - 1, VSM_PAGE - 1));
                float stored = atlas.Load(int3(vsm_slot_origin(entry & VSM_SLOT_MASK) + inside, 0));
                lit += depth >= stored ? 1.0 : 0.0;
            }
        }
        if (complete)
        {
            return lit / 9.0;
        }
    }
    return 1.0;
}

// Distance and cone falloff of a local light at squared distance `d2`, direction `l` towards it.
float local_falloff(GpuLight light, float d2, float3 l)
{
    float window = 1.0;
    if (light.range > 0.0)
    {
        float r = d2 / (light.range * light.range);
        window = saturate(1.0 - r * r);
        window *= window;
    }
    float cone = saturate(dot(light.direction, -l) * light.spot_scale + light.spot_offset);
    return window * cone * cone / max(d2, 1e-4);
}

// Material shading: `normal_variance` is the screen-space variance of the interpolated world
// normal (|dN/dx|² + |dN/dy|²) for specular antialiasing, `pixel` the pixel position (the
// froxel), `sun_shadow` the sun's shadow map (or none). Returns pre-exposed luminance.
template<bool GRAD>
float3 shade(GpuMaterial m, float4 base, float3 world, float3 normal, float4 tangent, SurfaceUv uv, float normal_variance, float2 pixel, SunShadow sun_shadow)
{
    float3 n = normalize(normal);
    // The geometric normal offsets the shadow lookup (before the normal map).
    float3 geometric = n;
    if (m.normal_texture != NO_TEXTURE)
    {
        // BC5: X and Y; Z is reconstructed. Maps are green-up (+Y towards the top of the image).
        // With texture coordinates from the top left (D-016), MikkTSpace's bitangent
        // w * (N x T) points down the image, so the map's +Y is its negation.
        float2 xy = sample_material<GRAD>(m.normal_texture, uv).rg * 2.0 - 1.0;
        float z = sqrt(saturate(1.0 - dot(xy, xy)));
        float3 t = normalize(tangent.xyz - n * dot(n, tangent.xyz));
        float3 b = cross(n, t) * tangent.w;
        n = normalize(t * xy.x - b * xy.y + n * z);
    }

    float roughness = m.roughness;
    float metallic = m.metallic;
    if (m.roughness_texture != NO_TEXTURE)
    {
        roughness *= sample_material<GRAD>(m.roughness_texture, uv).r;
    }
    if (m.metallic_texture != NO_TEXTURE)
    {
        metallic *= sample_material<GRAD>(m.metallic_texture, uv).r;
    }
    if (m.metallic_roughness_texture != NO_TEXTURE)
    {
        float4 mr = sample_material<GRAD>(m.metallic_roughness_texture, uv);
        roughness *= mr.g;
        metallic *= mr.b;
    }
    float occlusion = 1.0;
    if (m.occlusion_texture != NO_TEXTURE)
    {
        occlusion = sample_material<GRAD>(m.occlusion_texture, uv).r;
    }
    float3 emissive = m.emissive.rgb;
    if (m.emissive_texture != NO_TEXTURE)
    {
        emissive *= sample_material<GRAD>(m.emissive_texture, uv).rgb;
    }
    metallic = saturate(metallic);

    ShadingSurface s;
    s.n = n;
    s.v = normalize(frame.camera.xyz - world);
    // Normals facing away from the view (normal maps, interpolation) still shade.
    s.n_dot_v = max(dot(n, s.v), 1e-4);
    s.diffuse = base.rgb * (1.0 - metallic);
    s.f0 = lerp(0.04 * m.specular, base.rgb, metallic);
    s.f90 = lerp(m.specular, 1.0, metallic);
    float alpha = pow(clamp(roughness, SHADE_MIN_ROUGHNESS, 1.0), 2.0);
    // Cook-time specular antialiasing (M6.2): the roughness the normal map's minified normals
    // are worth, from its companion. The companion starts at the normal map's level 1, so its
    // level follows from the same coordinates; below level 1 it fades in (level 0 adds none).
    float spread = 0.0;
    if (m.normal_roughness_texture != NO_TEXTURE)
    {
        float2 dx = uv.dx * m.normal_size;
        float2 dy = uv.dy * m.normal_size;
        float level = 0.5 * log2(max(max(dot(dx, dx), dot(dy, dy)), 1e-12));
        float v = sample_material<GRAD>(m.normal_roughness_texture, uv).r;
        float v2 = v * v;
        spread = v2 * v2 * saturate(level);
    }
    s.a2 = saturate(alpha * alpha + spread
        + min(2.0 * SPECULAR_AA_VARIANCE * normal_variance, SPECULAR_AA_THRESHOLD));
    // The roughness the widened lobe corresponds to (the table's axis).
    float lobe_roughness = sqrt(sqrt(s.a2));
    float3 dfg = dfg_lookup(s.n_dot_v, lobe_roughness);
    s.compensation = 1.0;
    if ((frame.lights.w & LIGHTING_ENERGY_COMPENSATION) != 0)
    {
        s.compensation = 1.0 + s.f0 * (1.0 / max(dfg.x + dfg.y, 1e-3) - 1.0);
    }

    // The sky: the lookup table integrates the BRDF over the hemisphere exactly.
    float3 sky_specular = (s.f0 * dfg.x + s.f90 * dfg.y) * s.compensation;
    float3 sky_diffuse = s.diffuse * (1.0 - s.f0 - (s.f90 - s.f0) * dfg.z);
    float3 lit = frame.sky.rgb * (sky_specular + sky_diffuse) * occlusion;

    float3 sun = direct_light(s, frame.sun_direction.xyz);
    if (any(sun > 0.0) && dot(geometric, frame.sun_direction.xyz) > -0.1)
    {
        sun *= sun_visibility(sun_shadow, world, geometric);
    }
    lit += sun * frame.sun_illuminance.rgb;

    // The local lights of this pixel's froxel.
    uint2 range = frame.lights.x > 0 ? cluster_lights(cluster_index(pixel, world)) : uint2(0, 0);
    if (range.y > 0)
    {
        StructuredBuffer<GpuLight> lights = ResourceDescriptorHeap[frame.lights.y];
        StructuredBuffer<uint> list = ResourceDescriptorHeap[frame.clusters.y];
        for (uint i = 0; i < range.y; i++)
        {
            GpuLight light = lights[frame.lights.z + list[range.x + i]];
            float3 to = light.position - world;
            float d2 = dot(to, to);
            float3 l = to * rsqrt(max(d2, 1e-8));
            float falloff = local_falloff(light, d2, l);
            if (falloff > 0.0 && light.shadow != NO_SHADOW && dot(geometric, l) > -0.1)
            {
                falloff *= local_visibility(sun_shadow, light, world, geometric);
            }
            lit += direct_light(s, l) * light.intensity * falloff;
        }
    }
    // Emissive stays display-referred (not exposed) until materials carry luminance.
    return lit * frame.sun_direction.w + emissive;
}

// |dN/dx|² + |dN/dy|² of an interpolated normal from its screen derivatives.
float normal_variance(float3 dndx, float3 dndy)
{
    return dot(dndx, dndx) + dot(dndy, dndy);
}
