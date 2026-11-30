// GPU reference path tracer v1 (reference-validation.md level 3, D-024): unidirectional path
// tracing with inline ray queries, next-event estimation and BSDF sampling combined by MIS,
// Russian roulette, progressive accumulation with a per-pixel variance estimate (Welford).
// The algorithm, random streams and light selection mirror fe_ref (tools/ref/src/render.rs,
// scene.rs) so the two can be checked against each other.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>
#include <Engine/Shaders/ReferenceBsdf.hlsl>

ConstantBuffer<RefPass> pass : register(b0);
ConstantBuffer<RefFrame> frame : register(b1);

static const uint STRATEGY_MIS = 0;
static const uint STRATEGY_LIGHT = 1;
static const uint STRATEGY_BSDF = 2;

struct Hit
{
    float t;
    float3 position;
    float3 normal; // geometric, counter-clockwise front face
    uint triangle_index;
    float area;
};

// Wächter and Binder, Ray Tracing Gems ch. 6: moves `p` off the surface along `n`.
float3 offset_ray(float3 p, float3 n)
{
    const float origin = 1.0 / 32.0;
    const float float_scale = 1.0 / 65536.0;
    const float int_scale = 256.0;
    int3 of_i = int3(int_scale * n);
    float3 p_i = float3(
        asfloat(asint(p.x) + (p.x < 0 ? -of_i.x : of_i.x)),
        asfloat(asint(p.y) + (p.y < 0 ? -of_i.y : of_i.y)),
        asfloat(asint(p.z) + (p.z < 0 ? -of_i.z : of_i.z)));
    return float3(
        abs(p.x) < origin ? p.x + float_scale * n.x : p_i.x,
        abs(p.y) < origin ? p.y + float_scale * n.y : p_i.y,
        abs(p.z) < origin ? p.z + float_scale * n.z : p_i.z);
}

void triangle_vertices(uint index, out float3 p0, out float3 p1, out float3 p2)
{
    StructuredBuffer<float3> positions = ResourceDescriptorHeap[pass.positions];
    StructuredBuffer<uint3> indices = ResourceDescriptorHeap[pass.indices];
    uint3 tri = indices[index];
    p0 = positions[tri.x];
    p1 = positions[tri.y];
    p2 = positions[tri.z];
}

RefMaterial material_of(uint triangle_index)
{
    StructuredBuffer<uint> triangle_materials = ResourceDescriptorHeap[pass.triangle_materials];
    StructuredBuffer<RefMaterial> materials = ResourceDescriptorHeap[pass.materials];
    return materials[triangle_materials[triangle_index]];
}

