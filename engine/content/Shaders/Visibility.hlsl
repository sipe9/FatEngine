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
//
// Two-pass occlusion (M4.4): pass 1 tests instances and virtual clusters against the previous
// frame's HZB (a min-depth pyramid: the farthest depth under each texel) projected with the
// previous camera, draws what is visible and lists what is not; the HZB is rebuilt from this
// frame's depth; pass 2 re-tests the lists against it and draws what became visible. Both
// passes append to one visible cluster list; each raster draws its own range of it.
//
// Software raster (M4.5): a cluster whose screen rectangle is at most `frame.lod.z` pixels
// (and whose material is not alpha tested) goes to the list's second region, from element
// `cluster_capacity()`, and a compute rasterizer draws it into the same visibility buffer with
// the same rules as the hardware (8-bit subpixel snapping, top-left fill rule, back faces
// culled). Payloads index the whole list, so shading does not tell the two apart.
//
// Streaming (M4.6): a virtual cluster's page may not be resident. The page table maps global
// pages to byte offsets in the page buffer; selection refines a group (draws its members
// instead of its outputs) only if the group is resident, so the nearest resident ancestors
// stand in for what is still streaming, crack free. Selection touches the page of every
// cluster it would draw with every page resident, and of every cluster it draws, into a
// request list the CPU reads back (fe_render::vgeo_stream).
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<VisParams> params : register(b0);
ConstantBuffer<SceneFrame> frame : register(b1);

#include <Engine/Shaders/SceneShading.hlsli>
#include <Engine/Shaders/VGeo.hlsli>

static const uint INSTANCE_ALIVE = 1;
static const uint CHUNK_TRIANGLES = 64;
static const uint MESH_DISPATCH_WIDTH = 65535;
// Debug views (fe_render::scene_gpu::DebugView).
static const uint DEBUG_CLUSTERS = 1;
static const uint DEBUG_LEVELS = 2;
static const uint DEBUG_TRIANGLES = 3;
static const uint DEBUG_RASTER = 4;
// Virtual texture views (M5.6): the level samples want; how far below it they had to fall back.
static const uint DEBUG_VT_MIP = 5;
static const uint DEBUG_VT_RESIDENCY = 6;
static const uint DEBUG_LIGHTS = 7;
static const uint DEBUG_VSM_LEVELS = 8;
// GI v2 step 2 (fe_render::scene_gpu::DebugView::ScreenProbes): the screen probes and which
// light each pixel's gather found (`vis_gi_gather` writes the colours, `vis_shade` shows them).
static const uint DEBUG_SCREEN_PROBES = 13;
// Software raster: the largest cluster on screen, in pixels (it keeps the rasterizer's edge
// functions within 32 bits), and the subpixel precision (8 bits, as the hardware).
static const float SOFTWARE_LIMIT = 64.0;
static const int SUBPIXEL = 256;

static const uint NO_NODE = 0xFFFFFFFF;
// Shading bins (see `vis_classify`).
static const uint BIN_BACKGROUND = 0;
static const uint BIN_STANDARD = 1;
static const uint BIN_UNLIT = 2;
static const uint BIN_COAT = 3;
static const uint BIN_COUNT = 4;
// A bin's dispatch is this many groups wide when its tiles exceed one row's 65,535.
static const uint BIN_ROW = 1024;
static const uint HZB_OCCLUSION = 1;
static const uint HZB_PREVIOUS = 2;
// BVH traversal queue per frontier (meshes with wider BVH levels walk every cluster).
static const uint QUEUE = 1024;

uint slots() { return frame.vis.x; }
uint mesh_count() { return frame.vis.y; }
uint cluster_capacity() { return frame.vis.z; }
uint vinstance_capacity() { return frame.vis.w; }
// The software region of the visible cluster list starts here.
uint software_base() { return cluster_capacity(); }
uint stream_frame() { return frame.debug.y; }
uint request_capacity() { return frame.debug.z; }

// A virtual cluster with its data offset resolved through the page table (drawn clusters'
// pages are always resident).
GpuVCluster load_vcluster(uint index)
{
    StructuredBuffer<GpuVCluster> vclusters = ResourceDescriptorHeap[params.vclusters];
    StructuredBuffer<uint> table = ResourceDescriptorHeap[params.page_table];
    GpuVCluster c = vclusters[index];
    c.data_offset += table[c.page];
    return c;
}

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
        count[4] = 0;
        count[5] = 0;
        count[6] = 1;
        count[7] = 1;
        RWStructuredBuffer<uint> vcount = ResourceDescriptorHeap[params.vinstance_count];
        vcount[0] = 0;
        vcount[1] = 0;
        vcount[2] = 1;
        vcount[3] = 1;
        RWStructuredBuffer<uint> hidden = ResourceDescriptorHeap[params.occluded_instances];
        hidden[0] = 0;
        RWStructuredBuffer<VisCluster> occluded_clusters = ResourceDescriptorHeap[params.occluded_clusters];
        VisCluster none;
        none.instance = 0;
        none.chunk = 0;
        occluded_clusters[0] = none;
        RWStructuredBuffer<uint> total = ResourceDescriptorHeap[params.cluster_total];
        total[0] = 0;
        total[1] = 0;
        total[2] = 0;
        total[3] = 0;
        RWStructuredBuffer<uint> requests = ResourceDescriptorHeap[params.page_requests];
        requests[0] = 0;
    }
    if (id.y == 0 && id.x < BIN_COUNT)
    {
        // The shading bins' tile counts (`vis_classify`), when shading uses bins.
        if (frame.bins.w != 0)
        {
            RWStructuredBuffer<uint> bins = ResourceDescriptorHeap[frame.bins.x];
            bins[id.x * 4 + 3] = 0;
        }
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

// ---------------------------------------------------------------------------------------------
// Hierarchical depth (HZB)

uint2 hzb_size(uint level)
{
    uint2 size = frame.hzb.xy;
    for (uint l = 0; l < level; l++)
    {
        size = max((size + 1) / 2, uint2(1, 1));
    }
    return size;
}

uint hzb_offset(uint level)
{
    uint4 o = level < 4 ? frame.hzb_offsets0 : level < 8 ? frame.hzb_offsets1 : level < 12 ? frame.hzb_offsets2 : frame.hzb_offsets3;
    return o[level % 4];
}

// Whether the sphere is hidden behind the depth in the HZB: its nearest depth (over its
// bounding box's corners, projected with the previous camera in pass 1) is farther than the
// farthest depth under its screen rectangle. Conservative: anything uncertain is visible.
bool occluded(float3 center, float radius, bool previous)
{
    uint flags = frame.hzb.w;
    if ((flags & HZB_OCCLUSION) == 0 || (previous && (flags & HZB_PREVIOUS) == 0))
    {
        return false;
    }
    float4x4 vp = previous ? frame.prev_view_projection : frame.view_projection;
    float2 lo = float2(1e30, 1e30);
    float2 hi = float2(-1e30, -1e30);
    float nearest = 0.0;
    [unroll]
    for (uint k = 0; k < 8; k++)
    {
        float3 corner = center + radius * float3((k & 1) ? 1.0 : -1.0, (k & 2) ? 1.0 : -1.0, (k & 4) ? 1.0 : -1.0);
        float4 c = mul(vp, float4(corner, 1.0));
        if (c.w <= 1e-5)
        {
            return false; // crosses the camera plane
        }
        float3 ndc = c.xyz / c.w;
        lo = min(lo, ndc.xy);
        hi = max(hi, ndc.xy);
        nearest = max(nearest, ndc.z);
    }
    // Screen pixels (y down), clamped to the screen.
    float2 screen = frame.viewport.xy;
    float2 p0 = clamp(float2(lo.x * 0.5 + 0.5, 0.5 - hi.y * 0.5) * screen, 0.0, screen - 1.0);
    float2 p1 = clamp(float2(hi.x * 0.5 + 0.5, 0.5 - lo.y * 0.5) * screen, 0.0, screen - 1.0);
    // Level 0 texels cover 2 × 2 pixels; pick the level where the rectangle spans ≤ 2 texels.
    uint2 t0 = uint2(p0) / 2;
    uint2 t1 = uint2(p1) / 2;
    uint levels = frame.hzb.z;
    uint level = 0;
    while (level + 1 < levels && any((t1 >> level) - (t0 >> level) > 1))
    {
        level++;
    }
    uint2 size = hzb_size(level);
    uint2 a = min(t0 >> level, size - 1);
    uint2 b = min(t1 >> level, size - 1);
    StructuredBuffer<float> hzb = ResourceDescriptorHeap[params.hzb];
    uint base = hzb_offset(level);
    float farthest = min(min(hzb[base + a.y * size.x + a.x], hzb[base + a.y * size.x + b.x]),
                         min(hzb[base + b.y * size.x + a.x], hzb[base + b.y * size.x + b.x]));
    return nearest < farthest;
}

// One HZB level per dispatch (`params.hzb_level`): level 0 from the visibility buffer's depth,
// the others from the level below. A texel holds the minimum (farthest, reversed depth) of its
// 2 × 2 sources, and of a third row or column at an odd-sized edge.
[numthreads(8, 8, 1)]
void hzb_build(uint3 id : SV_DispatchThreadID)
{
    uint level = params.hzb_level;
    uint2 size = hzb_size(level);
    if (any(id.xy >= size))
    {
        return;
    }
    RWStructuredBuffer<float> hzb = ResourceDescriptorHeap[params.hzb];
    uint2 source = level == 0 ? uint2(frame.viewport.xy) : hzb_size(level - 1);
    uint2 extra = uint2(
        (source.x & 1) != 0 && id.x == size.x - 1 ? 3 : 2,
        (source.y & 1) != 0 && id.y == size.y - 1 ? 3 : 2);
    float m = 1e30;
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    uint below = level == 0 ? 0 : hzb_offset(level - 1);
    for (uint y = 0; y < extra.y; y++)
    {
        for (uint x = 0; x < extra.x; x++)
        {
            uint2 s = min(id.xy * 2 + uint2(x, y), source - 1);
            float d = level == 0 ? asfloat(vis.Load(int3(s, 0)).y) : hzb[below + s.y * source.x + s.x];
            m = min(m, d);
        }
    }
    hzb[hzb_offset(level) + id.y * size.x + id.x] = m;
}

// One thread, between the passes: the second pass's dispatches over the occluded lists, and
// the virtual instance list emptied for the second pass's selection.
[numthreads(1, 1, 1)]
void occlusion_args(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> hidden = ResourceDescriptorHeap[params.occluded_instances];
    RWStructuredBuffer<VisCluster> occluded_clusters = ResourceDescriptorHeap[params.occluded_clusters];
    RWStructuredBuffer<uint> args = ResourceDescriptorHeap[params.occlusion_args];
    RWStructuredBuffer<uint> vcount = ResourceDescriptorHeap[params.vinstance_count];
    uint instances = min(hidden[0], slots());
    hidden[0] = instances;
    uint clusters = min(occluded_clusters[0].instance, cluster_capacity());
    VisCluster head = occluded_clusters[0];
    head.instance = clusters;
    occluded_clusters[0] = head;
    args[0] = (instances + 63) / 64;
    args[1] = 1;
    args[2] = 1;
    args[4] = (clusters + 63) / 64;
    args[5] = 1;
    args[6] = 1;
    vcount[0] = 0;
}

// Whether a sphere is small enough on screen for the software rasterizer: the screen rectangle
// of its bounding box (holding every point inside, as all corners are in front of the camera)
// is at most `frame.lod.z` pixels wide and high. Off when that is 0.
bool small_on_screen(float3 center, float radius)
{
    float limit = min(frame.lod.z, SOFTWARE_LIMIT);
    if (limit <= 0.0)
    {
        return false;
    }
    float2 lo = float2(1e30, 1e30);
    float2 hi = float2(-1e30, -1e30);
    [unroll]
    for (uint k = 0; k < 8; k++)
    {
        float3 corner = center + radius * float3((k & 1) ? 1.0 : -1.0, (k & 2) ? 1.0 : -1.0, (k & 4) ? 1.0 : -1.0);
        float4 c = mul(frame.view_projection, float4(corner, 1.0));
        if (c.w <= 1e-5)
        {
            return false;
        }
        lo = min(lo, c.xy / c.w);
        hi = max(hi, c.xy / c.w);
    }
    float2 extent = (hi - lo) * 0.5 * frame.viewport.xy;
    return max(extent.x, extent.y) <= limit;
}

// Alpha-tested materials stay on the hardware rasterizer (its pixel shader samples them):
// `material` as instance `inst` renders it.
bool alpha_tested(GpuInstance inst, uint material)
{
    ByteAddressBuffer materials = ResourceDescriptorHeap[params.materials];
    return material_masked(materials, instance_material(materials, inst, material));
}

// Appends to the hardware region of the visible cluster list, or the software one.
void append_cluster(uint instance, uint chunk, bool software)
{
    RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.cluster_count];
    RWStructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    uint slot;
    InterlockedAdd(count[software ? 4 : 0], 1, slot);
    if (slot < cluster_capacity())
    {
        VisCluster v;
        v.instance = instance;
        v.chunk = chunk;
        clusters[(software ? software_base() : 0) + slot] = v;
    }
}

