// The visibility buffer path (fe_render::scene_gpu, M4.2–M4.3; virtual-geometry.md, renderer.md):
// culling into a list of visible clusters, mesh-shader raster that writes
// (depth << 32 | cluster << 7 | triangle) with a 64-bit atomic max per pixel, and a compute
// material pass that rebuilds each pixel's triangle, its barycentrics and their screen
// derivatives, then shades with the scene materials.
//
// Two kinds of clusters share the list (`VisCluster::chunk`):
// - chunks: at most 64 contiguous triangles of a regular mesh (GpuChunk, scene vertex/index
//   buffers);
// - virtual geometry clusters (bit 31 set; GpuVCluster): selected per instance from the mesh's
//   cluster-LOD DAG (`select_clusters`: draw a cluster if its own error projects within the
//   threshold and its parent's does not), decoded from the page buffer (fe_asset::vgeo).
// Reversed depth: nearer is larger, so the atomic max keeps the nearest surface without a depth
// buffer (alpha-tested pixels simply do not write).
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<VisParams> params : register(b0);
ConstantBuffer<SceneFrame> frame : register(b1);

#include <Engine/Shaders/SceneShading.hlsli>

static const uint INSTANCE_ALIVE = 1;
static const uint CHUNK_TRIANGLES = 64;
static const uint MESH_DISPATCH_WIDTH = 65535;
static const uint VGEO_CLUSTER = 0x80000000;
static const uint ATTR_TANGENTS = 1;
static const uint ATTR_UV0 = 2;
// Debug views (fe_render::scene_gpu::DebugView).
static const uint DEBUG_CLUSTERS = 1;
static const uint DEBUG_LEVELS = 2;
static const uint DEBUG_TRIANGLES = 3;

uint slots() { return frame.vis.x; }
uint mesh_count() { return frame.vis.y; }
uint cluster_capacity() { return frame.vis.z; }
uint vinstance_capacity() { return frame.vis.w; }

// Clears the visibility buffer (one thread per pixel) and the list counts.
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
        RWStructuredBuffer<uint> vcount = ResourceDescriptorHeap[params.vinstance_count];
        vcount[0] = 0;
        vcount[1] = 0;
        vcount[2] = 1;
        vcount[3] = 1;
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

void append_cluster(uint instance, uint chunk)
{
    RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.cluster_count];
    RWStructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    uint slot;
    InterlockedAdd(count[0], 1, slot);
    if (slot < cluster_capacity())
    {
        VisCluster v;
        v.instance = instance;
        v.chunk = chunk;
        clusters[slot] = v;
    }
}

// One thread per instance slot: frustum test; a regular mesh's chunks go to the visible cluster
// list (one atomic per instance), a virtual mesh's instance to the selection list. Visible
// instances are also counted per draw, as the forward path does (statistics).
[numthreads(64, 1, 1)]
void cull_clusters(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= slots())
    {
        return;
    }
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuInstance i = instances[id.x];
    if ((i.flags & INSTANCE_ALIVE) == 0 || i.mesh >= mesh_count() || !sphere_visible(i.bounds))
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
    if (m.vcluster_count > 0)
    {
        RWStructuredBuffer<uint> vcount = ResourceDescriptorHeap[params.vinstance_count];
        RWStructuredBuffer<uint> vinstances = ResourceDescriptorHeap[params.vinstances];
        uint slot;
        InterlockedAdd(vcount[0], 1, slot);
        if (slot < vinstance_capacity())
        {
            vinstances[slot + 1] = id.x;
        }
        return;
    }
    RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.cluster_count];
    RWStructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    uint first;
    InterlockedAdd(count[0], m.chunk_count, first);
    for (uint c = 0; c < m.chunk_count; c++)
    {
        uint slot = first + c;
        if (slot < cluster_capacity())
        {
            VisCluster v;
            v.instance = id.x;
            v.chunk = m.first_chunk + c;
            clusters[slot] = v;
        }
    }
}

