// Ray tracing the scene (M7.2, global-illumination.md): rays through the scene's TLAS
// (fe_render::rt_scene), alpha tested; their hits as surfaces; one material evaluation for hits;
// direct light at hits (the sun through the atmosphere, local lights within a shadow ray budget,
// the sky); and the reference path tracer on the scene (`rt_reference_sample`).
//
// Needs `rt_params` (RtParams: instances, meshes, draws, vertices, materials), `frame`
// (SceneFrame: `rt`, `rt_reference`, `rt_settings`) and SceneShading.hlsli.
//
// A hit's instance is `InstanceID()` (the slot), its draw `GpuMesh::first_draw +
// GeometryIndex()` (a BLAS geometry per submesh) and its triangle `PrimitiveIndex()` in the
// draw's index range. Virtual geometry meshes are traced as their proxy meshes; rays leave
// surfaces from an offset origin (Wächter & Binder 2019), which is enough while rays start on
// the same proxy triangles they hit.
#pragma once

static const uint RT_NO_TLAS = 0xFFFFFFFF;
static const uint RT_NONE = 0xFFFFFFFF;
// `frame.rt.w` bits 0-7: shadow rays for the strongest local lights at a hit (at most this many;
// one more samples the rest).
static const uint RT_MAX_LIGHT_BUDGET = 8;
// GpuLight::flags.
static const uint LIGHT_CASTS_SHADOWS = 1;
// `frame.rt_settings.w`: the reference's primary rays through pixel centres (no box filter).
static const uint RT_REFERENCE_PIXEL_CENTER = 1;
// The flattest a surface counts as for texture footprints (|cos| of the ray to its normal).
static const float RT_MIN_FOOTPRINT_COS = 0.05;

bool rt_on()
{
    return frame.rt.x != RT_NO_TLAS;
}

