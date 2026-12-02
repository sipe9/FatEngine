// The GPU scene (fe_render::scene_gpu): delta upload, frustum culling into per-draw indexed
// indirect draws, and the instanced draw with simple material shading. Everything is
// bindless; `params` are root constants, `frame` the per-frame constants (root CBV b1).
//
// Draws: every submesh of every mesh is a draw (`GpuDraw`). Culling appends each visible instance to every draw of its mesh, at
// the draw's `visible_offset`, and counts it in that draw's `DrawArgs.instance_count`.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<SceneParams> params : register(b0);
ConstantBuffer<SceneFrame> frame : register(b1);

#include <Engine/Shaders/SceneShading.hlsli>
#include <Engine/Shaders/AtmosphereLuts.hlsli>

static const uint INSTANCE_ALIVE = 1;

// Scatter upload: instances[update.index] = update.
[numthreads(64, 1, 1)]
void scatter(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.update_count)
    {
        return;
    }
    StructuredBuffer<InstanceUpdate> updates = ResourceDescriptorHeap[params.updates];
    RWStructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    InstanceUpdate u = updates[params.update_first + id.x];
    GpuInstance i;
    i.transform = u.transform;
    i.color = u.color;
    i.bounds = u.bounds;
    i.mesh = u.mesh;
    i.flags = u.flags;
    i.reserved = uint2(0, 0);
    if (params.moved != 0)
    {
        // Shadow caching: the old and new bounds of what changed (radius < 0: nothing there).
        GpuInstance before = instances[u.index];
        bool was = (before.flags & INSTANCE_ALIVE) != 0;
        bool is = (i.flags & INSTANCE_ALIVE) != 0;
        // The transform, not the bounds: a mesh spinning in place keeps its bounding sphere.
        bool same = was && is && all(before.transform == i.transform) && before.mesh == i.mesh;
        RWStructuredBuffer<float4> moved = ResourceDescriptorHeap[params.moved];
        moved[id.x * 2] = was && !same ? before.bounds : float4(0, 0, 0, -1);
        moved[id.x * 2 + 1] = is && !same ? i.bounds : float4(0, 0, 0, -1);
    }
    instances[u.index] = i;
}

// Zeroes every slot of a new instance buffer (GPU memory starts undefined).
[numthreads(64, 1, 1)]
void clear(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.capacity)
    {
        return;
    }
    RWStructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuInstance zero = (GpuInstance)0;
    instances[id.x] = zero;
}

GpuDraw load_draw(uint draw)
{
    StructuredBuffer<GpuDraw> draws = ResourceDescriptorHeap[params.draws];
    return draws[draw];
}

// One thread per draw: an empty indexed draw. The base vertex is added in the vertex shader
// (SV_VertexID does not include it).
[numthreads(64, 1, 1)]
void cull_reset(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.draw_count)
    {
        return;
    }
    GpuDraw d = load_draw(id.x);
    RWStructuredBuffer<DrawArgs> args = ResourceDescriptorHeap[params.args];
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
    if (id.x >= params.slots)
    {
        return;
    }
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuInstance i = instances[id.x];
    if ((i.flags & INSTANCE_ALIVE) == 0 || i.mesh >= params.mesh_count || !sphere_visible(i.bounds))
    {
        return;
    }
    StructuredBuffer<GpuMesh> meshes = ResourceDescriptorHeap[params.meshes];
    RWStructuredBuffer<DrawArgs> args = ResourceDescriptorHeap[params.args];
    RWStructuredBuffer<uint> visible = ResourceDescriptorHeap[params.visible];
    GpuMesh m = meshes[i.mesh];
    for (uint k = 0; k < m.draw_count; k++)
    {
        uint draw = m.first_draw + k;
        uint slot;
        InterlockedAdd(args[draw].instance_count, 1, slot);
        visible[load_draw(draw).visible_offset + slot] = id.x;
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
};

