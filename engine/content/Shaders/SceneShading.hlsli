// Material evaluation and simple shading shared by the forward scene path (Scene.hlsl) and the
// visibility buffer's material pass (Visibility.hlsl). Needs `frame` (SceneFrame, b1) and the
// generated GPU types.
#pragma once

#include "VirtualTexture.hlsli"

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

// Simple shading until the lighting milestone (M6): one directional light plus a constant
// ambient, Lambert diffuse and GGX specular. With no textures, no metal and `specular` 0 (the
// built-in meshes' default material) it is exactly `color * (ambient + (1 - ambient) * N.L)`.
template<bool GRAD>
float3 shade(GpuMaterial m, float4 base, float3 world, float3 normal, float4 tangent, SurfaceUv uv)
{
    float3 n = normalize(normal);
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

    float3 l = frame.light.xyz;
    float ambient = frame.light.w;
    float ndl = saturate(dot(n, l));
    float3 diffuse = base.rgb * (1.0 - metallic);
    float3 lit = diffuse * (ambient * occlusion + (1.0 - ambient) * ndl);

    float3 f0 = lerp(0.04 * m.specular, base.rgb, metallic);
    if (any(f0 > 0.0))
    {
        float3 v = normalize(frame.camera.xyz - world);
        float3 h = normalize(l + v);
        float ndv = max(dot(n, v), 1e-4);
        float ndh = saturate(dot(n, h));
        float vdh = saturate(dot(v, h));
        float a = max(roughness * roughness, 2e-3);
        float a2 = a * a;
        float d = ndh * ndh * (a2 - 1.0) + 1.0;
        float distribution = a2 / (PI * d * d);
        float k = a * 0.5;
        float visibility = 0.25 / ((ndv * (1.0 - k) + k) * (ndl * (1.0 - k) + k));
        float3 fresnel = f0 + (1.0 - f0) * pow(1.0 - vdh, 5.0);
        // The light's irradiance is normalized like the diffuse term's (N.L = 1 gives the base
        // color), hence the factor PI; the ambient adds a crude specular share.
        lit += PI * distribution * visibility * fresnel * ndl * (1.0 - ambient);
        lit += f0 * ambient * occlusion;
    }
    return lit + emissive;
}