// One thread: the selection dispatch's group counts (a group per virtual instance); the count
// also goes to element 0 of the instance list.
[numthreads(1, 1, 1)]
void vinstance_args(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> vcount = ResourceDescriptorHeap[params.vinstance_count];
    RWStructuredBuffer<uint> vinstances = ResourceDescriptorHeap[params.vinstances];
    uint n = min(vcount[0], vinstance_capacity());
    vcount[0] = n;
    // select_clusters reads the count beside the slots (its pass dispatches from `vcount`).
    vinstances[0] = n;
    vcount[1] = min(n, MESH_DISPATCH_WIDTH);
    vcount[2] = max((n + MESH_DISPATCH_WIDTH - 1) / MESH_DISPATCH_WIDTH, 1);
    vcount[3] = 1;
}

// `lod` (mesh-space sphere and error) projected to pixels for an instance.
float projected_error(float4 sphere, float error, float3x4 transform, float scale)
{
    float3 center = mul(transform, float4(sphere.xyz, 1.0));
    float distance = length(center - frame.camera.xyz) - sphere.w * scale;
    return error * scale / max(distance, 1e-6) * frame.lod.x;
}

// One group per visible virtual instance: every cluster of its mesh is tested (frustum, then the
// LOD rule) and the selected ones join the visible cluster list.
[numthreads(64, 1, 1)]
void select_clusters(uint3 group : SV_GroupID, uint thread : SV_GroupThreadID)
{
    StructuredBuffer<uint> vinstances = ResourceDescriptorHeap[params.vinstances];
    uint index = group.y * MESH_DISPATCH_WIDTH + group.x;
    if (index >= vinstances[0])
    {
        return;
    }
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    StructuredBuffer<GpuMesh> meshes = ResourceDescriptorHeap[params.meshes];
    StructuredBuffer<GpuVCluster> vclusters = ResourceDescriptorHeap[params.vclusters];
    uint slot = vinstances[index + 1];
    GpuInstance inst = instances[slot];
    GpuMesh m = meshes[inst.mesh];
    float3x4 t = inst.transform;
    // Uniform scale: the length of the first axis.
    float scale = length(float3(t[0][0], t[1][0], t[2][0]));
    float tau = frame.lod.y;
    for (uint c = thread; c < m.vcluster_count; c += 64)
    {
        GpuVCluster v = vclusters[m.first_vcluster + c];
        float own = projected_error(v.lod, v.lod_error, t, scale);
        bool parent_coarse = isinf(v.parent_error) || projected_error(v.parent_lod, v.parent_error, t, scale) > tau;
        if (own > tau || !parent_coarse)
        {
            continue;
        }
        float3 center = mul(t, float4(v.bounds.xyz, 1.0));
        if (!sphere_visible(float4(center, v.bounds.w * scale)))
        {
            continue;
        }
        append_cluster(slot, VGEO_CLUSTER | (m.first_vcluster + c));
    }
}

// One thread: the mesh dispatch's group counts for the visible clusters (2D past 65,535).
[numthreads(1, 1, 1)]
void cluster_args(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.cluster_count];
    RWStructuredBuffer<uint> total = ResourceDescriptorHeap[params.cluster_total];
    uint n = min(count[0], cluster_capacity());
    count[0] = n;
    total[0] = n;
    count[1] = min(n, MESH_DISPATCH_WIDTH);
    count[2] = max((n + MESH_DISPATCH_WIDTH - 1) / MESH_DISPATCH_WIDTH, 1);
    count[3] = 1;
}

// ---------------------------------------------------------------------------------------------
// Virtual geometry decoding (the layout of fe_asset::vgeo: positions bit-packed, octahedral
// normals and tangents, 16-bit UVs, 8-bit local indices; sections 4-byte aligned).

struct DecodedVertex
{
    float3 position;
    float3 normal;
    float4 tangent;
    float2 uv;
};

uint read_bits(ByteAddressBuffer pages, uint base, uint bit, uint count)
{
    if (count == 0)
    {
        return 0;
    }
    uint shift = bit & 31;
    uint2 w = pages.Load2(base + (bit >> 5) * 4);
    uint v = w.x >> shift;
    if (shift != 0)
    {
        v |= w.y << (32 - shift);
    }
    return count >= 32 ? v : v & ((1u << count) - 1);
}

float unsnorm(uint q, uint bits)
{
    int shift = 32 - bits;
    int s = ((int)(q << shift)) >> shift;
    return clamp((float)s / (float)((1u << (bits - 1)) - 1), -1.0, 1.0);
}