float rt_luminance(float3 c)
{
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

// ---------------------------------------------------------------------------------------------
// Random numbers: a PCG stream per (pixel, sample, seed).

uint rt_hash(uint x)
{
    x ^= x >> 16;
    x *= 0x7feb352d;
    x ^= x >> 15;
    x *= 0x846ca68b;
    x ^= x >> 16;
    return x;
}

struct RtRng
{
    uint state;

    float next()
    {
        state = state * 747796405u + 2891336453u;
        uint w = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
        w = (w >> 22u) ^ w;
        // 24 random bits: uniform in [0, 1).
        return float(w >> 8) * (1.0 / 16777216.0);
    }

    float2 next2()
    {
        float a = next();
        return float2(a, next());
    }
};

RtRng rt_rng(uint2 pixel, uint sample_index, uint seed)
{
    RtRng r;
    r.state = rt_hash(pixel.x ^ rt_hash(pixel.y ^ rt_hash(sample_index ^ rt_hash(seed))));
    return r;
}

// ---------------------------------------------------------------------------------------------
// Hit geometry.

// A triangle of the scene in world space, with what shading needs from its vertices.
struct RtTriangle
{
    float3 p0;
    float3 p1;
    float3 p2;
    float3 n0;
    float3 n1;
    float3 n2;
    float4 t0;
    float4 t1;
    float4 t2;
    float2 uv0;
    float2 uv1;
    float2 uv2;
    uint material;
    float3 tint;
};

RtTriangle rt_triangle(uint slot, uint geometry, uint primitive)
{
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[rt_params.instances];
    StructuredBuffer<GpuMesh> meshes = ResourceDescriptorHeap[rt_params.meshes];
    StructuredBuffer<GpuDraw> draws = ResourceDescriptorHeap[rt_params.draws];
    StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[rt_params.vertices];
    StructuredBuffer<uint> indices = ResourceDescriptorHeap[frame.rt.z];
    GpuInstance inst = instances[slot];
    GpuDraw d = draws[meshes[inst.mesh].first_draw + geometry];
    uint first = d.first_index + primitive * 3;
    SceneVertex a = vertices[d.base_vertex + indices[first]];
    SceneVertex b = vertices[d.base_vertex + indices[first + 1]];
    SceneVertex c = vertices[d.base_vertex + indices[first + 2]];
    RtTriangle t;
    t.p0 = mul(inst.transform, float4(a.position, 1.0));
    t.p1 = mul(inst.transform, float4(b.position, 1.0));
    t.p2 = mul(inst.transform, float4(c.position, 1.0));
    // As the raster: the linear part keeps normals' and tangents' directions (uniform scale).
    float3x3 linear_part = (float3x3)inst.transform;
    t.n0 = mul(linear_part, a.normal);
    t.n1 = mul(linear_part, b.normal);
    t.n2 = mul(linear_part, c.normal);
    t.t0 = float4(mul(linear_part, a.tangent.xyz), a.tangent.w);
    t.t1 = float4(mul(linear_part, b.tangent.xyz), b.tangent.w);
    t.t2 = float4(mul(linear_part, c.tangent.xyz), c.tangent.w);
    t.uv0 = a.uv;
    t.uv1 = b.uv;
    t.uv2 = c.uv;
    ByteAddressBuffer materials = ResourceDescriptorHeap[rt_params.materials];
    t.material = instance_material(materials, inst, d.material);
    t.tint = inst.color.rgb;
    return t;
}

// A hit as a surface: position, the triangle's normal facing where the ray came from, the
// interpolated normal and tangent on that side, texture coordinates with their footprint, the
// material and the instance's tint, and whether the ray hit the front (the side the vertex
// normals face).
struct RtSurface
{
    float3 position;
    float3 geometric;
    float3 normal;
    float4 tangent;
    SurfaceUv uv;
    uint material;
    float3 tint;
    bool front;
};

// Hit `t` at barycentrics `b` by a ray along `direction` whose cone is `width` metres across
// there (ray cones, Akenine-Möller et al. 2019): the texture footprint is the cone's width in
// texture coordinates, isotropic, at least `min_footprint` (hit shading reads materials at a low
// mip).
RtSurface rt_surface(RtTriangle t, float2 b, float3 direction, float width, float min_footprint)
{
    RtSurface s;
    float w0 = 1.0 - b.x - b.y;
    s.position = t.p0 * w0 + t.p1 * b.x + t.p2 * b.y;
    float3 c = cross(t.p1 - t.p0, t.p2 - t.p0);
    float area = length(c);
    float3 g = area > 0.0 ? c / area : -direction;
    float3 n = t.n0 * w0 + t.n1 * b.x + t.n2 * b.y;
    n = dot(n, n) > 0.0 ? normalize(n) : g;
    // The vertex normals say which side is the front (meshes wound against them, such as
    // some proxies, still shade): the triangle's normal turned to their side.
    if (dot(g, n) < 0.0)
    {
        g = -g;
    }
    s.front = dot(g, direction) < 0.0;
    float side = s.front ? 1.0 : -1.0;
    s.geometric = g * side;
    s.normal = n * side;
    s.tangent = t.t0 * w0 + t.t1 * b.x + t.t2 * b.y;
    s.tangent.w = t.t0.w;
    float2 e1 = t.uv1 - t.uv0;
    float2 e2 = t.uv2 - t.uv0;
    float uv_area = abs(e1.x * e2.y - e1.y * e2.x);
    float footprint = width * sqrt(uv_area / max(area, 1e-20))
        / max(abs(dot(g, direction)), RT_MIN_FOOTPRINT_COS);
    footprint = max(footprint, min_footprint);
    s.uv.uv = t.uv0 * w0 + t.uv1 * b.x + t.uv2 * b.y;
    s.uv.dx = float2(footprint, 0.0);
    s.uv.dy = float2(0.0, footprint);
    s.material = t.material;
    s.tint = t.tint;
    return s;
}

// A ray origin just off surface point `p` along its normal `n`, past the triangle the point came
// from at any distance from the origin (Wächter & Binder, Ray Tracing Gems ch. 6).
float3 rt_offset(float3 p, float3 n)
{
    const float origin = 1.0 / 32.0;
    const float float_scale = 1.0 / 65536.0;
    const float int_scale = 256.0;
    int3 o = int3(int_scale * n);
    float3 q = float3(
        asfloat(asint(p.x) + (p.x < 0.0 ? -o.x : o.x)),
        asfloat(asint(p.y) + (p.y < 0.0 ? -o.y : o.y)),
        asfloat(asint(p.z) + (p.z < 0.0 ? -o.z : o.z)));
    return float3(
        abs(p.x) < origin ? p.x + float_scale * n.x : q.x,
        abs(p.y) < origin ? p.y + float_scale * n.y : q.y,
        abs(p.z) < origin ? p.z + float_scale * n.z : q.z);
}

// ---------------------------------------------------------------------------------------------
// Tracing.

// The closest hit of a ray (`hit` false: a miss).
struct RtHit
{
    bool hit;
    float t;
    uint slot;
    uint geometry;
    uint primitive;
    float2 barycentrics;
};

// Alpha test at a candidate hit (BLAS geometries of alpha-tested materials are not opaque): the
// base colour's alpha against the material's cutoff, at the ray cone's footprint (`width`).
bool rt_alpha_passes(uint slot, uint geometry, uint primitive, float2 b, float3 direction, float width)
{
    RtTriangle t = rt_triangle(slot, geometry, primitive);
    ByteAddressBuffer materials = ResourceDescriptorHeap[rt_params.materials];
    GpuMaterial m = load_material(materials, t.material);
    if (m.alpha_cutoff <= 0.0)
    {
        return true;
    }
    RtSurface s = rt_surface(t, b, direction, width, 0.0);
    return material_base<true>(m, t.tint, s.uv).a >= m.alpha_cutoff;
}

// The closest hit along a ray within `t_max`; `spread` is the ray cone's growth per metre
// (its width at distance t is `width + spread * t`), for alpha tests.
RtHit rt_trace(float3 origin, float3 direction, float t_max, float width, float spread)
{
    RaytracingAccelerationStructure scene = ResourceDescriptorHeap[frame.rt.x];
    RayDesc ray;
    ray.Origin = origin;
    ray.Direction = direction;
    ray.TMin = 0.0;
    ray.TMax = t_max;
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(scene, RAY_FLAG_NONE, 0xFF, ray);
    while (q.Proceed())
    {
        if (q.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE
            && rt_alpha_passes(q.CandidateInstanceID(), q.CandidateGeometryIndex(), q.CandidatePrimitiveIndex(),
                q.CandidateTriangleBarycentrics(), direction, width + spread * q.CandidateTriangleRayT()))
        {
            q.CommitNonOpaqueTriangleHit();
        }
    }
    RtHit h;
    h.hit = q.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
    h.t = h.hit ? q.CommittedRayT() : t_max;
    h.slot = h.hit ? q.CommittedInstanceID() : RT_NONE;
    h.geometry = h.hit ? q.CommittedGeometryIndex() : 0;
    h.primitive = h.hit ? q.CommittedPrimitiveIndex() : 0;
    h.barycentrics = h.hit ? q.CommittedTriangleBarycentrics() : float2(0.0, 0.0);
    return h;
}

// Whether anything (alpha tested at a coarse footprint) is in the way within `t_max`.
bool rt_occluded(float3 origin, float3 direction, float t_max)
{
    RaytracingAccelerationStructure scene = ResourceDescriptorHeap[frame.rt.x];
    RayDesc ray;
    ray.Origin = origin;
    ray.Direction = direction;
    ray.TMin = 0.0;
    ray.TMax = t_max;
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, 0xFF, ray);
    while (q.Proceed())
    {
        if (q.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE
            && rt_alpha_passes(q.CandidateInstanceID(), q.CandidateGeometryIndex(), q.CandidatePrimitiveIndex(),
                q.CandidateTriangleBarycentrics(), direction, 0.01 * q.CandidateTriangleRayT()))
        {
            q.CommitNonOpaqueTriangleHit();
        }
    }
    return q.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
}