bool trace(float3 origin, float3 direction, out Hit hit)
{
    RaytracingAccelerationStructure scene = ResourceDescriptorHeap[pass.tlas];
    RayDesc ray;
    ray.Origin = origin;
    ray.Direction = direction;
    ray.TMin = 0.0;
    ray.TMax = 1e30;
    RayQuery<RAY_FLAG_FORCE_OPAQUE> query;
    query.TraceRayInline(scene, RAY_FLAG_NONE, 0xFF, ray);
    query.Proceed();
    hit = (Hit)0;
    if (query.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
        return false;
    hit.t = query.CommittedRayT();
    hit.triangle_index = query.CommittedPrimitiveIndex();
    hit.position = origin + direction * hit.t;
    float3 p0, p1, p2;
    triangle_vertices(hit.triangle_index, p0, p1, p2);
    float3 c = cross(p1 - p0, p2 - p0);
    float len = length(c);
    hit.normal = c / len;
    hit.area = 0.5 * len;
    return true;
}

bool occluded(float3 origin, float3 direction, float t_max)
{
    RaytracingAccelerationStructure scene = ResourceDescriptorHeap[pass.tlas];
    RayDesc ray;
    ray.Origin = origin;
    ray.Direction = direction;
    ray.TMin = 0.0;
    ray.TMax = t_max;
    RayQuery<RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> query;
    query.TraceRayInline(scene, RAY_FLAG_NONE, 0xFF, ray);
    query.Proceed();
    return query.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
}

bool has_sky() { return (frame.flags & (1u << 6)) != 0; }

bool includes(uint bounces)
{
    uint bit = bounces == 0 ? 2u : (bounces == 1 ? 3u : 4u);
    return (frame.flags & (1u << bit)) != 0;
}

uint light_count()
{
    return frame.point_count + frame.directional_count + (has_sky() ? 1u : 0u)
        + (frame.emissive_count > 0 ? 1u : 0u);
}

float3 emitted(RefMaterial m, float3 normal, float3 to_viewer)
{
    if (m.two_sided != 0 || dot(normal, to_viewer) > 0.0)
        return m.emission;
    return 0.0;
}

float emissive_weight(RefMaterial m, float area)
{
    float sides = m.two_sided != 0 ? 2.0 : 1.0;
    return area * max(luminance(m.emission), 1e-12) * sides;
}

float area_to_solid_angle(float pdf_area, float3 p, float3 q, float3 n)
{
    float3 to = q - p;
    float d2 = dot(to, to);
    float c = abs(dot(n, to)) / sqrt(d2);
    return c <= 1e-12 ? 0.0 : pdf_area * d2 / c;
}

struct LightSample
{
    float3 wi;
    float3 radiance;
    float pdf;
    float distance;
    bool delta;
};

// fe_ref's Scene::sample_light: always four random numbers; lights chosen uniformly, emissive
// triangles as one light chosen among by power.
bool sample_light(float3 p, float3 n, inout Rng rng, out LightSample s)
{
    s = (LightSample)0;
    float u_light = rng.next();
    float2 u = rng.next2();
    float u_pick = rng.next();
    uint count = light_count();
    if (count == 0)
        return false;
    float choice_pdf = 1.0 / float(count);
    uint index = min(uint(u_light * float(count)), count - 1);
    StructuredBuffer<RefLight> lights = ResourceDescriptorHeap[pass.lights];
    if (index < frame.point_count)
    {
        RefLight light = lights[index];
        float3 to = light.vector - p;
        float d2 = dot(to, to);
        s.distance = sqrt(d2);
        s.wi = to / s.distance;
        s.radiance = light.value / d2;
        s.pdf = choice_pdf;
        s.delta = true;
        return true;
    }
    index -= frame.point_count;
    if (index < frame.directional_count)
    {
        RefLight light = lights[frame.point_count + index];
        s.wi = light.vector;
        s.radiance = light.value;
        s.pdf = choice_pdf;
        s.distance = 1e30;
        s.delta = true;
        return true;
    }
    index -= frame.directional_count;
    if (has_sky() && index == 0)
    {
        float3 local = cosine_hemisphere(u);
        s.wi = make_frame(n).to_world(local);
        s.radiance = frame.sky;
        s.pdf = choice_pdf * cosine_hemisphere_pdf(local.z);
        s.distance = 1e30;
        s.delta = false;
        return true;
    }
    // Emissive triangles: the first CDF entry above the target.
    StructuredBuffer<RefEmissive> emissive = ResourceDescriptorHeap[pass.emissive];
    float target = u_pick * frame.emissive_total;
    uint lo = 0;
    uint hi = frame.emissive_count;
    while (lo < hi)
    {
        uint mid = (lo + hi) / 2;
        if (emissive[mid].cdf <= target)
            lo = mid + 1;
        else
            hi = mid;
    }
    RefEmissive e = emissive[min(lo, frame.emissive_count - 1)];
    float3 p0, p1, p2;
    triangle_vertices(e.triangle_index, p0, p1, p2);
    float2 b = uniform_triangle(u);
    float3 q = p0 * (1.0 - b.x - b.y) + p1 * b.x + p2 * b.y;
    float3 c = cross(p1 - p0, p2 - p0);
    float area = 0.5 * length(c);
    float3 normal = normalize(c);
    float3 to = q - p;
    s.distance = length(to);
    if (s.distance <= 0.0)
        return false;
    s.wi = to / s.distance;
    s.radiance = emitted(material_of(e.triangle_index), normal, -s.wi);
    float shape_pdf = area_to_solid_angle(1.0 / area, p, q, normal);
    if (all(s.radiance == 0.0) || shape_pdf <= 0.0)
        return false;
    s.pdf = choice_pdf * (e.weight / frame.emissive_total) * shape_pdf;
    s.delta = false;
    return true;
}

// Density with which sample_light picks the emitter point of `hit` seen from `p`.
float emitter_pdf(float3 p, Hit hit, RefMaterial m)
{
    if (all(m.emission == 0.0))
        return 0.0;
    float pick = emissive_weight(m, hit.area) / frame.emissive_total;
    float shape_pdf = area_to_solid_angle(1.0 / hit.area, p, hit.position, hit.normal);
    return shape_pdf / float(light_count()) * pick;
}

float sky_pdf(float3 n, float3 wi)
{
    return has_sky() ? cosine_hemisphere_pdf(dot(n, wi)) / float(light_count()) : 0.0;
}

float3 radiance(float3 origin, float3 direction, inout Rng rng)
{
    uint strategy = frame.flags & 3u;
    bool mis = strategy == STRATEGY_MIS;
    bool use_lights = strategy != STRATEGY_BSDF;
    bool use_bsdf_hits = strategy != STRATEGY_LIGHT;
    float3 l = 0.0;
    float3 throughput = 1.0;
    bool has_previous = false;
    float3 previous_point = 0.0;
    float3 previous_normal = 0.0;
    float previous_pdf = 0.0;
    uint depth = 0;
    for (;;)
    {
        Hit hit;
        if (!trace(origin, direction, hit))
        {
            if (has_sky() && includes(depth))
            {
                float weight = 1.0;
                if (has_previous)
                    weight = !use_bsdf_hits ? 0.0
                        : (!mis ? 1.0 : power_heuristic(previous_pdf, sky_pdf(previous_normal, direction)));
                l += throughput * frame.sky * weight;
            }
            break;
        }
        RefMaterial m = material_of(hit.triangle_index);
        float3 le = emitted(m, hit.normal, -direction);
        if (any(le != 0.0) && includes(depth))
        {
            float weight = 1.0;
            if (has_previous)
                weight = !use_bsdf_hits ? 0.0
                    : (!mis ? 1.0 : power_heuristic(previous_pdf, emitter_pdf(previous_point, hit, m)));
            l += throughput * le * weight;
        }
        if (depth >= frame.max_depth || m.kind == MATERIAL_BLACK)
            break;
        float3 n = dot(hit.normal, direction) < 0.0 ? hit.normal : -hit.normal;
        Frame f = make_frame(n);
        float3 wo = f.to_local(-direction);
        Bsdf bsdf = make_bsdf(m.kind, m.base_color, m.metallic, m.roughness);

        if (use_lights && includes(depth + 1))
        {
            LightSample light;
            if (sample_light(hit.position, n, rng, light))
            {
                float3 wi = f.to_local(light.wi);
                float3 fv = bsdf.eval(wo, wi);
                if (any(fv != 0.0))
                {
                    float3 shadow_origin = offset_ray(hit.position, dot(hit.normal, light.wi) >= 0.0 ? hit.normal : -hit.normal);
                    float t_max = light.distance < 1e29 ? length(hit.position + light.wi * light.distance - shadow_origin) * (1.0 - 1e-4) : 1e30;
                    if (!occluded(shadow_origin, light.wi, t_max))
                    {
                        float weight = (light.delta || !mis) ? 1.0 : power_heuristic(light.pdf, bsdf.pdf(wo, wi));
                        l += throughput * fv * light.radiance * (wi.z * weight / light.pdf);
                    }
                }
            }
        }
        else if (use_lights)
        {
            rng.next();
            rng.next2();
            rng.next();
        }

        float3 u = float3(rng.next(), rng.next(), rng.next());
        float3 wi, fv;
        float pdf;
        if (!bsdf.sample(wo, u, wi, fv, pdf))
            break;
        throughput *= fv * (wi.z / pdf);
        direction = f.to_world(wi);
        has_previous = true;
        previous_point = hit.position;
        previous_normal = n;
        previous_pdf = pdf;
        origin = offset_ray(hit.position, dot(hit.normal, direction) >= 0.0 ? hit.normal : -hit.normal);
        depth += 1;
        if (depth >= frame.roulette_depth)
        {
            float survive = clamp(max(throughput.x, max(throughput.y, throughput.z)), 0.05, 1.0);
            if (rng.next() >= survive)
                break;
            throughput /= survive;
        }
    }
    return l;
}

[numthreads(8, 8, 1)]
void trace_pixels(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= pass.width || id.y >= pass.height)
        return;
    uint pixel = id.y * pass.width + id.x;
    RWStructuredBuffer<float4> mean_buffer = ResourceDescriptorHeap[pass.mean];
    RWStructuredBuffer<float4> m2_buffer = ResourceDescriptorHeap[pass.m2];
    float4 mean = mean_buffer[pixel];
    float4 m2 = m2_buffer[pixel];
    uint64_t seed = (uint64_t(frame.seed_hi) << 32) | uint64_t(frame.seed_lo);
    bool center = (frame.flags & (1u << 5)) != 0;
    for (uint k = 0; k < pass.sample_count; ++k)
    {
        Rng rng = rng_for_sample(seed, uint64_t(pixel), uint64_t(pass.first_sample + k));
        float2 d = center ? float2(0.5, 0.5) : rng.next2();
        float ndc_x = 2.0 * (float(id.x) + d.x) / float(pass.width) - 1.0;
        float ndc_y = 1.0 - 2.0 * (float(id.y) + d.y) / float(pass.height);
        float3 direction = normalize(frame.forward + frame.right * ndc_x + frame.up * ndc_y);
        float3 l = radiance(frame.origin, direction, rng);
        if (any(isnan(l)) || any(isinf(l)))
        {
            m2.w += 1.0;
            continue;
        }
        mean.w += 1.0;
        float3 delta = l - mean.xyz;
        mean.xyz += delta / mean.w;
        m2.xyz += delta * (l - mean.xyz);
    }
    mean_buffer[pixel] = mean;
    m2_buffer[pixel] = m2;
}
