// The GPU scene (fe_render::scene_gpu): delta upload, frustum culling into per-draw indexed
// indirect draws, and the instanced draw with simple material shading. Everything is
// bindless; each pass's root constants are its own struct (below), `frame` the per-frame
// constants (root CBV b1).
//
// Draws: every submesh of every mesh is a draw (`GpuDraw`). Culling appends each visible instance to every draw of its mesh, at
// the draw's `visible_offset`, and counts it in that draw's `DrawArgs.instance_count`.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<SceneFrame> frame : register(b1);

// Root constants (b0): one struct per pass, so a pass carries exactly what it reads
// (fe_render::types). DXC refuses an entry that reads two of them. The probe updates, the
// reflection filters and the background read only `frame`.
ConstantBuffer<ScatterParams> scatter_params : register(b0);
ConstantBuffer<ClearParams> clear_params : register(b0);
ConstantBuffer<CullParams> cull_params : register(b0); // cull_reset, cull
ConstantBuffer<DrawParams> draw_params : register(b0); // vs, ps, ps_motion
ConstantBuffer<ResolveParams> resolve_params : register(b0);
ConstantBuffer<TaaParams> taa_params : register(b0);
ConstantBuffer<StabilityParams> stability_params : register(b0);
ConstantBuffer<ExposureParams> exposure_params : register(b0); // exposure_clear, exposure_histogram
ConstantBuffer<LightCullParams> light_cull_params : register(b0); // light_cull_reset, light_cull
ConstantBuffer<AtmosphereParams> atmosphere_params : register(b0); // AtmosphereLuts.hlsli
ConstantBuffer<RtParams> rt_params : register(b0); // RtHit.hlsli: rt_*, gi_trace, rt_reflect
ConstantBuffer<CompositeParams> composite_params : register(b0); // reflect_composite

#include <Engine/Shaders/SceneShading.hlsli>
#include <Engine/Shaders/AtmosphereLuts.hlsli>
#include <Engine/Shaders/RtHit.hlsli>

static const uint INSTANCE_ALIVE = 1;

// Scatter upload: instances[update.index] = update.
[numthreads(64, 1, 1)]
void scatter(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= scatter_params.update_count)
    {
        return;
    }
    StructuredBuffer<InstanceUpdate> updates = ResourceDescriptorHeap[scatter_params.updates];
    RWStructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[scatter_params.instances];
    InstanceUpdate u = updates[scatter_params.update_first + id.x];
    GpuInstance i;
    i.transform = u.transform;
    i.color = u.color;
    i.bounds = u.bounds;
    i.mesh = u.mesh;
    i.flags = u.flags;
    i.materials = u.materials;
    i.material_count = u.material_count;
    if (scatter_params.motion != 0)
    {
        // Motion vectors: the transform it had, for this frame's velocities.
        GpuInstance old = instances[u.index];
        if ((old.flags & INSTANCE_ALIVE) != 0 && (i.flags & INSTANCE_ALIVE) != 0
            && any(old.transform != i.transform))
        {
            RWStructuredBuffer<GpuMotion> motion = ResourceDescriptorHeap[scatter_params.motion];
            GpuMotion m;
            m.transform = old.transform;
            m.frame = scatter_params.motion_frame;
            m.reserved = uint3(0, 0, 0);
            motion[u.index] = m;
        }
    }
    if (scatter_params.moved != 0)
    {
        // Shadow caching: the old and new bounds of what changed (radius < 0: nothing there).
        GpuInstance before = instances[u.index];
        bool was = (before.flags & INSTANCE_ALIVE) != 0;
        bool is = (i.flags & INSTANCE_ALIVE) != 0;
        // The transform, not the bounds: a mesh spinning in place keeps its bounding sphere.
        bool same = was && is && all(before.transform == i.transform) && before.mesh == i.mesh;
        RWStructuredBuffer<float4> moved = ResourceDescriptorHeap[scatter_params.moved];
        moved[id.x * 2] = was && !same ? before.bounds : float4(0, 0, 0, -1);
        moved[id.x * 2 + 1] = is && !same ? i.bounds : float4(0, 0, 0, -1);
    }
    instances[u.index] = i;
}

// Zeroes every slot of a new instance buffer (GPU memory starts undefined).
[numthreads(64, 1, 1)]
void clear(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= clear_params.capacity)
    {
        return;
    }
    RWStructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[clear_params.instances];
    GpuInstance zero = (GpuInstance)0;
    instances[id.x] = zero;
}

GpuDraw load_draw(uint draws_index, uint draw)
{
    StructuredBuffer<GpuDraw> draws = ResourceDescriptorHeap[draws_index];
    return draws[draw];
}

// One thread per draw: an empty indexed draw. The base vertex is added in the vertex shader
// (SV_VertexID does not include it).
[numthreads(64, 1, 1)]
void cull_reset(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= cull_params.draw_count)
    {
        return;
    }
    GpuDraw d = load_draw(cull_params.draws, id.x);
    RWStructuredBuffer<DrawArgs> args = ResourceDescriptorHeap[cull_params.args];
    DrawArgs a;
    a.draw = id.x;
    a.index_count = d.index_count;
    a.instance_count = 0;
    a.start_index = d.first_index;
    a.base_vertex = 0;
    a.start_instance = 0;
    args[id.x] = a;
}

bool sphere_visible(float4 s)
{
    // Mirrors fe_math::Frustum::intersects_sphere.
    float4 planes[6] = { frame.plane0, frame.plane1, frame.plane2, frame.plane3, frame.plane4, frame.plane5 };
    [unroll]
    for (uint p = 0; p < 6; p++)
    {
        if (dot(planes[p].xyz, s.xyz) + planes[p].w < -s.w)
        {
            return false;
        }
    }
    return true;
}

// One thread per instance slot: frustum test, then append to every draw of its mesh.
[numthreads(64, 1, 1)]
void cull(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= cull_params.slots)
    {
        return;
    }
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[cull_params.instances];
    GpuInstance i = instances[id.x];
    if ((i.flags & INSTANCE_ALIVE) == 0 || i.mesh >= cull_params.mesh_count || !sphere_visible(i.bounds))
    {
        return;
    }
    StructuredBuffer<GpuMesh> meshes = ResourceDescriptorHeap[cull_params.meshes];
    RWStructuredBuffer<DrawArgs> args = ResourceDescriptorHeap[cull_params.args];
    RWStructuredBuffer<uint> visible = ResourceDescriptorHeap[cull_params.visible];
    GpuMesh m = meshes[i.mesh];
    for (uint k = 0; k < m.draw_count; k++)
    {
        uint draw = m.first_draw + k;
        uint slot;
        InterlockedAdd(args[draw].instance_count, 1, slot);
        visible[load_draw(cull_params.draws, draw).visible_offset + slot] = id.x;
    }
}

struct VsOut
{
    float4 position : SV_Position;
    float3 world : POSITION;
    float3 normal : NORMAL;
    // Tangent and bitangent sign (MikkTSpace).
    float4 tangent : TANGENT;
    float2 uv : TEXCOORD0;
    nointerpolation float3 color : COLOR0;
    nointerpolation uint material : MATERIAL;
    // Where the point was last frame (motion vectors, with TAA; M6.12).
    float3 before : POSITION1;
};

VsOut vs(uint vertex : SV_VertexID, uint instance : SV_InstanceID)
{
    StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[draw_params.vertices];
    StructuredBuffer<uint> visible = ResourceDescriptorHeap[draw_params.visible];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[draw_params.instances];
    GpuDraw d = load_draw(draw_params.draws, draw_params.draw);
    uint slot = visible[d.visible_offset + instance];
    GpuInstance inst = instances[slot];
    SceneVertex v = vertices[d.base_vertex + vertex];
    float3 world = mul(inst.transform, float4(v.position, 1.0));
    VsOut o;
    o.position = mul(frame.view_projection, float4(world, 1.0));
    o.world = world;
    o.before = world;
    if (frame.motion.x != 0)
    {
        // With TAA: the instance's previous transform if it moved this frame (as vis_shade).
        StructuredBuffer<GpuMotion> motion = ResourceDescriptorHeap[frame.motion.x];
        GpuMotion moved = motion[slot];
        if (moved.frame == frame.motion.z)
        {
            o.before = mul(moved.transform, float4(v.position, 1.0));
        }
    }
    // Uniform scale (fields, imported scenes) or near enough: the linear part keeps normals'
    // and tangents' directions.
    o.normal = mul((float3x3)inst.transform, v.normal);
    o.tangent = float4(mul((float3x3)inst.transform, v.tangent.xyz), v.tangent.w);
    o.uv = v.uv;
    o.color = inst.color.rgb;
    ByteAddressBuffer materials = ResourceDescriptorHeap[draw_params.materials];
    o.material = instance_material(materials, inst, d.material);
    return o;
}

float3 linear_to_srgb(float3 c)
{
    c = saturate(c);
    return select(c <= 0.0031308, c * 12.92, 1.055 * pow(c, 1.0 / 2.4) - 0.055);
}

// The forward path's material shading (SceneShading.hlsli, implicit derivatives).
float4 forward_shade(VsOut input)
{
    ByteAddressBuffer materials = ResourceDescriptorHeap[draw_params.materials];
    GpuMaterial m = load_material(materials, input.material);
    SurfaceUv uv = { input.uv, ddx(input.uv), ddy(input.uv) };
    // The geometric normal's derivatives (specular antialiasing), before any discard.
    float variance = normal_variance(ddx(input.normal), ddy(input.normal));
    // Virtual texture feedback for this pixel, if it is on this frame's pattern.
    vt_feedback_begin(uint2(input.position.xy), frame.vt.z, draw_params.vt_stamps, draw_params.vt_requests);
    float4 base = material_base<false>(m, input.color, uv);
    if (m.alpha_cutoff > 0.0 && base.a < m.alpha_cutoff)
    {
        discard;
    }
    if (material_program(materials, input.material) == MATERIAL_PROGRAM_UNLIT)
    {
        return float4(shade_unlit<false>(m, base, input.world, uv), 1.0);
    }
    // Linear HDR scene color; the resolve pass encodes it for the frame.
    // No sun shadows in the forward path (the virtual shadow map is the visibility path's).
    SunShadow none = { NO_TEXTURE, NO_TEXTURE, NO_TEXTURE };
    return float4(shade<false, false, true>(m, base, input.world, input.normal, input.tangent, uv, variance, input.position.xy, none), 1.0);
}

float4 ps(VsOut input) : SV_Target
{
    return forward_shade(input);
}

// With TAA (M6.12): the scene color and the velocity, as the visibility path's vis_shade writes.
struct MotionOut
{
    float4 color : SV_Target0;
    float4 velocity : SV_Target1;
};

MotionOut ps_motion(VsOut input)
{
    MotionOut o;
    o.color = forward_shade(input);
    o.velocity = float4(screen_velocity(float4(input.world, 1.0), float4(input.before, 1.0)), 0.0, 0.0);
    return o;
}

// Full-screen background (depth untouched).
float4 background_vs(uint vertex : SV_VertexID) : SV_Position
{
    float2 uv = float2((vertex << 1) & 2, vertex & 2);
    return float4(uv * 2.0 - 1.0, 0.0, 1.0);
}

float4 background_ps(float4 position : SV_Position) : SV_Target
{
    return float4(sky_background(position.xy), 1.0);
}

// With TAA (M6.12): the background moves with the camera's rotation only (a direction).
MotionOut background_motion_ps(float4 position : SV_Position)
{
    MotionOut o;
    o.color = float4(sky_background(position.xy), 1.0);
    float4 dir = float4(pixel_ray(position.xy), 0.0);
    o.velocity = float4(screen_velocity(dir, dir), 0.0, 0.0);
    return o;
}

// Tonemappers (M6.8; fe_render::exposure::tonemap is the CPU reference): `resolve_params.tonemap` 0
// clamps, 1 AgX, 2 ACES. In: pre-exposed linear Rec. 709; out: linear display values in [0, 1].
float3 tonemap_agx(float3 c)
{
    // Rows of AgX's inset and outset matrices.
    static const float3x3 inset = float3x3(
        0.842479062253094, 0.0784336, 0.0792237451477643,
        0.0423282422610123, 0.878468636469772, 0.0791661274605434,
        0.0423756549057051, 0.0784336, 0.879142973793104);
    static const float3x3 outset = float3x3(
        1.19687900512017, -0.0980208811401368, -0.0990297440797205,
        -0.0528968517574562, 1.15190312990417, -0.0989611768448433,
        -0.0529716355144438, -0.0980434501171241, 1.15107367264116);
    static const float min_ev = -12.47393;
    static const float max_ev = 4.026069;
    float3 v = mul(inset, max(c, 0.0));
    v = (clamp(log2(max(v, 1e-10)), min_ev, max_ev) - min_ev) / (max_ev - min_ev);
    float3 v2 = v * v;
    float3 v4 = v2 * v2;
    v = 15.5 * v4 * v2 - 40.14 * v4 * v + 31.96 * v4 - 6.868 * v2 * v + 0.4298 * v2 + 0.1191 * v - 0.00232;
    return saturate(pow(max(mul(outset, v), 0.0), 2.2));
}

float3 tonemap_aces(float3 c)
{
    static const float3x3 input = float3x3(
        0.59719, 0.35458, 0.04823,
        0.07600, 0.90834, 0.01566,
        0.02840, 0.13383, 0.83777);
    static const float3x3 output = float3x3(
        1.60475, -0.53108, -0.07367,
        -0.10208, 1.10813, -0.00605,
        -0.00327, -0.07276, 1.07602);
    float3 v = mul(input, max(c, 0.0));
    v = (v * (v + 0.0245786) - 0.000090537) / (v * (0.983729 * v + 0.4329510) + 0.238081);
    return saturate(mul(output, v));
}