// ---------------------------------------------------------------------------------------------
// One material evaluation for hits.

// Material inputs at a hit surface; `tail_only` reads virtual textures from their mip tail
// (hit shading) rather than the resident tiles (the reference's primary hits).
SurfaceMaterial rt_material(RtSurface s, bool tail_only)
{
    ByteAddressBuffer materials = ResourceDescriptorHeap[rt_params.materials];
    // One read of the row: its program and its parameters.
    GpuMaterialInstance row = material_row(materials, s.material);
    GpuMaterial m = materials.Load<GpuMaterial>(row.params);
    g_vt_tail_only = tail_only;
    float4 base = material_base<true>(m, s.tint, s.uv);
    SurfaceMaterial sm = surface_material<true>(m, base, s.normal, s.tangent, s.uv);
    if ((row.program & 0xFFFF) == MATERIAL_PROGRAM_UNLIT)
    {
        // Unlit: it only emits (its base colour and emissive) and reflects nothing; with no
        // reflectance every lit term is zero.
        sm.unlit = true;
        sm.emissive += sm.base;
        sm.base = 0.0;
        sm.metallic = 0.0;
        sm.specular = 0.0;
        sm.coat = 0.0;
    }
    g_vt_tail_only = false;
    return sm;
}

// ---------------------------------------------------------------------------------------------
// Direct light at hits.

// An orthonormal basis around unit `n` (Duff et al. 2017): tangent, bitangent.
void rt_basis(float3 n, out float3 t, out float3 b)
{
    float s = n.z >= 0.0 ? 1.0 : -1.0;
    float a = -1.0 / (s + n.z);
    float k = n.x * n.y * a;
    t = float3(1.0 + s * n.x * n.x * a, s * k, -s * n.x);
    b = float3(k, s + n.y * n.y * a, -n.y);
}

