// Material evaluation and physical shading shared by the forward scene path (Scene.hlsl) and the
// visibility buffer's material pass (Visibility.hlsl). Needs `frame` (SceneFrame, b1) and the
// generated GPU types.
#pragma once

#include "VirtualTexture.hlsli"
#include "Vsm.hlsli"
#include "Atmosphere.hlsli"

static const uint NO_TEXTURE = 0xFFFFFFFF;

// The material table (D-031, types.rs `GpuMaterialInstance`): a header (the remap region's byte
// offset), a GpuMaterialInstance row per material id, the parameter blocks the rows point at (the
// standard program's is a GpuMaterial), then the instances' material remaps.
static const uint MATERIAL_TABLE_HEADER = 16;
static const uint MATERIAL_ROW_SIZE = 8;
static const uint MATERIAL_FLAG_MASKED = 1u << 16;
// Programs (low 16 bits of a row's `program`): types.rs MATERIAL_PROGRAM_*.
static const uint MATERIAL_PROGRAM_STANDARD = 0;
static const uint MATERIAL_PROGRAM_UNLIT = 1;
static const uint MATERIAL_PROGRAM_COAT = 2;

GpuMaterialInstance material_row(ByteAddressBuffer table, uint material)
{
    return table.Load<GpuMaterialInstance>(MATERIAL_TABLE_HEADER + material * MATERIAL_ROW_SIZE);
}

// The material `inst` renders its mesh's `material` with: its remap's (from, to) pairs (a
// placement's material overrides), or the mesh's own.
uint instance_material(ByteAddressBuffer table, GpuInstance inst, uint material)
{
    if (inst.material_count == 0)
    {
        return material;
    }
    uint at = table.Load(0) + inst.materials * 8;
    for (uint i = 0; i < inst.material_count; i++)
    {
        uint2 pair = table.Load2(at + i * 8);
        if (pair.x == material)
        {
            return pair.y;
        }
    }
    return material;
}

uint material_program(ByteAddressBuffer table, uint material)
{
    return material_row(table, material).program & 0xFFFF;
}

bool material_masked(ByteAddressBuffer table, uint material)
{
    return (material_row(table, material).program & MATERIAL_FLAG_MASKED) != 0;
}

GpuMaterial load_material(ByteAddressBuffer table, uint material)
{
    return table.Load<GpuMaterial>(material_row(table, material).params);
}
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
// GTAO (M7.6): `frame.ao.w` flags, and how fast a half-resolution texel's weight falls with its
// relative depth difference when upsampling (none past a twentieth).
static const uint GTAO_ON = 1;
static const float GTAO_DEPTH_SHARPNESS = 20.0;
// RT reflections (M7.7): `frame.reflect.w` flags.
static const uint REFLECT_ON = 1;
static const uint REFLECT_HISTORY = 2;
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
    // The clear coat (D-031, the standard-coat program; `coat` 0 without one): a dielectric
    // GGX lobe (F0 0.04) about the normal before normal mapping, which lets 1 - coat × its
    // directional albedo (`coat_e`) of the light through to the base (`coat_base`).
    float coat;
    float3 coat_n;
    float coat_n_dot_v;
    float coat_a2;
    float coat_lobe_roughness;
    float coat_e;
    float coat_base;
    // The coat's ambient occlusion (`shade` sets the specular occlusion; RT reflections never
    // take the coat's share).
    float coat_occlusion;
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
    // The visibility buffer (`Texture2D<uint2>`) for contact shadows, or NO_TEXTURE.
    uint vis;
};

// A 16-point Poisson disc (within the unit circle).
static const float2 POISSON16[16] = {
    float2(-0.7536, -0.3193), float2(0.7565, -0.6151), float2(-0.0753, -0.7435), float2(0.2760, 0.2351),
    float2(-0.7327, 0.3662), float2(-0.6524, -0.7033), float2(-0.3062, 0.2214), float2(0.7799, 0.6052),
    float2(0.3546, -0.7801), float2(0.4299, -0.3790), float2(-0.2120, -0.3352), float2(0.6336, 0.1527),
    float2(-0.1935, 0.7977), float2(-0.6513, 0.7315), float2(0.1599, 0.6291), float2(0.1151, -0.1128)
};

// Interleaved gradient noise (Jimenez 2014): a per-pixel rotation for the Poisson disc, so
// penumbrae dither instead of banding (temporal antialiasing will average it, M6.8).
float interleaved_noise(float2 pixel)
{
    return frac(52.9829189 * frac(dot(pixel, float2(0.06711056, 0.00583715))));
}

// Disc point `i` rotated by `rotation` (its cosine and sine).
float2 poisson_tap(uint i, float2 rotation)
{
    float2 p = POISSON16[i];
    return float2(p.x * rotation.x - p.y * rotation.y, p.x * rotation.y + p.y * rotation.x);
}

// Soft shadows on TAA (M6.10): with TAA on (a velocity texture this frame) the noise moves every
// frame (Jimenez's temporal offset) and TAA averages it, so the filters take half their taps.
bool shadow_temporal()
{
    return frame.motion.y != 0;
}

float shadow_noise(float2 pixel)
{
    float offset = shadow_temporal() ? float(frame.motion.z % 64) * 5.588238 : 0.0;
    return interleaved_noise(pixel + offset);
}

// Every `filter_step()`th disc point filters (16 or 8 taps); every `search_step()`th searches
// for blockers, with the sample's own tap (9 or 5 taps).
uint filter_step()
{
    return shadow_temporal() ? 2 : 1;
}

uint search_step()
{
    return shadow_temporal() ? 4 : 2;
}

// The per-pixel rotation of the disc.
float2 poisson_rotation(float2 pixel)
{
    float s, c;
    sincos(shadow_noise(pixel) * 6.2831853, s, c);
    return float2(c, s);
}

// Normal offset and depth bias, in texels of the sampled level.
static const float VSM_NORMAL_OFFSET = 1.5;
static const float VSM_DEPTH_BIAS = 1.0;