float3 oct_decode(float2 e)
{
    float z = 1.0 - abs(e.x) - abs(e.y);
    float x = e.x;
    float y = e.y;
    if (z < 0.0)
    {
        x = (1.0 - abs(e.y)) * (e.x < 0.0 ? -1.0 : 1.0);
        y = (1.0 - abs(e.x)) * (e.y < 0.0 ? -1.0 : 1.0);
    }
    return normalize(float3(x, y, z));
}

uint position_bits(GpuVCluster c)
{
    return (c.q_bits & 255) + ((c.q_bits >> 8) & 255) + ((c.q_bits >> 16) & 255);
}

uint positions_size(GpuVCluster c)
{
    return ((c.vertex_count * position_bits(c) + 7) / 8 + 3) & ~3u;
}

float3 vgeo_position(ByteAddressBuffer pages, GpuVCluster c, uint i)
{
    uint bx = c.q_bits & 255;
    uint by = (c.q_bits >> 8) & 255;
    uint bz = (c.q_bits >> 16) & 255;
    uint bit = i * (bx + by + bz);
    uint3 q = uint3(
        read_bits(pages, c.data_offset, bit, bx),
        read_bits(pages, c.data_offset, bit + bx, by),
        read_bits(pages, c.data_offset, bit + bx + by, bz));
    return c.origin + float3(c.q_min + q) * c.step;
}

DecodedVertex vgeo_vertex(ByteAddressBuffer pages, GpuVCluster c, uint i)
{
    DecodedVertex d;
    d.position = vgeo_position(pages, c, i);
    uint at = c.data_offset + positions_size(c);
    uint n = pages.Load(at + i * 4);
    d.normal = oct_decode(float2(unsnorm(n & 0xffff, 16), unsnorm(n >> 16, 16)));
    at += c.vertex_count * 4;
    d.tangent = float4(1.0, 0.0, 0.0, 1.0);
    if ((c.attributes & ATTR_TANGENTS) != 0)
    {
        uint w = pages.Load(at + i * 4);
        d.tangent = float4(oct_decode(float2(unsnorm(w & 0x7fff, 15), unsnorm((w >> 15) & 0x7fff, 15))), (w >> 31) != 0 ? -1.0 : 1.0);
        at += c.vertex_count * 4;
    }
    d.uv = float2(0.0, 0.0);
    if ((c.attributes & ATTR_UV0) != 0)
    {
        uint w = pages.Load(at + i * 4);
        d.uv = c.uv_min + float2(w & 0xffff, w >> 16) * c.uv_scale;
    }
    return d;
}

uint3 vgeo_triangle(ByteAddressBuffer pages, GpuVCluster c, uint t)
{
    uint streams = 1 + ((c.attributes & ATTR_TANGENTS) != 0 ? 1 : 0) + ((c.attributes & ATTR_UV0) != 0 ? 1 : 0);
    uint at = c.data_offset + positions_size(c) + c.vertex_count * 4 * streams;
    uint3 tri;
    [unroll]
    for (uint k = 0; k < 3; k++)
    {
        uint b = t * 3 + k;
        tri[k] = (pages.Load(at + (b & ~3u)) >> ((b & 3) * 8)) & 255;
    }
    return tri;
}

// ---------------------------------------------------------------------------------------------
// Raster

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

