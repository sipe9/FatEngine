// The visibility buffer path (fe_render::scene_gpu, M4.2; virtual-geometry.md, renderer.md):
// culling into a list of visible clusters, mesh-shader raster that writes
// (depth << 32 | cluster << 7 | triangle) with a 64-bit atomic max per pixel, and a compute
// material pass that rebuilds each pixel's triangle, its barycentrics and their screen
// derivatives, then shades with the scene materials.
//
// Regular meshes enter as chunks of at most 64 triangles (GpuChunk); virtual geometry clusters
// join the same list in M4.3. Reversed depth: nearer is larger, so the atomic max keeps the
// nearest surface without a depth buffer (alpha-tested pixels simply do not write).
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<VisParams> params : register(b0);
ConstantBuffer<SceneFrame> frame : register(b1);

#include <Engine/Shaders/SceneShading.hlsli>

static const uint INSTANCE_ALIVE = 1;
static const uint CHUNK_TRIANGLES = 64;
static const uint MESH_DISPATCH_WIDTH = 65535;

// Clears the visibility buffer (one thread per pixel) and the visible cluster count.
[numthreads(8, 8, 1)]
void vis_clear(uint3 id : SV_DispatchThreadID)
{
    if (all(id.xy == 0))
    {
        RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.cluster_count];
        count[0] = 0;
        count[1] = 0;
        count[2] = 1;
        count[3] = 1;
    }
    if (id.x >= (uint)frame.viewport.x || id.y >= (uint)frame.viewport.y)
    {
        return;
    }
    RWTexture2D<uint64_t> vis = ResourceDescriptorHeap[params.vis];
    vis[id.xy] = 0;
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

// One thread per instance slot: frustum test, then every chunk of its mesh goes to the visible
// cluster list (one atomic per instance). Visible instances are also counted per draw, as the
// forward path does (statistics).
[numthreads(64, 1, 1)]
void cull_clusters(uint3 id : SV_DispatchThreadID)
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
    GpuMesh m = meshes[i.mesh];
    for (uint k = 0; k < m.draw_count; k++)
    {
        InterlockedAdd(args[m.first_draw + k].instance_count, 1);
    }
    RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.cluster_count];
    RWStructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    uint first;
    InterlockedAdd(count[0], m.chunk_count, first);
    for (uint c = 0; c < m.chunk_count; c++)
    {
        uint slot = first + c;
        if (slot < params.cluster_capacity)
        {
            VisCluster v;
            v.instance = id.x;
            v.chunk = m.first_chunk + c;
            clusters[slot] = v;
        }
    }
}

// One thread: the mesh dispatch's group counts for the visible clusters (2D past 65,535).
[numthreads(1, 1, 1)]
void cluster_args(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.cluster_count];
    RWStructuredBuffer<uint> total = ResourceDescriptorHeap[params.cluster_total];
    uint n = min(count[0], params.cluster_capacity);
    count[0] = n;
    total[0] = n;
    count[1] = min(n, MESH_DISPATCH_WIDTH);
    count[2] = max((n + MESH_DISPATCH_WIDTH - 1) / MESH_DISPATCH_WIDTH, 1);
    count[3] = 1;
}

struct VisVertex
{
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};

struct VisPrimitive
{
    nointerpolation uint payload : PAYLOAD;
    nointerpolation uint material : MATERIAL;
};

// One group per visible cluster, one thread per triangle (three vertices each).
[outputtopology("triangle")]
[numthreads(64, 1, 1)]
void vis_ms(
    uint thread : SV_GroupThreadID,
    uint3 group : SV_GroupID,
    out vertices VisVertex verts[192],
    out indices uint3 tris[64],
    out primitives VisPrimitive prims[64])
{
    StructuredBuffer<uint> total = ResourceDescriptorHeap[params.cluster_total];
    uint cluster = group.y * MESH_DISPATCH_WIDTH + group.x;
    // The last row of a 2D dispatch can run past the list: those groups emit nothing.
    bool valid = cluster < total[0];
    StructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    StructuredBuffer<GpuChunk> chunks = ResourceDescriptorHeap[params.chunks];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    VisCluster v = clusters[valid ? cluster : 0];
    GpuChunk chunk = chunks[v.chunk];
    GpuInstance inst = instances[v.instance];
    uint triangles = valid ? min(chunk.triangle_count, CHUNK_TRIANGLES) : 0;
    SetMeshOutputCounts(triangles * 3, triangles);
    if (thread >= triangles)
    {
        return;
    }
    StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[params.vertices];
    StructuredBuffer<uint> indices = ResourceDescriptorHeap[params.indices];
    [unroll]
    for (uint k = 0; k < 3; k++)
    {
        uint index = indices[chunk.first_index + thread * 3 + k] + chunk.base_vertex;
        SceneVertex sv = vertices[index];
        float3 world = mul(inst.transform, float4(sv.position, 1.0));
        verts[thread * 3 + k].position = mul(frame.view_projection, float4(world, 1.0));
        verts[thread * 3 + k].uv = sv.uv;
    }
    tris[thread] = uint3(thread * 3, thread * 3 + 1, thread * 3 + 2);
    prims[thread].payload = (cluster << 7) | thread;
    prims[thread].material = chunk.material;
}