// Scene color (pre-exposed linear) → frame texture: tone curve, then sRGB encoding (like the
// overlay drawn over it). Golden tests compare the linear input too (D-024).
// HDR display mapping (M6.8; fe_render::exposure::display_nits): 1.0 at paper white, luminance
// above it rolled off towards the display's peak.
float3 display_nits(float3 c)
{
    float paper = frame.display.y;
    float peak = max(frame.display.z, paper + 1.0);
    float3 nits = max(c, 0.0) * paper;
    float l = dot(nits, float3(0.2126, 0.7152, 0.0722));
    if (l <= paper)
    {
        return nits;
    }
    float range = peak - paper;
    float mapped = paper + range * (1.0 - exp(-(l - paper) / range));
    return nits * (mapped / l);
}

float4 resolve_ps(float4 position : SV_Position) : SV_Target
{
    Texture2D<float4> scene_color = ResourceDescriptorHeap[resolve_params.scene_color];
    float3 c = scene_color.Load(int3(position.xy, 0)).rgb;
    if (frame.display.x > 0.0)
    {
        // HDR: scRGB (1.0 = 80 nits) into the half-float frame. A tone curve keeps its shape but
        // reaches the display's peak, its input scaled so middle grey keeps its nits (M6.12;
        // fe_render::exposure::hdr_tonemap); without one, the display mapping.
        float peak = max(frame.display.z, frame.display.y);
        float3 nits;
        if (resolve_params.tonemap == 1)
        {
            nits = tonemap_agx(c / frame.display.w) * peak;
        }
        else if (resolve_params.tonemap == 2)
        {
            nits = tonemap_aces(c / frame.display.w) * peak;
        }
        else
        {
            nits = display_nits(c);
        }
        return float4(nits / 80.0, 1.0);
    }
    if (resolve_params.tonemap == 1)
    {
        c = tonemap_agx(c);
    }
    else if (resolve_params.tonemap == 2)
    {
        c = tonemap_aces(c);
    }
    return float4(linear_to_srgb(c), 1.0);
}

// ---------------------------------------------------------------------------------------------
// Temporal antialiasing (M6.8): this frame's jittered samples, filtered at each output pixel,
// blended with the reprojected history clipped to the samples' neighbourhood. In output pixels,
// so a render size below the output is a temporal upscaler.

float3 taa_ycocg(float3 c)
{
    return float3(
        dot(c, float3(0.25, 0.5, 0.25)),
        dot(c, float3(0.5, 0.0, -0.5)),
        dot(c, float3(-0.25, 0.5, -0.25)));
}

float3 taa_rgb(float3 y)
{
    return float3(y.x + y.y - y.z, y.x + y.z, y.x - y.y - y.z);
}