// One thread per instance slot: frustum test; a regular mesh's chunks go to the visible cluster
// list (one atomic per region and instance; an instance small on screen sends its chunks to the
// software region), a virtual mesh's instance to the selection list. Visible instances are also
// counted per draw, as the forward path does (statistics).
[numthreads(64, 1, 1)]
void cull_clusters(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> hidden = ResourceDescriptorHeap[params.occluded_instances];
    uint slot = id.x;
    if (params.pass == 2)
    {
        // The instances pass 1 found occluded.
        if (id.x >= hidden[0])
        {
            return;
        }
        slot = hidden[id.x + 1];
    }
    else if (id.x >= slots())
    {
        return;
    }
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuInstance i = instances[slot];
    if ((i.flags & INSTANCE_ALIVE) == 0 || i.mesh >= mesh_count() || !sphere_visible(i.bounds))
    {
        return;
    }
    if (occluded(i.bounds.xyz, i.bounds.w, params.pass == 1))
    {
        if (params.pass == 1)
        {
            uint at;
            InterlockedAdd(hidden[0], 1, at);
            if (at < slots())
            {
                hidden[at + 1] = slot;
            }
        }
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
        uint at;
        InterlockedAdd(vcount[0], 1, at);
        if (at < vinstance_capacity())
        {
            vinstances[at + 1] = slot;
        }
        return;
    }
    RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.cluster_count];
    RWStructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    StructuredBuffer<GpuChunk> chunks = ResourceDescriptorHeap[params.chunks];
    bool small = small_on_screen(i.bounds.xyz, i.bounds.w);
    uint software = 0;
    if (small)
    {
        for (uint c = 0; c < m.chunk_count; c++)
        {
            software += alpha_tested(i, chunks[m.first_chunk + c].material) ? 0 : 1;
        }
    }
    uint hardware = m.chunk_count - software;
    uint first_hardware = 0;
    uint first_software = 0;
    if (hardware > 0)
    {
        InterlockedAdd(count[0], hardware, first_hardware);
    }
    if (software > 0)
    {
        InterlockedAdd(count[4], software, first_software);
    }
    for (uint k = 0; k < m.chunk_count; k++)
    {
        uint chunk = m.first_chunk + k;
        bool sw = small && !alpha_tested(i, chunks[chunk].material);
        uint at = sw ? first_software++ : first_hardware++;
        if (at < cluster_capacity())
        {
            VisCluster v;
            v.instance = slot;
            v.chunk = chunk;
            clusters[(sw ? software_base() : 0) + at] = v;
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

// No group (NO_NODE) reads out of bounds: 0.
bool group_resident(uint group)
{
    StructuredBuffer<uint> resident = ResourceDescriptorHeap[params.group_resident];
    return resident[group] != 0;
}

// Marks a page used this frame; the first touch appends it to the request list.
void touch_page(uint page)
{
    RWStructuredBuffer<uint> stamps = ResourceDescriptorHeap[params.page_stamps];
    uint previous;
    InterlockedExchange(stamps[page], stream_frame(), previous);
    if (previous != stream_frame())
    {
        RWStructuredBuffer<uint> requests = ResourceDescriptorHeap[params.page_requests];
        uint at;
        InterlockedAdd(requests[0], 1, at);
        if (at < request_capacity())
        {
            requests[at + 1] = page;
        }
    }
}

// One cluster of a selected instance: the LOD rule (refining only resident groups), the
// frustum, page requests, then occlusion (pass 1: listed for pass 2 when hidden; pass 2:
// dropped).
void test_cluster(uint slot, uint c, float3x4 t, float scale, float tau)
{
    StructuredBuffer<GpuVCluster> vclusters = ResourceDescriptorHeap[params.vclusters];
    GpuVCluster v = vclusters[c];
    bool own_fine = projected_error(v.lod, v.lod_error, t, scale) <= tau;
    bool parent_coarse = isinf(v.parent_error) || projected_error(v.parent_lod, v.parent_error, t, scale) > tau;
    // What every page resident would draw, and what the resident pages allow: refine the group
    // that produced this cluster only if it is resident, draw this cluster only if its own
    // group is refined (or it is a root).
    // Both loads happen unconditionally and combine without short-circuits (WARP hangs on this
    // loop when a load sits in a short-circuited branch).
    bool producer_resident = group_resident(v.producer);
    bool group_in = group_resident(v.group);
    bool ideal = and(own_fine, parent_coarse);
    bool draw = and(or(own_fine, !producer_resident),
        or(isinf(v.parent_error), and(parent_coarse, group_in)));
    if (!ideal && !draw)
    {
        return;
    }
    float3 center = mul(t, float4(v.bounds.xyz, 1.0));
    float radius = v.bounds.w * scale;
    if (!sphere_visible(float4(center, radius)))
    {
        return;
    }
    touch_page(v.page);
    if (!draw)
    {
        return;
    }
    if (occluded(center, radius, params.pass == 1))
    {
        if (params.pass == 1)
        {
            RWStructuredBuffer<VisCluster> list = ResourceDescriptorHeap[params.occluded_clusters];
            uint at;
            InterlockedAdd(list[0].instance, 1, at);
            if (at < cluster_capacity())
            {
                VisCluster e;
                e.instance = slot;
                e.chunk = c;
                list[at + 1] = e;
            }
        }
        return;
    }
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    append_cluster(slot, VGEO_CLUSTER | c, small_on_screen(center, radius) && !alpha_tested(instances[slot], v.material));
}

groupshared uint g_queue[2][QUEUE];
groupshared uint g_count[2];

// One group per visible virtual instance: its mesh's BVH is walked breadth first (frontiers in
// group memory). A node is skipped when its culling sphere is outside the frustum or its
// parents' error already projects within the threshold (nothing below could be selected);
// a leaf's clusters are tested. Meshes whose widest BVH level does not fit the queue test every
// cluster instead: the same result.
[numthreads(64, 1, 1)]
void select_clusters(uint3 group : SV_GroupID, uint thread : SV_GroupThreadID)
{
    StructuredBuffer<uint> vinstances = ResourceDescriptorHeap[params.vinstances];
    uint index = group.y * MESH_DISPATCH_WIDTH + group.x;
    // Uniform per group: every thread leaves, or none does.
    if (index >= vinstances[0])
    {
        return;
    }
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    StructuredBuffer<GpuMesh> meshes = ResourceDescriptorHeap[params.meshes];
    uint slot = vinstances[index + 1];
    GpuInstance inst = instances[slot];
    GpuMesh m = meshes[inst.mesh];
    float3x4 t = inst.transform;
    // Uniform scale: the length of the first axis.
    float scale = length(float3(t[0][0], t[1][0], t[2][0]));
    float tau = frame.lod.y;
    if (m.bvh_frontier == 0 || m.bvh_frontier > QUEUE)
    {
        for (uint c = thread; c < m.vcluster_count; c += 64)
        {
            test_cluster(slot, m.first_vcluster + c, t, scale, tau);
        }
        return;
    }
    StructuredBuffer<GpuBvhNode> nodes = ResourceDescriptorHeap[params.bvh_nodes];
    StructuredBuffer<uint> leaf_clusters = ResourceDescriptorHeap[params.bvh_clusters];
    if (thread == 0)
    {
        g_queue[0][0] = m.first_bvh_node;
        g_count[0] = 1;
        g_count[1] = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    uint cur = 0;
    for (uint depth = 0; depth < 64; depth++)
    {
        uint n = g_count[cur];
        if (n == 0)
        {
            break;
        }
        for (uint i = thread; i < n; i += 64)
        {
            GpuBvhNode node = nodes[g_queue[cur][i]];
            float3 center = mul(t, float4(node.bounds.xyz, 1.0));
            if (!sphere_visible(float4(center, node.bounds.w * scale)))
            {
                continue;
            }
            if (!isinf(node.lod_error) && projected_error(node.lod, node.lod_error, t, scale) <= tau)
            {
                continue;
            }
            if (node.cluster_count > 0)
            {
                for (uint k = 0; k < node.cluster_count; k++)
                {
                    test_cluster(slot, leaf_clusters[node.first_cluster + k], t, scale, tau);
                }
            }
            else
            {
                [unroll]
                for (uint k = 0; k < 4; k++)
                {
                    if (node.children[k] != NO_NODE)
                    {
                        uint at;
                        InterlockedAdd(g_count[1 - cur], 1, at);
                        g_queue[1 - cur][at] = node.children[k];
                    }
                }
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (thread == 0)
        {
            g_count[cur] = 0;
        }
        cur = 1 - cur;
        GroupMemoryBarrierWithGroupSync();
    }
}

// Pass 2: the virtual clusters pass 1 found occluded, tested against this frame's HZB.
[numthreads(64, 1, 1)]
void retest_clusters(uint3 id : SV_DispatchThreadID)
{
    StructuredBuffer<VisCluster> list = ResourceDescriptorHeap[params.occluded_clusters];
    if (id.x >= list[0].instance)
    {
        return;
    }
    VisCluster e = list[id.x + 1];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    StructuredBuffer<GpuVCluster> vclusters = ResourceDescriptorHeap[params.vclusters];
    GpuInstance inst = instances[e.instance];
    GpuVCluster v = vclusters[e.chunk];
    float3x4 t = inst.transform;
    float scale = length(float3(t[0][0], t[1][0], t[2][0]));
    float3 center = mul(t, float4(v.bounds.xyz, 1.0));
    float radius = v.bounds.w * scale;
    if (!occluded(center, radius, false))
    {
        append_cluster(e.instance, VGEO_CLUSTER | e.chunk, small_on_screen(center, radius) && !alpha_tested(inst, v.material));
    }
}

// One thread: this pass's ranges of both regions of the visible cluster list, and the group
// counts of their dispatches (2D past 65,535 groups): the mesh dispatch at `count[1..4]`, the
// software raster's at `count[5..8]`. `total` holds each range's end and start (hardware, then
// software, counted within the region).
[numthreads(1, 1, 1)]
void cluster_args(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.cluster_count];
    RWStructuredBuffer<uint> total = ResourceDescriptorHeap[params.cluster_total];
    [unroll]
    for (uint r = 0; r < 2; r++)
    {
        uint n = min(count[r * 4], cluster_capacity());
        // Pass 2 draws what it appended after pass 1's range.
        uint base = params.pass == 2 ? total[r * 2] : 0;
        count[r * 4] = n;
        total[r * 2] = n;
        total[r * 2 + 1] = base;
        uint draw = n - min(base, n);
        count[r * 4 + 1] = min(draw, MESH_DISPATCH_WIDTH);
        count[r * 4 + 2] = max((draw + MESH_DISPATCH_WIDTH - 1) / MESH_DISPATCH_WIDTH, 1);
        count[r * 4 + 3] = 1;
    }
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
    uint cluster = total[1] + group.y * MESH_DISPATCH_WIDTH + group.x;
    // The last row of a 2D dispatch can run past the list: those groups emit nothing.
    bool valid = cluster < total[0];
    StructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    VisCluster v = clusters[valid ? cluster : 0];
    GpuInstance inst = instances[v.instance];
    bool virtual_cluster = (v.chunk & VGEO_CLUSTER) != 0;
    StructuredBuffer<GpuChunk> chunks = ResourceDescriptorHeap[params.chunks];
    GpuVCluster c = load_vcluster(virtual_cluster ? (v.chunk & ~VGEO_CLUSTER) : 0);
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
    ByteAddressBuffer materials = ResourceDescriptorHeap[params.materials];
    material = instance_material(materials, inst, material);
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
    ByteAddressBuffer materials = ResourceDescriptorHeap[params.materials];
    GpuMaterial m = load_material(materials, p.material);
    float2 uv_dx = ddx(v.uv);
    float2 uv_dy = ddy(v.uv);
    if (m.alpha_cutoff > 0.0)
    {
        SurfaceUv uv = { v.uv, uv_dx, uv_dy };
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
// Software raster

// A cluster's vertices: snapped screen position (subpixels) and depth; NaN depth when behind
// the camera (never, for binned clusters; such triangles are skipped).
groupshared int2 g_pixel[256];
groupshared float g_depth[256];

void project_vertex(uint index, float3 world)
{
    float4 c = mul(frame.view_projection, float4(world, 1.0));
    if (c.w <= 0.0)
    {
        g_pixel[index] = int2(0, 0);
        g_depth[index] = asfloat(0x7fc00000);
        return;
    }
    float3 ndc = c.xyz / c.w;
    // The viewport transform, then 8-bit subpixel snapping (round to nearest even, as the
    // hardware).
    float2 screen = float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) * frame.viewport.xy;
    g_pixel[index] = int2(round(clamp(screen, -16384.0, 16384.0) * SUBPIXEL));
    g_depth[index] = ndc.z;
}

// Twice the signed area of (a, b, p), y down: positive when p is right of a -> b seen on screen
// (the inside of a clockwise triangle).
int orient(int2 a, int2 b, int2 p)
{
    return (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
}

// The top-left rule for edge a -> b of a triangle with positive `orient`: a top edge (horizontal,
// the inside below) or a left edge (going up) owns pixel centres exactly on it.
int edge_bias(int2 a, int2 b)
{
    bool top = a.y == b.y && b.x > a.x;
    bool left = b.y < a.y;
    return top || left ? 0 : -1;
}

// One triangle into the visibility buffer: every pixel centre inside it (fill rule), at depth
// interpolated across the screen as the hardware does, kept if nearer.
void raster_triangle(RWTexture2D<uint64_t> vis, uint3 tri, uint payload)
{
    int2 a = g_pixel[tri.x];
    int2 b = g_pixel[tri.y];
    int2 c = g_pixel[tri.z];
    float za = g_depth[tri.x];
    float zb = g_depth[tri.y];
    float zc = g_depth[tri.z];
    if (isnan(za) || isnan(zb) || isnan(zc))
    {
        return;
    }
    int2 lo = min(a, min(b, c));
    int2 hi = max(a, max(b, c));
    // Binning keeps clusters within the limit; anything larger would overflow the edge functions.
    if (any(hi - lo > int(SOFTWARE_LIMIT) * SUBPIXEL))
    {
        return;
    }
    a -= lo;
    b -= lo;
    c -= lo;
    // Front faces are counter-clockwise on screen (the pipelines' winding): negative here. Swap
    // two corners so the inside is on the positive side of every edge.
    int area = orient(a, b, c);
    if (area >= 0)
    {
        return; // a back face, or no area
    }
    int2 t = b;
    b = c;
    c = t;
    float tz = zb;
    zb = zc;
    zc = tz;
    area = -area;
    // Pixels whose centres (x + 0.5) lie within the triangle's box, clamped to the screen.
    int half_pixel = SUBPIXEL / 2;
    int2 p0 = max((lo - half_pixel + SUBPIXEL - 1) >> 8, int2(0, 0));
    int2 p1 = min((hi - half_pixel) >> 8, int2(frame.viewport.xy) - 1);
    int bias_a = edge_bias(b, c);
    int bias_b = edge_bias(c, a);
    int bias_c = edge_bias(a, b);
    float inv_area = 1.0 / (float)area;
    for (int y = p0.y; y <= p1.y; y++)
    {
        for (int x = p0.x; x <= p1.x; x++)
        {
            int2 p = int2(x, y) * SUBPIXEL + half_pixel - lo;
            int wa = orient(b, c, p);
            int wb = orient(c, a, p);
            int wc = orient(a, b, p);
            if (wa + bias_a < 0 || wb + bias_b < 0 || wc + bias_c < 0)
            {
                continue;
            }
            float z = (za * (float)wa + zb * (float)wb + zc * (float)wc) * inv_area;
            // The hardware clips to the depth range.
            if (z < 0.0 || z > 1.0)
            {
                continue;
            }
            InterlockedMax(vis[uint2(x, y)], ((uint64_t)asuint(z) << 32) | (uint64_t)payload);
        }
    }
}

// One group per cluster of this pass's software range: its vertices projected and snapped into
// group memory, then one thread per triangle.
[numthreads(128, 1, 1)]
void vis_sw(uint thread : SV_GroupThreadID, uint3 group : SV_GroupID)
{
    StructuredBuffer<uint> total = ResourceDescriptorHeap[params.cluster_total];
    uint index = total[3] + group.y * MESH_DISPATCH_WIDTH + group.x;
    // Uniform per group: the last row of a 2D dispatch can run past the range.
    if (index >= total[2])
    {
        return;
    }
    uint cluster = software_base() + index;
    StructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    VisCluster v = clusters[cluster];
    GpuInstance inst = instances[v.instance];
    uint triangle_count = 0;
    uint3 tri = uint3(0, 0, 0);
    if ((v.chunk & VGEO_CLUSTER) != 0)
    {
        ByteAddressBuffer pages = ResourceDescriptorHeap[params.pages];
        GpuVCluster c = load_vcluster(v.chunk & ~VGEO_CLUSTER);
        triangle_count = min(c.triangle_count, 128u);
        if (thread < min(c.vertex_count, 128u))
        {
            project_vertex(thread, mul(inst.transform, float4(vgeo_position(pages, c, thread), 1.0)));
        }
        if (thread < triangle_count)
        {
            tri = vgeo_triangle(pages, c, thread);
        }
    }
    else
    {
        StructuredBuffer<GpuChunk> chunks = ResourceDescriptorHeap[params.chunks];
        GpuChunk chunk = chunks[v.chunk];
        triangle_count = min(chunk.triangle_count, CHUNK_TRIANGLES);
        if (thread < triangle_count)
        {
            StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[params.vertices];
            StructuredBuffer<uint> indices = ResourceDescriptorHeap[params.indices];
            [unroll]
            for (uint k = 0; k < 3; k++)
            {
                uint i = indices[chunk.first_index + thread * 3 + k] + chunk.base_vertex;
                project_vertex(thread * 3 + k, mul(inst.transform, float4(vertices[i].position, 1.0)));
            }
            tri = uint3(thread * 3, thread * 3 + 1, thread * 3 + 2);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (thread < triangle_count)
    {
        RWTexture2D<uint64_t> vis = ResourceDescriptorHeap[params.vis];
        raster_triangle(vis, tri, (cluster << 7) | thread);
    }
}

// ---------------------------------------------------------------------------------------------
// Material pass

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

float3 level_color(uint level)
{
    static const float3 colors[8] = {
        float3(0.9, 0.2, 0.2), float3(0.95, 0.6, 0.15), float3(0.9, 0.9, 0.2), float3(0.3, 0.85, 0.3),
        float3(0.2, 0.8, 0.85), float3(0.25, 0.4, 0.95), float3(0.65, 0.3, 0.9), float3(0.9, 0.9, 0.9) };
    return colors[min(level, 7u)];
}

// Velocity (M6.8): this pixel's screen movement since last frame (`screen_velocity`).
// The visible triangle behind a visibility-buffer payload: its cluster and instance, its corners
// in world space and in the instance's, their normals, tangents and texture coordinates (in the
// instance's space), its material and (VGeo) level.
struct VisTriangle
{
    VisCluster cluster;
    GpuInstance inst;
    float3 p[3];
    float3 local[3];
    float3 n[3];
    float4 t[3];
    float2 uv[3];
    uint material;
    uint level;
};

VisTriangle vis_triangle(uint payload)
{
    VisTriangle o;
    uint tri = payload & 127;
    StructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    VisCluster v = clusters[payload >> 7];
    o.cluster = v;
    o.inst = instances[v.instance];
    o.level = 0;
    if ((v.chunk & VGEO_CLUSTER) != 0)
    {
        ByteAddressBuffer pages = ResourceDescriptorHeap[params.pages];
        GpuVCluster c = load_vcluster(v.chunk & ~VGEO_CLUSTER);
        uint3 corners = vgeo_triangle(pages, c, tri);
        [unroll]
        for (uint k = 0; k < 3; k++)
        {
            DecodedVertex d = vgeo_vertex(pages, c, corners[k]);
            o.local[k] = d.position;
            o.n[k] = d.normal;
            o.t[k] = d.tangent;
            o.uv[k] = d.uv;
        }
        o.material = c.material;
        o.level = c.level;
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
            o.local[k] = sv.position;
            o.n[k] = sv.normal;
            o.t[k] = sv.tangent;
            o.uv[k] = sv.uv;
        }
        o.material = chunk.material;
    }
    ByteAddressBuffer materials = ResourceDescriptorHeap[params.materials];
    o.material = instance_material(materials, o.inst, o.material);
    [unroll]
    for (uint k = 0; k < 3; k++)
    {
        o.p[k] = mul(o.inst.transform, float4(o.local[k], 1.0));
    }
    return o;
}

void write_velocity(uint2 pixel, float4 now, float4 before)
{
    RWTexture2D<float4> velocity = ResourceDescriptorHeap[frame.motion.y];
    velocity[pixel] = float4(screen_velocity(now, before), 0.0, 0.0);
}

// ---------------------------------------------------------------------------------------------
// Shading bins (D-031, materials.md: shading bins). `vis_classify` sorts each 8 x 8 tile's pixels
// into bins: the background, or the bin of the program of the material a pixel shows (debug
// views shade in the standard bin). Each bin is one kernel, dispatched indirectly over the
// tiles that have pixels in it; a thread shades its pixel if the tile's mask has it.
//
// frame.bins: x the UAV of the bins (per bin: its dispatch's group counts, then its tile count),
// y the UAV of the tile lists (the bins' counts in the first BIN_COUNT elements, then each bin's
// list of `frame.bins.z` entries: the tile packed as x | y << 16, then its pixel mask).

// The material the visible triangle of `payload` shows (with its instance's remap).
uint vis_material(uint payload)
{
    StructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    VisCluster v = clusters[payload >> 7];
    uint material;
    if ((v.chunk & VGEO_CLUSTER) != 0)
    {
        StructuredBuffer<GpuVCluster> vclusters = ResourceDescriptorHeap[params.vclusters];
        material = vclusters[v.chunk & ~VGEO_CLUSTER].material;
    }
    else
    {
        StructuredBuffer<GpuChunk> chunks = ResourceDescriptorHeap[params.chunks];
        material = chunks[v.chunk].material;
    }
    ByteAddressBuffer materials = ResourceDescriptorHeap[params.materials];
    return instance_material(materials, instances[v.instance], material);
}

// The bin of a pixel holding `value`.
uint pixel_bin(uint2 value)
{
    if (value.y == 0)
    {
        return BIN_BACKGROUND;
    }
    if (frame.debug.x != 0)
    {
        return BIN_STANDARD;
    }
    ByteAddressBuffer materials = ResourceDescriptorHeap[params.materials];
    // Program p's bin follows the standard program's (0); the last bin takes any beyond.
    uint program = material_row(materials, vis_material(value.x)).program & 0xFFFF;
    return min(BIN_STANDARD + program, BIN_COUNT - 1);
}

groupshared uint g_bin_mask[BIN_COUNT * 2];

// One group per 8 x 8 tile: each pixel's bin, then the tile appended to every bin it has pixels
// in, with their mask.
[numthreads(8, 8, 1)]
void vis_classify(uint3 id : SV_DispatchThreadID, uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    if (index < BIN_COUNT * 2)
    {
        g_bin_mask[index] = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    if (id.x < (uint)frame.viewport.x && id.y < (uint)frame.viewport.y)
    {
        Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
        uint bin = pixel_bin(vis.Load(int3(id.xy, 0)));
        InterlockedOr(g_bin_mask[bin * 2 + index / 32], 1u << (index & 31));
    }
    GroupMemoryBarrierWithGroupSync();
    if (index < BIN_COUNT)
    {
        uint2 mask = uint2(g_bin_mask[index * 2], g_bin_mask[index * 2 + 1]);
        if (any(mask != 0))
        {
            RWStructuredBuffer<uint> bins = ResourceDescriptorHeap[frame.bins.x];
            RWStructuredBuffer<uint4> tiles = ResourceDescriptorHeap[frame.bins.y];
            uint at;
            InterlockedAdd(bins[index * 4 + 3], 1, at);
            tiles[BIN_COUNT + index * frame.bins.z + at] = uint4(group.x | (group.y << 16), mask, 0);
        }
    }
}

// One thread per bin: its dispatch from its tile count (two-dimensional past 65,535 tiles), and
// the count at the head of the tile lists, where its kernel reads it.
[numthreads(32, 1, 1)]
void vis_bin_args(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= BIN_COUNT)
    {
        return;
    }
    RWStructuredBuffer<uint> bins = ResourceDescriptorHeap[frame.bins.x];
    RWStructuredBuffer<uint4> tiles = ResourceDescriptorHeap[frame.bins.y];
    uint count = bins[id.x * 4 + 3];
    bins[id.x * 4] = count <= 65535 ? count : BIN_ROW;
    bins[id.x * 4 + 1] = count <= 65535 ? 1 : (count + BIN_ROW - 1) / BIN_ROW;
    bins[id.x * 4 + 2] = 1;
    tiles[id.x] = uint4(count, 0, 0, 0);
}

// The pixel thread `index` of group `group` of bin `bin`'s dispatch shades; false if that
// pixel is not in the bin (or the group is past its tiles).
bool bin_pixel(uint bin, uint3 group, uint index, out uint2 pixel)
{
    RWStructuredBuffer<uint4> tiles = ResourceDescriptorHeap[frame.bins.y];
    uint at = group.y * BIN_ROW + group.x;
    pixel = uint2(0, 0);
    if (at >= tiles[bin].x)
    {
        return false;
    }
    uint4 e = tiles[BIN_COUNT + bin * frame.bins.z + at];
    pixel = uint2(e.x & 0xFFFF, e.x >> 16) * 8 + uint2(index % 8, index / 8);
    uint mask = index < 32 ? e.y : e.z;
    return ((mask >> (index & 31)) & 1) != 0;
}

void clear_reflection_surface(uint2 pixel)
{
    if (reflect_on())
    {
        // No surface for the reflections unless shading hands one over.
        RWTexture2D<float4> surfaces = ResourceDescriptorHeap[frame.reflect.x];
        surfaces[pixel] = 0.0;
    }
}

// The background bin: the sky behind everything.
void shade_background(uint2 pixel)
{
    clear_reflection_surface(pixel);
    RWTexture2D<float4> scene_color = ResourceDescriptorHeap[params.scene_color];
    scene_color[pixel] = float4(sky_background(float2(pixel) + 0.5), 1.0);
    if (frame.motion.y != 0)
    {
        // The background moves with the camera's rotation only (a direction, w = 0).
        float4 dir = float4(pixel_ray(float2(pixel) + 0.5), 0.0);
        write_velocity(pixel, dir, dir);
    }
}

[numthreads(8, 8, 1)]
void vis_shade_background(uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    uint2 pixel;
    if (bin_pixel(BIN_BACKGROUND, group, index, pixel))
    {
        shade_background(pixel);
    }
}

// A pixel with a visible triangle: its material shaded with program PROGRAM, or a debug view
// (the standard program's bin takes those).
template<uint PROGRAM>
void shade_surface(uint2 pixel)
{
    uint3 id = uint3(pixel, 0);
    RWTexture2D<float4> scene_color = ResourceDescriptorHeap[params.scene_color];
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    uint2 value = vis.Load(int3(id.xy, 0));
    // Virtual texture feedback for this pixel, if it is on this frame's pattern.
    vt_feedback_begin(id.xy, frame.vt.z, params.vt_stamps, params.vt_requests);
    uint payload = value.x;
    uint cluster = payload >> 7;
    uint tri = payload & 127;
    VisTriangle visible = vis_triangle(payload);
    VisCluster v = visible.cluster;
    GpuInstance inst = visible.inst;
    float3 p[3] = visible.p;
    float3 n[3] = visible.n;
    float4 t[3] = visible.t;
    float2 uvs[3] = visible.uv;
    float3 local[3] = visible.local;
    uint material = visible.material;
    uint level = visible.level;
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
    if (frame.motion.y != 0)
    {
        // Motion vectors (M6.8): where this point was last frame, its instance's previous
        // transform if it moved this frame.
        float3 before = world;
        StructuredBuffer<GpuMotion> motion = ResourceDescriptorHeap[frame.motion.x];
        GpuMotion moved = motion[v.instance];
        if (moved.frame == frame.motion.z)
        {
            float3 l = local[0] * w.x + local[1] * w.y + local[2] * w.z;
            before = mul(moved.transform, float4(l, 1.0));
        }
        write_velocity(id.xy, float4(world, 1.0), float4(before, 1.0));
    }
    float3 normal = n[0] * w.x + n[1] * w.y + n[2] * w.z;
    float4 tangent = t[0] * w.x + t[1] * w.y + t[2] * w.z;
    // The normal one pixel right and down (specular antialiasing), normalized like the centre's.
    float3 normal_x = n[0] * wx.x + n[1] * wx.y + n[2] * wx.z;
    float3 normal_y = n[0] * wy.x + n[1] * wy.y + n[2] * wy.z;
    float3 unit = normalize(normal);
    float variance = normal_variance(normalize(normal_x) - unit, normalize(normal_y) - unit);
    // Uniform scale: the linear part keeps normals' and tangents' directions.
    normal = mul((float3x3)inst.transform, normal);
    tangent = float4(mul((float3x3)inst.transform, tangent.xyz), t[0].w);

    uint debug = PROGRAM == MATERIAL_PROGRAM_STANDARD ? frame.debug.x : 0;
    if (debug == DEBUG_SCREEN_PROBES)
    {
        // The gather's debug colours (`vis_gi_gather`), lightly shaded for shape.
        float3 unit_normal = normalize(normal);
        GiLight g = gi_gathered(centre, world, unit_normal);
        float shape = 0.8 + 0.2 * saturate(dot(unit_normal, normalize(float3(0.3, 0.8, 0.5))));
        scene_color[id.xy] = float4(g.diffuse * shape, 1.0);
        return;
    }
    if (debug == DEBUG_VSM_LEVELS)
    {
        // The clipmap level the pixel samples its sun shadow from, shaded by the sun's
        // visibility (dark where it is shadowed).
        uint level = vsm_level(world);
        SunShadow shadow = { params.shadow_atlas, params.shadow_pages, NO_TEXTURE };
        float visible = sun_visibility(shadow, world, normalize(normal), float2(id.xy) + 0.5);
        float3 color = level_color(level % 8) * (level >= 8 ? 0.6 : 1.0);
        scene_color[id.xy] = float4(color * (0.25 + 0.75 * visible), 1.0);
        return;
    }
    if (debug == DEBUG_LIGHTS)
    {
        // Local lights in the pixel's froxel: black none, then blue, green, yellow, red at 8, 32,
        // 128 and 512 (log scale), white beyond.
        uint lights = frame.lights.x > 0 ? cluster_lights(cluster_index(centre, world)).y : 0;
        float x = lights == 0 ? 0.0 : log2(float(lights)) / 9.0;
        float3 color = lights == 0 ? float3(0.05, 0.05, 0.05)
            : x < 0.333 ? lerp(float3(0.1, 0.2, 0.9), float3(0.1, 0.8, 0.3), x * 3.0)
            : x < 0.667 ? lerp(float3(0.1, 0.8, 0.3), float3(0.95, 0.85, 0.1), x * 3.0 - 1.0)
            : x < 1.0 ? lerp(float3(0.95, 0.85, 0.1), float3(0.9, 0.15, 0.1), x * 3.0 - 2.0)
            : float3(1.0, 1.0, 1.0);
        float ndl = saturate(dot(normalize(normal), frame.sun_direction.xyz));
        scene_color[id.xy] = float4(color * (0.6 + 0.4 * ndl), 1.0);
        return;
    }
    if (debug == DEBUG_VT_MIP || debug == DEBUG_VT_RESIDENCY)
    {
        // Sample the material for what its first virtual texture records; gray without one.
        ByteAddressBuffer debug_materials = ResourceDescriptorHeap[params.materials];
        material_base<true>(load_material(debug_materials, material), inst.color.rgb, uv);
        float3 color = float3(0.5, 0.5, 0.5);
        if (g_vt_debug_valid)
        {
            if (debug == DEBUG_VT_MIP)
            {
                color = level_color(g_vt_wanted);
            }
            else
            {
                // Green: the wanted level is resident; yellow, orange, red: 1, 2, 3+ levels
                // coarser; dark red: only the tail.
                uint below = g_vt_used - g_vt_wanted;
                color = below == 0 ? float3(0.2, 0.85, 0.3)
                    : below == 1 ? float3(0.9, 0.9, 0.2)
                    : below == 2 ? float3(0.95, 0.55, 0.15)
                    : float3(0.9, 0.2, 0.2);
                if (g_vt_tail_fallback)
                {
                    color = float3(0.45, 0.08, 0.08);
                }
            }
        }
        float ndl = saturate(dot(normalize(normal), frame.sun_direction.xyz));
        scene_color[id.xy] = float4(color * (0.35 + 0.65 * ndl), 1.0);
        return;
    }
    if (debug != 0)
    {
        // Stable per object and cluster (the list order changes every frame).
        uint key = v.instance * 2654435761u ^ v.chunk;
        float3 color = debug == DEBUG_LEVELS ? level_color(level)
            : debug == DEBUG_TRIANGLES ? hash_color(key * 131u + tri)
            : debug == DEBUG_RASTER ? (cluster >= software_base() ? float3(0.95, 0.55, 0.15) : float3(0.25, 0.45, 0.95))
            : hash_color(key);
        float ndl = saturate(dot(normalize(normal), frame.sun_direction.xyz));
        scene_color[id.xy] = float4(color * (0.35 + 0.65 * ndl), 1.0);
        return;
    }
    ByteAddressBuffer materials = ResourceDescriptorHeap[params.materials];
    GpuMaterial m = load_material(materials, material);
    float4 base = material_base<true>(m, inst.color.rgb, uv);
    if (PROGRAM == MATERIAL_PROGRAM_UNLIT)
    {
        scene_color[id.xy] = float4(shade_unlit<true>(m, base, world, uv), 1.0);
        return;
    }
    SunShadow sun_shadow = { params.shadow_atlas, params.shadow_pages, params.vis };
    scene_color[id.xy] = float4(shade<true, true, PROGRAM == MATERIAL_PROGRAM_COAT>(m, base, world, normal, tangent, uv, variance, centre, sun_shadow), 1.0);
    if (any(shade_reflection_weight > 0.0))
    {
        // RT reflections (M7.7): the surface (normal, roughness, distance) and the weight of its
        // reflected light.
        RWTexture2D<float4> surfaces = ResourceDescriptorHeap[frame.reflect.x];
        RWTexture2D<float4> weights = ResourceDescriptorHeap[frame.reflect.y];
        surfaces[id.xy] = float4(gi_oct_encode(shade_reflection_normal), shade_reflection_roughness, length(world - frame.camera.xyz));
        weights[id.xy] = float4(shade_reflection_weight, 0.0);
    }
}

// The standard bin: the visible triangle's material shaded (or a debug view).
[numthreads(8, 8, 1)]
void vis_shade_standard(uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    uint2 pixel;
    if (!bin_pixel(BIN_STANDARD, group, index, pixel))
    {
        return;
    }
    clear_reflection_surface(pixel);
    shade_surface<MATERIAL_PROGRAM_STANDARD>(pixel);
}

// The unlit bin: the visible triangle's base colour and emissive.
[numthreads(8, 8, 1)]
void vis_shade_unlit(uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    uint2 pixel;
    if (!bin_pixel(BIN_UNLIT, group, index, pixel))
    {
        return;
    }
    clear_reflection_surface(pixel);
    shade_surface<MATERIAL_PROGRAM_UNLIT>(pixel);
}

// The standard-coat bin: the standard program with the clear coat lobe.
[numthreads(8, 8, 1)]
void vis_shade_coat(uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    uint2 pixel;
    if (!bin_pixel(BIN_COAT, group, index, pixel))
    {
        return;
    }
    clear_reflection_surface(pixel);
    shade_surface<MATERIAL_PROGRAM_COAT>(pixel);
}

// Without bins (every material on the standard program), one thread per pixel: the background
// or the standard program.
[numthreads(8, 8, 1)]
void vis_shade(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= (uint)frame.viewport.x || id.y >= (uint)frame.viewport.y)
    {
        return;
    }
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    if (vis.Load(int3(id.xy, 0)).y == 0)
    {
        shade_background(id.xy);
        return;
    }
    clear_reflection_surface(id.xy);
    shade_surface<MATERIAL_PROGRAM_STANDARD>(id.xy);
}

// Half resolution, one thread per texel (M7.9): the probes' light at the visible surface for the
// 2 x 2 pixels from 2i, which `vis_shade` reads (`gi_gathered`). The diffuse lobe's irradiance
// along the normal with the clipmap's coverage, and the specular lobe's along the reflection,
// scaled by `GI_STORE_SCALE`, at the nearest of the four pixels (thin objects in front keep their
// own light), with its view depth (0: all four are background) and its normal, which shading's
// upsampling weighs. Inside `vis_shade` the lookup ran at every pixel at that shader's low
// occupancy. The normal is the interpolated vertex normal: indirect light does not follow normal
// maps.
// The gather's per-pixel history with screen probes (Lumen's screen-space temporal filter, id
// Tech 8's per-pixel accumulation): each half-resolution pixel keeps its diffuse light (32-bit
// floats: in half floats a 1/16 blend stalls up to 8 ulps, ~0.8%, short of its target), and in
// the fourth word how many frames it averages (bits 0 to 4, 0: none), its normal (octahedral,
// 6 and 5 bits, bits 5 to 15) and its view depth (a half float, bits 16 to 31)
// (frame.gi_gather_normal.z: last frame's, ~0 while there is none; .w: this frame's). Turning, a third of the view's probes are new and
// their few rays' noise moved the light under every pixel they cover each frame; every pixel of
// a turning view reprojects exactly, so its own history carries on and averages that out.
static const float GI_TEMPORAL_FRAMES = 16.0;
// How far the history's luminance may be from this frame's, as a ratio (Lumen's screen-space
// temporal filter clamps likewise): turning, the probes' noise moves a pixel's light by a few
// percent, which the history averages; a light switched on or off moves it far more, and the
// history then follows at once to within this, not 16 frames behind.
static const float GI_TEMPORAL_RANGE = 1.25;

uint gi_temporal_pack(float frames, float3 n, float depth)
{
    float2 o = n.xy / (abs(n.x) + abs(n.y) + abs(n.z));
    o = n.z < 0.0 ? (1.0 - abs(o.yx)) * select(o >= 0.0, 1.0, -1.0) : o;
    uint2 q = uint2(round(saturate(o * 0.5 + 0.5) * float2(63.0, 31.0)));
    return uint(round(frames)) | (q.x << 5) | (q.y << 11) | (f32tof16(depth) << 16);
}

float3 gi_temporal_normal(uint packed)
{
    float2 o = float2((packed >> 5) & 63, (packed >> 11) & 31) / float2(63.0, 31.0) * 2.0 - 1.0;
    float3 n = float3(o, 1.0 - abs(o.x) - abs(o.y));
    float t = saturate(-n.z);
    n.xy += select(n.xy >= 0.0, -t, t);
    return normalize(n);
}

// `value` (scaled by GI_STORE_SCALE) blended with last frame's history at the point `world`
// (normal `normal`): a bilinear lookup where the previous camera saw it, each of the four pixels
// kept only where its normal is within about 25° and its depth within 3% of the point's (a
// revealed surface starts afresh), its luminance clamped to within GI_TEMPORAL_RANGE of the
// value's. `frames` is the frames the result averages (1: none before).
float3 gi_temporal(float3 world, float3 normal, float3 value, out float frames)
{
    frames = 1.0;
    if (frame.gi_gather_normal.z == ~0u)
    {
        return value;
    }
    float4 c = mul(frame.prev_view_projection, float4(world, 1.0));
    if (c.w <= 0.0)
    {
        return value;
    }
    float2 ndc = c.xy / c.w;
    // Half-resolution pixel i stands for the full-resolution pixels 2i and 2i + 1.
    float2 h = float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) * frame.viewport.xy * 0.5 - 0.5;
    int2 base = int2(floor(h));
    float2 f = h - float2(base);
    int2 half_size = int2((uint2(frame.viewport.xy) + 1) / 2);
    Texture2D<uint4> history = ResourceDescriptorHeap[frame.gi_gather_normal.z];
    float3 sum = 0.0;
    float count = 0.0;
    float weights = 0.0;
    [unroll]
    for (uint k = 0; k < 4; k++)
    {
        int2 q = base + int2(k & 1, k >> 1);
        if (any(q < 0) || any(q >= half_size))
        {
            continue;
        }
        uint4 e = history.Load(int3(q, 0));
        float old_frames = float(e.w & 31);
        if (old_frames <= 0.0 || abs(f16tof32(e.w >> 16) - c.w) > 0.03 * c.w || dot(gi_temporal_normal(e.w), normal) < 0.9)
        {
            continue;
        }
        float w = ((k & 1) != 0 ? f.x : 1.0 - f.x) * ((k >> 1) != 0 ? f.y : 1.0 - f.y);
        sum += asfloat(e.xyz) * w;
        count += old_frames * w;
        weights += w;
    }
    if (weights <= 1e-3)
    {
        return value;
    }
    frames = min(count / weights + 1.0, GI_TEMPORAL_FRAMES);
    float3 old = sum / weights;
    float old_lum = dot(old, float3(0.2126, 0.7152, 0.0722));
    float lum = dot(value, float3(0.2126, 0.7152, 0.0722));
    if (old_lum > 0.0)
    {
        old *= clamp(old_lum, lum / GI_TEMPORAL_RANGE, lum * GI_TEMPORAL_RANGE) / old_lum;
    }
    return lerp(old, value, 1.0 / frames);
}

[numthreads(8, 8, 1)]
void vis_gi_gather(uint3 id : SV_DispatchThreadID)
{
    // With the world radiance cache, the view's lookups allocate the entries they miss and keep
    // the ones they read alive.
    cache_inserts = true;
    cache_claim_view = true;
    uint2 half_size = (uint2(frame.viewport.xy) + 1) / 2;
    if (any(id.xy >= half_size))
    {
        return;
    }
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    RWTexture2D<float4> diffuse = ResourceDescriptorHeap[frame.gi_gather.z];
    RWTexture2D<float4> specular = ResourceDescriptorHeap[frame.gi_gather.w];
    RWTexture2D<uint> normals = ResourceDescriptorHeap[frame.gi_gather_normal.y];
    RWTexture2D<uint4> next_history = ResourceDescriptorHeap[frame.gi_gather_normal.w];
    // The nearest of the four (reversed depth: the largest).
    int2 last = int2(frame.viewport.xy) - 1;
    uint2 value = 0;
    int2 px = 0;
    [unroll]
    for (uint k = 0; k < 4; k++)
    {
        int2 q = min(int2(id.xy * 2) + int2(k & 1, k >> 1), last);
        uint2 here = vis.Load(int3(q, 0));
        if (asfloat(here.y) > asfloat(value.y))
        {
            value = here;
            px = q;
        }
    }
    if (value.y == 0)
    {
        diffuse[id.xy] = 0.0;
        specular[id.xy] = 0.0;
        normals[id.xy] = 0;
        next_history[id.xy] = 0;
        return;
    }
    VisTriangle t = vis_triangle(value.x);
    float2 b = barycentrics(frame.camera.xyz, pixel_ray(float2(px) + 0.5), t.p[0], t.p[1], t.p[2]);
    float3 w = float3(1.0 - b.x - b.y, b.x, b.y);
    float3 world = t.p[0] * w.x + t.p[1] * w.y + t.p[2] * w.z;
    float3 normal = normalize(mul((float3x3)t.inst.transform, t.n[0] * w.x + t.n[1] * w.y + t.n[2] * w.z));
    float3 v = normalize(frame.camera.xyz - world);
    float3 r = reflect(-v, normal);
    GiLight g;
    if (screen_probes_on())
    {
        // The screen probes (GI v2 step 2), and the world cache where they fit poorly (id Tech
        // 8's order: the screen's cache, then the world's).
        float3 geometric = normalize(cross(t.p[1] - t.p[0], t.p[2] - t.p[0]));
        geometric = dot(geometric, v) < 0.0 ? -geometric : geometric;
        float fit;
        float near_fit;
        g = screen_probe_light(world, geometric, normal, r, float2(px) + 0.5, view_depth(world), fit, near_fit);
        float trust = saturate(fit / SCREEN_FIT);
        if (frame.debug.x == DEBUG_SCREEN_PROBES)
        {
            g.diffuse = screen_probe_debug(px, near_fit, fit);
            g.specular = 0.0;
            g.coverage = 1.0;
            trust = 1.0;
        }
        if (trust < 1.0)
        {
            GiLight c = gi_light(world, normal, normal, v, r);
            g.diffuse = lerp(c.diffuse, g.diffuse, trust);
            g.specular = lerp(c.specular, g.specular, trust);
            g.coverage = lerp(c.coverage, 1.0, trust);
        }
    }
    else
    {
        g = gi_light(world, normal, normal, v, r);
    }
    float3 lit = g.diffuse * GI_STORE_SCALE;
    float frames = 0.0;
    if (screen_probes_on() && frame.debug.x != DEBUG_SCREEN_PROBES)
    {
        lit = gi_temporal(world, normal, lit, frames);
    }
    float depth = view_depth(world);
    next_history[id.xy] = uint4(asuint(lit), gi_temporal_pack(frames, normal, depth));
    diffuse[id.xy] = float4(lit, g.coverage);
    specular[id.xy] = float4(g.specular * GI_STORE_SCALE, max(depth, 1e-6));
    normals[id.xy] = gi_pack_normal(normal);
}

// The tile's pick: the lowest hash of a surface point's quantized position (~0 while no pixel
// shows a surface), then among that cell's pixels the one nearest its centre (the distance in
// 1/256ths of the cell, bits 8 to 31; its pixel in the tile, bits 0 to 7).
groupshared uint screen_pick_hash;
groupshared uint screen_pick;
// Last frame's probes of the 3 x 3 tiles around this one: the pixel of this tile each lands on
// now (~0: elsewhere), and the one kept (its rank, the tile itself first, bits 8 and up; its
// candidate, bits 0 to 7; ~0: none).
groupshared uint screen_keep_pixel[9];
groupshared uint screen_keep;

// Screen probe placement (GI v2 step 2, ScreenProbes.hlsli): a group per 16 x 16 tile.
// 1. Last frame's probes are reprojected (GI-1.0): one of the 3 x 3 tiles' probes around this
//    tile that lands in it and whose surface point is still what its pixel shows (within a
//    quarter of the cell size of its plane, normals within about 18°) keeps its exact position,
//    this tile's own first. A probe then never moves while the camera holds still, not even by
//    TAA's jitter (picked afresh, it jumped wherever jitter moved a cell boundary across the
//    tile's edge, and its cells were re-aimed from elsewhere: blotches that flickered).
// 2. Else a new pick on one of its visible pixels: of the power-of-two cells about the tile's
//    footprint that its pixels show, the one whose position hashes lowest, and the pixel nearest
//    that cell's centre.
// A tile showing only background gets no probe (depth 0).
[numthreads(16, 16, 1)]
void vis_screen_probe_place(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID, uint index : SV_GroupIndex)
{
    uint2 tiles = screen_tiles();
    if (index == 0)
    {
        screen_pick_hash = ~0u;
        screen_pick = ~0u;
        screen_keep = ~0u;
    }
    if (index < 9)
    {
        screen_keep_pixel[index] = ~0u;
        int2 old_tile = int2(group.xy) + int2(int(index % 3) - 1, int(index / 3) - 1);
        if (screen_probes_history() && all(old_tile >= 0) && all(old_tile < int2(tiles)))
        {
            GpuScreenProbe q = screen_previous_probes()[uint(old_tile.y) * tiles.x + uint(old_tile.x)];
            float4 c = mul(frame.view_projection, float4(q.position, 1.0));
            if (q.depth > 0.0 && c.w > 0.0)
            {
                float2 ndc = c.xy / c.w;
                int2 at = int2(floor(float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) * frame.viewport.xy));
                int2 in_tile = at - int2(group.xy * SCREEN_TILE);
                if (all(in_tile >= 0) && all(in_tile < int(SCREEN_TILE)))
                {
                    screen_keep_pixel[index] = uint(in_tile.y) * SCREEN_TILE + uint(in_tile.x);
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    int2 px = int2(group.xy * SCREEN_TILE + local.xy);
    uint2 value = all(px < int2(frame.viewport.xy)) ? vis.Load(int3(px, 0)) : uint2(0, 0);
    float3 world = 0.0;
    float3 geometric = float3(0.0, 0.0, 1.0);
    uint h = ~0u;
    float centre_distance = 0.0;
    if (value.y != 0)
    {
        VisTriangle t = vis_triangle(value.x);
        float2 b = barycentrics(frame.camera.xyz, pixel_ray(float2(px) + 0.5), t.p[0], t.p[1], t.p[2]);
        world = t.p[0] * (1.0 - b.x - b.y) + t.p[1] * b.x + t.p[2] * b.y;
        geometric = normalize(cross(t.p[1] - t.p[0], t.p[2] - t.p[0]));
        geometric = dot(geometric, frame.camera.xyz - world) < 0.0 ? -geometric : geometric;
        // The tile is 16 pixels across: twice the 8-pixel cell size.
        float footprint = 2.0 * screen_cell_size(world);
        int level = int(ceil(log2(max(footprint, 1e-4))));
        float size = exp2(float(level));
        int3 cell = int3(floor(world / size));
        h = cache_hashes(cell, uint(level + 64), 0).x >> 1;
        centre_distance = distance(world, (float3(cell) + 0.5) * size) / size;
        InterlockedMin(screen_pick_hash, h);
        for (uint k = 0; k < 9; k++)
        {
            if (screen_keep_pixel[k] == index)
            {
                GpuScreenProbe q = screen_previous_probes()[uint(int(group.y) + int(k / 3) - 1) * tiles.x + uint(int(group.x) + int(k % 3) - 1)];
                float3 qn = cache_unpack_normal(q.normal);
                float cell = screen_cell_size(q.position);
                if (abs(dot(world - q.position, qn)) < 0.25 * cell
                    && distance(world, q.position) < cell
                    && dot(geometric, qn) > 0.95)
                {
                    InterlockedMin(screen_keep, ((k == 4 ? 0u : k + 1) << 8) | k);
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (value.y != 0 && h == screen_pick_hash)
    {
        uint d = uint(min(centre_distance * 256.0, 16777215.0));
        InterlockedMin(screen_pick, (d << 8) | index);
    }
    GroupMemoryBarrierWithGroupSync();
    uint pick = screen_pick;
    if (any(group.xy >= tiles))
    {
        return;
    }
    uint tile = group.y * tiles.x + group.x;
    if (screen_keep != ~0u)
    {
        uint k = screen_keep & 0xFF;
        if (screen_keep_pixel[k] == index)
        {
            GpuScreenProbe q = screen_previous_probes()[uint(int(group.y) + int(k / 3) - 1) * tiles.x + uint(int(group.x) + int(k % 3) - 1)];
            q.depth = max(view_depth(q.position), 1e-6);
            q.pixel = uint(px.x) | (uint(px.y) << 16);
            q.history = 0;
            q.reserved = 0;
            screen_probes()[tile] = q;
        }
    }
    else if (pick == ~0u)
    {
        if (index == 0)
        {
            screen_probes()[tile] = (GpuScreenProbe)0;
        }
    }
    else if ((pick & 0xFF) == index)
    {
        GpuScreenProbe p;
        p.position = world;
        p.normal = cache_pack_normal(geometric);
        p.depth = max(view_depth(world), 1e-6);
        p.pixel = uint(px.x) | (uint(px.y) << 16);
        p.history = 0;
        p.reserved = 0;
        screen_probes()[tile] = p;
    }
}

// ---------------------------------------------------------------------------------------------
// Ground-truth ambient occlusion (M7.6; Jimenez et al. 2016, after XeGTAO)

static const float HALF_PI = 1.5707963267949;
// Across a depth edge (the four pixels around a sample spread by more than this share of their
// distance) a sample takes the nearest pixel's depth instead of interpolating.
static const float GTAO_EDGE = 0.1;

// The world position the visibility buffer shows at full-resolution pixel `px`; false for the
// background.
bool vis_world(Texture2D<uint2> vis, int2 px, out float3 world)
{
    uint depth = vis.Load(int3(px, 0)).y;
    float2 centre = float2(px) + 0.5;
    float2 ndc = float2(centre.x * frame.viewport.z * 2.0 - 1.0, 1.0 - centre.y * frame.viewport.w * 2.0);
    float4 h = mul(frame.inverse_view_projection, float4(ndc, asfloat(depth), 1.0));
    world = h.xyz / h.w;
    return depth != 0;
}

// The surface normal at pixel `px` (showing `p`) from its neighbours' positions: on each axis
// the neighbour nearer in depth, so the difference stays on the surface at edges.
float3 depth_normal(Texture2D<uint2> vis, int2 px, float3 p)
{
    int2 last = int2(frame.viewport.xy) - 1;
    float3 axis[2];
    [unroll]
    for (uint a = 0; a < 2; a++)
    {
        int2 step = a == 0 ? int2(1, 0) : int2(0, 1);
        float3 q0;
        float3 q1;
        int2 p0 = px - step;
        int2 p1 = px + step;
        bool v0 = all(p0 >= 0) && vis_world(vis, p0, q0);
        bool v1 = all(p1 <= last) && vis_world(vis, p1, q1);
        float3 d0 = p - q0;
        float3 d1 = q1 - p;
        float g0 = v0 ? abs(view_depth(q0) - view_depth(p)) : 1e30;
        float g1 = v1 ? abs(view_depth(q1) - view_depth(p)) : 1e30;
        axis[a] = g1 <= g0 ? d1 : d0;
    }
    // Screen x right, y down: right × down points away from the camera.
    float3 n = normalize(cross(axis[1], axis[0]));
    return dot(n, frame.camera.xyz - p) < 0.0 ? -n : n;
}

// A 4 × 4 ordered pattern in [0, 1).
float bayer4(uint2 p)
{
    static const float pattern[16] = { 0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5 };
    return pattern[(p.y & 3) * 4 + (p.x & 3)] / 16.0;
}

// The world position at full-resolution pixel position `q` (not snapped to a pixel centre), from
// GTAO's half-resolution depth `depths` (texel i holds full-resolution pixel 2i, centre 2i + 0.5):
// reversed depth interpolated bilinearly between the four nearest texels (exact on a plane), or
// across a depth edge the nearest texel's position. False for the background. A small texture
// keeps the taps, spread over up to a sixth of the screen, in the cache (M7.9).
bool ao_world_at(Texture2D<float> depths, float2 q, out float3 world)
{
    int2 last = int2((uint2(frame.viewport.xy) + 1) / 2) - 1;
    float2 f = (q - 0.5) * 0.5;
    int2 i0 = int2(floor(f));
    float2 t = f - float2(i0);
    float d[4];
    float lo = 1e30;
    float hi = 0.0;
    [unroll]
    for (uint k = 0; k < 4; k++)
    {
        d[k] = depths.Load(int3(clamp(i0 + int2(k & 1, k >> 1), 0, last), 0));
        lo = min(lo, d[k]);
        hi = max(hi, d[k]);
    }
    float depth;
    float2 at = q;
    // Reversed depth is near / distance: its relative spread is the distances'.
    if (lo > 0.0 && hi - lo <= GTAO_EDGE * hi)
    {
        depth = lerp(lerp(d[0], d[1], t.x), lerp(d[2], d[3], t.x), t.y);
    }
    else
    {
        int2 c = clamp(int2(round(f)), 0, last);
        depth = depths.Load(int3(c, 0));
        at = float2(c) * 2.0 + 0.5;
        if (depth <= 0.0)
        {
            world = 0.0;
            return false;
        }
    }
    float2 ndc = float2(at.x * frame.viewport.z * 2.0 - 1.0, 1.0 - at.y * frame.viewport.w * 2.0);
    float4 h = mul(frame.inverse_view_projection, float4(ndc, depth, 1.0));
    world = h.xyz / h.w;
    return true;
}

// Half resolution, one thread per texel: the reversed depth of full-resolution pixel 2i (0: the
// background), which GTAO's taps read (`frame.ao_depth`).
[numthreads(8, 8, 1)]
void vis_gtao_depth(uint3 id : SV_DispatchThreadID)
{
    uint2 half_size = (uint2(frame.viewport.xy) + 1) / 2;
    if (any(id.xy >= half_size))
    {
        return;
    }
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    RWTexture2D<float> depths = ResourceDescriptorHeap[frame.ao_depth.y];
    int2 px = min(int2(id.xy * 2), int2(frame.viewport.xy) - 1);
    depths[id.xy] = asfloat(vis.Load(int3(px, 0)).y);
}

// The full-resolution pixel position of a world position.
float2 screen_position(float3 world)
{
    float4 clip = mul(frame.view_projection, float4(world, 1.0));
    float2 ndc = clip.xy / clip.w;
    return float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) * frame.viewport.xy;
}

// Half resolution, one thread per texel (full-resolution pixel 2i): GTAO's visibility
// (cosine-weighted, occluders within `frame.ao_params.x` metres, fading out from 0.385 of it;
// one slice's estimate scatters above 1, so it is not clamped before the blur) and the texel's
// view depth (0: background) into the raw texture (`frame.ao.y`).
[numthreads(8, 8, 1)]
void vis_gtao(uint3 id : SV_DispatchThreadID)
{
    uint2 half_size = (uint2(frame.viewport.xy) + 1) / 2;
    if (any(id.xy >= half_size))
    {
        return;
    }
    RWTexture2D<float4> raw = ResourceDescriptorHeap[frame.ao.y];
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    Texture2D<float> depths = ResourceDescriptorHeap[frame.ao_depth.x];
    int2 last = int2(frame.viewport.xy) - 1;
    int2 px = min(int2(id.xy * 2), last);
    float3 p;
    if (!vis_world(vis, px, p))
    {
        raw[id.xy] = float4(1.0, 0.0, 0.0, 0.0);
        return;
    }
    float depth = view_depth(p);
    float3 v = normalize(frame.camera.xyz - p);
    float3 n = depth_normal(vis, px, p);
    float radius = frame.ao_params.x;
    // The radius on screen in full-resolution pixels (`frame.lod.x`: pixels per metre at 1 m).
    float radius_px = min(radius * frame.lod.x / depth, frame.ao_params.y);
    if (radius_px < 1.0)
    {
        raw[id.xy] = float4(1.0, depth, 0.0, 0.0);
        return;
    }
    float falloff_range = 0.615 * radius;
    float falloff_mul = -1.0 / falloff_range;
    float falloff_add = (radius - falloff_range) / falloff_range + 1.0;
    // Noise: the slices' rotation over a 4 × 4 pattern (the blur averages it out), the steps'
    // offset by interleaved gradient noise; both advance each frame with TAA (`frame.ao.w`).
    float frame_offset = float(frame.ao.w >> 8);
    float slice_noise = frac(bayer4(id.xy) + frame_offset * 0.618034);
    float step_noise = frac(52.9829189 * frac(dot(float2(id.xy) + frame_offset * 5.588238, float2(0.06711056, 0.00583715))));
    float2 centre = float2(px) + 0.5;
    // The slices turn uniformly around the view vector (the integral's measure); each is
    // marched along its direction's projection on the screen (a line through the pixel: the
    // slice's plane holds the camera).
    float3 basis_a = normalize(cross(frame.view_up.xyz, v));
    float3 basis_b = cross(v, basis_a);
    // Slices per texel (rotated per texel over a 4 × 4 pattern, and per frame with TAA) and
    // steps per side of each slice.
    uint slices = max(uint(frame.ao_params.z), 1u);
    uint steps = max(uint(frame.ao_params.w), 1u);
    float visibility = 0.0;
    for (uint s = 0; s < slices; s++)
    {
        float phi = (float(s) + slice_noise) * PI / float(slices);
        float3 dir = basis_a * cos(phi) + basis_b * sin(phi);
        float2 omega = normalize(screen_position(p + dir * (0.01 * depth)) - centre);
        float3 slice_axis = cross(dir, v);
        float3 projected = n - slice_axis * dot(n, slice_axis);
        float projected_length = length(projected);
        float cos_n = saturate(dot(projected, v) / max(projected_length, 1e-6));
        float angle_n = (dot(dir, projected) >= 0.0 ? 1.0 : -1.0) * acos(cos_n);
        // The horizons start at the tangent plane on either side.
        float low0 = cos(angle_n + HALF_PI);
        float low1 = cos(angle_n - HALF_PI);
        float horizon0 = low0;
        float horizon1 = low1;
        for (uint k = 0; k < steps; k++)
        {
            float t = (float(k) + step_noise) / float(steps);
            float2 offset = omega * max(t * t * radius_px, float(k) + 1.0);
            [unroll]
            for (uint side = 0; side < 2; side++)
            {
                float2 q = centre + (side == 0 ? offset : -offset);
                float3 sample_p;
                if (any(q < 0.0) || any(q >= frame.viewport.xy) || !ao_world_at(depths, q, sample_p))
                {
                    continue;
                }
                float3 delta = sample_p - p;
                float dist = length(delta);
                if (dist <= 1e-6)
                {
                    continue;
                }
                float weight = saturate(dist * falloff_mul + falloff_add);
                if (side == 0)
                {
                    horizon0 = max(horizon0, lerp(low0, dot(delta, v) / dist, weight));
                }
                else
                {
                    horizon1 = max(horizon1, lerp(low1, dot(delta, v) / dist, weight));
                }
            }
        }
        // The horizon angles from the view vector (side 0 positive), within the hemisphere.
        float h0 = -acos(clamp(horizon1, -1.0, 1.0));
        float h1 = acos(clamp(horizon0, -1.0, 1.0));
        h0 = angle_n + clamp(h0 - angle_n, -HALF_PI, HALF_PI);
        h1 = angle_n + clamp(h1 - angle_n, -HALF_PI, HALF_PI);
        float sin_n = sin(angle_n);
        float arc0 = (cos_n + 2.0 * h0 * sin_n - cos(2.0 * h0 - angle_n)) * 0.25;
        float arc1 = (cos_n + 2.0 * h1 * sin_n - cos(2.0 * h1 - angle_n)) * 0.25;
        visibility += projected_length * (arc0 + arc1);
    }
    raw[id.xy] = float4(max(visibility / float(slices), 0.0), depth, 0.0, 0.0);
}

// Half resolution: the raw visibility averaged over 5 × 5 texels (weights 1/2, 1, 1, 1, 1/2 per
// axis: one period of the slice pattern), each weighted down as its depth departs from the
// centre's, into the texture shading reads (`frame.ao.x`, written through `frame.ao.z`).
[numthreads(8, 8, 1)]
void vis_gtao_blur(uint3 id : SV_DispatchThreadID)
{
    uint2 half_size = (uint2(frame.viewport.xy) + 1) / 2;
    if (any(id.xy >= half_size))
    {
        return;
    }
    RWTexture2D<float4> raw = ResourceDescriptorHeap[frame.ao.y];
    RWTexture2D<float4> blurred = ResourceDescriptorHeap[frame.ao.z];
    float4 centre = raw[id.xy];
    if (centre.y <= 0.0)
    {
        blurred[id.xy] = float4(1.0, 0.0, 0.0, 0.0);
        return;
    }
    int2 last = int2(half_size) - 1;
    float sum = 0.0;
    float weight = 0.0;
    for (int y = -2; y <= 2; y++)
    {
        for (int x = -2; x <= 2; x++)
        {
            int2 q = int2(id.xy) + int2(x, y);
            if (any(q < 0) || any(q > last))
            {
                continue;
            }
            float4 texel = raw[q];
            if (texel.y <= 0.0)
            {
                continue;
            }
            float gap = abs(texel.y - centre.y) / centre.y;
            float w = (abs(x) == 2 ? 0.5 : 1.0) * (abs(y) == 2 ? 0.5 : 1.0) * saturate(1.0 - gap * GTAO_DEPTH_SHARPNESS);
            sum += texel.x * w;
            weight += w;
        }
    }
    blurred[id.xy] = float4(saturate(weight > 0.0 ? sum / weight : centre.x), centre.y, 0.0, 0.0);
}

// ---------------------------------------------------------------------------------------------
// Volumetric fog (M7.8, fe_render::fog): the froxels' medium and light, then their integration.

// The largest light a froxel stores per metre (half floats end at 65,504).
static const float FOG_MAX = 60000.0;

// The sky's average radiance (the height fog's ambient light).
float3 fog_sky_ambient()
{
    return atmosphere_on() ? sky_average() * frame.atmosphere_sun.rgb : frame.sky.rgb;
}

// The ambient light's coarse grid (with probe GI): half the froxels across, down and deep, in
// a texture laid out as the froxels'.
uint3 fog_ambient_grid()
{
    return uint3((frame.fog_grid.xy + 1) / 2, frame.fog_grid.z / 2);
}

int2 fog_ambient_texel(uint3 a)
{
    uint3 g = fog_ambient_grid();
    return int2((a.z % FOG_ATLAS_COLUMNS) * g.x + a.x, (a.z / FOG_ATLAS_COLUMNS) * g.y + a.y);
}

// One thread per cell of the coarse grid (with probe GI): the ambient light at its centre, as
// radiance averaged over directions: the probes' irradiance up and down (each the
// cosine-weighted half of the sphere, so together 2π times the average radiance), blended into
// the sky's average past the clipmap.
[numthreads(8, 8, 1)]
void fog_ambient_update(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= fog_ambient_grid().xy))
    {
        return;
    }
    float3 dir;
    float3 world = fog_froxel_world((float3(id) + 0.5) * 2.0, dir);
    GiLight g = gi_light(world, float3(0.0, 0.0, 0.0), float3(0.0, 1.0, 0.0), -dir, float3(0.0, -1.0, 0.0));
    float3 ambient = lerp(fog_sky_ambient(), (g.diffuse + g.specular) / (2.0 * PI), g.coverage);
    RWTexture2D<float4> grid = ResourceDescriptorHeap[frame.fog_lookup.z];
    grid[fog_ambient_texel(id)] = float4(min(ambient, FOG_MAX), 0.0);
}

// The ambient light at froxel coordinates `c`: the coarse grid's, interpolated, with probe GI;
// the sky's average without.
float3 fog_ambient(float3 c)
{
    if (!gi_on())
    {
        return fog_sky_ambient();
    }
    RWTexture2D<float4> grid = ResourceDescriptorHeap[frame.fog_lookup.z];
    uint3 g = fog_ambient_grid();
    float3 p = clamp(c * 0.5 - 0.5, 0.0, float3(g) - 1.0);
    uint3 a = uint3(p);
    uint3 b = min(a + 1, g - 1);
    float3 t = p - float3(a);
    float3 ambient = 0.0;
    [unroll]
    for (uint k = 0; k < 8; k++)
    {
        uint3 corner = uint3(k, k >> 1, k >> 2) & 1;
        float3 w = lerp(1.0 - t, t, float3(corner));
        ambient += grid[fog_ambient_texel(select(corner != 0, b, a))].rgb * (w.x * w.y * w.z);
    }
    return ambient;
}

// One thread per froxel: a sample at this frame's point in the froxel (`frame.fog_jitter`)
// takes the medium there and the light arriving: the sun through its shadow maps, the local
// lights of the sample's light cluster through theirs (Henyey-Greenstein phase for both), the
// ambient light. Light scattered towards the camera (per metre, not exposed) and extinction are
// blended into the froxel's history, reprojected from where the previous frame saw it.
[numthreads(8, 8, 1)]
void fog_inject(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= frame.fog_grid.xy))
    {
        return;
    }
    float3 centre_dir;
    float3 centre = fog_froxel_world(float3(id) + 0.5, centre_dir);
    float3 dir;
    float3 sample_at = float3(id) + 0.5 + frame.fog_jitter.xyz;
    float3 world = fog_froxel_world(sample_at, dir);
    float extinction = fog_extinction(world);
    float3 light = 0.0;
    if (extinction > 0.0)
    {
        SunShadow shadow = { params.shadow_atlas, params.shadow_pages, NO_TEXTURE };
        // The level (or mip) matching the froxel's width, as `vsm_mark_fog` marks it.
        float footprint = vsm_footprint(centre) * float(frame.fog_grid.w);
        float g = frame.fog.w;
        if (any(frame.sun_illuminance.rgb > 0.0))
        {
            float visible = sun_volume_visibility(shadow, world, footprint);
            light += frame.sun_illuminance.rgb * henyey_greenstein(g, dot(dir, frame.sun_direction.xyz)) * visible;
        }
        light += fog_ambient(sample_at);
        float2 pixel = (float2(id.xy) + 0.5 + frame.fog_jitter.xy) * float(frame.fog_grid.w);
        uint2 range = frame.lights.x > 0 ? cluster_lights(cluster_index(pixel, world)) : uint2(0, 0);
        if (range.y > 0)
        {
            StructuredBuffer<GpuLight> lights = ResourceDescriptorHeap[frame.lights.y];
            StructuredBuffer<uint> list = ResourceDescriptorHeap[frame.clusters.y];
            for (uint i = 0; i < range.y; i++)
            {
                GpuLight l = lights[frame.lights.z + list[range.x + i]];
                float3 to = l.position - world;
                float d2 = dot(to, to);
                float3 towards = to * rsqrt(max(d2, 1e-8));
                float falloff = local_falloff(l, d2, towards);
                if (falloff <= 0.0)
                {
                    continue;
                }
                if (l.shadow != NO_SHADOW)
                {
                    falloff *= local_volume_visibility(shadow, l, world, footprint);
                }
                light += l.intensity * falloff * henyey_greenstein(g, dot(dir, towards));
            }
        }
    }
    float4 value = float4(min(light * frame.fog_albedo.rgb * extinction, FOG_MAX), min(extinction, FOG_MAX));
    RWTexture2D<float4> history = ResourceDescriptorHeap[frame.fog_volume.x];
    RWTexture2D<float4> froxels = ResourceDescriptorHeap[frame.fog_volume.y];
    float keep = frame.fog_params.y;
    if ((frame.fog_volume.w & FOG_VOLUME_HISTORY) != 0 && keep > 0.0)
    {
        // The froxel's centre where the previous frame saw it (`clip.w`: its view depth then).
        float4 clip = mul(frame.prev_view_projection, float4(centre, 1.0));
        if (clip.w > 0.0)
        {
            float2 ndc = clip.xy / clip.w;
            float2 uv = float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
            float3 c = float3(uv * frame.viewport.xy / float(frame.fog_grid.w), fog_slice_of(clip.w));
            if (all(c >= 0.0) && all(c <= float3(frame.fog_grid.xyz)))
            {
                value = lerp(value, fog_trilinear(history, c), keep);
            }
        }
    }
    froxels[fog_texel(id.xy, id.z)] = value;
}

// One thread per froxel column: front to back through the slices, each slice's medium taken as
// constant along the ray's length through it, its in-scattering integrated exactly
// (σs L (1 − T) / σt; Hillaire 2015) and seen through the transmittance before it; each froxel
// gets the light scattered towards the camera up to its far side (pre-exposed) and the
// transmittance there.
[numthreads(8, 8, 1)]
void fog_integrate(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= frame.fog_grid.xy))
    {
        return;
    }
    RWTexture2D<float4> froxels = ResourceDescriptorHeap[frame.fog_volume.y];
    RWTexture2D<float4> volume = ResourceDescriptorHeap[frame.fog_volume.z];
    float3 dir = pixel_ray((float2(id.xy) + 0.5) * float(frame.fog_grid.w));
    float per_depth = 1.0 / max(dot(dir, frame.view_forward.xyz), 1e-4);
    float exposure = frame.sun_direction.w;
    float3 scattered = 0.0;
    float transmittance = 1.0;
    float near = 0.0;
    for (uint s = 0; s < frame.fog_grid.z; s++)
    {
        float far = fog_slice_depth(float(s + 1));
        float span = (far - near) * per_depth;
        int2 texel = fog_texel(id.xy, s);
        float4 f = froxels[texel];
        float extinction = max(f.a, 0.0);
        float t = exp(-extinction * span);
        float3 inscatter = extinction > 1e-7 ? f.rgb * ((1.0 - t) / extinction) : f.rgb * span;
        scattered += transmittance * inscatter * exposure;
        transmittance *= t;
        volume[texel] = float4(min(scattered, FOG_MAX), transmittance);
        near = far;
    }
}

// One thread per pixel (M7.8): the scene colour (shaded, reflections composited) behind the fog
// between the camera and what the pixel shows: the volume up to its distance, then the height
// fog (the background as far as `fog_sky_distance`).
[numthreads(8, 8, 1)]
void fog_apply(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= (uint2)frame.viewport.xy))
    {
        return;
    }
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    RWTexture2D<float4> scene_color = ResourceDescriptorHeap[params.scene_color];
    float2 pixel = float2(id.xy) + 0.5;
    uint depth = vis.Load(int3(id.xy, 0)).y;
    float3 dir;
    float distance;
    if (depth == 0)
    {
        dir = pixel_ray(pixel);
        distance = fog_sky_distance(dir);
    }
    else
    {
        float2 ndc = float2(pixel.x * frame.viewport.z * 2.0 - 1.0, 1.0 - pixel.y * frame.viewport.w * 2.0);
        float4 h = mul(frame.inverse_view_projection, float4(ndc, asfloat(depth), 1.0));
        float3 to = h.xyz / h.w - frame.camera.xyz;
        distance = length(to);
        dir = to / max(distance, 1e-6);
    }
    float4 fog = fog_along(dir, distance, pixel * frame.viewport.zw);
    float4 color = scene_color[id.xy];
    scene_color[id.xy] = float4(color.rgb * fog.a + fog.rgb, color.a);
}