// A direction towards the sun, uniform over its disc (`frame.soft.x`: tan of its angular
// radius; 0: its centre).
float3 rt_sun_direction(float2 u)
{
    float3 d = frame.sun_direction.xyz;
    float tan_radius = frame.soft.x;
    if (tan_radius <= 0.0)
    {
        return d;
    }
    float cos_max = rsqrt(1.0 + tan_radius * tan_radius);
    float cos_theta = 1.0 - u.x * (1.0 - cos_max);
    float sin_theta = sqrt(max(0.0, 1.0 - cos_theta * cos_theta));
    float phi = 2.0 * PI * u.y;
    float3 t;
    float3 b;
    rt_basis(d, t, b);
    return normalize(t * (sin_theta * cos(phi)) + b * (sin_theta * sin(phi)) + d * cos_theta);
}

// The sun's illuminance at `world` (lux): the frame's (at the camera), with an atmosphere scaled
// by the transmittance towards the sun from there relative to the camera's.
float3 rt_sun_illuminance(float3 world)
{
    float3 e = frame.sun_illuminance.rgb;
    if (atmosphere_on())
    {
        StructuredBuffer<float4> table = ResourceDescriptorHeap[frame.atmosphere.x];
        AtmosphereModel a = atmosphere_model();
        float3 sun = frame.sun_direction.xyz;
        float3 pc = atmo_camera();
        float3 ph = atmo_position(world);
        float rc = length(pc);
        float rh = max(length(ph), a.bottom);
        float3 tc = atmo_transmittance(table, a, rc, dot(pc, sun) / rc);
        float3 th = atmo_transmittance(table, a, rh, dot(ph, sun) / max(length(ph), 1e-6));
        e *= min(th / max(tc, 1e-6), 4.0);
    }
    return e;
}

// The sky's luminance along `direction` (no sun disc): uniform, or the atmosphere's seen from
// the camera.
float3 rt_sky_radiance(float3 direction)
{
    if (atmosphere_on())
    {
        StructuredBuffer<float4> table = ResourceDescriptorHeap[frame.atmosphere.x];
        return sky_view_luminance(table, atmosphere_model(), direction) * frame.atmosphere_sun.rgb;
    }
    return frame.sky.rgb;
}

// The local lights near a point (fe_render::rt_lights): the global lights (no range), then the
// lights of its cell in the light grid. Outside the grid only the global lights reach, unless the
// grid was clamped to the camera's reach: then `exact` (the reference) looks at every light.
static const uint3 RT_LIGHT_GRID = uint3(16, 8, 16);
static const uint RT_LIGHT_GRID_CELLS = 1;
static const uint RT_LIGHT_GRID_CLAMPED = 2;

struct RtLightRange
{
    uint count;
    uint global;
    uint cell;
    bool all;
};

RtLightRange rt_light_range(float3 p, bool exact)
{
    RtLightRange r;
    r.all = false;
    r.cell = 0;
    r.global = frame.rt_light_grid.z;
    r.count = r.global;
    if (frame.lights.x == 0)
    {
        r.count = 0;
        return r;
    }
    uint flags = frame.rt_light_grid.w;
    if ((flags & RT_LIGHT_GRID_CELLS) == 0)
    {
        return r;
    }
    float3 c = floor((p - frame.rt_light_origin.xyz) / frame.rt_light_cell.xyz);
    if (all(c >= 0.0) && all(c < float3(RT_LIGHT_GRID)))
    {
        uint3 i = uint3(c);
        uint cell = (i.z * RT_LIGHT_GRID.y + i.y) * RT_LIGHT_GRID.x + i.x;
        StructuredBuffer<uint> words = ResourceDescriptorHeap[frame.rt_light_grid.x];
        uint at = frame.rt_light_grid.y + 2 * cell;
        r.cell = words[at];
        r.count += words[at + 1];
    }
    else if (exact && (flags & RT_LIGHT_GRID_CLAMPED) != 0)
    {
        r.all = true;
        r.count = frame.lights.x;
    }
    return r;
}

// The `k`th light of a range: its index among the frame's lights.
uint rt_light_index(RtLightRange r, uint k)
{
    if (r.all)
    {
        return k;
    }
    StructuredBuffer<uint> words = ResourceDescriptorHeap[frame.rt_light_grid.x];
    uint cells = RT_LIGHT_GRID.x * RT_LIGHT_GRID.y * RT_LIGHT_GRID.z;
    uint first = frame.rt_light_grid.y;
    return k < r.global ? words[first + 2 * cells + k] : words[first + r.cell + (k - r.global)];
}