float taa_luma(float3 c)
{
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

// Bilinear in a texture of `size` at `pixel` (continuous pixel coordinates), clamped.
float3 taa_bilinear(Texture2D<float4> t, float2 pixel, int2 size)
{
    float2 p = pixel - 0.5;
    int2 lo = int2(floor(p));
    float2 f = p - float2(lo);
    int2 a = clamp(lo, 0, size - 1);
    int2 b = clamp(lo + 1, 0, size - 1);
    float3 top = lerp(t.Load(int3(a.x, a.y, 0)).rgb, t.Load(int3(b.x, a.y, 0)).rgb, f.x);
    float3 bottom = lerp(t.Load(int3(a.x, b.y, 0)).rgb, t.Load(int3(b.x, b.y, 0)).rgb, f.x);
    return lerp(top, bottom, f.y);
}

static const float TAA_BLEND = 0.1;
static const float TAA_CLIP = 1.25;

[numthreads(8, 8, 1)]
void taa_resolve(uint3 id : SV_DispatchThreadID)
{
    int2 out_size = int2(frame.taa.xy);
    if (any(int2(id.xy) >= out_size))
    {
        return;
    }
    Texture2D<float4> current = ResourceDescriptorHeap[taa_params.scene_color];
    Texture2D<float4> velocity = ResourceDescriptorHeap[taa_params.velocity];
    RWTexture2D<float4> output = ResourceDescriptorHeap[taa_params.output];
    int2 render = int2(frame.viewport.xy);
    float2 uv = (float2(id.xy) + 0.5) / float2(out_size);
    // Where the output pixel's centre falls among the render pixels; sample k shows the point
    // at k + 0.5 - jitter.
    float2 r = uv * frame.viewport.xy;
    float2 jitter = frame.jitter.xy;
    int2 nearest = int2(floor(r + jitter));
    // Distances are measured in output pixels: when upscaling, samples are sparser and fewer
    // land near each output pixel.
    float2 to_output = float2(out_size) / frame.viewport.xy;
    float3 sum = 0.0;
    float weight = 0.0;
    float nearest_weight = 0.0;
    float3 m1 = 0.0;
    float3 m2 = 0.0;
    for (int dy = -1; dy <= 1; dy++)
    {
        for (int dx = -1; dx <= 1; dx++)
        {
            int2 k = clamp(nearest + int2(dx, dy), 0, render - 1);
            float3 c = max(current.Load(int3(k, 0)).rgb, 0.0);
            float2 d = (float2(k) + 0.5 - jitter - r) * to_output;
            // Blackman-Harris, approximated by a Gaussian.
            float w = exp(-2.29 * dot(d, d));
            sum += c * w;
            weight += w;
            nearest_weight = max(nearest_weight, w);
            float3 y = taa_ycocg(c);
            m1 += y;
            m2 += y * y;
        }
    }
    float3 filtered = sum / max(weight, 1e-6);
    float3 result = filtered;
    float2 v = velocity.Load(int3(clamp(int2(r), 0, render - 1), 0)).xy;
    float2 previous = uv - v;
    if (frame.taa.z > 0.0 && all(previous >= 0.0) && all(previous <= 1.0))
    {
        Texture2D<float4> history_texture = ResourceDescriptorHeap[taa_params.history];
        float3 history = taa_bilinear(history_texture, previous * float2(out_size), out_size) * frame.taa.w;
        // Clip the history to the neighbourhood's colour box (variance clipping, YCoCg).
        float3 mean = m1 / 9.0;
        float3 sigma = sqrt(max(m2 / 9.0 - mean * mean, 0.0));
        float3 extent = TAA_CLIP * sigma + 1e-5;
        float3 h = taa_ycocg(history) - mean;
        float scale = max(max(abs(h.x) / extent.x, abs(h.y) / extent.y), abs(h.z) / extent.z);
        history = taa_rgb(mean + (scale > 1.0 ? h / scale : h));
        // Weighted by inverse luminance (fireflies do not dominate the average).
        // Upscaling: this frame counts as much as its nearest sample is close.
        float blend = TAA_BLEND * (to_output.x > 1.001 ? nearest_weight : 1.0);
        float wc = blend / (1.0 + taa_luma(filtered));
        float wh = (1.0 - blend) / (1.0 + taa_luma(max(history, 0.0)));
        result = (filtered * wc + max(history, 0.0) * wh) / (wc + wh);
    }
    if (any(isnan(result)) || any(isinf(result)))
    {
        result = filtered;
    }
    output[id.xy] = float4(result, 1.0);
}

// ---------------------------------------------------------------------------------------------
// The temporal instability metric (GI v2 step 0, docs/research/gi-v2-design.md): how much the
// picture changes by itself from one frame to the next. Each output pixel compares this frame's
// resolved colour with last frame's (TAA's history) reprojected through the velocity, as TAA
// reads it, on a display-like scale (the pre-exposed luminance l as l / (1 + l)), so motion
// cancels and what is left is noise, shimmer and popping. Pixels whose previous position is off
// the screen are skipped. A group per 16 x 16 pixels writes its sums (change, pixels measured)
// to `stability_params.sums` (`RWStructuredBuffer<float4>`, one element per group, row-major).

groupshared float2 stability_sums[256];

[numthreads(16, 16, 1)]
void stability_measure(uint3 id : SV_DispatchThreadID, uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    int2 out_size = int2(frame.taa.xy);
    float2 sums = 0.0;
    if (all(int2(id.xy) < out_size) && frame.taa.z > 0.0)
    {
        Texture2D<float4> current = ResourceDescriptorHeap[stability_params.current];
        Texture2D<float4> velocity = ResourceDescriptorHeap[stability_params.velocity];
        Texture2D<float4> history = ResourceDescriptorHeap[stability_params.history];
        int2 render = int2(frame.viewport.xy);
        float2 uv = (float2(id.xy) + 0.5) / float2(out_size);
        float2 r = uv * frame.viewport.xy;
        float2 v = velocity.Load(int3(clamp(int2(r), 0, render - 1), 0)).xy;
        float2 previous = uv - v;
        if (all(previous >= 0.0) && all(previous <= 1.0))
        {
            float now = taa_luma(max(current.Load(int3(id.xy, 0)).rgb, 0.0));
            float before = taa_luma(max(taa_bilinear(history, previous * float2(out_size), out_size) * frame.taa.w, 0.0));
            sums = float2(abs(now / (1.0 + now) - before / (1.0 + before)), 1.0);
        }
    }
    stability_sums[index] = sums;
    GroupMemoryBarrierWithGroupSync();
    for (uint stride = 128; stride > 0; stride >>= 1)
    {
        if (index < stride)
        {
            stability_sums[index] += stability_sums[index + stride];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (index == 0)
    {
        RWStructuredBuffer<float4> sums_out = ResourceDescriptorHeap[stability_params.sums];
        uint groups_x = (uint(out_size.x) + 15) / 16;
        sums_out[group.y * groups_x + group.x] = float4(stability_sums[0], 0.0, 0.0);
    }
}

// ---------------------------------------------------------------------------------------------
// Auto exposure (M6.8; fe_render::exposure): a histogram of the scene color's luminance (divided
// by the exposure it was written with) in log2 nits, with each bin's sum of in-bin positions.

static const uint EXPOSURE_BINS = 128;
static const float EXPOSURE_MIN_LOG2 = -12.0;
static const float EXPOSURE_MAX_LOG2 = 20.0;
static const float EXPOSURE_FRACTION = 1024.0;

groupshared uint gs_exposure_count[EXPOSURE_BINS];
groupshared uint gs_exposure_sum[EXPOSURE_BINS];

// Zeroes the histogram (`uint[2 · bins]`: counts, then sums).
[numthreads(256, 1, 1)]
void exposure_clear(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> histogram = ResourceDescriptorHeap[exposure_params.histogram];
    if (id.x < 2 * EXPOSURE_BINS)
    {
        histogram[id.x] = 0;
    }
}

[numthreads(16, 16, 1)]
void exposure_histogram(uint3 id : SV_DispatchThreadID, uint index : SV_GroupIndex)
{
    if (index < EXPOSURE_BINS)
    {
        gs_exposure_count[index] = 0;
        gs_exposure_sum[index] = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    if (id.x < (uint)frame.viewport.x && id.y < (uint)frame.viewport.y)
    {
        Texture2D<float4> scene_color = ResourceDescriptorHeap[exposure_params.scene_color];
        float3 c = scene_color.Load(int3(id.xy, 0)).rgb;
        float l = dot(c, float3(0.2126, 0.7152, 0.0722)) / max(frame.sun_direction.w, 1e-30);
        float t = (log2(max(l, 1e-30)) - EXPOSURE_MIN_LOG2) / (EXPOSURE_MAX_LOG2 - EXPOSURE_MIN_LOG2) * float(EXPOSURE_BINS);
        uint bin = (uint)clamp(floor(t), 0.0, float(EXPOSURE_BINS - 1));
        uint position = (uint)(saturate(t - float(bin)) * EXPOSURE_FRACTION);
        InterlockedAdd(gs_exposure_count[bin], 1);
        InterlockedAdd(gs_exposure_sum[bin], position);
    }
    GroupMemoryBarrierWithGroupSync();
    if (index < EXPOSURE_BINS && gs_exposure_count[index] > 0)
    {
        RWStructuredBuffer<uint> histogram = ResourceDescriptorHeap[exposure_params.histogram];
        InterlockedAdd(histogram[index], gs_exposure_count[index]);
        InterlockedAdd(histogram[EXPOSURE_BINS + index], gs_exposure_sum[index]);
    }
}

// ---------------------------------------------------------------------------------------------
// Light culling (M6.3, SceneShading.hlsli): every frame, the local lights of each froxel.

// Lights a tile can hold after its frustum test (the rest are dropped: counted in the counter's
// second word, `light_cull_params.counter`).
static const uint TILE_LIGHTS = 1024;

groupshared float4 g_tile_spheres[TILE_LIGHTS];
groupshared uint g_tile_index[TILE_LIGHTS];
groupshared uint g_tile_count;

// One thread: the index list's allocation counter, before `light_cull`.
[numthreads(1, 1, 1)]
void light_cull_reset(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> counter = ResourceDescriptorHeap[light_cull_params.counter];
    counter[0] = 0;
    counter[1] = 0;
}

// Squared distance from `c` to the box [lo, hi].
float box_distance2(float3 c, float3 lo, float3 hi)
{
    float3 d = max(max(lo - c, c - hi), 0.0);
    return dot(d, d);
}

// One group per screen tile, one thread per depth slice: the lights inside the tile's frustum
// (every thread tests some, into group memory), then each slice keeps those whose sphere
// (range; unlimited lights everywhere) meets its view-space box, and writes them to the index
// list (a count pass, one allocation, a write pass).
[numthreads(32, 1, 1)]
void light_cull(uint3 group : SV_GroupID, uint thread : SV_GroupThreadID)
{
    if (thread == 0)
    {
        g_tile_count = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    float2 size = frame.viewport.xy;
    float2 p0 = float2(group.xy) * CLUSTER_TILE;
    float2 p1 = min(p0 + CLUSTER_TILE, size);
    // The tile's edges in NDC and its side planes through the eye (view space: x right, y up,
    // z forward; normals point inside).
    float l = p0.x / size.x * 2.0 - 1.0;
    float r = p1.x / size.x * 2.0 - 1.0;
    float t = 1.0 - p0.y / size.y * 2.0;
    float b = 1.0 - p1.y / size.y * 2.0;
    float tx = frame.view_right.w;
    float ty = frame.view_up.w;
    float3 n_left = normalize(float3(1.0, 0.0, -l * tx));
    float3 n_right = normalize(float3(-1.0, 0.0, r * tx));
    float3 n_top = normalize(float3(0.0, -1.0, t * ty));
    float3 n_bottom = normalize(float3(0.0, 1.0, -b * ty));
    float near = frame.cluster_depth.x;
    float far = frame.cluster_depth.z;
    StructuredBuffer<GpuLight> lights = ResourceDescriptorHeap[frame.lights.y];
    uint count = frame.lights.x;
    for (uint i = thread; i < count; i += 32)
    {
        GpuLight light = lights[frame.lights.z + i];
        float3 d = light.position - frame.camera.xyz;
        float3 c = float3(dot(d, frame.view_right.xyz), dot(d, frame.view_up.xyz), dot(d, frame.view_forward.xyz));
        float radius = light.range > 0.0 ? light.range : 1e30;
        if (c.z + radius < near || c.z - radius > far
            || dot(n_left, c) < -radius || dot(n_right, c) < -radius
            || dot(n_top, c) < -radius || dot(n_bottom, c) < -radius)
        {
            continue;
        }
        uint at;
        InterlockedAdd(g_tile_count, 1, at);
        if (at < TILE_LIGHTS)
        {
            g_tile_spheres[at] = float4(c, radius);
            g_tile_index[at] = i;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    uint tile_lights = min(g_tile_count, TILE_LIGHTS);
    RWStructuredBuffer<uint> counter = ResourceDescriptorHeap[light_cull_params.counter];
    if (thread == 0 && g_tile_count > TILE_LIGHTS)
    {
        InterlockedAdd(counter[1], g_tile_count - TILE_LIGHTS);
    }

    // This thread's slice: its depth range and view-space box.
    uint slice = thread;
    float z0 = near * exp(float(slice) / frame.cluster_depth.y);
    float z1 = slice + 1 == CLUSTER_SLICES ? far : near * exp(float(slice + 1) / frame.cluster_depth.y);
    float3 lo = float3(min(l * tx * z0, l * tx * z1), min(b * ty * z0, b * ty * z1), z0);
    float3 hi = float3(max(r * tx * z0, r * tx * z1), max(t * ty * z0, t * ty * z1), z1);
    uint found = 0;
    for (uint k = 0; k < tile_lights; k++)
    {
        float4 s = g_tile_spheres[k];
        found += box_distance2(s.xyz, lo, hi) <= s.w * s.w ? 1 : 0;
    }
    uint offset = 0;
    if (found > 0)
    {
        InterlockedAdd(counter[0], found, offset);
    }
    uint capacity = light_cull_params.capacity;
    uint written = 0;
    RWStructuredBuffer<uint> list = ResourceDescriptorHeap[light_cull_params.indices];
    for (uint k2 = 0; k2 < tile_lights && written < found; k2++)
    {
        float4 s = g_tile_spheres[k2];
        if (box_distance2(s.xyz, lo, hi) <= s.w * s.w)
        {
            if (offset + written < capacity)
            {
                list[offset + written] = g_tile_index[k2];
            }
            written++;
        }
    }
    uint kept = offset >= capacity ? 0 : min(found, capacity - offset);
    if (kept < found)
    {
        InterlockedAdd(counter[1], found - kept);
    }
    uint2 tiles = frame.clusters.zw;
    RWStructuredBuffer<uint2> records = ResourceDescriptorHeap[light_cull_params.records];
    records[(slice * tiles.y + group.y) * tiles.x + group.x] = uint2(offset, kept);
}

// The RT debug view (M7.1): a primary ray per pixel through the scene's TLAS. A hit shows its
// instance's colour (hashed from the slot), darker near triangle edges; alpha is the slot + 1
// (0: a miss, which shows the background darkened).
[numthreads(8, 8, 1)]
void rt_debug(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= (uint2)frame.viewport.xy))
        return;
    RWTexture2D<float4> output = ResourceDescriptorHeap[rt_params.output];
    if (frame.rt.x == 0xFFFFFFFFu)
    {
        output[id.xy] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }
    // Alpha tested (M7.2) at the pixel's footprint.
    RtHit h = rt_trace(frame.camera.xyz, pixel_ray(float2(id.xy) + 0.5), 1e30, 0.0,
        2.0 * frame.view_up.w * frame.viewport.w);
    if (!h.hit)
    {
        output[id.xy] = float4(frame.background.rgb * 0.25, 0.0);
        return;
    }
    uint slot = h.slot;
    float2 b = h.barycentrics;
    float edge = min(min(b.x, b.y), 1.0 - b.x - b.y);
    float shade = lerp(0.6, 1.0, smoothstep(0.0, 0.02, edge));
    output[id.xy] = float4(hash_color(slot) * shade, float(slot + 1));
}

// The hit shading view (M7.2, `DebugView::RtShading`): a primary ray per pixel, shaded as ray
// hits are (RtHit.hlsli: materials at the pixel's footprint with virtual textures from their
// tail, shadow rays for the sun and the local lights within the budget, the sky unoccluded),
// then the atmosphere as the raster; alpha the instance slot + 1 (0: the background).
[numthreads(8, 8, 1)]
void rt_shading(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= (uint2)frame.viewport.xy))
        return;
    RWTexture2D<float4> output = ResourceDescriptorHeap[rt_params.output];
    float2 at = float2(id.xy) + 0.5;
    if (!rt_on())
    {
        output[id.xy] = float4(sky_background(at), 0.0);
        return;
    }
    float3 direction = pixel_ray(at);
    float spread = 2.0 * frame.view_up.w * frame.viewport.w;
    RtHit h = rt_trace(frame.camera.xyz, direction, 1e30, 0.0, spread);
    if (!h.hit)
    {
        output[id.xy] = float4(sky_background(at), 0.0);
        return;
    }
    RtRng rng = rt_rng(id.xy, frame.vt.z, 0x52545348u);
    RtShaded o = rt_shade_hit(h, direction, h.t * spread, 0.0, frame.rt.w & 0xFF, true, rt_light_random(rng));
    float3 color = apply_atmosphere(o.lit * frame.sun_direction.w + o.emissive, o.position);
    output[id.xy] = float4(color, float(h.slot + 1));
}

// The reference path tracer on the scene (M7.2, `DebugView::Reference`; RtHit.hlsli): adds
// `frame.rt_reference.w` samples per pixel to the running mean and Welford sums (starting over
// when `.z` is 0), and shows the mean (pre-exposed; alpha the valid samples).
[numthreads(8, 8, 1)]
void rt_reference(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= (uint2)frame.viewport.xy))
        return;
    RWTexture2D<float4> mean = ResourceDescriptorHeap[frame.rt_reference.x];
    RWTexture2D<float4> m2 = ResourceDescriptorHeap[frame.rt_reference.y];
    RWTexture2D<float4> output = ResourceDescriptorHeap[rt_params.output];
    bool restart = frame.rt_reference.z == 0;
    float4 m = restart ? float4(0.0, 0.0, 0.0, 0.0) : mean[id.xy];
    float4 q = restart ? float4(0.0, 0.0, 0.0, 0.0) : m2[id.xy];
    if (rt_on())
    {
        for (uint i = 0; i < frame.rt_reference.w; i++)
        {
            RtRng rng = rt_rng(id.xy, frame.rt_reference.z + i, frame.rt_settings.z);
            float3 v = rt_reference_sample(id.xy, rng);
            if (any(isnan(v)) || any(isinf(v)))
            {
                q.w += 1.0;
                continue;
            }
            m.w += 1.0;
            float3 d = v - m.rgb;
            m.rgb += d / m.w;
            q.rgb += d * (v - m.rgb);
        }
    }
    mean[id.xy] = m;
    m2[id.xy] = q;
    output[id.xy] = float4(m.rgb * frame.sun_direction.w, m.w);
}

// ---------------------------------------------------------------------------------------------
// Probe GI (M7.3, Probes.hlsli; fe_render::gi): trace each probe's rays, then blend their light
// and distances into the probe's irradiance and visibility.

// The probe states for updating (the GI passes that write them).
RWStructuredBuffer<GpuProbe> gi_states_rw()
{
    return ResourceDescriptorHeap[frame.gi_history.y];
}

// Whether probe `index` (its state `state`) is updated this frame.
bool gi_scheduled(GpuProbe state)
{
    return (state.flags & GI_PROBE_SCHEDULED) != 0;
}

// A probe's hysteresis this update: a running mean over its own updates since it entered the grid
// (a slot whose state holds another cell starts over), up to the settings' (fe_render::gi::
// GiState::hysteresis). 0: the stored values are not read.
float gi_probe_hysteresis(GpuProbe state, int3 cell)
{
    float n = all(state.cell == cell) ? float(state.updates) : 0.0;
    return min(frame.gi_params.x, n / (n + 1.0));
}

// The clipmap's schedule (M7.5): a thread per probe of every cascade marks it for this frame's
// update if it just entered the grid (its state holds another cell), its light changed at its
// last update, or its turn came: cascade k's probes every `period` frames, staggered by slot;
// probes inside geometry eight times less often. When every probe starts over (GI_RESTART),
// each is marked with no updates of its own, so this frame's rays alone give its light.
[numthreads(64, 1, 1)]
void gi_schedule(uint3 id : SV_DispatchThreadID)
{
    uint probe = id.x;
    if (probe >= gi_probes_per_cascade() * gi_cascade_count())
        return;
    RWStructuredBuffer<GpuProbe> states = gi_states_rw();
    GpuProbe state = states[probe];
    GpuGiCascade c = gi_cascade(gi_probe_cascade(probe));
    int3 cell = gi_slot_cell(c, gi_probe_slot(probe));
    bool restart = (frame.gi.w & GI_RESTART) != 0;
    bool fresh = restart || any(state.cell != cell) || state.updates == 0;
    if (restart)
    {
        states[probe].updates = 0;
    }
    uint period = c.period * ((state.flags & GI_PROBE_INACTIVE) != 0 ? 8 : 1);
    uint turn = (frame.gi_update.w + probe * 7919u) % period;
    bool scheduled = fresh || state.changed != 0 || turn == 0;
    states[probe].flags = (state.flags & ~GI_PROBE_SCHEDULED) | (scheduled ? GI_PROBE_SCHEDULED : 0);
}

// A thread per (ray, probe). Each ray's radiance (luminance, unexposed, scaled by
// GI_STORE_SCALE) and distance go to the rays texture: a hit's light back along the ray (hit
// shading with the probes' light from earlier frames, M7.4, plus its emission), the sky on a miss
// (GI_MISS_DISTANCE), and for a back face no light and minus a fifth of the distance (the probe
// sees inside geometry: its irradiance skips the ray, its visibility takes the shorter
// distance).
[numthreads(64, 1, 1)]
void gi_trace(uint3 id : SV_DispatchThreadID)
{
    uint ray = id.x;
    uint probe = id.y;
    if (ray >= frame.gi_probes.w || !gi_scheduled(gi_probe_state(probe)))
        return;
    RWTexture2D<float4> rays = ResourceDescriptorHeap[frame.gi_update.x];
    float3 origin = gi_probe_position(probe);
    float3 direction = gi_ray_direction(ray);
    float4 result = float4(rt_sky_radiance(direction) * GI_STORE_SCALE, GI_MISS_DISTANCE);
    if (rt_on())
    {
        // Each ray stands for 4π / n steradians: its cone for texture footprints.
        float spread = sqrt(4.0 * PI / float(frame.gi_probes.w));
        RtHit h = rt_trace(origin, direction, 1e30, 0.0, spread);
        if (h.hit)
        {
            RtTriangle t = rt_triangle(h.slot, h.geometry, h.primitive);
            RtSurface s = rt_surface(t, h.barycentrics, direction, h.t * spread, 0.0);
            float distance = min(h.t, GI_MISS_DISTANCE);
            if (s.front)
            {
                RtRng rng = rt_rng(uint2(ray, probe), frame.gi_update.w, 0x47495052u);
                RtShaded o = rt_shade_surface(s, direction, frame.rt.w & 0xFF, true, rt_light_random(rng));
                result = float4((o.lit + o.emissive) * GI_STORE_SCALE, distance);
            }
            else
            {
                result = float4(0.0, 0.0, 0.0, -0.2 * distance);
            }
        }
    }
    rays[uint2(ray, probe)] = result;
}

groupshared float4 gi_shared_rays[GI_MAX_RAYS];
groupshared float4 gi_shared_directions[GI_MAX_RAYS];
// A probe's updated interior texels, before they go to its tile with the border.
groupshared float4 gi_shared_texels[GI_VISIBILITY_TEXELS * GI_VISIBILITY_TEXELS];

// A probe's rays and their directions into group memory.
void gi_load_rays(uint probe, uint thread, uint threads)
{
    RWTexture2D<float4> rays = ResourceDescriptorHeap[frame.gi_update.x];
    for (uint i = thread; i < frame.gi_probes.w; i += threads)
    {
        gi_shared_rays[i] = rays[uint2(i, probe)];
        gi_shared_directions[i] = float4(gi_ray_direction(i), 0.0);
    }
    GroupMemoryBarrierWithGroupSync();
}

// Writes a probe's tile from its updated interior texels in group memory: every texel of the
// tile, the border copied across the octahedron's edges.
void gi_write_tile(RWTexture2D<float4> atlas, uint probe, uint texels, uint thread, uint threads)
{
    GroupMemoryBarrierWithGroupSync();
    uint tile = texels + 2;
    uint2 corner = gi_tile_of(probe) * tile;
    for (uint i = thread; i < tile * tile; i += threads)
    {
        uint2 t = uint2(i % tile, i / tile);
        uint2 src = gi_border_source(t, texels) - 1;
        atlas[corner + t] = gi_shared_texels[src.y * texels + src.x];
    }
}

// Adaptive hysteresis (M7.4): a texel keeps its history while this frame's estimate is within its
// noise, and drops it when the light has changed (a light switched, or more bounces arrived).
//
// The noise is measured by splitting the rays in halves, four ways (by the bits of their index):
// the halves' estimates differ by d, whose square over four is the variance of the whole
// estimate. This respects the rays' stratification, which the rays' spread over their count
// would not (it overstates the noise of a smooth light field several times). Each irradiance
// texel has a history word (`frame.gi_history.x`, two halves): the running noise (the mean of
// d² / 4 over the splits and earlier frames) and the drift (below).
//
// The change is measured against a level: the larger of the running noise from earlier frames
// and this frame's (a few bright rays, as from a small emitter, fall unevenly in the halves and
// count as noise, not change), and at least GI_NOISE_FLOOR of the light (half-float rounding).
// Not this frame's noise alone: it would track its sample (a frame that misses the bright rays
// would look changed: a bias to the dark). Past GI_CHANGE_FROM levels the history starts going,
// past GI_CHANGE_TO it is gone. Two changes count: this frame's, and the drift (the running mean
// of the frames' changes, kept with GI_DRIFT_HYSTERESIS) in its own noise levels: noise averages
// out of it, a change that persists (a small gap left by the history) does not.
static const float GI_CHANGE_FROM = 2.0;
static const float GI_CHANGE_TO = 4.0;
static const float GI_NOISE_FLOOR = 0.001;
static const float GI_NOISE_HYSTERESIS = 0.8;
static const float GI_DRIFT_HYSTERESIS = 0.9;
// The drift's noise against a frame's: sqrt((1 − a) / (1 + a)).
static const float GI_DRIFT_NOISE = 0.2294;
static const uint GI_SPLITS = 4;
// A probe's statistics live in two border texels of its history tile, alternating by frame
// parity: a frame writes one and reads the other, so neighbouring probes (other groups of the
// same dispatch) are read as of the previous frame, deterministically.

// A probe's change (M7.4): a light switched on or off moves most of a probe's texels the same
// way, noise does not. The probe's mean luminance over its texels, with its noise from the same
// splits (the texels' half differences averaged first, so their shared rays are accounted for),
// gives a change the probe's texels share; its running noise and drift live in the history
// texture's corner texel of the probe's tile (borders are not used otherwise).
groupshared float4 gi_shared_split[GI_IRRADIANCE_TEXELS * GI_IRRADIANCE_TEXELS];
groupshared float2 gi_shared_light[GI_IRRADIANCE_TEXELS * GI_IRRADIANCE_TEXELS];

// The sums over the group's texels of `split` and `light` (thread 0 holds them after).
void gi_probe_sums(uint index, uint threads, float4 split, float2 light)
{
    gi_shared_split[index] = split;
    gi_shared_light[index] = light;
    GroupMemoryBarrierWithGroupSync();
    for (uint stride = threads / 2; stride > 0; stride >>= 1)
    {
        if (index < stride)
        {
            gi_shared_split[index] += gi_shared_split[index + stride];
            gi_shared_light[index] += gi_shared_light[index + stride];
        }
        GroupMemoryBarrierWithGroupSync();
    }
}

// A group per probe, a thread per interior texel of its irradiance tile. Irradiance is π times
// the cosine-weighted mean radiance of the rays (back faces skipped), blended with the stored
// value by this frame's hysteresis, made adaptive by the change against the noise.
[numthreads(GI_IRRADIANCE_TEXELS, GI_IRRADIANCE_TEXELS, 1)]
void gi_irradiance(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID, uint index : SV_GroupIndex)
{
    uint probe = group.x;
    const uint threads = GI_IRRADIANCE_TEXELS * GI_IRRADIANCE_TEXELS;
    RWStructuredBuffer<GpuProbe> states = gi_states_rw();
    GpuProbe state = states[probe];
    if (!gi_scheduled(state))
        return;
    uint k = gi_probe_cascade(probe);
    GpuGiCascade cascade = gi_cascade(k);
    int3 cell = gi_slot_cell(cascade, gi_probe_slot(probe));
    gi_load_rays(probe, index, threads);
    uint2 interior = thread.xy + 1;
    float3 dir = gi_texel_direction(interior, GI_IRRADIANCE_TEXELS);
    float3 sum = 0.0;
    float weight = 0.0;
    float luminance = 0.0;
    // Per split: the luminance and weight of the half with the bit set.
    float4 split_sum = 0.0;
    float4 split_weight = 0.0;
    for (uint i = 0; i < frame.gi_probes.w; i++)
    {
        float4 r = gi_shared_rays[i];
        float w = max(0.0, dot(dir, gi_shared_directions[i].xyz));
        if (r.a >= 0.0)
        {
            float l = rt_luminance(r.rgb) * w;
            sum += r.rgb * w;
            weight += w;
            luminance += l;
            float4 bits = float4((uint4(i, i, i, i) >> uint4(0, 1, 2, 3)) & 1);
            split_sum += bits * l;
            split_weight += bits * w;
        }
    }
    float3 e = weight > 0.0 ? sum / weight * PI : 0.0;
    // The halves' difference per split (a split with an empty half tells nothing).
    float4 other_weight = weight - split_weight;
    bool4 valid = and(split_weight > 0.0, other_weight > 0.0);
    float4 d = select(valid, PI * (split_sum / max(split_weight, 1e-20) - (luminance - split_sum) / max(other_weight, 1e-20)), 0.0);
    float4 d2 = d * d;
    float valid_splits = dot(float4(valid), 1.0);
    float variance = valid_splits > 0.0 ? dot(d2, 1.0) / (4.0 * valid_splits) : 0.0;
    RWTexture2D<float4> atlas = ResourceDescriptorHeap[frame.gi_update.y];
    RWTexture2D<uint> history = ResourceDescriptorHeap[frame.gi_history.x];
    uint2 texel = gi_tile_of(probe) * (GI_IRRADIANCE_TEXELS + 2) + interior;
    float h = gi_probe_hysteresis(state, cell);
    float3 result = e;
    float2 stats = float2(sqrt(variance), 0.0);
    uint parity = frame.gi_update.w & 1;
    uint2 tile_corner = gi_tile_of(probe) * (GI_IRRADIANCE_TEXELS + 2);
    // The probe's latest statistics are at `own`; a copy for the neighbours goes to `corner`
    // (this frame's parity), and they read the other parity's (last frame's or older).
    uint2 own = tile_corner + uint2(2, 0);
    uint2 corner = tile_corner + uint2(parity, 0);
    uint2 previous_corner = tile_corner + uint2(1 - parity, 0);
    bool changed = false;
    // After a reset (h = 0) the stored values are not read: they may be anything.
    if (h > 0.0)
    {
        float3 previous = atlas[texel].rgb;
        uint word = history[texel];
        float running = f16tof32(word);
        float now = rt_luminance(e);
        float before = rt_luminance(previous);
        float delta = now - before;
        float drift = lerp(delta, f16tof32(word >> 16), GI_DRIFT_HYSTERESIS);
        float level = max(max(running, sqrt(variance)), GI_NOISE_FLOOR * max(now, before));
        float change = level > 0.0 ? max(abs(delta), abs(drift) / GI_DRIFT_NOISE) / level : 0.0;
        // The probe's change, shared by its texels.
        gi_probe_sums(index, threads, d, float2(now, before));
        float inv = 1.0 / float(threads);
        float4 probe_d = gi_shared_split[0] * inv;
        float probe_now = gi_shared_light[0].x * inv;
        float probe_before = gi_shared_light[0].y * inv;
        float probe_variance = valid_splits > 0.0 ? dot(probe_d * probe_d, 1.0) / (4.0 * GI_SPLITS) : 0.0;
        uint probe_word = history[own];
        float probe_running = f16tof32(probe_word);
        float probe_delta = probe_now - probe_before;
        float probe_drift = lerp(probe_delta, f16tof32(probe_word >> 16), GI_DRIFT_HYSTERESIS);
        float probe_level = max(max(probe_running, sqrt(probe_variance)), GI_NOISE_FLOOR * max(probe_now, probe_before));
        float probe_change = probe_level > 0.0 ? max(abs(probe_delta), abs(probe_drift) / GI_DRIFT_NOISE) / probe_level : 0.0;
        change = max(change, probe_change);
        // The neighbourhood's change: the 3 x 3 x 3 probes' drifts as of last frame (this
        // probe's too) summed against their noise, a coherent change many probes share. Only
        // last frame's: whether it fires is then independent of this frame's sample, so the
        // history is not dropped selectively on bright frames (whose rays are skewed). A thread
        // per neighbour reads it; the group sums them.
        float2 neighbour = 0.0;
        if (index < 27)
        {
            // Neighbours in this cascade's grid that hold their cell (not just entered).
            int3 o = cell + int3(index % 3, (index / 3) % 3, index / 9) - 1;
            int3 local = o - cascade.origin;
            if (all(local >= 0) && all(local < int3(gi_probe_count())))
            {
                uint3 slot = gi_storage(o);
                if (all(states[gi_probe_index(k, slot)].cell == o))
                {
                    uint w = history[gi_probe_tile(k, slot) * (GI_IRRADIANCE_TEXELS + 2) + uint2(1 - parity, 0)];
                    float sigma = f16tof32(w);
                    neighbour = sigma > 0.0 ? float2(f16tof32(w >> 16), sigma * sigma) : 0.0;
                }
            }
        }
        GroupMemoryBarrierWithGroupSync();
        gi_probe_sums(index, threads, 0.0, neighbour);
        float2 neighbourhood = gi_shared_light[0];
        change = max(change, neighbourhood.y > 0.0 ? abs(neighbourhood.x) / (sqrt(neighbourhood.y) * GI_DRIFT_NOISE) : 0.0);
        // This probe's statistics for the next frame (into the other parity's texel).
        if (index == 0)
        {
            float2 probe_stats = float2(sqrt(lerp(probe_variance, probe_running * probe_running, GI_NOISE_HYSTERESIS)), probe_drift);
            uint word_out = f32tof16(probe_stats.x) | (f32tof16(probe_stats.y) << 16);
            history[own] = word_out;
            history[corner] = word_out;
        }
        // The probe's own change (not its neighbourhood's) schedules it again next frame.
        changed = probe_change > GI_CHANGE_FROM;
        float adapted = h * (1.0 - smoothstep(GI_CHANGE_FROM, GI_CHANGE_TO, change));
        result = lerp(e, previous, adapted);
        stats = float2(sqrt(lerp(variance, running * running, GI_NOISE_HYSTERESIS)), drift);
    }
    history[texel] = f32tof16(stats.x) | (f32tof16(stats.y) << 16);
    if (index == 0)
    {
        if (h <= 0.0)
        {
            history[own] = 0;
            history[corner] = 0;
            history[previous_corner] = 0;
        }
        // A probe that just started is updated again next frame (its running mean).
        states[probe].changed = (changed || h <= 0.0) ? 1 : 0;
    }
    gi_shared_texels[thread.y * GI_IRRADIANCE_TEXELS + thread.x] = float4(result, 1.0);
    gi_write_tile(atlas, probe, GI_IRRADIANCE_TEXELS, index, threads);
}

// Relocation (M7.5): how close to a surface a probe may be, and how far it may move from its
// cell (per axis), in its cascade's spacings.
static const float GI_RELOCATE_NEAR = 0.2;
static const float GI_RELOCATE_MAX = 0.45;

// The visibility lobe: cos^50 around a texel's direction, nothing past cos 0.8 (where it is
// below 1.5e-5).
static const float GI_VISIBILITY_SHARPNESS = 50.0;
static const float GI_VISIBILITY_MIN_COS = 0.8;

// As `gi_irradiance` for the visibility tile: the mean and mean squared distance in each
// direction (misses and long hits at the saturation distance), and in blue the share of the
// probe's rays that hit back faces (every texel the same; shading skips probes inside geometry).
[numthreads(GI_VISIBILITY_TEXELS, GI_VISIBILITY_TEXELS, 1)]
void gi_visibility(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID, uint index : SV_GroupIndex)
{
    uint probe = group.x;
    const uint threads = GI_VISIBILITY_TEXELS * GI_VISIBILITY_TEXELS;
    RWStructuredBuffer<GpuProbe> states = gi_states_rw();
    GpuProbe state = states[probe];
    if (!gi_scheduled(state))
        return;
    GpuGiCascade cascade = gi_cascade(gi_probe_cascade(probe));
    int3 cell = gi_slot_cell(cascade, gi_probe_slot(probe));
    gi_load_rays(probe, index, threads);
    uint2 interior = thread.xy + 1;
    float3 dir = gi_texel_direction(interior, GI_VISIBILITY_TEXELS);
    float max_distance = frame.gi_params.y * cascade.spacing;
    float2 sum = 0.0;
    float weight = 0.0;
    uint backfaces = 0;
    for (uint i = 0; i < frame.gi_probes.w; i++)
    {
        float a = gi_shared_rays[i].a;
        backfaces += a < 0.0 ? 1 : 0;
        float c = dot(dir, gi_shared_directions[i].xyz);
        if (c > GI_VISIBILITY_MIN_COS)
        {
            float w = pow(c, GI_VISIBILITY_SHARPNESS);
            float d = min(abs(a), max_distance);
            sum += float2(d, d * d) * w;
            weight += w;
        }
    }
    float2 m = weight > 0.0 ? sum / weight : float2(max_distance, max_distance * max_distance);
    float3 v = float3(m, float(backfaces) / float(frame.gi_probes.w));
    RWTexture2D<float4> atlas = ResourceDescriptorHeap[frame.gi_update.z];
    uint2 texel = gi_tile_of(probe) * (GI_VISIBILITY_TEXELS + 2) + interior;
    float h = gi_probe_hysteresis(state, cell);
    float3 previous = h > 0.0 ? atlas[texel].rgb : v;
    gi_shared_texels[thread.y * GI_VISIBILITY_TEXELS + thread.x] = float4(lerp(v, previous, h), 1.0);
    gi_write_tile(atlas, probe, GI_VISIBILITY_TEXELS, index, threads);
    if (index == 0)
    {
        // Relocation (M7.5, DDGI): a probe inside geometry (its rays see back faces) moves out
        // through the nearest back face; one closer than GI_RELOCATE_NEAR spacings to a surface
        // moves away from it; at most GI_RELOCATE_MAX spacings from its cell per axis. A probe
        // still inside is inactive: shading skips it, and it is updated less often.
        bool same = all(state.cell == cell);
        float3 offset = same ? state.offset : 0.0;
        float spacing = cascade.spacing;
        float back_distance = 1e30;
        float3 back_dir = 0.0;
        float front_distance = 1e30;
        float3 front_dir = 0.0;
        for (uint r = 0; r < frame.gi_probes.w; r++)
        {
            float a = gi_shared_rays[r].a;
            float3 d = gi_shared_directions[r].xyz;
            if (a < 0.0)
            {
                // Back faces are stored at minus a fifth of their distance (`gi_trace`).
                float t = -a * 5.0;
                if (t < back_distance)
                {
                    back_distance = t;
                    back_dir = d;
                }
            }
            else if (a < front_distance)
            {
                front_distance = a;
                front_dir = d;
            }
        }
        float inside = float(backfaces) / float(frame.gi_probes.w);
        if (inside >= GI_INSIDE)
        {
            offset += back_dir * (back_distance + GI_RELOCATE_NEAR * spacing);
        }
        else if (front_distance < GI_RELOCATE_NEAR * spacing)
        {
            offset -= front_dir * (GI_RELOCATE_NEAR * spacing - front_distance);
        }
        offset = clamp(offset, -GI_RELOCATE_MAX * spacing, GI_RELOCATE_MAX * spacing);
        states[probe].offset = offset;
        states[probe].updates = (same ? state.updates : 0) + 1;
        states[probe].cell = cell;
        states[probe].flags = (state.flags & ~GI_PROBE_INACTIVE) | (inside >= GI_INSIDE ? GI_PROBE_INACTIVE : 0);
    }
}

// ---------------------------------------------------------------------------------------------
// RT reflections (M7.7, fe_render::reflections): a ray per half-resolution texel from the
// surfaces `vis_shade` handed over, hit-shaded through the TLAS, accumulated over frames,
// filtered in space, then added to the scene colour.

// The surface shading handed over at full-resolution pixel `pixel`: false if none.
bool reflect_surface(int2 pixel, out float3 position, out float3 n, out float roughness)
{
    RWTexture2D<float4> surfaces = ResourceDescriptorHeap[frame.reflect.x];
    float4 s = surfaces[pixel];
    n = gi_oct_decode(s.xy);
    roughness = s.z;
    position = frame.camera.xyz + pixel_ray(float2(pixel) + 0.5) * s.w;
    return s.w > 0.0;
}

// The half-resolution size the rays and the denoisers work at.
uint2 reflect_half_size()
{
    return (uint2(frame.viewport.xy) + 1) / 2;
}

// Half-resolution texel `texel`'s full-resolution pixel.
int2 reflect_pixel(uint2 texel)
{
    return min(int2(texel * 2), int2(frame.viewport.xy) - 1);
}

// One thread per half-resolution texel: a direction sampled from the surface's GGX lobe (visible
// normals), traced through the TLAS; hits shaded as probe rays' are (direct light with shadow
// rays, emission, the probes' light from around them), misses see the sky (no sun disc: that is
// the direct light's specular lobe). Pre-exposed radiance and the hit distance (w < 0: no
// surface).
[numthreads(8, 8, 1)]
void rt_reflect(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= reflect_half_size()))
        return;
    RWTexture2D<float4> rays = ResourceDescriptorHeap[frame.reflect.z];
    int2 pixel = reflect_pixel(id.xy);
    float3 p;
    float3 n;
    float roughness;
    if (!reflect_surface(pixel, p, n, roughness))
    {
        rays[id.xy] = float4(0.0, 0.0, 0.0, -1.0);
        return;
    }
    float3 v = normalize(frame.camera.xyz - p);
    // A normal facing away from the viewer (normal maps, interpolation) reflects about the one
    // turned just towards it.
    float n_dot_v = dot(n, v);
    if (n_dot_v < 1e-3)
    {
        n = normalize(n + v * (1e-3 - n_dot_v));
    }
    RtRng rng = rt_rng(id.xy, frame.reflect.w >> 8, 0x5245464Cu);
    float alpha = roughness * roughness;
    float3 t;
    float3 b;
    rt_basis(n, t, b);
    float3 wo = float3(dot(v, t), dot(v, b), dot(v, n));
    float3 m = rt_sample_vndf(wo, max(alpha, 1e-4), rng.next2());
    float3 h = t * m.x + b * m.y + n * m.z;
    float3 dir = reflect(-v, h);
    if (dot(dir, n) <= 0.0)
    {
        dir = reflect(-v, n);
    }
    float3 radiance;
    float distance;
    if (!rt_on())
    {
        radiance = rt_sky_radiance(dir);
        distance = 1e4;
    }
    else
    {
        // The ray cone: two pixels across where it starts, widening with the lobe.
        float pixel_spread = 2.0 * frame.view_up.w * frame.viewport.w;
        float width = 2.0 * pixel_spread * length(frame.camera.xyz - p);
        float spread = pixel_spread + alpha;
        RtHit hit = rt_trace(rt_offset(p, n), dir, 1e30, width, spread);
        if (hit.hit)
        {
            RtShaded o = rt_shade_hit(hit, dir, width + spread * hit.t, 0.0, frame.rt.w & 0xFF, true, rt_light_random(rng));
            // Emissive is display-referred on screen: as unexposed light here.
            radiance = o.lit + o.emissive / max(frame.sun_direction.w, 1e-30);
            distance = hit.t;
        }
        else
        {
            radiance = rt_sky_radiance(dir);
            distance = 1e4;
        }
    }
    radiance *= frame.sun_direction.w;
    if (any(isnan(radiance)) || any(isinf(radiance)))
    {
        radiance = 0.0;
    }
    // Half floats: keep it in range.
    rays[id.xy] = float4(min(radiance, 60000.0), distance);
}