VsOut vs(uint vertex : SV_VertexID, uint instance : SV_InstanceID)
{
    StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[params.vertices];
    StructuredBuffer<uint> visible = ResourceDescriptorHeap[params.visible];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuDraw d = load_draw(params.draw);
    GpuInstance inst = instances[visible[d.visible_offset + instance]];
    SceneVertex v = vertices[d.base_vertex + vertex];
    float3 world = mul(inst.transform, float4(v.position, 1.0));
    VsOut o;
    o.position = mul(frame.view_projection, float4(world, 1.0));
    o.world = world;
    // Uniform scale (fields, imported scenes) or near enough: the linear part keeps normals'
    // and tangents' directions.
    o.normal = mul((float3x3)inst.transform, v.normal);
    o.tangent = float4(mul((float3x3)inst.transform, v.tangent.xyz), v.tangent.w);
    o.uv = v.uv;
    o.color = inst.color.rgb;
    o.material = d.material;
    return o;
}

float3 linear_to_srgb(float3 c)
{
    c = saturate(c);
    return select(c <= 0.0031308, c * 12.92, 1.055 * pow(c, 1.0 / 2.4) - 0.055);
}

// The forward path's material shading (SceneShading.hlsli, implicit derivatives).
float4 ps(VsOut input) : SV_Target
{
    StructuredBuffer<GpuMaterial> materials = ResourceDescriptorHeap[params.materials];
    GpuMaterial m = materials[input.material];
    SurfaceUv uv = { input.uv, ddx(input.uv), ddy(input.uv) };
    // The geometric normal's derivatives (specular antialiasing), before any discard.
    float variance = normal_variance(ddx(input.normal), ddy(input.normal));
    // Virtual texture feedback for this pixel, if it is on this frame's pattern.
    vt_feedback_begin(uint2(input.position.xy), frame.vt.z, params.vt_stamps, params.vt_requests);
    float4 base = material_base<false>(m, input.color, uv);
    if (m.alpha_cutoff > 0.0 && base.a < m.alpha_cutoff)
    {
        discard;
    }
    // Linear HDR scene color; the resolve pass encodes it for the frame.
    // No sun shadows in the forward path (the virtual shadow map is the visibility path's).
    SunShadow none = { NO_TEXTURE, NO_TEXTURE, NO_TEXTURE };
    return float4(shade<false>(m, base, input.world, input.normal, input.tangent, uv, variance, input.position.xy, none), 1.0);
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

// Scene color (linear) → frame texture (sRGB-encoded, like the overlay drawn over it). The
// tonemapper goes here (M6); golden tests compare the linear input (D-024).
float4 resolve_ps(float4 position : SV_Position) : SV_Target
{
    Texture2D<float4> scene_color = ResourceDescriptorHeap[params.scene_color];
    float3 c = scene_color.Load(int3(position.xy, 0)).rgb;
    return float4(linear_to_srgb(c), 1.0);
}

// ---------------------------------------------------------------------------------------------
// Light culling (M6.3, SceneShading.hlsli): every frame, the local lights of each froxel.

// Lights a tile can hold after its frustum test (the rest are dropped: counted by
// `params.light_overflow`).
static const uint TILE_LIGHTS = 1024;

groupshared float4 g_tile_spheres[TILE_LIGHTS];
groupshared uint g_tile_index[TILE_LIGHTS];
groupshared uint g_tile_count;

// One thread: the index list's allocation counter, before `light_cull`.
[numthreads(1, 1, 1)]
void light_cull_reset(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> counter = ResourceDescriptorHeap[params.light_counter];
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
    RWStructuredBuffer<uint> counter = ResourceDescriptorHeap[params.light_counter];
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
    uint capacity = params.light_capacity;
    uint written = 0;
    RWStructuredBuffer<uint> list = ResourceDescriptorHeap[params.light_indices];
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
    RWStructuredBuffer<uint2> records = ResourceDescriptorHeap[params.light_records];
    records[(slice * tiles.y + group.y) * tiles.x + group.x] = uint2(offset, kept);
}