// Light `light`'s unshadowed luminance reflected by `s` at `position` (zero behind the geometric
// normal `geometric`), and the direction and distance towards it.
float3 rt_local_light(ShadingSurface s, GpuLight light, float3 position, float3 geometric, out float3 l, out float distance)
{
    float3 to = light.position - position;
    float d2 = dot(to, to);
    distance = sqrt(d2);
    l = to / max(distance, 1e-6);
    if (dot(geometric, l) <= 0.0)
    {
        return 0.0;
    }
    float falloff = local_falloff(light, d2, l);
    return falloff > 0.0 ? direct_light(s, l) * light.intensity * falloff : 0.0;
}

// Whether a shadowed light's point `light.position` (jittered over its sphere by `u` when it has
// a radius) is visible from `origin`.
bool rt_light_visible(float3 origin, GpuLight light, float3 l, float distance, float2 u)
{
    float3 target = light.position;
    if (light.radius > 0.0)
    {
        // A point on the disc facing the origin: soft shadows of the sphere.
        float3 t;
        float3 b;
        rt_basis(-l, t, b);
        float r = light.radius * sqrt(u.x);
        float phi = 2.0 * PI * u.y;
        target += (t * cos(phi) + b * sin(phi)) * r;
    }
    float3 to = target - origin;
    float d = length(to);
    return !rt_occluded(origin, to / max(d, 1e-6), d * 0.999);
}

// Random numbers for direct light at a hit: the sun's disc, the light picked from those past the
// budget, the point on a light's sphere.
struct RtLightRandom
{
    float2 sun;
    float pick;
    float2 sphere;
};

RtLightRandom rt_light_random(inout RtRng rng)
{
    RtLightRandom u;
    u.sun = rng.next2();
    u.pick = rng.next();
    u.sphere = rng.next2();
    return u;
}

// Direct light at a hit (luminance, unexposed) from the sun and the local lights near it (the
// light grid), with shadow rays. Shadowed local lights: the `budget` strongest (unshadowed) get a
// shadow ray each, and
// one of the rest, picked in proportion to its contribution, stands for all of them (weighted
// by their sum over its own; unbiased).
float3 rt_direct(ShadingSurface s, float3 position, float3 geometric, uint budget, RtLightRandom u)
{
    float3 origin = rt_offset(position, geometric);
    float3 lit = 0.0;
    float3 sun_l = rt_sun_direction(u.sun);
    if (any(frame.sun_illuminance.rgb > 0.0) && dot(geometric, sun_l) > 0.0)
    {
        float3 f = direct_light(s, sun_l);
        if (any(f > 0.0) && !rt_occluded(origin, sun_l, 1e30))
        {
            lit += f * rt_sun_illuminance(position);
        }
    }
    RtLightRange range = rt_light_range(position, false);
    if (range.count == 0)
    {
        return lit;
    }
    StructuredBuffer<GpuLight> lights = ResourceDescriptorHeap[frame.lights.y];
    budget = min(budget, RT_MAX_LIGHT_BUDGET);
    uint top[RT_MAX_LIGHT_BUDGET];
    float top_w[RT_MAX_LIGHT_BUDGET];
    uint kept = 0;
    float rest = 0.0;
    uint pick = RT_NONE;
    float pick_w = 0.0;
    float r = u.pick;
    for (uint n = 0; n < range.count; n++)
    {
        uint i = rt_light_index(range, n);
        GpuLight light = lights[frame.lights.z + i];
        float3 l;
        float distance;
        float3 c = rt_local_light(s, light, position, geometric, l, distance);
        float w = rt_luminance(c);
        if (w <= 0.0)
        {
            continue;
        }
        if ((light.flags & LIGHT_CASTS_SHADOWS) == 0)
        {
            lit += c;
            continue;
        }
        if (kept < budget)
        {
            top[kept] = i;
            top_w[kept] = w;
            kept++;
            continue;
        }
        // The weakest of the kept lights or this one joins the rest.
        uint candidate = i;
        float candidate_w = w;
        if (kept > 0)
        {
            uint weakest = 0;
            for (uint j = 1; j < kept; j++)
            {
                if (top_w[j] < top_w[weakest])
                {
                    weakest = j;
                }
            }
            if (top_w[weakest] < w)
            {
                candidate = top[weakest];
                candidate_w = top_w[weakest];
                top[weakest] = i;
                top_w[weakest] = w;
            }
        }
        // A weighted reservoir of one, from one random number (rescaled at each step).
        rest += candidate_w;
        float p = candidate_w / rest;
        if (r < p)
        {
            pick = candidate;
            pick_w = candidate_w;
            r = r / p;
        }
        else
        {
            r = (r - p) / max(1.0 - p, 1e-6);
        }
    }
    for (uint k = 0; k < kept; k++)
    {
        GpuLight light = lights[frame.lights.z + top[k]];
        float3 l;
        float distance;
        float3 c = rt_local_light(s, light, position, geometric, l, distance);
        if (rt_light_visible(origin, light, l, distance, u.sphere))
        {
            lit += c;
        }
    }
    if (pick != RT_NONE)
    {
        GpuLight light = lights[frame.lights.z + pick];
        float3 l;
        float distance;
        float3 c = rt_local_light(s, light, position, geometric, l, distance);
        if (rt_light_visible(origin, light, l, distance, u.sphere))
        {
            lit += c * (rest / pick_w);
        }
    }
    return lit;
}