// One level of the sun's clipmap around a sample: what every tap at that level shares.
struct SunLevel
{
    uint level;
    float texel;
    // The sample's texel coordinates, and the level's page origin (for the wrapped table).
    float2 centre;
    int2 origin;
};

SunLevel sun_level(uint level, float3 light)
{
    SunLevel l;
    l.level = level;
    l.texel = vsm_texel(level);
    l.centre = vsm_texel_coords(light, level);
    l.origin = vsm_origin(level);
    return l;
}

// One tap `offset` texels from the sample: the stored depth, or -1 when its page is not there.
float sun_level_tap(Texture2D<float> atlas, StructuredBuffer<uint> table, SunLevel l, float2 offset)
{
    float2 t = l.centre + offset;
    int2 page = int2(floor(t / VSM_PAGE));
    if (any(page < 0) || any(page >= int(VSM_PAGES)))
    {
        return -1.0;
    }
    uint2 wrapped = uint2((l.origin + page) & int(VSM_PAGES - 1));
    uint entry = table[(l.level * VSM_PAGES + wrapped.y) * VSM_PAGES + wrapped.x];
    if ((entry & VSM_VALID) == 0)
    {
        return -1.0;
    }
    uint2 inside = min(uint2(t - float2(page) * VSM_PAGE), uint2(VSM_PAGE - 1, VSM_PAGE - 1));
    return atlas.Load(int3(vsm_slot_origin(entry & VSM_SLOT_MASK) + inside, 0));
}

// Soft sun shadows (M6.6, contact hardening): the mean depth of the blockers around the pixel
// (one level coarser), the penumbra the sun's disc casts from that far (radius = distance along
// the light · tan(angular radius)), then a 16-tap Poisson filter of that radius in the level
// where it spans at most SOFT_KERNEL texels. Taps compare against the receiver's plane, not its
// centre (receiver plane depth bias), so wide kernels on slopes stay free of acne.
float sun_soft_visibility(SunShadow shadow, float3 world, float3 normal, float2 pixel)
{
    Texture2D<float> atlas = ResourceDescriptorHeap[shadow.atlas];
    StructuredBuffer<uint> table = ResourceDescriptorHeap[shadow.pages];
    float r = frame.vsm_y.w;
    uint level0 = vsm_level(world);
    // The receiver plane's depth gradient across light space (the surface faces the sun, so
    // its normal's light-space z is negative; clamped at grazing angles).
    float3 n = float3(dot(normal, frame.vsm_x.xyz), dot(normal, frame.vsm_y.xyz), dot(normal, frame.vsm_z.xyz));
    float nz = n.z < 0.0 ? min(n.z, -0.2) : max(n.z, 0.2);
    float2 slope = clamp(-n.xy / nz, -4.0, 4.0);
    float2 angle = poisson_rotation(pixel);

    // The coarser levels this sun's penumbrae can need (as marking): the search runs one level
    // coarser if there are any, else in the pixel's level; or in the first coarser level whose
    // page under the sample is there (a full pool drops the finest pages).
    uint extra = vsm_soft_levels(SOFT_MAX_DISTANCE * vsm_sun_softness(), vsm_texel(level0));
    uint step = min(extra, 1u);
    uint search = min(level0 + step, VSM_LEVELS - 1);
    float texel_s = vsm_texel(search);
    float3 ls = vsm_light_space(world + normal * (texel_s * VSM_NORMAL_OFFSET));
    SunLevel sl = sun_level(search, ls);
    while (sun_level_tap(atlas, table, sl, float2(0.0, 0.0)) < 0.0)
    {
        if (search == VSM_LEVELS - 1)
        {
            return 1.0;
        }
        search++;
        texel_s = vsm_texel(search);
        ls = vsm_light_space(world + normal * (texel_s * VSM_NORMAL_OFFSET));
        sl = sun_level(search, ls);
    }
    level0 = max(level0, search - step);
    float zs = vsm_z(ls) - texel_s * VSM_DEPTH_BIAS;
    float blockers = 0.0;
    float blocker_z = 0.0;
    // Nine taps (five on TAA: the sample, and every second or fourth point of the disc) find the
    // blockers' mean depth; the sample's own tap keeps pixels just inside a shadow from missing it.
    for (uint i = 0; i < 17; i += search_step())
    {
        float2 o = i == 16 ? float2(0.0, 0.0) : poisson_tap(i, angle) * SOFT_SEARCH;
        float stored = sun_level_tap(atlas, table, sl, o);
        float z_stored = r - stored * 2.0 * r;
        if (stored >= 0.0 && z_stored < zs + dot(slope, o) * texel_s)
        {
            blockers += 1.0;
            blocker_z += z_stored;
        }
    }
    if (blockers == 0.0)
    {
        return 1.0;
    }
    float penumbra = max(zs - blocker_z / blockers, 0.0) * vsm_sun_softness();
    float kernel0 = penumbra / vsm_texel(level0);
    uint first = level0 + uint(clamp(ceil(log2(max(kernel0, 1e-3) / SOFT_KERNEL)), 0.0, float(extra)));
    for (uint level = min(first, VSM_LEVELS - 1); level < VSM_LEVELS; level++)
    {
        float texel = vsm_texel(level);
        float radius = max(penumbra / texel, 1.0);
        float3 lp = vsm_light_space(world + normal * (texel * VSM_NORMAL_OFFSET));
        SunLevel l = sun_level(level, lp);
        // Reversed depth of the receiver plane: at the sample, and per texel of offset.
        float ref0 = (r - (vsm_z(lp) - texel * VSM_DEPTH_BIAS)) / (2.0 * r);
        float2 ref_slope = -slope * texel / (2.0 * r);
        float lit = 0.0;
        bool complete = true;
        for (uint k = 0; k < 16; k += filter_step())
        {
            float2 o = poisson_tap(k, angle) * radius;
            float stored = sun_level_tap(atlas, table, l, o);
            if (stored < 0.0)
            {
                complete = false;
                break;
            }
            lit += ref0 + dot(ref_slope, o) >= stored ? 1.0 : 0.0;
        }
        if (complete)
        {
            return lit * float(filter_step()) / 16.0;
        }
    }
    return 1.0;
}