// The largest luminance the history's second moment takes in (half floats).
static const float REFLECT_MOMENT_MAX = 200.0;

// The view depth of a position (clip w of the frame's projection).
float reflect_depth(float3 p)
{
    return dot(p - frame.camera.xyz, frame.view_forward.xyz);
}

// One thread per half-resolution texel: a running mean of the rays up to
// `frame.reflect_params.w` frames, its history the surface reprojected with the previous camera
// (bilinear over the texels whose depth agrees), clipped to the new rays' 3 × 3 neighbourhood:
// their mean ± 1.5 standard deviations (up to 5.5 at the roughness limit), widened by the
// history's own standard deviation over time (its luminance's second moment). Mirrors' rays
// agree, so their box stays tight; a glossy lobe's tails come from rare rays that a box of the
// new rays alone would clip away. Writes the history, and its view depth and moment for the next
// frame.
[numthreads(8, 8, 1)]
void reflect_temporal(uint3 id : SV_DispatchThreadID)
{
    uint2 size = reflect_half_size();
    if (any(id.xy >= size))
        return;
    RWTexture2D<float4> rays = ResourceDescriptorHeap[frame.reflect.z];
    RWTexture2D<float4> history = ResourceDescriptorHeap[frame.reflect_history.x];
    RWTexture2D<float4> next = ResourceDescriptorHeap[frame.reflect_history.y];
    RWTexture2D<float4> moments = ResourceDescriptorHeap[frame.reflect_history.z];
    RWTexture2D<float4> next_moments = ResourceDescriptorHeap[frame.reflect_history.w];
    float4 current = rays[id.xy];
    float3 p;
    float3 n;
    float roughness;
    if (current.a < 0.0 || !reflect_surface(reflect_pixel(id.xy), p, n, roughness))
    {
        next[id.xy] = 0.0;
        next_moments[id.xy] = 0.0;
        return;
    }
    float depth = reflect_depth(p);
    // The new rays around this texel.
    float3 sum = 0.0;
    float3 sum2 = 0.0;
    float count = 0.0;
    int2 last = int2(size) - 1;
    for (int y = -1; y <= 1; y++)
    {
        for (int x = -1; x <= 1; x++)
        {
            float4 r = rays[clamp(int2(id.xy) + int2(x, y), 0, last)];
            if (r.a >= 0.0)
            {
                sum += r.rgb;
                sum2 += r.rgb * r.rgb;
                count += 1.0;
            }
        }
    }
    float3 mean = sum / count;
    float3 sigma = sqrt(max(sum2 / count - mean * mean, 0.0));
    // Moments in a range half floats hold.
    float l = min(rt_luminance(current.rgb), REFLECT_MOMENT_MAX);
    float3 result = current.rgb;
    float second = l * l;
    float frames = 1.0;
    if ((frame.reflect.w & REFLECT_HISTORY) != 0)
    {
        float4 clip = mul(frame.prev_view_projection, float4(p, 1.0));
        if (clip.w > 0.0)
        {
            float2 ndc = clip.xy / clip.w;
            float2 previous = float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) * frame.viewport.xy;
            // Half-resolution texel i holds pixel 2i (centre 2i + 0.5).
            float2 f = (previous - 0.5) * 0.5;
            int2 i0 = int2(floor(f));
            float2 w = f - float2(i0);
            float4 h = 0.0;
            float h2 = 0.0;
            float weight = 0.0;
            [unroll]
            for (uint k = 0; k < 4; k++)
            {
                int2 o = int2(k & 1, k >> 1);
                int2 q = i0 + o;
                if (any(q < 0) || any(q > last))
                {
                    continue;
                }
                float4 m = moments[q];
                if (m.x <= 0.0 || abs(m.x - clip.w) > 0.05 * clip.w)
                {
                    continue;
                }
                float bw = (o.x ? w.x : 1.0 - w.x) * (o.y ? w.y : 1.0 - w.y);
                h += history[q] * bw;
                h2 += m.y * bw;
                weight += bw;
            }
            if (weight > 1e-3)
            {
                float ratio = frame.reflect_params.z;
                h /= weight;
                float3 old = h.rgb * ratio;
                float old_second = h2 / weight * ratio * ratio;
                float old_l = min(rt_luminance(old), REFLECT_MOMENT_MAX);
                // The history's spread over time, as a share of its luminance per channel.
                float temporal = sqrt(max(old_second - old_l * old_l, 0.0)) / max(old_l, 1e-6);
                float gamma = 1.5 + 4.0 * saturate(roughness / max(frame.reflect_params.x, 1e-3));
                float3 box = gamma * sigma + 2.0 * temporal * old;
                old = clamp(old, mean - box, mean + box);
                frames = min(h.a + 1.0, frame.reflect_params.w);
                result = lerp(old, current.rgb, 1.0 / frames);
                second = lerp(old_second, second, 1.0 / frames);
            }
        }
    }
    next[id.xy] = float4(result, frames);
    next_moments[id.xy] = float4(depth, second, 0.0, 0.0);
}