// Hit shading: the light leaving a hit back along its ray, from one material evaluation (virtual
// textures from their mip tail) and direct light (shadow rays for at most `budget` + 1 local
// lights), with the light from around it if `sky`: the sky's (unoccluded), or with probe GI the
// probes' from earlier frames (M7.4; more bounces each frame). Luminance, unexposed; the emissive part
// separately (display-referred on screen, luminance as light).
struct RtShaded
{
    float3 lit;
    float3 emissive;
    float3 position;
};

// Hit shading of a hit's surface (`rt_shade_hit` finds it; probe rays look at its side first).
RtShaded rt_shade_surface(RtSurface surface, float3 direction, uint budget, bool sky, RtLightRandom u)
{
    SurfaceMaterial sm = rt_material(surface, true);
    // Hit shading drops the clear coat (D-031: ray tracing may substitute the standard
    // program): its code in every hit shader slowed GI's traces; the reference keeps it.
    sm.coat = 0.0;
    float lobe_roughness;
    float3 dfg;
    ShadingSurface s = shading_surface(sm, -direction, 0.0, lobe_roughness, dfg);
    RtShaded o;
    o.lit = rt_direct(s, surface.position, surface.geometric, budget, u);
    if (sky)
    {
        o.lit += ambient_light(s, lobe_roughness, dfg, surface.position, surface.geometric,
            (frame.gi.w & GI_HISTORY) != 0, 1.0) * sm.occlusion;
    }
    o.emissive = sm.emissive;
    o.position = surface.position;
    return o;
}

RtShaded rt_shade_hit(RtHit h, float3 direction, float width, float min_footprint, uint budget, bool sky, RtLightRandom u)
{
    RtTriangle t = rt_triangle(h.slot, h.geometry, h.primitive);
    return rt_shade_surface(rt_surface(t, h.barycentrics, direction, width, min_footprint), direction, budget, sky, u);
}

// ---------------------------------------------------------------------------------------------
// The reference path tracer on the scene (D-024's ground truth, on real maps): the scene's
// TLAS, materials (the shading model's BRDF, single scattering) and lights.
//
// - Next event estimation for the sun (over its disc) and every local light (over its sphere),
//   with shadow rays; emissive surfaces and the sky are found by BSDF sampling.
// - BSDF sampling as the reference's standard material (ReferenceBsdf.hlsl): GGX VNDF or cosine,
//   chosen by the Fresnel-weighted specular share; Russian roulette after
//   `roulette_depth` bounces.
// - `frame.rt_settings.x` path vertices with light sampling (1: direct light only, which takes
//   in the sky and emissive surfaces the first BSDF ray finds).
// - Primary hits' emissive is display-referred (as the raster's); emission at later hits is
//   luminance. With exposure 1 the two agree.
// Returns the pixel's pre-exposed colour divided by the exposure (so a running mean survives
// small exposure changes).

float rt_specular_probability(ShadingSurface s)
{
    float spec = rt_luminance(schlick_f(s.f0, s.f90, s.n_dot_v));
    float diff = rt_luminance(s.diffuse) * (1.0 - spec);
    if (diff <= 0.0)
    {
        return 1.0;
    }
    if (spec <= 0.0)
    {
        return 0.0;
    }
    return clamp(spec / (spec + diff), 0.1, 0.9);
}

float rt_smith_g1(float n_dot_v, float a2)
{
    return 2.0 * n_dot_v / (n_dot_v + sqrt(a2 + (1.0 - a2) * n_dot_v * n_dot_v));
}