// The sun's visibility at `world` (unit `normal` for the offset): soft with a sun of some size
// (`sun_soft_visibility`), else a 3 × 3 percentage-closer filter in the clipmap level the pixel
// marked, or the first coarser level whose pages it finds when a tap misses (a full pool); lit
// when none has them.
float sun_visibility(SunShadow shadow, float3 world, float3 normal, float2 pixel)
{
    if (vsm_enabled() && shadow.atlas != NO_TEXTURE && vsm_sun_softness() > 0.0)
    {
        return sun_soft_visibility(shadow, world, normal, pixel);
    }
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
// The base's part of `direct_light` (no coat).
float3 base_light(ShadingSurface s, float3 l)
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

// The light surface `s` reflects towards its viewer from light arriving along `l`, per unit
// irradiance at normal incidence: the base through the coat's transmittance, plus the coat.
float3 direct_light(ShadingSurface s, float3 l)
{
    float3 light = base_light(s, l);
    if (s.coat <= 0.0)
    {
        return light;
    }
    light *= s.coat_base;
    float c_dot_l = dot(s.coat_n, l);
    if (c_dot_l > 0.0)
    {
        float3 h = normalize(l + s.v);
        float f = schlick_f(0.04, 1.0, saturate(dot(s.v, h))).x;
        float specular = ggx_distribution(saturate(dot(s.coat_n, h)), s.coat_a2) * smith_visibility(s.coat_n_dot_v, c_dot_l, s.coat_a2);
        light += s.coat * f * specular * c_dot_l;
    }
    return light;
}

// One tap of a local view at texel coordinates `t` of `mip` (kept on the face; `base`: the
// table index of the mip's first page): the stored depth, or -1 when its page is not there.
float local_tap(Texture2D<float> atlas, StructuredBuffer<uint> table, uint base, uint mip, float2 t)
{
    float res = vsm_mip_res(mip);
    float2 tap = clamp(t, 0.5, res - 0.5);
    uint2 page = uint2(tap / VSM_PAGE);
    uint entry = table[base + page.y * vsm_mip_pages(mip) + page.x];
    if ((entry & VSM_VALID) == 0)
    {
        return -1.0;
    }
    uint2 inside = min(uint2(tap - float2(page) * VSM_PAGE), uint2(VSM_PAGE - 1, VSM_PAGE - 1));
    return atlas.Load(int3(vsm_slot_origin(entry & VSM_SLOT_MASK) + inside, 0));
}

// The distance along a local view's axis where the ray from the light through texel `t` of
// `mip` meets the receiver's plane (`p0`, `n`); `fallback` when it does not.
float local_plane_distance(GpuShadowView v, float2 t, uint mip, float3 p0, float3 n, float fallback)
{
    float res = vsm_mip_res(mip);
    float2 ndc = float2(t.x / res * 2.0 - 1.0, 1.0 - t.y / res * 2.0);
    float3 right = v.view_projection[0].xyz * v.forward.w;
    float3 up = v.view_projection[1].xyz * v.forward.w;
    float3 dir = v.forward.xyz + (ndc.x * right + ndc.y * up) * v.forward.w;
    float denom = dot(n, dir);
    float s = abs(denom) > 1e-4 ? dot(n, p0 - v.position.xyz) / denom : -1.0;
    return s > v.position.w ? s : fallback;
}

// Soft local shadows (M6.6): as the sun's, for a light of `light.radius` metres. Blockers at
// distance `db` from a receiver at `d` widen the penumbra to `radius · (d − db) / db`.
float local_soft_visibility(SunShadow shadow, GpuLight light, uint view, float3 world, float3 normal, float2 pixel)
{
    Texture2D<float> atlas = ResourceDescriptorHeap[shadow.atlas];
    StructuredBuffer<uint> table = ResourceDescriptorHeap[shadow.pages];
    GpuShadowView v = vsm_view(view);
    float near = v.position.w;
    float d = vsm_view_distance(v, world);
    uint mip0 = vsm_view_mip(v, d, vsm_footprint(world));
    float2 angle = poisson_rotation(pixel);

    // As the sun's: one mip coarser if the light's penumbrae can need coarser mips, else the
    // pixel's; or the first coarser mip whose page under the sample is there.
    uint extra = vsm_soft_levels(light.radius * SOFT_MAX_RATIO, vsm_view_texel0(v, d) * float(1u << mip0));
    uint step = min(extra, 1u);
    uint search = min(mip0 + step, VSM_LOCAL_MIPS - 1);
    float texel_s = vsm_view_texel0(v, d) * float(1u << search);
    float3 ps = world + normal * (texel_s * VSM_NORMAL_OFFSET);
    float2 ts = vsm_view_texel(vsm_view_clip(v, ps), search);
    while (local_tap(atlas, table, vsm_local_index(view, search, uint2(0, 0)), search, ts) < 0.0)
    {
        if (search == VSM_LOCAL_MIPS - 1)
        {
            return 1.0;
        }
        search++;
        texel_s = vsm_view_texel0(v, d) * float(1u << search);
        ps = world + normal * (texel_s * VSM_NORMAL_OFFSET);
        ts = vsm_view_texel(vsm_view_clip(v, ps), search);
    }
    mip0 = max(mip0, search - step);
    float blockers = 0.0;
    float blocker_d = 0.0;
    uint base_s = vsm_local_index(view, search, uint2(0, 0));
    for (uint i = 0; i < 17; i += search_step())
    {
        float2 t = ts + (i == 16 ? float2(0.0, 0.0) : poisson_tap(i, angle) * SOFT_SEARCH);
        float stored = local_tap(atlas, table, base_s, search, t);
        if (stored <= 0.0)
        {
            continue;
        }
        float d_stored = near / stored;
        float d_plane = local_plane_distance(v, t, search, ps, normal, d);
        if (d_stored < d_plane - texel_s * VSM_DEPTH_BIAS)
        {
            blockers += 1.0;
            blocker_d += d_stored;
        }
    }
    if (blockers == 0.0)
    {
        return 1.0;
    }
    float db = blocker_d / blockers;
    float penumbra = light.radius * max(d - db, 0.0) / max(db, near);
    float kernel0 = penumbra / (vsm_view_texel0(v, d) * float(1u << mip0));
    uint first = mip0 + uint(clamp(ceil(log2(max(kernel0, 1e-3) / SOFT_KERNEL)), 0.0, float(extra)));
    for (uint mip = min(first, VSM_LOCAL_MIPS - 1); mip < VSM_LOCAL_MIPS; mip++)
    {
        float texel = vsm_view_texel0(v, d) * float(1u << mip);
        float radius = max(penumbra / texel, 1.0);
        float3 p = world + normal * (texel * VSM_NORMAL_OFFSET);
        float4 clip = vsm_view_clip(v, p);
        if (clip.w <= near)
        {
            return 1.0;
        }
        float2 t0 = vsm_view_texel(clip, mip);
        uint base = vsm_local_index(view, mip, uint2(0, 0));
        float lit = 0.0;
        bool complete = true;
        for (uint k = 0; k < 16; k += filter_step())
        {
            float2 t = t0 + poisson_tap(k, angle) * radius;
            float stored = local_tap(atlas, table, base, mip, t);
            if (stored < 0.0)
            {
                complete = false;
                break;
            }
            float d_plane = local_plane_distance(v, t, mip, p, normal, clip.w);
            float ref = near / max(d_plane - texel * VSM_DEPTH_BIAS, near);
            lit += ref >= stored ? 1.0 : 0.0;
        }
        if (complete)
        {
            return lit * float(filter_step()) / 16.0;
        }
    }
    return 1.0;
}

// A shadowed local light's visibility at `world` (M6.5): soft for a light with a radius
// (`local_soft_visibility`), else a 3 × 3 percentage-closer filter in the view and mip the
// pixel marked, or the first coarser mip whose pages it finds; lit without.
float local_visibility(SunShadow shadow, GpuLight light, float3 world, float3 normal, float2 pixel)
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
    if (light.radius > 0.0)
    {
        return local_soft_visibility(shadow, light, view, world, normal, pixel);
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
                // Taps stay on the face: a cube face reaches past its edge (its guard band,
                // `CUBE_FACE_TAN_HALF`), so taps near the edge read real depths there.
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

// Shadows in the air for volumetric fog (M7.8): a bilinear filter of the four texels around the
// point, without the surface's normal offset (the froxels' moving samples and their history
// soften it further), in the level whose texels match `footprint` metres or the nearest coarser
// one holding the pages (`vsm_mark_fog` marks the level and the next); lit where no level has
// them.
float sun_volume_visibility(SunShadow shadow, float3 world, float footprint)
{
    if (!vsm_enabled() || shadow.atlas == NO_TEXTURE)
    {
        return 1.0;
    }
    Texture2D<float> atlas = ResourceDescriptorHeap[shadow.atlas];
    StructuredBuffer<uint> table = ResourceDescriptorHeap[shadow.pages];
    float3 light = vsm_light_space(world);
    float first = ceil(log2(max(footprint / vsm_texel(0), 1e-6)));
    for (uint level = uint(clamp(first, 0.0, float(VSM_LEVELS - 1))); level < VSM_LEVELS; level++)
    {
        SunLevel l = sun_level(level, light);
        float depth = vsm_depth(light) + l.texel * VSM_DEPTH_BIAS / (2.0 * frame.vsm_y.w);
        // Texel centres around the point, and the point's place between them.
        float2 base = floor(l.centre - 0.5) + 0.5;
        float2 f = l.centre - base;
        float lit = 0.0;
        bool complete = true;
        [unroll]
        for (uint k = 0; k < 4; k++)
        {
            float2 corner = float2(k & 1, k >> 1);
            float stored = sun_level_tap(atlas, table, l, base + corner - l.centre);
            if (stored < 0.0)
            {
                complete = false;
                break;
            }
            float2 w = lerp(1.0 - f, f, corner);
            lit += (depth >= stored ? 1.0 : 0.0) * w.x * w.y;
        }
        if (complete)
        {
            return lit;
        }
    }
    return 1.0;
}

// A local light's shadow in the air (M7.8): as `sun_volume_visibility`, in the mip whose texels
// match `footprint` metres or a coarser one holding the pages.
float local_volume_visibility(SunShadow shadow, GpuLight light, float3 world, float footprint)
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
    float4 clip = vsm_view_clip(v, world);
    for (uint mip = vsm_view_mip(v, d, footprint); mip < VSM_LOCAL_MIPS; mip++)
    {
        float res = vsm_mip_res(mip);
        float2 t = vsm_view_texel(clip, mip);
        float texel = vsm_view_texel0(v, d) * float(1u << mip);
        float depth = v.position.w / max(clip.w - texel * VSM_DEPTH_BIAS, v.position.w);
        float2 base = floor(t - 0.5) + 0.5;
        float2 f = saturate(t - base);
        float lit = 0.0;
        bool complete = true;
        [unroll]
        for (uint k = 0; k < 4; k++)
        {
            float2 corner = float2(k & 1, k >> 1);
            float2 tap = clamp(base + corner, 0.5, res - 0.5);
            uint2 page = uint2(tap / VSM_PAGE);
            uint entry = table[vsm_local_index(view, mip, page)];
            if ((entry & VSM_VALID) == 0)
            {
                complete = false;
                break;
            }
            uint2 inside = min(uint2(tap - float2(page) * VSM_PAGE), uint2(VSM_PAGE - 1, VSM_PAGE - 1));
            float stored = atlas.Load(int3(vsm_slot_origin(entry & VSM_SLOT_MASK) + inside, 0));
            float2 w = lerp(1.0 - f, f, corner);
            lit += (depth >= stored ? 1.0 : 0.0) * w.x * w.y;
        }
        if (complete)
        {
            return lit;
        }
    }
    return 1.0;
}

// Screen-space contact shadows (M6.6): eight steps (four on TAA) from `world` towards the light (direction `l`,
// at most `max_length` metres) through the visibility buffer's depth; shadowed (0) when a step
// passes behind a surface by less than the assumed thickness. Catches contact and detail below
// a shadow texel; needs the visibility buffer (the forward path has none).
float contact_shadow(SunShadow shadow, float3 world, float3 normal, float3 l, float max_length, float2 pixel)
{
    float ray_length = min(frame.soft.y, max_length);
    if (shadow.vis == NO_TEXTURE || ray_length <= 0.0)
    {
        return 1.0;
    }
    Texture2D<uint2> vis = ResourceDescriptorHeap[shadow.vis];
    float depth0 = view_depth(world);
    float3 start = world + normal * (0.002 * depth0 + 0.002);
    // A step counts as hidden behind a surface past this gap: a pixel's depth varies across it,
    // most on surfaces seen at grazing angles, which must not shadow themselves.
    float facing = abs(dot(normal, normalize(frame.camera.xyz - world)));
    float bias = 0.002 * depth0 + 0.002 + vsm_footprint(world) / max(facing, 0.05);
    float jitter = shadow_noise(pixel + 37.0);
    float near = frame.cluster_depth.x;
    float far = frame.cluster_depth.z;
    // Eight steps, or four on TAA (the jitter moves every frame and TAA averages it).
    uint steps = shadow_temporal() ? 4 : 8;
    for (uint i = 0; i < steps; i++)
    {
        float3 p = start + l * (ray_length * (float(i) + jitter) / float(steps));
        float4 c = mul(frame.view_projection, float4(p, 1.0));
        if (c.w <= 0.0)
        {
            break;
        }
        float2 ndc = c.xy / c.w;
        float2 px = float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) * frame.viewport.xy;
        if (any(px < 0.0) || any(px >= frame.viewport.xy))
        {
            break;
        }
        uint2 value = vis.Load(int3(px, 0));
        if (value.y == 0)
        {
            continue; // background
        }
        // View depths: the step's is its clip w; the surface's comes from its reversed depth
        // (z = near / (far − near) · (far / d − 1)).
        float gap = c.w - far / (asfloat(value.y) * (far - near) / near + 1.0);
        if (gap > bias && gap < bias + frame.soft.z)
        {
            return 0.0;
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

// A material's inputs at a surface point: the shading normal (normal mapped) and the geometric
// one, base colour, metallic, roughness, occlusion, emissive, the specular factor, and the
// normal map's roughness companion (`spread`: α² it adds).
struct SurfaceMaterial
{
    float3 n;
    float3 geometric;
    float3 base;
    float metallic;
    float roughness;
    float occlusion;
    float3 emissive;
    float spread;
    float specular;
    // The clear coat's weight (0: none) and roughness; its normal is `geometric`.
    float coat;
    float coat_roughness;
    // The unlit program: `emissive` holds the base colour and emissive, and nothing is lit.
    bool unlit;
};

template<bool GRAD>
SurfaceMaterial surface_material(GpuMaterial m, float4 base, float3 normal, float4 tangent, SurfaceUv uv)
{
    SurfaceMaterial sm;
    float3 n = normalize(normal);
    // The geometric normal offsets the shadow lookup (before the normal map).
    sm.geometric = n;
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
    sm.n = n;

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
    sm.occlusion = 1.0;
    if (m.occlusion_texture != NO_TEXTURE)
    {
        sm.occlusion = sample_material<GRAD>(m.occlusion_texture, uv).r;
    }
    sm.emissive = m.emissive.rgb;
    if (m.emissive_texture != NO_TEXTURE)
    {
        sm.emissive *= sample_material<GRAD>(m.emissive_texture, uv).rgb;
    }
    sm.metallic = saturate(metallic);
    sm.roughness = roughness;
    sm.base = base.rgb;
    sm.specular = m.specular;
    sm.coat = m.coat;
    sm.coat_roughness = m.coat_roughness;
    sm.unlit = false;
    // Cook-time specular antialiasing (M6.2): the roughness the normal map's minified normals
    // are worth, from its companion. The companion starts at the normal map's level 1, so its
    // level follows from the same coordinates; below level 1 it fades in (level 0 adds none).
    sm.spread = 0.0;
    if (m.normal_roughness_texture != NO_TEXTURE)
    {
        float2 dx = uv.dx * m.normal_size;
        float2 dy = uv.dy * m.normal_size;
        float level = 0.5 * log2(max(max(dot(dx, dx), dot(dy, dy)), 1e-12));
        float v = sample_material<GRAD>(m.normal_roughness_texture, uv).r;
        float v2 = v * v;
        sm.spread = v2 * v2 * saturate(level);
    }
    return sm;
}

// The shading surface of material inputs `sm` seen from direction `v` (unit, towards the
// viewer), with `normal_variance` for specular antialiasing (0 for rays); also the roughness of
// the widened lobe and the BRDF table's entry for it.
ShadingSurface shading_surface(SurfaceMaterial sm, float3 v, float normal_variance, out float lobe_roughness, out float3 dfg)
{
    ShadingSurface s;
    s.n = sm.n;
    s.v = v;
    // Normals facing away from the view (normal maps, interpolation) still shade.
    s.n_dot_v = max(dot(sm.n, s.v), 1e-4);
    s.diffuse = sm.base * (1.0 - sm.metallic);
    s.f0 = lerp(0.04 * sm.specular, sm.base, sm.metallic);
    s.f90 = lerp(sm.specular, 1.0, sm.metallic);
    float alpha = pow(clamp(sm.roughness, SHADE_MIN_ROUGHNESS, 1.0), 2.0);
    s.a2 = saturate(alpha * alpha + sm.spread
        + min(2.0 * SPECULAR_AA_VARIANCE * normal_variance, SPECULAR_AA_THRESHOLD));
    // The roughness the widened lobe corresponds to (the table's axis).
    lobe_roughness = sqrt(sqrt(s.a2));
    dfg = dfg_lookup(s.n_dot_v, lobe_roughness);
    s.compensation = 1.0;
    if ((frame.lights.w & LIGHTING_ENERGY_COMPENSATION) != 0)
    {
        s.compensation = 1.0 + s.f0 * (1.0 / max(dfg.x + dfg.y, 1e-3) - 1.0);
    }
    s.coat = 0.0;
    s.coat_n = sm.geometric;
    s.coat_n_dot_v = 1.0;
    s.coat_a2 = 1.0;
    s.coat_lobe_roughness = 1.0;
    s.coat_e = 0.0;
    s.coat_base = 1.0;
    s.coat_occlusion = 1.0;
    if (sm.coat > 0.0)
    {
        s.coat = saturate(sm.coat);
        s.coat_n_dot_v = max(dot(s.coat_n, s.v), 1e-4);
        float coat_alpha = pow(clamp(sm.coat_roughness, SHADE_MIN_ROUGHNESS, 1.0), 2.0);
        s.coat_a2 = saturate(coat_alpha * coat_alpha
            + min(2.0 * SPECULAR_AA_VARIANCE * normal_variance, SPECULAR_AA_THRESHOLD));
        s.coat_lobe_roughness = sqrt(sqrt(s.coat_a2));
        float3 coat_dfg = dfg_lookup(s.coat_n_dot_v, s.coat_lobe_roughness);
        s.coat_e = 0.04 * coat_dfg.x + coat_dfg.y;
        s.coat_base = 1.0 - s.coat * s.coat_e;
    }
    return s;
}

// The sky's light reflected by surface `s`, unoccluded: the lookup table integrates the BRDF
// over the hemisphere exactly for a uniform sky; an atmosphere's sky (M6.7) is prefiltered
// around the reflection for the specular lobe (split sum) and projected to irradiance for the
// diffuse one. `ao` scales the diffuse lobe (rgb) and the specular one (w): ambient occlusion.
float3 sky_light(ShadingSurface s, float lobe_roughness, float3 dfg, float4 ao)
{
    float3 sky_specular_weight = (s.f0 * dfg.x + s.f90 * dfg.y) * s.compensation * ao.w;
    float3 sky_diffuse_weight = s.diffuse * (1.0 - s.f0 - (s.f90 - s.f0) * dfg.z) * ao.rgb;
    float3 sky_specular_l = frame.sky.rgb;
    float3 sky_diffuse_l = frame.sky.rgb;
    float3 sky_coat_l = frame.sky.rgb;
    if (atmosphere_on())
    {
        float3 sun_top = frame.atmosphere_sun.rgb;
        sky_specular_l = sky_specular(reflect(-s.v, s.n), lobe_roughness) * sun_top;
        sky_diffuse_l = sky_irradiance(s.n) * sun_top * INV_PI;
        if (s.coat > 0.0)
        {
            sky_coat_l = sky_specular(reflect(-s.v, s.coat_n), s.coat_lobe_roughness) * sun_top;
        }
    }
    float3 light = sky_specular_l * sky_specular_weight + sky_diffuse_l * sky_diffuse_weight;
    if (s.coat > 0.0)
    {
        // Split sum for the coat too: its directional albedo times the sky about its reflection.
        light = light * s.coat_base + sky_coat_l * (s.coat * s.coat_e * s.coat_occlusion);
    }
    return light;
}

#include <Engine/Shaders/Probes.hlsli>

// The light from around a surface with the probes' light `g` (M7.3): their irradiance where the
// grid covers the point, which sees the sky only where it is open, and the sky's (unoccluded)
// past it. The diffuse lobe takes the irradiance along the normal; the specular lobe takes the
// irradiance along the reflection as its incoming light (blurred, but occluded). `ao` scales the
// diffuse lobe (rgb) and the specular one (w).
float3 ambient_gi_light(ShadingSurface s, float lobe_roughness, float3 dfg, GiLight g, float4 ao)
{
    float3 sky = sky_light(s, lobe_roughness, dfg, ao);
    if (g.coverage <= 0.0)
    {
        return sky;
    }
    float3 specular_weight = (s.f0 * dfg.x + s.f90 * dfg.y) * s.compensation * ao.w;
    float3 diffuse_weight = s.diffuse * (1.0 - s.f0 - (s.f90 - s.f0) * dfg.z) * ao.rgb;
    float3 light = (g.diffuse * diffuse_weight + g.specular * specular_weight) * INV_PI;
    if (s.coat > 0.0)
    {
        // The coat takes the irradiance along the base's reflection too.
        light = light * s.coat_base + g.specular * (s.coat * s.coat_e * s.coat_occlusion * INV_PI);
    }
    return lerp(sky, light, g.coverage);
}

// The light from around a surface at `world` (geometric normal `geometric`): the sky's, or with
// probe GI the probes' light looked up here. Without `history` (ray hits before the probes have
// any history) the grid's points get no light.
float3 ambient_light(ShadingSurface s, float lobe_roughness, float3 dfg, float3 world, float3 geometric, bool history, float4 ao)
{
    if (!gi_on())
    {
        return sky_light(s, lobe_roughness, dfg, ao);
    }
    if (!history)
    {
        return sky_light(s, lobe_roughness, dfg, ao) * (1.0 - gi_coverage(world, geometric, s.v));
    }
    return ambient_gi_light(s, lobe_roughness, dfg, gi_light(world, geometric, s.n, s.v, reflect(-s.v, s.n)), ao);
}

// Ground-truth ambient occlusion (M7.6, `vis_gtao`): on when the visibility path computed it
// this frame.
bool gtao_on()
{
    return (frame.ao.w & GTAO_ON) != 0;
}

// GTAO's visibility at full-resolution pixel position `pixel` showing `world`: the half-resolution
// result upsampled bilinearly, each texel weighted down as its depth departs from this pixel's.
float gtao_sample(float2 pixel, float3 world)
{
    Texture2D<float4> ao = ResourceDescriptorHeap[frame.ao.x];
    float depth = view_depth(world);
    // Half-resolution texel i holds full-resolution pixel 2i (centre 2i + 0.5).
    float2 f = (pixel - 0.5) * 0.5;
    int2 i0 = int2(floor(f));
    float2 t = f - float2(i0);
    int2 last = int2((uint2(frame.viewport.xy) + 1) / 2) - 1;
    float sum = 0.0;
    float weight = 0.0;
    float nearest = 1.0;
    float nearest_gap = 1e30;
    [unroll]
    for (uint k = 0; k < 4; k++)
    {
        int2 o = int2(k & 1, k >> 1);
        float4 texel = ao.Load(int3(clamp(i0 + o, 0, last), 0));
        float gap = texel.y > 0.0 ? abs(texel.y - depth) / depth : 1e30;
        float w = (o.x ? t.x : 1.0 - t.x) * (o.y ? t.y : 1.0 - t.y) * saturate(1.0 - gap * GTAO_DEPTH_SHARPNESS);
        sum += texel.x * w;
        weight += w;
        if (gap < nearest_gap)
        {
            nearest_gap = gap;
            nearest = texel.x;
        }
    }
    return weight > 1e-3 ? sum / weight : nearest;
}

// RT reflections (M7.7, fe_render::reflections): on this frame (the visibility path).
bool reflect_on()
{
    return (frame.reflect.w & REFLECT_ON) != 0;
}

// The share of the ambient specular lobe RT reflections take at perceptual roughness `r`
// (fe_render::reflections::ReflectionSettings::share): all up to `frame.reflect_params.y`, none
// from `.x`.
float reflect_share(float r)
{
    if (!reflect_on())
    {
        return 0.0;
    }
    float range = max(frame.reflect_params.x - frame.reflect_params.y, 1e-4);
    return saturate((frame.reflect_params.x - r) / range);
}

// What `shade` leaves for the reflections (zero where they take no share): the weight of the
// reflected pre-exposed light, the shading normal and the lobe's perceptual roughness.
static float3 shade_reflection_weight = 0.0;
static float3 shade_reflection_normal = 0.0;
static float shade_reflection_roughness = 0.0;

// Jimenez et al.'s fit of ambient occlusion with interreflections, for an albedo.
float3 gtao_multi_bounce(float ao, float3 albedo)
{
    float3 a = 2.0404 * albedo - 0.3324;
    float3 b = -4.7951 * albedo + 0.6417;
    float3 c = 2.7552 * albedo + 0.6903;
    return max(ao, ((ao * a + b) * ao + c) * ao);
}

// Specular occlusion from ambient occlusion (Lagarde and de Rousiers): for perceptual
// `roughness`, the visibility of the specular lobe around the reflection.
float specular_occlusion(float n_dot_v, float ao, float roughness)
{
    return saturate(pow(abs(n_dot_v + ao), exp2(-16.0 * roughness - 1.0)) - 1.0 + ao);
}

// The probes' light at the shaded point: with `GATHERED` (the visibility path) what the gather
// pass (M7.9, `vis_gi_gather`) left around pixel position `pixel`, else looked up here.
template<bool GATHERED>
GiLight shade_gi_light(float2 pixel, float3 world, float3 geometric, ShadingSurface s)
{
    if (GATHERED)
    {
        return gi_gathered(pixel, world, geometric);
    }
    return gi_light(world, geometric, s.n, s.v, reflect(-s.v, s.n));
}

// Material shading: `normal_variance` is the screen-space variance of the interpolated world
// normal (|dN/dx|² + |dN/dy|²) for specular antialiasing, `pixel` the pixel position (the
// froxel), `sun_shadow` the sun's shadow map (or none). With `GATHERED` (the visibility path)
// the probes' light comes from the gather pass, so shading never samples the probes itself.
// Returns pre-exposed luminance.
// COAT: with the clear coat lobe (the standard-coat program); without it the coat's code
// compiles away.
template<bool GRAD, bool GATHERED, bool COAT>
float3 shade(GpuMaterial m, float4 base, float3 world, float3 normal, float4 tangent, SurfaceUv uv, float normal_variance, float2 pixel, SunShadow sun_shadow)
{
    SurfaceMaterial sm = surface_material<GRAD>(m, base, normal, tangent, uv);
    if (!COAT)
    {
        sm.coat = 0.0;
    }
    float3 geometric = sm.geometric;
    float lobe_roughness;
    float3 dfg;
    ShadingSurface s = shading_surface(sm, normalize(frame.camera.xyz - world), normal_variance, lobe_roughness, dfg);
    GiLight gi = (GiLight)0;
    if (gi_on())
    {
        gi = shade_gi_light<GATHERED>(pixel, world, geometric, s);
    }
    // The GI debug view (M7.3): the probes' irradiance on a white diffuse surface.
    if ((frame.gi.w & GI_DEBUG) != 0)
    {
        return lerp(0.0, gi.diffuse * INV_PI, gi.coverage) * frame.sun_direction.w;
    }
    // RT reflections (M7.7) take this share of the ambient specular lobe.
    float share = reflect_share(lobe_roughness);
    float4 occlusion;
    float specular_ao;
    if (gtao_on())
    {
        // Ambient occlusion (M7.6): the screen's (GTAO) with the material's, the diffuse lobe
        // through the multiple-bounce fit, the specular one through specular occlusion.
        float ao = min(sm.occlusion, gtao_sample(pixel, world));
        occlusion = float4(gtao_multi_bounce(ao, s.diffuse), specular_occlusion(s.n_dot_v, ao, lobe_roughness));
        specular_ao = occlusion.w;
        occlusion.w *= 1.0 - share;
    }
    else
    {
        // The material's occlusion on both lobes.
        specular_ao = sm.occlusion;
        occlusion = float4(sm.occlusion.xxx, sm.occlusion * (1.0 - share));
    }
    s.coat_occlusion = specular_ao;
    float3 lit = gi_on() ? ambient_gi_light(s, lobe_roughness, dfg, gi, occlusion) : sky_light(s, lobe_roughness, dfg, occlusion);
    if (share > 0.0)
    {
        // What the reflections need (`vis_shade` hands it over): the split-sum weight of the
        // specular lobe they replace, occluded, then through the atmosphere below.
        shade_reflection_weight = (s.f0 * dfg.x + s.f90 * dfg.y) * s.compensation * specular_ao * share * s.coat_base;
        shade_reflection_normal = s.n;
        shade_reflection_roughness = lobe_roughness;
    }

    float3 sun = direct_light(s, frame.sun_direction.xyz);
    if (any(sun > 0.0) && dot(geometric, frame.sun_direction.xyz) > -0.1)
    {
        // Contact shadows only where the shadow map leaves some light.
        float visible = sun_visibility(sun_shadow, world, geometric, pixel);
        if (visible > 0.0)
        {
            visible *= contact_shadow(sun_shadow, world, geometric, frame.sun_direction.xyz, 1e9, pixel);
        }
        sun *= visible;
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
                float visible = local_visibility(sun_shadow, light, world, geometric, pixel);
                if (visible > 0.0)
                {
                    visible *= contact_shadow(sun_shadow, world, geometric, l, sqrt(d2) * 0.5, pixel);
                }
                falloff *= visible;
            }
            lit += direct_light(s, l) * light.intensity * falloff;
        }
    }
    // Emissive stays display-referred (not exposed) until materials carry luminance. Then the
    // atmosphere between the camera and the surface, and the fog (M6.7).
    float4 transfer = atmosphere_transfer(world);
    if (share > 0.0)
    {
        // The reflected light is seen through the atmosphere's transmittance too.
        shade_reflection_weight *= transfer.a;
    }
    return (lit * frame.sun_direction.w + sm.emissive) * transfer.a + transfer.rgb;
}

// The unlit program's emission: the base colour (alpha aside) and the emissive.
template<bool GRAD>
float3 unlit_emission(GpuMaterial m, float4 base, SurfaceUv uv)
{
    float3 emissive = m.emissive.rgb;
    if (m.emissive_texture != NO_TEXTURE)
    {
        emissive *= sample_material<GRAD>(m.emissive_texture, uv).rgb;
    }
    return base.rgb + emissive;
}

// The unlit program on screen: its emission, display-referred like emissive (not exposed), seen
// through the atmosphere and the fog. No reflections are handed over.
template<bool GRAD>
float3 shade_unlit(GpuMaterial m, float4 base, float3 world, SurfaceUv uv)
{
    float4 transfer = atmosphere_transfer(world);
    return unlit_emission<GRAD>(m, base, uv) * transfer.a + transfer.rgb;
}

// |dN/dx|² + |dN/dy|² of an interpolated normal from its screen derivatives.
float normal_variance(float3 dndx, float3 dndy)
{
    return dot(dndx, dndx) + dot(dndy, dndy);
}

// The ray through pixel position `pixel`, from the camera.
float3 pixel_ray(float2 pixel)
{
    float2 ndc = float2(pixel.x * frame.viewport.z * 2.0 - 1.0, 1.0 - pixel.y * frame.viewport.w * 2.0);
    // Reversed depth: 1 is the near plane.
    float4 near = mul(frame.inverse_view_projection, float4(ndc, 1.0, 1.0));
    return normalize(near.xyz / near.w - frame.camera.xyz);
}

// A debug colour per id (clusters, triangles, instances).
float3 hash_color(uint x)
{
    x ^= x >> 16;
    x *= 0x7feb352d;
    x ^= x >> 15;
    x *= 0x846ca68b;
    x ^= x >> 16;
    return float3(x & 255, (x >> 8) & 255, (x >> 16) & 255) / 255.0 * 0.8 + 0.2;
}

// The screen position (uv) of a clip-space point, without this or last frame's jitter.
float2 unjittered_uv(float4 clip, float2 jitter)
{
    float2 ndc = clip.xy / clip.w;
    return float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) - jitter * frame.viewport.zw;
}