// One group per visible cluster. A chunk: one thread per triangle, three vertices each. A
// virtual cluster: one thread per vertex and per triangle (≤ 128 each).
[outputtopology("triangle")]
[numthreads(128, 1, 1)]
void vis_ms(
    uint thread : SV_GroupThreadID,
    uint3 group : SV_GroupID,
    out vertices VisVertex verts[256],
    out indices uint3 tris[128],
    out primitives VisPrimitive prims[128])
{
    StructuredBuffer<uint> total = ResourceDescriptorHeap[params.cluster_total];
    uint cluster = group.y * MESH_DISPATCH_WIDTH + group.x;
    // The last row of a 2D dispatch can run past the list: those groups emit nothing.
    bool valid = cluster < total[0];
    StructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    VisCluster v = clusters[valid ? cluster : 0];
    GpuInstance inst = instances[v.instance];
    bool virtual_cluster = (v.chunk & VGEO_CLUSTER) != 0;
    StructuredBuffer<GpuVCluster> vclusters = ResourceDescriptorHeap[params.vclusters];
    StructuredBuffer<GpuChunk> chunks = ResourceDescriptorHeap[params.chunks];
    GpuVCluster c = vclusters[virtual_cluster ? (v.chunk & ~VGEO_CLUSTER) : 0];
    GpuChunk chunk = chunks[virtual_cluster ? 0 : v.chunk];
    // Decode everything first, then declare the output counts once, then write: DXC requires
    // SetMeshOutputCounts to dominate every output write, which it fails to see through the
    // inlined decoders.
    uint vertex_count = 0;
    uint triangle_count = 0;
    // This thread's vertices: one (virtual cluster) or three (chunk triangle) from `vbase`.
    float4 pos[3] = { float4(0, 0, 0, 1), float4(0, 0, 0, 1), float4(0, 0, 0, 1) };
    float2 uv[3] = { float2(0, 0), float2(0, 0), float2(0, 0) };
    uint vbase = 0;
    uint vn = 0;
    uint3 tri = uint3(0, 0, 0);
    uint material = 0;
    if (valid && virtual_cluster)
    {
        ByteAddressBuffer pages = ResourceDescriptorHeap[params.pages];
        vertex_count = min(c.vertex_count, 128u);
        triangle_count = min(c.triangle_count, 128u);
        material = c.material;
        if (thread < vertex_count)
        {
            DecodedVertex d = vgeo_vertex(pages, c, thread);
            float3 world = mul(inst.transform, float4(d.position, 1.0));
            pos[0] = mul(frame.view_projection, float4(world, 1.0));
            uv[0] = d.uv;
            vbase = thread;
            vn = 1;
        }
        if (thread < triangle_count)
        {
            tri = vgeo_triangle(pages, c, thread);
        }
    }
    else if (valid)
    {
        triangle_count = min(chunk.triangle_count, CHUNK_TRIANGLES);
        vertex_count = triangle_count * 3;
        material = chunk.material;
        if (thread < triangle_count)
        {
            StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[params.vertices];
            StructuredBuffer<uint> indices = ResourceDescriptorHeap[params.indices];
            [unroll]
            for (uint k = 0; k < 3; k++)
            {
                uint index = indices[chunk.first_index + thread * 3 + k] + chunk.base_vertex;
                SceneVertex sv = vertices[index];
                float3 world = mul(inst.transform, float4(sv.position, 1.0));
                pos[k] = mul(frame.view_projection, float4(world, 1.0));
                uv[k] = sv.uv;
            }
            vbase = thread * 3;
            vn = 3;
            tri = uint3(thread * 3, thread * 3 + 1, thread * 3 + 2);
        }
    }
    SetMeshOutputCounts(vertex_count, triangle_count);
    [unroll]
    for (uint k = 0; k < 3; k++)
    {
        if (k < vn)
        {
            verts[vbase + k].position = pos[k];
            verts[vbase + k].uv = uv[k];
        }
    }
    if (thread < triangle_count)
    {
        tris[thread] = tri;
        prims[thread].payload = (cluster << 7) | thread;
        prims[thread].material = material;
    }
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

// ---------------------------------------------------------------------------------------------
// Material pass

// The ray through pixel position `pixel`, from the camera.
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

float3 hash_color(uint x)
{
    x ^= x >> 16;
    x *= 0x7feb352d;
    x ^= x >> 15;
    x *= 0x846ca68b;
    x ^= x >> 16;
    return float3(x & 255, (x >> 8) & 255, (x >> 16) & 255) / 255.0 * 0.8 + 0.2;
}

float3 level_color(uint level)
{
    static const float3 colors[8] = {
        float3(0.9, 0.2, 0.2), float3(0.95, 0.6, 0.15), float3(0.9, 0.9, 0.2), float3(0.3, 0.85, 0.3),
        float3(0.2, 0.8, 0.85), float3(0.25, 0.4, 0.95), float3(0.65, 0.3, 0.9), float3(0.9, 0.9, 0.9) };
    return colors[min(level, 7u)];
}

// One thread per pixel: background, or the visible triangle's material shaded (or a debug view).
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
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    VisCluster v = clusters[cluster];
    GpuInstance inst = instances[v.instance];

    float3 p[3];
    float3 n[3];
    float4 t[3];
    float2 uvs[3];
    uint material;
    uint level = 0;
    if ((v.chunk & VGEO_CLUSTER) != 0)
    {
        StructuredBuffer<GpuVCluster> vclusters = ResourceDescriptorHeap[params.vclusters];
        ByteAddressBuffer pages = ResourceDescriptorHeap[params.pages];
        GpuVCluster c = vclusters[v.chunk & ~VGEO_CLUSTER];
        uint3 corners = vgeo_triangle(pages, c, tri);
        [unroll]
        for (uint k = 0; k < 3; k++)
        {
            DecodedVertex d = vgeo_vertex(pages, c, corners[k]);
            p[k] = d.position;
            n[k] = d.normal;
            t[k] = d.tangent;
            uvs[k] = d.uv;
        }
        material = c.material;
        level = c.level;
    }
    else
    {
        StructuredBuffer<GpuChunk> chunks = ResourceDescriptorHeap[params.chunks];
        StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[params.vertices];
        StructuredBuffer<uint> indices = ResourceDescriptorHeap[params.indices];
        GpuChunk chunk = chunks[v.chunk];
        [unroll]
        for (uint k = 0; k < 3; k++)
        {
            SceneVertex sv = vertices[indices[chunk.first_index + tri * 3 + k] + chunk.base_vertex];
            p[k] = sv.position;
            n[k] = sv.normal;
            t[k] = sv.tangent;
            uvs[k] = sv.uv;
        }
        material = chunk.material;
    }
    [unroll]
    for (uint k = 0; k < 3; k++)
    {
        p[k] = mul(inst.transform, float4(p[k], 1.0));
    }
    float3 origin = frame.camera.xyz;
    float2 centre = float2(id.xy) + 0.5;
    float2 b = barycentrics(origin, pixel_ray(centre), p[0], p[1], p[2]);
    float2 bx = barycentrics(origin, pixel_ray(centre + float2(1.0, 0.0)), p[0], p[1], p[2]);
    float2 by = barycentrics(origin, pixel_ray(centre + float2(0.0, 1.0)), p[0], p[1], p[2]);
    float3 w = float3(1.0 - b.x - b.y, b.x, b.y);
    float3 wx = float3(1.0 - bx.x - bx.y, bx.x, bx.y);
    float3 wy = float3(1.0 - by.x - by.y, by.x, by.y);

    float2 uv0 = uvs[0] * w.x + uvs[1] * w.y + uvs[2] * w.z;
    float2 uvx = uvs[0] * wx.x + uvs[1] * wx.y + uvs[2] * wx.z;
    float2 uvy = uvs[0] * wy.x + uvs[1] * wy.y + uvs[2] * wy.z;
    SurfaceUv uv = { uv0, uvx - uv0, uvy - uv0 };
    float3 world = p[0] * w.x + p[1] * w.y + p[2] * w.z;
    float3 normal = n[0] * w.x + n[1] * w.y + n[2] * w.z;
    float4 tangent = t[0] * w.x + t[1] * w.y + t[2] * w.z;
    // Uniform scale: the linear part keeps normals' and tangents' directions.
    normal = mul((float3x3)inst.transform, normal);
    tangent = float4(mul((float3x3)inst.transform, tangent.xyz), t[0].w);

    uint debug = frame.debug.x;
    if (debug != 0)
    {
        // Stable per object and cluster (the list order changes every frame).
        uint key = v.instance * 2654435761u ^ v.chunk;
        float3 color = debug == DEBUG_LEVELS ? level_color(level)
            : debug == DEBUG_TRIANGLES ? hash_color(key * 131u + tri)
            : hash_color(key);
        float ndl = saturate(dot(normalize(normal), frame.light.xyz));
        scene_color[id.xy] = float4(color * (0.35 + 0.65 * ndl), 1.0);
        return;
    }
    StructuredBuffer<GpuMaterial> materials = ResourceDescriptorHeap[params.materials];
    GpuMaterial m = materials[material];
    float4 base = material_base<true>(m, inst.color.rgb, uv);
    scene_color[id.xy] = float4(shade<true>(m, base, world, normal, tangent, uv), 1.0);
}