// Heitz 2018: a visible normal of a GGX surface of `alpha` seen from `wo` (local, z up).
float3 rt_sample_vndf(float3 wo, float alpha, float2 u)
{
    float3 vh = normalize(float3(alpha * wo.x, alpha * wo.y, wo.z));
    float len2 = vh.x * vh.x + vh.y * vh.y;
    float3 t1 = len2 > 0.0 ? float3(-vh.y, vh.x, 0.0) / sqrt(len2) : float3(1.0, 0.0, 0.0);
    float3 t2 = cross(vh, t1);
    float r = sqrt(u.x);
    float phi = 2.0 * PI * u.y;
    float p1 = r * cos(phi);
    float k = 0.5 * (1.0 + vh.z);
    float p2 = (1.0 - k) * sqrt(max(0.0, 1.0 - p1 * p1)) + k * r * sin(phi);
    float3 nh = t1 * p1 + t2 * p2 + vh * sqrt(max(0.0, 1.0 - p1 * p1 - p2 * p2));
    return normalize(float3(alpha * nh.x, alpha * nh.y, max(0.0, nh.z)));
}

// The sampling density of direction `wi` (local) from `wo`.
float rt_bsdf_pdf(ShadingSurface s, float3 wo, float3 wi, float p_spec)
{
    if (wi.z <= 0.0)
    {
        return 0.0;
    }
    float3 h = normalize(wo + wi);
    float spec = rt_smith_g1(wo.z, s.a2) * ggx_distribution(h.z, s.a2) / (4.0 * wo.z);
    return p_spec * spec + (1.0 - p_spec) * wi.z * INV_PI;
}

// The density of the coat lobe's VNDF sampling of `wi` from `wo` (both in the coat's frame).
float rt_coat_pdf(ShadingSurface s, float3 wo, float3 wi)
{
    if (wi.z <= 0.0)
    {
        return 0.0;
    }
    float3 h = normalize(wo + wi);
    return rt_smith_g1(wo.z, s.coat_a2) * ggx_distribution(h.z, s.coat_a2) / (4.0 * wo.z);
}

// A direction from surface `s` (world) and its weight f·cos / pdf; false if none.
bool rt_sample_bsdf(ShadingSurface s, float3 u, out float3 wi, out float3 weight)
{
    wi = 0.0;
    weight = 0.0;
    float3 t;
    float3 b;
    rt_basis(s.n, t, b);
    float3 wo = float3(dot(s.v, t), dot(s.v, b), dot(s.v, s.n));
    if (wo.z <= 0.0)
    {
        return false;
    }
    float p_spec = rt_specular_probability(s);
    // The coat lobe (when there is one) is picked with this probability, the base's otherwise.
    float p_coat = s.coat > 0.0 ? lerp(0.1, 0.5, saturate(4.0 * s.coat * s.coat_e)) : 0.0;
    float3 ct;
    float3 cb;
    rt_basis(s.coat_n, ct, cb);
    float3 coat_wo = float3(dot(s.v, ct), dot(s.v, cb), s.coat_n_dot_v);
    if (u.x < p_coat)
    {
        float3 h = rt_sample_vndf(coat_wo, sqrt(s.coat_a2), u.yz);
        float3 c = 2.0 * dot(coat_wo, h) * h - coat_wo;
        wi = ct * c.x + cb * c.y + s.coat_n * c.z;
    }
    else
    {
        // The base's lobes, with u.x rescaled to [0, 1).
        float ux = (u.x - p_coat) / (1.0 - p_coat);
        float3 local;
        if (ux < p_spec)
        {
            float3 h = rt_sample_vndf(wo, sqrt(s.a2), u.yz);
            local = 2.0 * dot(wo, h) * h - wo;
        }
        else
        {
            float r = sqrt(u.y);
            float phi = 2.0 * PI * u.z;
            local = float3(r * cos(phi), r * sin(phi), sqrt(max(0.0, 1.0 - u.y)));
        }
        wi = t * local.x + b * local.y + s.n * local.z;
    }
    float3 local = float3(dot(wi, t), dot(wi, b), dot(wi, s.n));
    float pdf = (1.0 - p_coat) * rt_bsdf_pdf(s, wo, local, p_spec);
    if (p_coat > 0.0)
    {
        pdf += p_coat * rt_coat_pdf(s, coat_wo, float3(dot(wi, ct), dot(wi, cb), dot(wi, s.coat_n)));
    }
    if (pdf <= 0.0 || (dot(wi, s.n) <= 0.0 && dot(wi, s.coat_n) <= 0.0))
    {
        wi = 0.0;
        return false;
    }
    weight = direct_light(s, wi) / pdf;
    return true;
}