// Keeps the nearest surface per pixel: (depth bits << 32 | payload), largest wins.
void vis_ps(VisVertex v, VisPrimitive p)
{
    StructuredBuffer<GpuMaterial> materials = ResourceDescriptorHeap[params.materials];
    GpuMaterial m = materials[p.material];
    if (m.alpha_cutoff > 0.0)
    {
        SurfaceUv uv = { v.uv, float2(0.0, 0.0), float2(0.0, 0.0) };
        if (material_base<false>(m, float3(1.0, 1.0, 1.0), uv).a < m.alpha_cutoff)
        {
            return;
        }
    }
    RWTexture2D<uint64_t> vis = ResourceDescriptorHeap[params.vis];
    uint64_t value = ((uint64_t)asuint(v.position.z) << 32) | (uint64_t)p.payload;
    InterlockedMax(vis[uint2(v.position.xy)], value);
}

// The ray through pixel centre `pixel` (+ `offset`), from the camera.
float3 pixel_ray(float2 pixel)
{
    float2 ndc = float2(pixel.x * frame.viewport.z * 2.0 - 1.0, 1.0 - pixel.y * frame.viewport.w * 2.0);
    // Reversed depth: 1 is the near plane.
    float4 near = mul(frame.inverse_view_projection, float4(ndc, 1.0, 1.0));
    return normalize(near.xyz / near.w - frame.camera.xyz);
}

// Barycentrics (u for p1, v for p2) where `dir` from `origin` meets the triangle's plane
// (Möller–Trumbore, valid outside the triangle too: neighbouring pixels' derivatives).
float2 barycentrics(float3 origin, float3 dir, float3 p0, float3 p1, float3 p2)
{
    float3 e1 = p1 - p0;
    float3 e2 = p2 - p0;
    float3 pv = cross(dir, e2);
    float det = dot(e1, pv);
    float inv = abs(det) > 1e-20 ? 1.0 / det : 0.0;
    float3 tv = origin - p0;
    float u = dot(tv, pv) * inv;
    float3 qv = cross(tv, e1);
    float v = dot(dir, qv) * inv;
    return float2(u, v);
}

// One thread per pixel: background, or the visible triangle's material shaded.
[numthreads(8, 8, 1)]
void vis_shade(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= (uint)frame.viewport.x || id.y >= (uint)frame.viewport.y)
    {
        return;
    }
    RWTexture2D<float4> scene_color = ResourceDescriptorHeap[params.scene_color];
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    uint2 value = vis.Load(int3(id.xy, 0));
    if (value.y == 0)
    {
        scene_color[id.xy] = float4(frame.background.rgb, 1.0);
        return;
    }
    uint payload = value.x;
    uint cluster = payload >> 7;
    uint tri = payload & 127;
    StructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    StructuredBuffer<GpuChunk> chunks = ResourceDescriptorHeap[params.chunks];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[params.vertices];
    StructuredBuffer<uint> indices = ResourceDescriptorHeap[params.indices];
    StructuredBuffer<GpuMaterial> materials = ResourceDescriptorHeap[params.materials];
    VisCluster v = clusters[cluster];
    GpuChunk chunk = chunks[v.chunk];
    GpuInstance inst = instances[v.instance];
    SceneVertex sv[3];
    float3 p[3];
    [unroll]
    for (uint k = 0; k < 3; k++)
    {
        sv[k] = vertices[indices[chunk.first_index + tri * 3 + k] + chunk.base_vertex];
        p[k] = mul(inst.transform, float4(sv[k].position, 1.0));
    }
    float3 origin = frame.camera.xyz;
    float2 centre = float2(id.xy) + 0.5;
    float2 b = barycentrics(origin, pixel_ray(centre), p[0], p[1], p[2]);
    float2 bx = barycentrics(origin, pixel_ray(centre + float2(1.0, 0.0)), p[0], p[1], p[2]);
    float2 by = barycentrics(origin, pixel_ray(centre + float2(0.0, 1.0)), p[0], p[1], p[2]);
    float3 w = float3(1.0 - b.x - b.y, b.x, b.y);
    float3 wx = float3(1.0 - bx.x - bx.y, bx.x, bx.y);
    float3 wy = float3(1.0 - by.x - by.y, by.x, by.y);

    float2 uv0 = sv[0].uv * w.x + sv[1].uv * w.y + sv[2].uv * w.z;
    float2 uvx = sv[0].uv * wx.x + sv[1].uv * wx.y + sv[2].uv * wx.z;
    float2 uvy = sv[0].uv * wy.x + sv[1].uv * wy.y + sv[2].uv * wy.z;
    SurfaceUv uv = { uv0, uvx - uv0, uvy - uv0 };
    float3 world = p[0] * w.x + p[1] * w.y + p[2] * w.z;
    float3 normal = sv[0].normal * w.x + sv[1].normal * w.y + sv[2].normal * w.z;
    float4 tangent = sv[0].tangent * w.x + sv[1].tangent * w.y + sv[2].tangent * w.z;
    // Uniform scale: the linear part keeps normals' and tangents' directions.
    normal = mul((float3x3)inst.transform, normal);
    tangent = float4(mul((float3x3)inst.transform, tangent.xyz), sv[0].tangent.w);

    GpuMaterial m = materials[chunk.material];
    float4 base = material_base<true>(m, inst.color.rgb, uv);
    scene_color[id.xy] = float4(shade<true>(m, base, world, normal, tangent, uv), 1.0);
}