// ---------------------------------------------------------------------------------------------
// Volumetric fog's froxels (M7.8, fe_render::fog; the volume's lookups are in Atmosphere.hlsli).

// The world position of froxel coordinates `c` (x and y in froxels across the screen, z a slice
// coordinate; a froxel's centre is at +0.5), with the unit ray from the camera through it.
float3 fog_froxel_world(float3 c, out float3 dir)
{
    dir = pixel_ray(c.xy * float(frame.fog_grid.w));
    float depth = fog_slice_depth(c.z);
    return frame.camera.xyz + dir * (depth / max(dot(dir, frame.view_forward.xyz), 1e-4));
}

// The height fog's extinction per metre at `world` (its scattering: times the albedo).
float fog_extinction(float3 world)
{
    return frame.fog.x * exp(min(-frame.fog.z * (world.y - frame.fog.y), 80.0));
}

// Velocity (M6.8; both scene paths since M6.12): a point's screen movement since last frame in
// uv, from where it is now and where it was (w = 0: a direction, which moves with the camera's
// rotation only), with both frames' jitter taken out.
float2 screen_velocity(float4 now, float4 before)
{
    float2 a = unjittered_uv(mul(frame.view_projection, now), frame.jitter.xy);
    float2 b = unjittered_uv(mul(frame.prev_view_projection, before), frame.jitter.zw);
    return a - b;
}