// Every light at a reference vertex: the sun over its disc and each local light that reaches it
// (the light grid's, exact) over its sphere, each with a shadow ray (lights that cast no shadows
// without).
float3 rt_reference_direct(ShadingSurface s, float3 position, float3 geometric, inout RtRng rng)
{
    float3 origin = rt_offset(position, geometric);
    float3 lit = 0.0;
    float3 sun_l = rt_sun_direction(rng.next2());
    if (any(frame.sun_illuminance.rgb > 0.0) && dot(geometric, sun_l) > 0.0)
    {
        float3 f = direct_light(s, sun_l);
        if (any(f > 0.0) && !rt_occluded(origin, sun_l, 1e30))
        {
            lit += f * rt_sun_illuminance(position);
        }
    }
    float2 sphere = rng.next2();
    StructuredBuffer<GpuLight> lights = ResourceDescriptorHeap[frame.lights.y];
    RtLightRange range = rt_light_range(position, true);
    for (uint n = 0; n < range.count; n++)
    {
        GpuLight light = lights[frame.lights.z + rt_light_index(range, n)];
        float3 l;
        float distance;
        float3 c = rt_local_light(s, light, position, geometric, l, distance);
        if (all(c <= 0.0))
        {
            continue;
        }
        if ((light.flags & LIGHT_CASTS_SHADOWS) == 0 || rt_light_visible(origin, light, l, distance, sphere))
        {
            lit += c;
        }
    }
    return lit;
}

float3 rt_reference_sample(uint2 pixel, inout RtRng rng)
{
    float exposure = frame.sun_direction.w;
    bool center = (frame.rt_settings.w & RT_REFERENCE_PIXEL_CENTER) != 0;
    float2 at = float2(pixel) + (center ? float2(0.5, 0.5) : rng.next2());
    float3 direction = pixel_ray(at);
    float3 origin = frame.camera.xyz;
    // The pixel cone's spread per metre: tan(fov_y / 2) over half the height in pixels.
    float spread = 2.0 * frame.view_up.w * frame.viewport.w;
    uint max_depth = frame.rt_settings.x;
    uint roulette_depth = frame.rt_settings.y;
    float3 throughput = 1.0;
    float3 radiance = 0.0;
    float3 primary_emissive = 0.0;
    float3 first_hit = 0.0;
    float travelled = 0.0;
    for (uint depth = 0;; depth++)
    {
        RtHit h = rt_trace(origin, direction, 1e30, travelled * spread, spread);
        if (!h.hit)
        {
            if (depth == 0)
            {
                // The background as the raster shows it (pre-exposed, the sun's disc included).
                return sky_background(at) / exposure;
            }
            radiance += throughput * rt_sky_radiance(direction);
            break;
        }
        travelled += h.t;
        RtTriangle tri = rt_triangle(h.slot, h.geometry, h.primitive);
        RtSurface surface = rt_surface(tri, h.barycentrics, direction, travelled * spread, 0.0);
        SurfaceMaterial sm = rt_material(surface, depth > 0);
        float lobe_roughness;
        float3 dfg;
        ShadingSurface s = shading_surface(sm, -direction, 0.0, lobe_roughness, dfg);
        // Single scattering: no multiple-scattering compensation.
        s.compensation = 1.0;
        if (depth == 0)
        {
            primary_emissive = sm.emissive;
            first_hit = surface.position;
        }
        else
        {
            radiance += throughput * sm.emissive;
        }
        if (sm.unlit)
        {
            // Unlit surfaces emit and reflect nothing: the path ends.
            break;
        }
        // Past the last vertex only what the previous vertex's BSDF ray found counts (its
        // emission, or the sky on a miss): direct light from emitters and the sky.
        if (depth >= max_depth)
        {
            break;
        }
        radiance += throughput * rt_reference_direct(s, surface.position, surface.geometric, rng);
        float3 wi;
        float3 weight;
        float3 u = float3(rng.next(), rng.next2());
        if (!rt_sample_bsdf(s, u, wi, weight) || dot(wi, surface.geometric) <= 0.0)
        {
            break;
        }
        throughput *= weight;
        if (depth + 1 >= roulette_depth)
        {
            float survive = min(max(throughput.r, max(throughput.g, throughput.b)), 0.95);
            if (rng.next() >= survive)
            {
                break;
            }
            throughput /= survive;
        }
        origin = rt_offset(surface.position, surface.geometric);
        direction = wi;
    }
    return apply_atmosphere(radiance * exposure + primary_emissive, first_hit) / exposure;
}