// One thread per half-resolution texel: the accumulated reflections averaged over the reflected
// lobe's footprint on the screen (its blur at the rays' mean hit distance seen from the camera,
// which keeps contacts sharp; none for mirrors; wider while few frames have accumulated), at most
// 4 texels, each
// texel weighted by depth (2 % of the distance) and normal (cos^32).
[numthreads(8, 8, 1)]
void reflect_spatial(uint3 id : SV_DispatchThreadID)
{
    uint2 size = reflect_half_size();
    if (any(id.xy >= size))
        return;
    RWTexture2D<float4> accumulated = ResourceDescriptorHeap[frame.reflect_history.y];
    RWTexture2D<float4> moments = ResourceDescriptorHeap[frame.reflect_history.w];
    RWTexture2D<float4> denoised = ResourceDescriptorHeap[frame.reflect_output.x];
    RWTexture2D<float4> rays = ResourceDescriptorHeap[frame.reflect.z];
    float4 centre = accumulated[id.xy];
    float depth = moments[id.xy].x;
    float3 p;
    float3 n;
    float roughness;
    if (depth <= 0.0 || !reflect_surface(reflect_pixel(id.xy), p, n, roughness))
    {
        denoised[id.xy] = centre;
        return;
    }
    int2 last = int2(size) - 1;
    // The rays' mean hit distance around this texel.
    float hit = 0.0;
    float hits = 0.0;
    for (int hy = -1; hy <= 1; hy++)
    {
        for (int hx = -1; hx <= 1; hx++)
        {
            float4 r = rays[clamp(int2(id.xy) + int2(hx, hy), 0, last)];
            if (r.a >= 0.0)
            {
                hit += r.a;
                hits += 1.0;
            }
        }
    }
    hit = hits > 0.0 ? hit / hits : 0.0;
    // The lobe's blur as the camera sees it: about alpha radians from the surface, its width at
    // the hit seen from the camera through the mirror image (distance + hit distance), over a
    // half-resolution texel's angle. Misses (the sky) blur by the lobe's angle alone.
    float alpha = roughness * roughness;
    float view = length(frame.camera.xyz - p);
    float texel_angle = 4.0 * frame.view_up.w * frame.viewport.w;
    float footprint = alpha * hit / ((view + hit) * texel_angle);
    float young = saturate(1.0 - centre.a / 8.0);
    int radius = int(round(min(0.5 * footprint * (1.0 + young), 4.0)));
    if (radius == 0)
    {
        denoised[id.xy] = centre;
        return;
    }
    float3 sum = 0.0;
    float weight = 0.0;
    for (int y = -radius; y <= radius; y++)
    {
        for (int x = -radius; x <= radius; x++)
        {
            int2 q = int2(id.xy) + int2(x, y);
            if (any(q < 0) || any(q > last))
            {
                continue;
            }
            float d = moments[q].x;
            if (d <= 0.0 || abs(d - depth) > 0.02 * depth)
            {
                continue;
            }
            float3 qp;
            float3 qn;
            float qr;
            reflect_surface(reflect_pixel(uint2(q)), qp, qn, qr);
            float w = pow(saturate(dot(n, qn)), 32.0) * exp(-0.5 * float(x * x + y * y) / float(radius * radius));
            sum += accumulated[q].rgb * w;
            weight += w;
        }
    }
    denoised[id.xy] = float4(weight > 0.0 ? sum / weight : centre.rgb, centre.a);
}

// One thread per full-resolution pixel: the denoised reflection upsampled (bilinear, weighted by
// depth and normal against this pixel's surface) times the weight shading left, added to the
// scene colour (`composite_params.scene_color`).
[numthreads(8, 8, 1)]
void reflect_composite(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= (uint2)frame.viewport.xy))
        return;
    float3 p;
    float3 n;
    float roughness;
    if (!reflect_surface(int2(id.xy), p, n, roughness))
        return;
    RWTexture2D<float4> weights = ResourceDescriptorHeap[frame.reflect.y];
    RWTexture2D<float4> denoised = ResourceDescriptorHeap[frame.reflect_output.x];
    RWTexture2D<float4> moments = ResourceDescriptorHeap[frame.reflect_history.w];
    RWTexture2D<float4> scene_color = ResourceDescriptorHeap[composite_params.scene_color];
    float3 weight = weights[id.xy].rgb;
    float depth = reflect_depth(p);
    float2 f = (float2(id.xy) + 0.5 - 0.5) * 0.5;
    int2 i0 = int2(floor(f));
    float2 t = f - float2(i0);
    int2 last = int2(reflect_half_size()) - 1;
    float3 sum = 0.0;
    float total = 0.0;
    float3 nearest = 0.0;
    float nearest_gap = 1e30;
    [unroll]
    for (uint k = 0; k < 4; k++)
    {
        int2 o = int2(k & 1, k >> 1);
        int2 q = clamp(i0 + o, 0, last);
        float d = moments[q].x;
        if (d <= 0.0)
        {
            continue;
        }
        float3 qp;
        float3 qn;
        float qr;
        reflect_surface(reflect_pixel(uint2(q)), qp, qn, qr);
        float gap = abs(d - depth) / depth;
        float3 value = denoised[q].rgb;
        float w = (o.x ? t.x : 1.0 - t.x) * (o.y ? t.y : 1.0 - t.y)
            * saturate(1.0 - gap * 20.0) * pow(saturate(dot(n, qn)), 8.0);
        sum += value * w;
        total += w;
        if (gap < nearest_gap)
        {
            nearest_gap = gap;
            nearest = value;
        }
    }
    float3 reflection = total > 1e-3 ? sum / total : nearest;
    scene_color[id.xy] += float4(weight * reflection, 0.0);
}

// ---------------------------------------------------------------------------------------------
// The world radiance cache (GI v2 step 1, RadianceCache.hlsli; fe_render::radiance_cache): its
// own passes. Each frame `cache_reset` empties the update list, `cache_maintain` sweeps entries
// unused for a while and lists the ones to update, `cache_update` traces their rays and
// `cache_warm` sends rays from the camera in every direction so what a turn reveals is in the
// table already. The update list (`frame.gi_cache.z`): a header (CACHE_LIST_*), then slots.

// Rays an entry traces at each update (a group of 64 threads updates 8 entries).
static const uint CACHE_RAYS = 8;
// Entries with fewer updates are listed every frame (new ones converge first).
static const uint CACHE_YOUNG_UPDATES = 8;
// The update list's header: entries listed this frame (also past its capacity), old entries
// last frame and counted this frame, young entries last frame and counted this frame, the
// bucket cut-off when the list overflowed (~0: it did not); then the listed entries' count by
// bucket (CACHE_LIST_BUCKETS of them); the slots follow (from CACHE_LIST_HEADER).
static const uint CACHE_LIST_COUNT = 0;
static const uint CACHE_LIST_OLD_LAST = 1;
static const uint CACHE_LIST_OLD = 2;
static const uint CACHE_LIST_YOUNG_LAST = 3;
static const uint CACHE_LIST_YOUNG = 4;
static const uint CACHE_LIST_CUTOFF = 5;
static const uint CACHE_LIST_HISTOGRAM = 8;
static const uint CACHE_LIST_BUCKETS = 1024;
static const uint CACHE_LIST_HEADER = CACHE_LIST_HISTOGRAM + CACHE_LIST_BUCKETS;

RWStructuredBuffer<uint> cache_list()
{
    return ResourceDescriptorHeap[frame.gi_cache.z];
}

// The update results (`cache_update` writes, `cache_commit` reads): a listed entry's irradiance
// and its estimates' variance, by its place in the list.
RWStructuredBuffer<float4> cache_results()
{
    return ResourceDescriptorHeap[frame.gi_cache_work.w];
}

// A thread per slot: every slot empty, every entry zeroed (a new table).
[numthreads(64, 1, 1)]
void cache_clear(uint3 id : SV_DispatchThreadID)
{
    if (id.x > frame.gi_cache_table.x)
    {
        return;
    }
    cache_keys()[id.x] = CACHE_EMPTY;
    cache_entries()[id.x] = (GpuCacheEntry)0;
    cache_claims()[id.x] = 0;
    if (id.x < CACHE_LIST_HEADER)
    {
        cache_list()[id.x] = 0;
    }
}

// Whether the entry in `slot` (key fingerprint `key`) is listed for an update this frame, and its
// bucket: young entries (under CACHE_YOUNG_UPDATES) in the lower half, each by a hash of its key.
// The rates come from last frame's counts, so `cache_maintain` and `cache_relist` agree.
bool cache_listing(uint key, GpuCacheEntry e, RWStructuredBuffer<uint> list, out uint bucket)
{
    float capacity = float(frame.gi_cache_table.z);
    float young_last = float(list[CACHE_LIST_YOUNG_LAST]);
    float young_rate = saturate(0.75 * capacity / max(young_last, 1.0));
    bool young = e.updates < CACHE_YOUNG_UPDATES;
    float rate = young_rate;
    if (!young)
    {
        float room = max(capacity - young_last * young_rate, 0.25 * capacity);
        rate = saturate(room / max(float(list[CACHE_LIST_OLD_LAST]), 1.0));
    }
    bucket = (young ? 0 : CACHE_LIST_BUCKETS / 2) + (cache_mix(key ^ 0x1b873593u) >> 23);
    float phase = float(cache_mix(key ^ 0x2545f491u) >> 8) / 16777216.0;
    float frame_now = float(cache_frame() & 0xFFFFF);
    return rate >= 1.0 || floor(frame_now * rate + phase) != floor((frame_now - 1.0) * rate + phase);
}

// Empties the update list, keeping last frame's counts.
[numthreads(1, 1, 1)]
void cache_reset(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> list = cache_list();
    list[CACHE_LIST_OLD_LAST] = list[CACHE_LIST_OLD];
    list[CACHE_LIST_YOUNG_LAST] = list[CACHE_LIST_YOUNG];
    list[CACHE_LIST_OLD] = 0;
    list[CACHE_LIST_YOUNG] = 0;
    list[CACHE_LIST_COUNT] = 0;
    list[CACHE_LIST_CUTOFF] = ~0u;
    for (uint i = 0; i < CACHE_LIST_BUCKETS; i++)
    {
        list[CACHE_LIST_HISTOGRAM + i] = 0;
    }
}

// A thread per slot. An entry no lookup has used for `frame.gi_cache_work.z` frames is swept (a
// tombstone, its entry zeroed for the next tenant). Young entries take up to three quarters of
// the list's capacity and old ones what young ones left (at least a quarter), each at a rate from
// last frame's count of its kind: an entry is listed at evenly spaced frames (its phase from its
// slot), every frame when its kind fits. The cost stays the budget's however many entries there
// are, and none starves (a list filled past its capacity drops entries in about the same order
// every frame).
[numthreads(64, 1, 1)]
void cache_maintain(uint3 id : SV_DispatchThreadID)
{
    uint slot = id.x;
    if (slot > frame.gi_cache_table.x)
    {
        return;
    }
    RWStructuredBuffer<uint> keys = cache_keys();
    uint key = keys[slot];
    if (key < 2)
    {
        return;
    }
    RWStructuredBuffer<GpuCacheEntry> entries = cache_entries();
    RWStructuredBuffer<uint64_t> claims = cache_claims();
    GpuCacheEntry e = entries[slot];
    if (cache_frame() - e.last_used > frame.gi_cache_work.z)
    {
        keys[slot] = CACHE_TOMBSTONE;
        entries[slot] = (GpuCacheEntry)0;
        claims[slot] = 0;
        return;
    }
    // Placed from its best claim (RadianceCache.hlsli): where its rays leave from, its normal,
    // and whether it is secondary.
    if ((e.flags & CACHE_PLACED) == 0)
    {
        uint64_t claim = claims[slot];
        if (claim == 0)
        {
            return;
        }
        float3 offset;
        float3 geometric;
        cache_claim_unpack(~claim, cache_cell_size((e.flags >> CACHE_LEVEL_SHIFT) & 15), offset, geometric);
        e.position += offset;
        e.normal = cache_pack_normal(geometric);
        e.flags = (e.flags & ~(CACHE_PRIMARY_SEEN | CACHE_SECONDARY)) | CACHE_PLACED | ((e.flags & CACHE_PRIMARY_SEEN) != 0 ? 0 : CACHE_SECONDARY);
        entries[slot].position = e.position;
        entries[slot].normal = e.normal;
        entries[slot].flags = e.flags;
        claims[slot] = 0;
    }
    else if ((e.flags & CACHE_OPEN) != 0)
    {
        // Its lease ended (RadianceCache.hlsli): unconfirmed, it moves to the best claim, starting
        // over unless that is the same surface (near, facing the same way).
        uint64_t claim = claims[slot];
        if ((e.flags & CACHE_CONFIRMED) == 0 && claim != 0)
        {
            float size = cache_cell_size((e.flags >> CACHE_LEVEL_SHIFT) & 15);
            float3 offset;
            float3 geometric;
            cache_claim_unpack(~claim, size, offset, geometric);
            float3 placed_normal = cache_unpack_normal(e.normal);
            bool same = abs(dot(offset, placed_normal)) < CACHE_CONFIRM_DISTANCE * size && dot(placed_normal, geometric) > 0.9;
            e.position += offset;
            e.normal = cache_pack_normal(geometric);
            entries[slot].position = e.position;
            entries[slot].normal = e.normal;
            if (!same)
            {
                e.updates = 0;
                entries[slot].updates = 0;
            }
        }
        e.flags &= ~(CACHE_OPEN | CACHE_CONFIRMED);
        entries[slot].flags = e.flags;
        claims[slot] = 0;
    }
    else if ((cache_mix(key ^ 0x68e31da4u) & (CACHE_LEASE - 1)) == (cache_frame() & (CACHE_LEASE - 1)))
    {
        e.flags |= CACHE_OPEN;
        entries[slot].flags = e.flags;
    }
    RWStructuredBuffer<uint> list = cache_list();
    InterlockedAdd(list[e.updates < CACHE_YOUNG_UPDATES ? CACHE_LIST_YOUNG : CACHE_LIST_OLD], 1);
    uint bucket;
    if (cache_listing(key, e, list, bucket))
    {
        InterlockedAdd(list[CACHE_LIST_HISTOGRAM + bucket], 1);
        uint index;
        InterlockedAdd(list[CACHE_LIST_COUNT], 1, index);
        if (index < frame.gi_cache_table.z)
        {
            list[CACHE_LIST_HEADER + index] = slot;
        }
    }
}

// When more entries were listed than the list holds, which ones made it depended on the order
// threads ran in. Then this finds the bucket cut-off that fits (the buckets below it hold at most
// the capacity; young entries' buckets first) and empties the list for `cache_relist`, which
// lists the entries below the cut-off: the same set every run, whatever the order.
[numthreads(1, 1, 1)]
void cache_cut(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> list = cache_list();
    uint capacity = frame.gi_cache_table.z;
    if (list[CACHE_LIST_COUNT] <= capacity)
    {
        return;
    }
    uint sum = 0;
    uint cutoff = 0;
    for (; cutoff < CACHE_LIST_BUCKETS; cutoff++)
    {
        uint n = list[CACHE_LIST_HISTOGRAM + cutoff];
        if (sum + n > capacity)
        {
            break;
        }
        sum += n;
    }
    list[CACHE_LIST_CUTOFF] = cutoff;
    list[CACHE_LIST_COUNT] = 0;
}

// A thread per slot, after `cache_cut` found the list overflowed: the listed entries in the
// buckets below its cut-off, listed again.
[numthreads(64, 1, 1)]
void cache_relist(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> list = cache_list();
    uint cutoff = list[CACHE_LIST_CUTOFF];
    uint slot = id.x;
    if (cutoff == ~0u || slot > frame.gi_cache_table.x)
    {
        return;
    }
    uint key = cache_keys()[slot];
    if (key < 2)
    {
        return;
    }
    GpuCacheEntry e = cache_entries()[slot];
    uint bucket;
    if ((e.flags & CACHE_PLACED) == 0 || !cache_listing(key, e, list, bucket) || bucket >= cutoff)
    {
        return;
    }
    uint index;
    InterlockedAdd(list[CACHE_LIST_COUNT], 1, index);
    list[CACHE_LIST_HEADER + index] = slot;
}

groupshared float4 cache_shared_rays[64];

// A thread per (ray, listed entry): cosine-distributed rays over the hemisphere of the entry's
// axis direction from its surface point, each entry's own low-discrepancy set turned by its key
// and update count. Hits are shaded with the cache's light at them (a bounce
// a frame), back faces give no light (inside geometry), misses the sky. The irradiance estimate
// (π times the mean radiance) is blended into the entry by its running mean over at most
// `frame.gi_cache_work.y` updates, written to the update results (`frame.gi_cache_work.w`) for
// `cache_commit`: rays that hit an entry being updated read its light from before the pass,
// whichever group runs first. The entry also keeps the variance of its estimates'
// luminance, for a change detector to come: halving the history on any estimate past 3σ made
// still views far noisier (rays that find a small emitter make the estimates heavy-tailed).
//
// A primary entry's lookups at its hits allocate secondary entries and keep what they read
// alive, so a bounce off a surface nothing else asked for reads that surface's light rather than
// the sky. A secondary entry's lookups only read (allocating there too kept a churn of young
// entries that took the update budget from the ones the view reads, which then showed blotches as
// a turn brought them into view).
[numthreads(64, 1, 1)]
void cache_update(uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    uint ray = index % CACHE_RAYS;
    uint listed = group.x * (64 / CACHE_RAYS) + index / CACHE_RAYS;
    RWStructuredBuffer<uint> list = cache_list();
    uint count = min(list[CACHE_LIST_COUNT], frame.gi_cache_table.z);
    float3 radiance = 0.0;
    // 0 for a ray that hit a back face (it left from inside geometry): left out of the mean.
    float valid = 1.0;
    uint slot = ~0u;
    GpuCacheEntry e = (GpuCacheEntry)0;
    if (listed < count)
    {
        slot = list[CACHE_LIST_HEADER + listed];
        e = cache_entries()[slot];
        // The axis: the key's direction (keys hash it; entries keep it in `flags`).
        uint axis = e.flags & 7;
        cache_inserts = (e.flags & CACHE_SECONDARY) == 0;
        cache_insert_flags = CACHE_SECONDARY;
        float3 normal = cache_axis_direction(axis);
        float3 t;
        float3 b;
        rt_basis(normal, t, b);
        uint key = cache_keys()[slot];
        uint seed = cache_mix(key * 0x9e3779b9u ^ e.updates * 0x85ebca6bu ^ cache_frame() * 0xc2b2ae35u);
        float u0 = frac((float(ray) + 0.5) / float(CACHE_RAYS) + float(seed & 0xFFFF) / 65536.0);
        float u1 = frac(float(ray) * 0.618034 + float(seed >> 16) / 65536.0);
        float radius = sqrt(u0);
        float phi = 2.0 * PI * u1;
        float3 direction = normalize(t * (radius * cos(phi)) + b * (radius * sin(phi)) + normal * sqrt(max(0.0, 1.0 - u0)));
        float3 geometric = cache_unpack_normal(e.normal);
        float3 origin = rt_offset(e.position, geometric);
        radiance = rt_sky_radiance(direction);
        if (rt_on())
        {
            float spread = sqrt(2.0 * PI / float(CACHE_RAYS));
            RtHit h = rt_trace(origin, direction, 1e30, 0.0, spread);
            if (h.hit)
            {
                RtTriangle tri = rt_triangle(h.slot, h.geometry, h.primitive);
                RtSurface s = rt_surface(tri, h.barycentrics, direction, h.t * spread, 0.0);
                if (s.front)
                {
                    RtRng rng = rt_rng(uint2(ray, key), cache_frame(), 0x43414348u);
                    cache_sampled = true;
                    cache_seed = cache_mix(key * 0x9e3779b9u ^ ray * 0x85ebca6bu ^ cache_frame() * 0xc2b2ae35u);
                    RtShaded o = rt_shade_surface(s, direction, frame.rt.w & 0xFF, true, rt_light_random(rng));
                    cache_sampled = false;
                    radiance = o.lit + o.emissive;
                }
                else
                {
                    radiance = 0.0;
                    valid = 0.0;
                }
            }
        }
    }
    cache_shared_rays[index] = float4(radiance, valid);
    GroupMemoryBarrierWithGroupSync();
    if (slot != ~0u && ray == 0)
    {
        float4 sum = 0.0;
        [unroll]
        for (uint i = 0; i < CACHE_RAYS; i++)
        {
            sum += cache_shared_rays[index + i];
        }
        // Back faces seen by most rays: the point is inside geometry, no light; else the mean over
        // the rays that left into the open.
        float3 irradiance = sum.w > float(CACHE_RAYS) * 0.5 ? sum.rgb * (PI / sum.w) : 0.0;
        float l = dot(irradiance, float3(0.2126, 0.7152, 0.0722));
        float mean = dot(e.irradiance, float3(0.2126, 0.7152, 0.0722));
        float d = l - mean;
        uint updates = min(e.updates + 1, frame.gi_cache_work.y);
        float weight = 1.0 / float(updates);
        // The estimates' variance over the last 32 updates or so (the first sets it).
        float luma_m2 = e.updates == 0 ? 0.0 : lerp(e.luma_m2, d * d, 1.0 / float(min(updates, 32u)));
        cache_results()[listed] = float4(lerp(e.irradiance, irradiance, weight), luma_m2);
    }
}

// A thread per listed entry: its update from `cache_update` written into it.
[numthreads(64, 1, 1)]
void cache_commit(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> list = cache_list();
    uint count = min(list[CACHE_LIST_COUNT], frame.gi_cache_table.z);
    if (id.x >= count)
    {
        return;
    }
    uint slot = list[CACHE_LIST_HEADER + id.x];
    RWStructuredBuffer<GpuCacheEntry> entries = cache_entries();
    float4 r = cache_results()[id.x];
    entries[slot].irradiance = r.rgb;
    entries[slot].luma_m2 = r.a;
    entries[slot].updates = min(entries[slot].updates + 1, frame.gi_cache_work.y);
    entries[slot].last_updated = cache_frame();
}

// A thread per ray from the camera, `frame.gi_cache_work.x` of them over the sphere (a Fibonacci
// set turned each frame by `frame.gi_rotation*`): the entries at each hit are allocated (or
// marked used), so surfaces behind the camera and beside the view converge before a turn shows
// them.
[numthreads(64, 1, 1)]
void cache_warm(uint3 id : SV_DispatchThreadID)
{
    cache_inserts = true;
    cache_confirm_ray = true;
    uint n = frame.gi_cache_work.x;
    if (id.x >= n || !rt_on())
    {
        return;
    }
    float z = 1.0 - (2.0 * float(id.x) + 1.0) / float(n);
    float radius = sqrt(max(0.0, 1.0 - z * z));
    float phi = float(id.x) * 2.399963;
    float3 d = float3(radius * cos(phi), z, radius * sin(phi));
    float3 direction = normalize(float3(
        dot(frame.gi_rotation0.xyz, d),
        dot(frame.gi_rotation1.xyz, d),
        dot(frame.gi_rotation2.xyz, d)));
    float spread = sqrt(4.0 * PI / float(n));
    RtHit h = rt_trace(frame.camera.xyz, direction, 1e30, 0.0, spread);
    if (!h.hit)
    {
        return;
    }
    RtTriangle tri = rt_triangle(h.slot, h.geometry, h.primitive);
    RtSurface s = rt_surface(tri, h.barycentrics, direction, h.t * spread, 0.0);
    if (s.front)
    {
        cache_light(s.position, s.geometric, s.geometric, s.geometric);
    }
}

// ---------------------------------------------------------------------------------------------
// Screen probes (GI v2 step 2, ScreenProbes.hlsli): history, rays, blend and irradiance

// Last frame's probes the reprojection tried (the 3 x 3 tiles around the reprojected position;
// ~0: none fit) and the best one's score (distance in cell sizes as a half float, high bits; the
// candidate, low bits).
groupshared uint screen_candidates[9];
groupshared uint screen_best;
// The old probe's cells re-aimed from this probe: radiance and distance from this probe, and the
// cell each lands in (SCREEN_CELLS: behind this probe's hemisphere).
groupshared float4 screen_old[SCREEN_CELLS];
groupshared float3 screen_old_direction[SCREEN_CELLS];
groupshared uint screen_old_cell[SCREEN_CELLS];
// Re-aimed cells in all, and the world cache's radiance for a probe with no history.
groupshared uint screen_old_count;
groupshared float3 screen_prior;
// The guide: each cell's share of the rays, and their running sum (the last one 2: past any u).
groupshared float screen_guide[SCREEN_CELLS];
groupshared float screen_guide_sum[SCREEN_CELLS];
// This frame's rays: radiance and distance, direction times luminance, and cell.
groupshared float4 screen_ray[SCREEN_CELLS];
groupshared float3 screen_ray_direction[SCREEN_CELLS];
groupshared uint screen_ray_cell[SCREEN_CELLS];
// The share of a probe's rays its history's light guides (the rest are spread evenly).
static const float SCREEN_GUIDE = 0.5;
// This frame's cells (radiance, relative solid angle), their light's mean directions and their
// centres' directions, for the irradiance (the filter).
groupshared float4 screen_cell_light[SCREEN_CELLS];
groupshared float3 screen_cell_direction[SCREEN_CELLS];
groupshared float3 screen_cell_centre[SCREEN_CELLS];

// A group of 64 threads per probe, a thread per cell:
// 1. Last frame's probes in the 3 x 3 tiles around this probe's reprojected position are tried
//    (GI-1.0): plane distance under the cell size, normals within about 18° (dot > 0.95); the
//    nearest wins.
// 2. Its cells are re-aimed at their hit points from this probe (GI-1.0's parallax correction),
//    each along its light's mean direction: each cell's history is the mean of the old cells that
//    land in it, cells none land in take the mean of all (at a frame's weight). No old probe fits: the world cache's irradiance / π
//    in every direction, counting as `gi_screen_params.z` frames.
// 3. Each cell traces a ray, jittered in the cell by the probe's own sequence (R2 over frames),
//    shaded with direct light and the world cache at the hit (allocating entries there); misses
//    take the sky, back faces give nothing.
// 4. A running mean of up to `gi_screen_params.y` frames (id Tech 8's frame counter). GI-1.0's
//    hysteresis (holding back samples much brighter than the history) was tried and dropped: our
//    rays find emitters themselves, and it left the Cornell box 18 % dark.
// The spatial filter and the irradiance follow in `screen_probe_filter`.
[numthreads(64, 1, 1)]
void screen_probe_trace(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    cache_inserts = true;
    cache_confirm_ray = rt_on();
    uint2 tiles = screen_tiles();
    uint index = group.x;
    if (index >= tiles.x * tiles.y)
    {
        return;
    }
    RWStructuredBuffer<GpuScreenProbe> probes = screen_probes();
    GpuScreenProbe p = probes[index];
    if (p.depth <= 0.0)
    {
        return;
    }
    float3 n = cache_unpack_normal(p.normal);
    float3 t;
    float3 b;
    screen_basis(n, t, b);
    float cell = screen_cell_size(p.position);
    if (lane == 0)
    {
        screen_best = ~0u;
    }
    GroupMemoryBarrierWithGroupSync();

    // 1. The old probe.
    if (lane < 9)
    {
        screen_candidates[lane] = ~0u;
        float4 c = mul(frame.prev_view_projection, float4(p.position, 1.0));
        if (screen_probes_history() && c.w > 0.0)
        {
            float2 ndc = c.xy / c.w;
            float2 pixel = float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) * frame.viewport.xy;
            int2 tile = int2(floor(pixel / float(SCREEN_TILE))) + int2(int(lane % 3) - 1, int(lane / 3) - 1);
            if (all(tile >= 0) && all(tile < int2(tiles)))
            {
                uint qi = uint(tile.y) * tiles.x + uint(tile.x);
                GpuScreenProbe q = screen_previous_probes()[qi];
                if (q.depth > 0.0
                    && abs(dot(q.position - p.position, n)) < cell
                    && dot(n, cache_unpack_normal(q.normal)) > 0.95)
                {
                    screen_candidates[lane] = qi;
                    float score = min(distance(q.position, p.position) / cell, 60000.0);
                    InterlockedMin(screen_best, (f32tof16(score) << 16) | lane);
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // 2. Its cells re-aimed from here.
    bool found = screen_best != ~0u;
    uint qi = found ? screen_candidates[screen_best & 0xF] : 0;
    GpuScreenProbe q = (GpuScreenProbe)0;
    float3 qn = n;
    float3 qt = t;
    float3 qb = b;
    screen_old_cell[lane] = SCREEN_CELLS;
    if (found)
    {
        q = screen_previous_probes()[qi];
        qn = cache_unpack_normal(q.normal);
        screen_basis(qn, qt, qb);
        uint old_cell = qi * SCREEN_CELLS + lane;
        float3 dir = cache_unpack_normal(screen_previous_directions()[old_cell]);
        float4 old = screen_previous_cells()[old_cell];
        // The cell lands by its centre's hit point (unmoved, it lands on itself: by its light's
        // mean direction, which may lie outside the cell, cells traded history every frame under
        // TAA's jitter); its mean direction is re-aimed alongside.
        float3 qc = screen_hemi_direction(screen_cell_uv(lane));
        float3 centre_hit = q.position + (qt * qc.x + qb * qc.y + qn * qc.z) * old.w - p.position;
        float centre_len = length(centre_hit);
        float3 land = centre_len > 0.0 ? centre_hit / centre_len : qn;
        float3 to = q.position + dir * old.w - p.position;
        float len = length(to);
        to = len > 0.0 ? to / len : dir;
        float z = dot(land, n);
        if (z > 0.0)
        {
            screen_old_cell[lane] = screen_cell(screen_hemi_uv(float3(dot(land, t), dot(land, b), z)));
            screen_old[lane] = float4(old.rgb, centre_len);
            screen_old_direction[lane] = to;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (lane == 0)
    {
        uint count = 0;
        for (uint i = 0; i < SCREEN_CELLS; i++)
        {
            count += screen_old_cell[i] < SCREEN_CELLS ? 1 : 0;
        }
        screen_old_count = count;
        if (count == 0)
        {
            cache_claim_view = true;
            screen_prior = cache_light(p.position, n, n, n).diffuse / PI;
            cache_claim_view = false;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    float2 centre = screen_cell_uv(lane);
    float3 c = screen_hemi_direction(centre);
    float3 centre_direction = t * c.x + b * c.y + n * c.z;
    float4 history;
    float3 history_direction = centre_direction;
    float frames;
    uint max_history = uint(frame.gi_screen_params.y);
    if (screen_old_count > 0)
    {
        float4 mine = 0.0;
        float3 mine_direction = 0.0;
        float mine_count = 0.0;
        float4 all = 0.0;
        for (uint i = 0; i < SCREEN_CELLS; i++)
        {
            uint c = screen_old_cell[i];
            if (c < SCREEN_CELLS)
            {
                float4 o = screen_old[i];
                all += o;
                if (c == lane)
                {
                    mine += o;
                    mine_direction += screen_old_direction[i] * (dot(o.rgb, float3(0.2126, 0.7152, 0.0722)) + 1e-6);
                    mine_count += 1.0;
                }
            }
        }
        uint old_frames = min(q.history, max_history);
        if (mine_count > 0.0)
        {
            history = mine / mine_count;
            history_direction = normalize(mine_direction);
            frames = float(old_frames);
        }
        else
        {
            // No re-aimed cell landed here (the old cells' rays crowd into neighbours, as a
            // small move does near a close wall): the old probe's cell facing the same way,
            // without the parallax, at half its weight (a frame's weight lost all of a still
            // probe's history wherever a pick moved by a pixel).
            uint same = screen_cell(screen_hemi_uv(float3(dot(centre_direction, qt), dot(centre_direction, qb), dot(centre_direction, qn))));
            if (dot(centre_direction, qn) > 0.0)
            {
                history = screen_previous_cells()[qi * SCREEN_CELLS + same];
                frames = float(old_frames) * 0.5;
            }
            else
            {
                history = all / float(screen_old_count);
                frames = min(float(old_frames), 1.0);
            }
        }
    }
    else
    {
        history = float4(screen_prior, SCREEN_SKY);
        frames = frame.gi_screen_params.z;
    }

    // 3. This frame's rays, guided: cell i gets 64 p_i of them (the floor or the ceiling, by
    // systematic sampling over the cells' running sum), p_i = (1 - g) / 64 + g L_i w_i / sum(L w)
    // from its history's luminance L_i and solid angle w_i (GI-1.0's and Lumen's guiding: a small
    // bright source's cells get many rays, every cell keeps some). Each cell still averages
    // uniform samples within itself, so the guide changes the noise, not the mean.
    float centre_weight = screen_cell_weight(centre);
    screen_guide[lane] = dot(history.rgb, float3(0.2126, 0.7152, 0.0722)) * centre_weight;
    GroupMemoryBarrierWithGroupSync();
    if (lane == 0)
    {
        float total = 0.0;
        for (uint i = 0; i < SCREEN_CELLS; i++)
        {
            total += screen_guide[i];
        }
        float guided = total > 1e-12 ? SCREEN_GUIDE : 0.0;
        float sum = 0.0;
        for (uint j = 0; j < SCREEN_CELLS; j++)
        {
            float pdf = (1.0 - guided) / float(SCREEN_CELLS) + guided * screen_guide[j] / max(total, 1e-12);
            screen_guide[j] = pdf;
            sum += pdf;
            screen_guide_sum[j] = sum;
        }
        screen_guide_sum[SCREEN_CELLS - 1] = 2.0;
    }
    GroupMemoryBarrierWithGroupSync();
    // A young probe traces more rounds of 64 (GI-1.0 gives new probes more of the frame's
    // rays): 4 with no history of its own, 2 under 8 frames. Rotating, a third of the view's
    // probes were under 24 frames old and their noise showed as blotches and shimmer.
    uint seq = screen_probes_frame();
    uint age = screen_old_count > 0 ? q.history : 0;
    uint rounds = age < 3 ? 4 : age < 8 ? 2 : 1;
    float4 rays = 0.0;
    float3 ray_toward = 0.0;
    float k = 0.0;
    for (uint round = 0; round < rounds; round++)
    {
        uint seq_r = seq * 4u + round;
        float u = (float(lane) + float(cache_mix(index ^ (seq_r * 0x9e3779b9u)) >> 8) / 16777216.0) / float(SCREEN_CELLS);
        uint ray_cell = 0;
        for (uint step = 32; step > 0; step >>= 1)
        {
            ray_cell += screen_guide_sum[ray_cell + step - 1] <= u ? step : 0;
        }
        // This ray's place among its cell's rays (they are consecutive lanes).
        uint first = ray_cell == 0 ? 0 : uint(ceil(screen_guide_sum[ray_cell - 1] * float(SCREEN_CELLS) - (u * float(SCREEN_CELLS) - float(lane))));
        uint nth = lane - min(first, lane);
        uint h = cache_mix(index * SCREEN_CELLS + ray_cell + 0x51f15e5u);
        uint sample_index = seq_r * 64u + nth;
        uint2 r2 = uint2(sample_index * 3242174889u + h, sample_index * 2447445413u + cache_mix(h));
        float2 jitter = float2(r2 >> 8) / 16777216.0;
        float3 l = screen_hemi_direction((float2(ray_cell % 8, ray_cell / 8) + jitter) / 8.0);
        float3 dir = normalize(t * l.x + b * l.y + n * l.z);
        float3 radiance = rt_sky_radiance(dir);
        float dist = SCREEN_SKY;
        if (rt_on())
        {
            float spread = sqrt(2.0 * PI / float(SCREEN_CELLS));
            RtHit hit = rt_trace(rt_offset(p.position, n), dir, 1e30, 0.0, spread);
            if (hit.hit)
            {
                dist = min(hit.t, SCREEN_SKY);
                RtTriangle tri = rt_triangle(hit.slot, hit.geometry, hit.primitive);
                RtSurface s = rt_surface(tri, hit.barycentrics, dir, hit.t * spread, 0.0);
                radiance = 0.0;
                if (s.front)
                {
                    RtRng rng = rt_rng(uint2(lane, index), seq_r, 0x53505242u);
                    cache_sampled = true;
                    cache_seed = cache_mix(index * 0x9e3779b9u ^ lane * 0x85ebca6bu ^ seq_r * 0xc2b2ae35u);
                    RtShaded o = rt_shade_surface(s, dir, frame.rt.w & 0xFF, true, rt_light_random(rng));
                    cache_sampled = false;
                    radiance = o.lit + o.emissive;
                }
            }
        }

        // The round's rays, summed per cell. The rays' cells rise with the lanes (u rises, the
        // running sum too): this cell's rays are the lanes from the first whose cell is not
        // below it to the first whose cell is above it.
        GroupMemoryBarrierWithGroupSync();
        screen_ray[lane] = float4(radiance, dist);
        screen_ray_direction[lane] = dir * dot(radiance, float3(0.2126, 0.7152, 0.0722));
        screen_ray_cell[lane] = ray_cell;
        GroupMemoryBarrierWithGroupSync();
        uint begin = 0;
        uint end = 0;
        for (uint step2 = 32; step2 > 0; step2 >>= 1)
        {
            begin += screen_ray_cell[begin + step2 - 1] < lane ? step2 : 0;
            end += screen_ray_cell[end + step2 - 1] <= lane ? step2 : 0;
        }
        begin += screen_ray_cell[begin] < lane ? 1 : 0;
        end += screen_ray_cell[end] <= lane ? 1 : 0;
        for (uint i = begin; i < end; i++)
        {
            rays += screen_ray[i];
            ray_toward += screen_ray_direction[i];
        }
        k += float(end - begin);
    }
    // 4. The blend: the radiance, the distance and the light's mean direction (weighted by
    // luminance). This cell's k rays count as k / (64 p) frames, so the history's weight in
    // frames, and with it how fast the cell follows a change, is the guide's no matter how
    // many rays it got (a young probe's extra rounds count as extra frames); a cell with none
    // this frame keeps its history.
    float alpha = k > 0.0 ? k / (frames * float(SCREEN_CELLS) * screen_guide[lane] + k) : 0.0;
    float4 value = lerp(history, rays / max(k, 1.0), alpha);
    float3 toward = history_direction * ((1.0 - alpha) * dot(history.rgb, float3(0.2126, 0.7152, 0.0722)))
        + ray_toward * (alpha / max(k, 1.0));
    float3 mean_direction = dot(toward, toward) > 1e-20 ? normalize(toward) : centre_direction;
    screen_cells()[index * SCREEN_CELLS + lane] = value;
    screen_directions()[index * SCREEN_CELLS + lane] = cache_pack_normal(mean_direction);
    if (lane == 0)
    {
        // The history counts frames' worth of rays: a young probe's extra rounds count.
        uint started = uint(frame.gi_screen_params.z) + rounds;
        probes[index].history = screen_old_count > 0 ? min(q.history + rounds, max_history) : started;
    }
}

// The spatial filter's neighbours: the probes in the 5 x 5 tiles around this one that share its
// plane (~0: none, the probe itself, or past the filter's radius).
groupshared uint screen_neighbours[25];

// How far a neighbour's sample may be from this probe's view of its hit point: Lumen's 10°.
static const float SCREEN_FILTER_ANGLE = 0.985;
// Neighbours' normals within about 25° of the probe's.
static const float SCREEN_FILTER_NORMAL = 0.9;
// Whether the filter runs (else each probe's irradiance comes from its own cells).
static const bool SCREEN_FILTER_ON = true;

// The screen probes' spatial filter (GI v2 step 2, after GI-1.0's probe filter and Lumen's
// angle test) and their irradiance, a group of 64 threads per probe, a thread per cell, after
// every probe is traced:
// 1. The probes of the 3 x 3 tiles around it (5 x 5 for a probe under 12 frames old, as SVGF
//    and ReBLUR widen their filters where the history is short) whose plane is within the cell
//    size of its and whose normal is within about 25°.
// 2. Each cell averages its own value with each neighbour's cell facing the same way, where
//    that neighbour's sample, seen from here (its hit point along its light's mean direction),
//    is within 10° of the neighbour's own direction (no parallax across a close wall or a
//    contact shadow). Each probe weighs by its history (frames' worth of rays): a new probe
//    leans on its older neighbours rather than on its own few rays. The temporal history
//    stays unfiltered.
// 3. The cells, weighted by solid angle, convolved with the cosine at each texel of the 6 x 6
//    irradiance map along their light's mean directions, not their centres: a small bright
//    source low in a cell near the horizon would otherwise count at the centre's larger cosine
//    (several times too much where an emitter lights a wall at a grazing angle). Each texel
//    holds the cosine-weighted mean radiance (normalized by the same sum over the centres), so
//    light from every direction alike gives the exact irradiance at any direction.
[numthreads(64, 1, 1)]
void screen_probe_filter(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint2 tiles = screen_tiles();
    uint index = group.x;
    if (index >= tiles.x * tiles.y)
    {
        return;
    }
    RWStructuredBuffer<GpuScreenProbe> probes = screen_probes();
    RWStructuredBuffer<float4> cells = screen_cells();
    RWStructuredBuffer<uint> directions = screen_directions();
    RWStructuredBuffer<float4> irradiance = screen_irradiance();
    GpuScreenProbe p = probes[index];
    if (p.depth <= 0.0)
    {
        if (lane < SCREEN_TEXELS)
        {
            irradiance[index * SCREEN_TEXELS + lane] = 0.0;
        }
        return;
    }
    float3 n = cache_unpack_normal(p.normal);
    float3 t;
    float3 b;
    screen_basis(n, t, b);
    float cell = screen_cell_size(p.position);

    // 1. The neighbours.
    int radius = p.history < 12 ? 2 : 1;
    if (lane < 25)
    {
        screen_neighbours[lane] = ~0u;
        int2 offset = int2(int(lane % 5) - 2, int(lane / 5) - 2);
        int2 tile = int2(index % tiles.x, index / tiles.x) + offset;
        if (SCREEN_FILTER_ON && lane != 12 && all(abs(offset) <= radius) && all(tile >= 0) && all(tile < int2(tiles)))
        {
            uint qi = uint(tile.y) * tiles.x + uint(tile.x);
            GpuScreenProbe q = probes[qi];
            if (q.depth > 0.0
                && abs(dot(q.position - p.position, n)) < cell
                && dot(n, cache_unpack_normal(q.normal)) > SCREEN_FILTER_NORMAL)
            {
                screen_neighbours[lane] = qi;
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // 2. The filter.
    float2 centre = screen_cell_uv(lane);
    float3 c = screen_hemi_direction(centre);
    float3 centre_direction = t * c.x + b * c.y + n * c.z;
    float4 own = cells[index * SCREEN_CELLS + lane];
    float3 own_direction = cache_unpack_normal(directions[index * SCREEN_CELLS + lane]);
    float own_weight = float(max(p.history, 1u));
    float3 sum = own.rgb * own_weight;
    float count = own_weight;
    for (uint k = 0; k < 25; k++)
    {
        uint qi = screen_neighbours[k];
        if (qi == ~0u)
        {
            continue;
        }
        GpuScreenProbe q = probes[qi];
        float3 qn = cache_unpack_normal(q.normal);
        float3 qt;
        float3 qb;
        screen_basis(qn, qt, qb);
        float z = dot(centre_direction, qn);
        if (z <= 0.0)
        {
            continue;
        }
        uint qc = qi * SCREEN_CELLS + screen_cell(screen_hemi_uv(float3(dot(centre_direction, qt), dot(centre_direction, qb), z)));
        float4 o = cells[qc];
        float3 od = cache_unpack_normal(directions[qc]);
        float3 to = q.position + od * o.w - p.position;
        float len = length(to);
        to = len > 0.0 ? to / len : od;
        if (dot(to, od) < SCREEN_FILTER_ANGLE || dot(to, n) <= 0.0)
        {
            continue;
        }
        float weight = float(max(q.history, 1u));
        sum += o.rgb * weight;
        count += weight;
    }

    // 3. The irradiance.
    screen_cell_light[lane] = float4(sum / count, screen_cell_weight(centre));
    screen_cell_direction[lane] = own_direction;
    screen_cell_centre[lane] = centre_direction;
    GroupMemoryBarrierWithGroupSync();
    if (lane < SCREEN_TEXELS)
    {
        float3 e = screen_texel_direction(lane);
        float3 facing = t * e.x + b * e.y + n * e.z;
        float3 sum = 0.0;
        float cosines = 0.0;
        for (uint i = 0; i < SCREEN_CELLS; i++)
        {
            float4 cl = screen_cell_light[i];
            sum += cl.rgb * (cl.w * max(dot(facing, screen_cell_direction[i]), 0.0));
            cosines += cl.w * max(dot(facing, screen_cell_centre[i]), 0.0);
        }
        irradiance[index * SCREEN_TEXELS + lane] = float4(sum / max(cosines, 1e-12), 0.0);
    }
}
