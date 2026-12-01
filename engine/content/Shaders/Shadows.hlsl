// Virtual shadow maps for the sun (M6.4, caching M6.5; Vsm.hlsli, fe_render::scene_gpu). Every
// frame, in the visibility path after the raster passes:
// 1. `vsm_update`: forgets pages whose slot in the wrapped page table now stands for another
//    absolute page (the camera moved), clears last frame's marks and render flags; with
//    FLAG_RESET, forgets everything (the light turned, the depth origin moved). `vsm_invalidate`
//    marks dirty the cached pages that instances which moved or changed cover (their old and new
//    bounds, written by the scene's scatter upload).
// 2. `vsm_mark`: each pixel with geometry marks the pages of the clipmap level its footprint
//    needs (with a margin of VSM_MARGIN texels for filtering).
// 3. `vsm_allocate_a`: a marked page that is cached is kept (rendered again only if dirty); one
//    that is not goes on the need list. `vsm_allocate_b` lists the physical pages not needed this
//    frame: free ones, then old ones, then recent ones. `vsm_allocate_c` gives each needed page
//    one of those, in that order (evicting what it held). Pages to render go on the render list.
// 4. `vsm_cull`: every live instance lists the pages to render its bounds meet, as
//    (instance, page) pairs; `vsm_pair_args` sizes the next dispatch.
// 5. `vsm_expand`: one group per pair turns it into items (chunk or cluster, page). A regular
//    mesh gives all its chunks; a virtual geometry mesh walks its BVH and picks clusters with
//    the LOD rule of the visibility path in the page's texels (the projection is orthographic,
//    so the cut depends only on the level), among resident pages only, culled to the page.
//    `vsm_args` sizes the mesh dispatch.
// 6. `vsm_clear_ms` clears the pages to render; `vsm_ms`: one group per item rasterizes its
//    chunk or cluster into its page's atlas tile, clipped to the page by SV_ClipDistance,
//    depth-tested in hardware (reversed: nearer the sun larger).
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<ShadowParams> params : register(b0);
ConstantBuffer<SceneFrame> frame : register(b1);

#include <Engine/Shaders/Vsm.hlsli>
#include <Engine/Shaders/VGeo.hlsli>

static const uint INSTANCE_ALIVE = 1;
static const uint CHUNK_TRIANGLES = 64;
static const uint MESH_DISPATCH_WIDTH = 65535;
static const uint NO_NODE = 0xFFFFFFFF;
// BVH traversal queue per frontier (meshes with wider BVH levels test every cluster), as in the
// visibility path.
static const uint QUEUE = 1024;
// A virtual cluster is fine enough when its error is within this many texels of its page.
static const float LOD_TEXELS = 1.0;
// Pairs pack the physical page above the virtual page's 18 bits.
static const uint PAIR_SLOT_SHIFT = 18;
static const uint PAIR_PAGE_MASK = (1u << PAIR_SLOT_SHIFT) - 1;
// Slot records (`uint4` per physical page): x = its page table index | SLOT_DIRTY |
// SLOT_PROVISIONAL (SLOT_FREE: holds nothing), y and z = the page's absolute coordinates, w = the
// frame it was last needed.
static const uint SLOT_DIRTY = 0x80000000;
static const uint SLOT_PROVISIONAL = 0x40000000;
static const uint SLOT_INDEX = 0x3FFFFFFF;
static const uint SLOT_FREE = SLOT_INDEX;
// ShadowParams::flags (fe_render::scene_gpu::SHADOW_*).
static const uint FLAG_RESET = 1;
// Geometry streaming has not settled: pages rendered now may draw coarser stand-ins.
static const uint FLAG_PROVISIONAL = 2;
// Render provisional pages again.
static const uint FLAG_REFRESH = 4;
// Physical pages not needed for this many frames are evicted before more recent ones.
static const uint OLD_FRAMES = 8;

uint virtual_pages() { return VSM_LEVELS * VSM_PAGES * VSM_PAGES; }
uint pool() { return frame.vsm.z; }

void page_of(uint vpage, out uint level, out uint2 page)
{
    level = vpage / (VSM_PAGES * VSM_PAGES);
    page = uint2(vpage % VSM_PAGES, (vpage / VSM_PAGES) % VSM_PAGES);
}

// The page rectangle a light-space sphere covers in `level`, clamped to the map (lo > hi when it
// misses the map).
void sphere_pages(float3 light, float radius, uint level, out uint2 lo, out uint2 hi)
{
    float2 t = vsm_texel_coords(light, level);
    float r = radius / vsm_texel(level);
    int2 a = int2(floor((t - r) / VSM_PAGE));
    int2 b = int2(floor((t + r) / VSM_PAGE));
    lo = uint2(clamp(a, 0, int(VSM_PAGES) - 1));
    hi = uint2(clamp(b, 0, int(VSM_PAGES) - 1));
    if (any(b < 0) || any(a >= int(VSM_PAGES)))
    {
        lo = uint2(1, 1);
        hi = uint2(0, 0); // empty
    }
}

void append_render(uint vpage, uint slot)
{
    RWStructuredBuffer<uint> list = ResourceDescriptorHeap[params.render_list];
    uint at;
    InterlockedAdd(list[0], 1, at);
    if (at < pool())
    {
        list[at + 1] = vpage | (slot << PAIR_SLOT_SHIFT);
    }
}

// One thread per page table entry (and per physical page): see the file comment, step 1. The
// table side owns its slot's record (so slot records see one writer).
[numthreads(64, 1, 1)]
void vsm_update(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    RWStructuredBuffer<uint4> slots = ResourceDescriptorHeap[params.slot_info];
    if (i < pool() && (params.flags & FLAG_RESET) != 0)
    {
        slots[i] = uint4(SLOT_FREE, 0, 0, 0);
    }
    if (i < virtual_pages())
    {
        RWStructuredBuffer<uint> marks = ResourceDescriptorHeap[params.marks];
        marks[i] = 0;
        RWStructuredBuffer<uint> table = ResourceDescriptorHeap[params.page_table];
        uint e = table[i];
        if ((params.flags & FLAG_RESET) != 0)
        {
            e = 0;
        }
        else if ((e & VSM_VALID) != 0)
        {
            uint slot = e & VSM_SLOT_MASK;
            uint level;
            uint2 wrapped;
            page_of(i, level, wrapped);
            // The absolute page this entry stands for in this frame's clipmap.
            int2 origin = vsm_origin(level);
            int2 a = origin + ((int2(wrapped) - origin) & int(VSM_PAGES - 1));
            uint4 info = slots[slot];
            if (int(info.y) != a.x || int(info.z) != a.y)
            {
                e = 0;
                slots[slot].x = SLOT_FREE;
            }
            else
            {
                e &= ~VSM_RENDER;
                if ((params.flags & FLAG_REFRESH) != 0 && (info.x & SLOT_PROVISIONAL) != 0)
                {
                    slots[slot].x = (info.x & SLOT_INDEX) | SLOT_DIRTY;
                }
            }
        }
        table[i] = e;
    }
    if (i == 0)
    {
        RWStructuredBuffer<uint> render = ResourceDescriptorHeap[params.render_list];
        render[0] = 0;
        RWStructuredBuffer<uint> need = ResourceDescriptorHeap[params.need];
        need[0] = 0;
        RWStructuredBuffer<uint> avail = ResourceDescriptorHeap[params.avail];
        avail[0] = 0;
        avail[1] = 0;
        avail[2] = 0;
        RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.item_count];
        count[0] = 0;
        count[1] = 0;
        RWStructuredBuffer<uint2> pairs = ResourceDescriptorHeap[params.pairs];
        pairs[0] = uint2(0, 0);
    }
}

// Marks a cached page dirty if it is there.
void dirty_page(uint level, uint2 page)
{
    StructuredBuffer<uint> table = ResourceDescriptorHeap[params.page_table];
    uint e = table[vsm_table_index(level, page)];
    if ((e & VSM_VALID) != 0)
    {
        RWStructuredBuffer<uint4> slots = ResourceDescriptorHeap[params.slot_info];
        InterlockedOr(slots[e & VSM_SLOT_MASK].x, SLOT_DIRTY);
    }
}

// One thread per bounding sphere of a moved instance (old and new; radius < 0: none): every
// cached page it covers is rendered again when next needed. Large spheres near the camera
// cover thousands of fine pages: they walk the physical pages instead.
[numthreads(64, 1, 1)]
void vsm_invalidate(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.moved_count)
    {
        return;
    }
    StructuredBuffer<float4> moved = ResourceDescriptorHeap[params.moved];
    float4 sphere = moved[id.x];
    if (sphere.w < 0.0)
    {
        return;
    }
    float3 light = vsm_light_space(sphere.xyz);
    if (!vsm_in_depth(light, sphere.w))
    {
        return;
    }
    uint area = 0;
    for (uint level = 0; level < VSM_LEVELS; level++)
    {
        uint2 lo, hi;
        sphere_pages(light, sphere.w, level, lo, hi);
        if (all(lo <= hi))
        {
            area += (hi.x - lo.x + 1) * (hi.y - lo.y + 1);
        }
    }
    if (area > pool())
    {
        RWStructuredBuffer<uint4> slots = ResourceDescriptorHeap[params.slot_info];
        for (uint s = 0; s < pool(); s++)
        {
            uint4 info = slots[s];
            if ((info.x & SLOT_INDEX) == SLOT_FREE)
            {
                continue;
            }
            uint level2 = (info.x & SLOT_INDEX) / (VSM_PAGES * VSM_PAGES);
            int2 page = int2(info.y, info.z) - vsm_origin(level2);
            uint2 lo, hi;
            sphere_pages(light, sphere.w, level2, lo, hi);
            if (all(page >= int2(lo)) && all(page <= int2(hi)))
            {
                InterlockedOr(slots[s].x, SLOT_DIRTY);
            }
        }
        return;
    }
    for (uint level3 = 0; level3 < VSM_LEVELS; level3++)
    {
        uint2 lo, hi;
        sphere_pages(light, sphere.w, level3, lo, hi);
        for (uint y = lo.y; y <= hi.y; y++)
        {
            for (uint x = lo.x; x <= hi.x; x++)
            {
                dirty_page(level3, uint2(x, y));
            }
        }
    }
}

// One thread per pixel: the pages its sample needs.
[numthreads(8, 8, 1)]
void vsm_mark(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= (uint)frame.viewport.x || id.y >= (uint)frame.viewport.y)
    {
        return;
    }
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    uint2 value = vis.Load(int3(id.xy, 0));
    if (value.y == 0)
    {
        return; // background
    }
    float2 pixel = float2(id.xy) + 0.5;
    float2 ndc = float2(pixel.x * frame.viewport.z * 2.0 - 1.0, 1.0 - pixel.y * frame.viewport.w * 2.0);
    float4 h = mul(frame.inverse_view_projection, float4(ndc, asfloat(value.y), 1.0));
    float3 world = h.xyz / h.w;
    uint level = vsm_level(world);
    float2 t = vsm_texel_coords(vsm_light_space(world), level);
    RWStructuredBuffer<uint> marks = ResourceDescriptorHeap[params.marks];
    // The corners of the sample's footprint (at most four pages).
    [unroll]
    for (uint k = 0; k < 4; k++)
    {
        float2 corner = t + float2((k & 1) ? VSM_MARGIN : -VSM_MARGIN, (k & 2) ? VSM_MARGIN : -VSM_MARGIN);
        int2 page = int2(floor(corner / VSM_PAGE));
        if (all(page >= 0) && all(page < int(VSM_PAGES)))
        {
            marks[vsm_page_index(level, uint2(page))] = 1;
        }
    }
}

// One thread per clipmap page: a marked page that is cached is kept (and goes on the render list
// if dirty); one that is not goes on the need list.
[numthreads(64, 1, 1)]
void vsm_allocate_a(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= virtual_pages())
    {
        return;
    }
    StructuredBuffer<uint> marks = ResourceDescriptorHeap[params.marks];
    if (marks[id.x] == 0)
    {
        return;
    }
    uint level;
    uint2 page;
    page_of(id.x, level, page);
    uint t = vsm_table_index(level, page);
    RWStructuredBuffer<uint> table = ResourceDescriptorHeap[params.page_table];
    uint e = table[t];
    if ((e & VSM_VALID) != 0)
    {
        uint slot = e & VSM_SLOT_MASK;
        RWStructuredBuffer<uint4> slots = ResourceDescriptorHeap[params.slot_info];
        uint4 info = slots[slot];
        info.w = params.frame_index;
        if ((info.x & SLOT_DIRTY) != 0)
        {
            info.x = (info.x & SLOT_INDEX) | ((params.flags & FLAG_PROVISIONAL) != 0 ? SLOT_PROVISIONAL : 0);
            table[t] = e | VSM_RENDER;
            append_render(id.x, slot);
        }
        slots[slot] = info;
        return;
    }
    RWStructuredBuffer<uint> need = ResourceDescriptorHeap[params.need];
    uint at;
    InterlockedAdd(need[0], 1, at);
    if (at < pool())
    {
        need[at + 1] = id.x;
    }
}

// One thread per physical page: the ones not needed this frame, in three lists (free, not needed
// for OLD_FRAMES frames, recent) that `vsm_allocate_c` takes from in that order.
[numthreads(64, 1, 1)]
void vsm_allocate_b(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= pool())
    {
        return;
    }
    // The allocate pass binds its lists for writing.
    RWStructuredBuffer<uint4> slots = ResourceDescriptorHeap[params.slot_info];
    uint4 info = slots[id.x];
    bool free = (info.x & SLOT_INDEX) == SLOT_FREE;
    if (!free && info.w == params.frame_index)
    {
        return; // needed this frame
    }
    uint list = free ? 0 : (params.frame_index - info.w >= OLD_FRAMES ? 1 : 2);
    RWStructuredBuffer<uint> avail = ResourceDescriptorHeap[params.avail];
    uint at;
    InterlockedAdd(avail[list], 1, at);
    avail[3 + list * pool() + at] = id.x;
}

// One thread per needed page (up to the pool): the next available physical page; what it held
// leaves the page table.
[numthreads(64, 1, 1)]
void vsm_allocate_c(uint3 id : SV_DispatchThreadID)
{
    // The allocate pass binds its lists for writing.
    RWStructuredBuffer<uint> need = ResourceDescriptorHeap[params.need];
    uint j = id.x;
    if (j >= min(need[0], pool()))
    {
        return;
    }
    RWStructuredBuffer<uint> avail = ResourceDescriptorHeap[params.avail];
    uint k = j;
    uint list = 0;
    while (list < 3 && k >= avail[list])
    {
        k -= avail[list];
        list++;
    }
    if (list == 3)
    {
        return; // the pool is full: sampling falls back to a coarser level
    }
    uint slot = avail[3 + list * pool() + k];
    RWStructuredBuffer<uint4> slots = ResourceDescriptorHeap[params.slot_info];
    RWStructuredBuffer<uint> table = ResourceDescriptorHeap[params.page_table];
    uint4 info = slots[slot];
    uint old = info.x & SLOT_INDEX;
    if (old != SLOT_FREE)
    {
        uint e = table[old];
        if ((e & VSM_VALID) != 0 && (e & VSM_SLOT_MASK) == slot)
        {
            table[old] = 0;
        }
    }
    uint vpage = need[j + 1];
    uint level;
    uint2 page;
    page_of(vpage, level, page);
    uint t = vsm_table_index(level, page);
    int2 a = vsm_origin(level) + int2(page);
    table[t] = VSM_VALID | VSM_RENDER | slot;
    slots[slot] = uint4(t | ((params.flags & FLAG_PROVISIONAL) != 0 ? SLOT_PROVISIONAL : 0), asuint(a.x), asuint(a.y), params.frame_index);
    append_render(vpage, slot);
}

// One thread: the clear pass's mesh dispatch, one group per page to render (2D past 65,535).
[numthreads(1, 1, 1)]
void vsm_render_args(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> render = ResourceDescriptorHeap[params.render_list];
    RWStructuredBuffer<uint> args = ResourceDescriptorHeap[params.render_args];
    uint n = min(render[0], pool());
    args[0] = min(n, MESH_DISPATCH_WIDTH);
    args[1] = max((n + MESH_DISPATCH_WIDTH - 1) / MESH_DISPATCH_WIDTH, 1);
    args[2] = 1;
}

// Whether a world-space sphere meets virtual page `page` of `level` (and the depth range).
bool sphere_meets_page(float3 world, float radius, uint level, uint2 page)
{
    float3 light = vsm_light_space(world);
    if (!vsm_in_depth(light, radius))
    {
        return false;
    }
    float2 t = vsm_texel_coords(light, level);
    float r = radius / vsm_texel(level);
    float2 lo = float2(page * VSM_PAGE);
    return all(t + r >= lo) && all(t - r <= lo + VSM_PAGE);
}

// The pages to render this frame that an instance's bounds meet: counted (`write` false) or
// appended as pairs from `at`. Walks the bounds' page rectangle in every level, or the render
// list when that is shorter (large casters near the camera cover thousands of fine pages).
uint instance_pages(uint instance, float3 light, float radius, bool write, uint at)
{
    StructuredBuffer<uint> table = ResourceDescriptorHeap[params.page_table];
    StructuredBuffer<uint> render = ResourceDescriptorHeap[params.render_list];
    RWStructuredBuffer<uint2> pairs = ResourceDescriptorHeap[params.pairs];
    uint used = min(render[0], pool());
    uint area = 0;
    for (uint level = 0; level < VSM_LEVELS; level++)
    {
        uint2 lo, hi;
        sphere_pages(light, radius, level, lo, hi);
        if (all(lo <= hi))
        {
            area += (hi.x - lo.x + 1) * (hi.y - lo.y + 1);
        }
    }
    uint found = 0;
    if (area > used)
    {
        for (uint s = 0; s < used; s++)
        {
            uint entry = render[s + 1];
            uint level;
            uint2 page;
            page_of(entry & PAIR_PAGE_MASK, level, page);
            uint2 lo, hi;
            sphere_pages(light, radius, level, lo, hi);
            if (all(page >= lo) && all(page <= hi))
            {
                if (write && at + found < params.pair_capacity)
                {
                    pairs[at + found + 1] = uint2(instance, entry);
                }
                found++;
            }
        }
        return found;
    }
    for (uint level2 = 0; level2 < VSM_LEVELS; level2++)
    {
        uint2 lo, hi;
        sphere_pages(light, radius, level2, lo, hi);
        for (uint y = lo.y; y <= hi.y; y++)
        {
            for (uint x = lo.x; x <= hi.x; x++)
            {
                uint entry = table[vsm_table_index(level2, uint2(x, y))];
                if ((entry & (VSM_VALID | VSM_RENDER)) == (VSM_VALID | VSM_RENDER))
                {
                    if (write && at + found < params.pair_capacity)
                    {
                        uint vpage = vsm_page_index(level2, uint2(x, y));
                        pairs[at + found + 1] = uint2(instance, vpage | ((entry & VSM_SLOT_MASK) << PAIR_SLOT_SHIFT));
                    }
                    found++;
                }
            }
        }
    }
    return found;
}

// One thread per instance slot: a pair per allocated page its bounds meet (a count, one
// allocation, then the writes).
[numthreads(64, 1, 1)]
void vsm_cull(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.slots_in_use)
    {
        return;
    }
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuInstance inst = instances[id.x];
    if ((inst.flags & INSTANCE_ALIVE) == 0)
    {
        return;
    }
    StructuredBuffer<GpuMesh> meshes = ResourceDescriptorHeap[params.meshes];
    GpuMesh m = meshes[inst.mesh];
    if (m.chunk_count == 0 && m.vcluster_count == 0)
    {
        return;
    }
    StructuredBuffer<uint> render = ResourceDescriptorHeap[params.render_list];
    if (render[0] == 0)
    {
        return; // every page needed is cached
    }
    float3 light = vsm_light_space(inst.bounds.xyz);
    float radius = inst.bounds.w;
    if (!vsm_in_depth(light, radius))
    {
        return; // outside the depth range
    }
    uint n = instance_pages(id.x, light, radius, false, 0);
    if (n == 0)
    {
        return;
    }
    RWStructuredBuffer<uint2> pairs = ResourceDescriptorHeap[params.pairs];
    uint first;
    InterlockedAdd(pairs[0].x, n, first);
    instance_pages(id.x, light, radius, true, first);
}

// One thread: the expand dispatch over the pairs (2D past 65,535 groups) at `pair_args[1..3]`,
// the dropped pairs at `pair_args[0]`.
[numthreads(1, 1, 1)]
void vsm_pair_args(uint3 id : SV_DispatchThreadID)
{
    // The cull pass binds the pairs for writing.
    RWStructuredBuffer<uint2> pairs = ResourceDescriptorHeap[params.pairs];
    RWStructuredBuffer<uint> args = ResourceDescriptorHeap[params.pair_args];
    uint n = pairs[0].x;
    uint kept = min(n, params.pair_capacity);
    args[0] = n - kept;
    args[1] = min(kept, MESH_DISPATCH_WIDTH);
    args[2] = max((kept + MESH_DISPATCH_WIDTH - 1) / MESH_DISPATCH_WIDTH, 1);
    args[3] = 1;
}

void append_item(uint4 item)
{
    RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.item_count];
    uint at;
    InterlockedAdd(count[0], 1, at);
    if (at < params.item_capacity)
    {
        RWStructuredBuffer<uint4> items = ResourceDescriptorHeap[params.items];
        items[at] = item;
    }
}

bool group_resident(uint group)
{
    StructuredBuffer<uint> resident = ResourceDescriptorHeap[params.group_resident];
    return resident[group] != 0;
}

// One virtual cluster for a page: the visibility path's LOD rule with errors measured in the
// page's texels (refining only resident groups), then the page's bounds.
void test_cluster(uint instance, uint c, float3x4 t, float scale, float texel, uint level, uint2 page, uint slot, uint vpage)
{
    StructuredBuffer<GpuVCluster> vclusters = ResourceDescriptorHeap[params.vclusters];
    GpuVCluster v = vclusters[c];
    bool own_fine = v.lod_error * scale <= LOD_TEXELS * texel;
    bool parent_coarse = isinf(v.parent_error) || v.parent_error * scale > LOD_TEXELS * texel;
    // Both loads happen unconditionally and combine without short-circuits (WARP hangs on such
    // loops when a load sits in a short-circuited branch; see test_cluster in Visibility.hlsl).
    bool producer_resident = group_resident(v.producer);
    bool group_in = group_resident(v.group);
    bool draw = and(or(own_fine, !producer_resident),
        or(isinf(v.parent_error), and(parent_coarse, group_in)));
    if (!draw)
    {
        return;
    }
    float3 center = mul(t, float4(v.bounds.xyz, 1.0));
    if (sphere_meets_page(center, v.bounds.w * scale, level, page))
    {
        append_item(uint4(instance, VGEO_CLUSTER | c, slot, vpage));
    }
}

groupshared uint g_queue[2][QUEUE];
groupshared uint g_count[2];

// One group per pair: its items. Regular meshes give every chunk; virtual geometry walks the
// mesh's BVH breadth first (as `select_clusters` does), skipping nodes that miss the page or
// whose parents' error is already within a texel.
[numthreads(64, 1, 1)]
void vsm_expand(uint3 group : SV_GroupID, uint thread : SV_GroupThreadID)
{
    StructuredBuffer<uint2> pairs = ResourceDescriptorHeap[params.pairs];
    uint index = group.y * MESH_DISPATCH_WIDTH + group.x;
    // Uniform per group: every thread leaves, or none does.
    if (index >= min(pairs[0].x, params.pair_capacity))
    {
        return;
    }
    uint2 pair = pairs[index + 1];
    uint instance = pair.x;
    uint vpage = pair.y & PAIR_PAGE_MASK;
    uint slot = pair.y >> PAIR_SLOT_SHIFT;
    uint level = vpage / (VSM_PAGES * VSM_PAGES);
    uint2 page = uint2(vpage % VSM_PAGES, (vpage / VSM_PAGES) % VSM_PAGES);
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    StructuredBuffer<GpuMesh> meshes = ResourceDescriptorHeap[params.meshes];
    GpuInstance inst = instances[instance];
    GpuMesh m = meshes[inst.mesh];
    if (m.vcluster_count == 0)
    {
        for (uint c = thread; c < m.chunk_count; c += 64)
        {
            append_item(uint4(instance, m.first_chunk + c, slot, vpage));
        }
        return;
    }
    float3x4 t = inst.transform;
    // Uniform scale: the length of the first axis.
    float scale = length(float3(t[0][0], t[1][0], t[2][0]));
    float texel = vsm_texel(level);
    if (m.bvh_frontier == 0 || m.bvh_frontier > QUEUE)
    {
        for (uint c = thread; c < m.vcluster_count; c += 64)
        {
            test_cluster(instance, m.first_vcluster + c, t, scale, texel, level, page, slot, vpage);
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
            if (!sphere_meets_page(center, node.bounds.w * scale, level, page))
            {
                continue;
            }
            if (!isinf(node.lod_error) && node.lod_error * scale <= LOD_TEXELS * texel)
            {
                continue;
            }
            if (node.cluster_count > 0)
            {
                for (uint k = 0; k < node.cluster_count; k++)
                {
                    test_cluster(instance, leaf_clusters[node.first_cluster + k], t, scale, texel, level, page, slot, vpage);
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

// One thread: the mesh dispatch over the items (2D past 65,535 groups); `item_count` holds
// the count, then the dropped items, then the group counts (indirect arguments at byte 8).
[numthreads(1, 1, 1)]
void vsm_args(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> count = ResourceDescriptorHeap[params.item_count];
    uint n = count[0];
    uint kept = min(n, params.item_capacity);
    count[1] = n - kept;
    count[0] = kept;
    count[2] = min(kept, MESH_DISPATCH_WIDTH);
    count[3] = max((kept + MESH_DISPATCH_WIDTH - 1) / MESH_DISPATCH_WIDTH, 1);
    count[4] = 1;
    // The mesh pass reads the count from here: it dispatches from `item_count` (a pass declares
    // a buffer one way only).
    RWStructuredBuffer<uint> total = ResourceDescriptorHeap[params.item_total];
    total[0] = kept;
}

struct ShadowVertex
{
    float4 position : SV_Position;
    float4 clip : SV_ClipDistance;
};

// One group per item, its triangles projected into the page's atlas tile, clip distances keeping
// them inside the page. A chunk: one thread per triangle, three vertices each. A virtual cluster:
// one thread per vertex and per triangle (≤ 128 each).
[outputtopology("triangle")]
[numthreads(128, 1, 1)]
void vsm_ms(
    uint thread : SV_GroupThreadID,
    uint3 group : SV_GroupID,
    out vertices ShadowVertex verts[192],
    out indices uint3 tris[128])
{
    StructuredBuffer<uint> total = ResourceDescriptorHeap[params.item_total];
    uint index = group.y * MESH_DISPATCH_WIDTH + group.x;
    bool valid = index < total[0];
    StructuredBuffer<uint4> items = ResourceDescriptorHeap[params.items];
    uint4 item = items[valid ? index : 0];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuInstance inst = instances[item.x];
    bool virtual_cluster = (item.y & VGEO_CLUSTER) != 0;
    StructuredBuffer<GpuChunk> chunks = ResourceDescriptorHeap[params.chunks];
    StructuredBuffer<GpuVCluster> vclusters = ResourceDescriptorHeap[params.vclusters];
    StructuredBuffer<uint> vgeo_table = ResourceDescriptorHeap[params.vgeo_table];
    GpuChunk chunk = chunks[virtual_cluster ? 0 : item.y];
    GpuVCluster c = vclusters[virtual_cluster ? (item.y & ~VGEO_CLUSTER) : 0];
    // Drawn clusters' pages are resident.
    c.data_offset += vgeo_table[c.page];
    // The page: level, coordinates, and its atlas tile.
    uint level = item.w / (VSM_PAGES * VSM_PAGES);
    uint2 page = uint2(item.w % VSM_PAGES, (item.w / VSM_PAGES) % VSM_PAGES);
    float2 page_origin = float2(page * VSM_PAGE);
    float2 tile = float2(vsm_slot_origin(item.z));
    float2 atlas = float2(vsm_atlas_pages_across() * VSM_PAGE, frame.vsm.y);
    // Decode everything first, then declare the output counts once, then write (DXC requires
    // SetMeshOutputCounts to dominate every output write; see vis_ms).
    uint vertex_count = 0;
    uint triangle_count = 0;
    float3 world[3] = { float3(0, 0, 0), float3(0, 0, 0), float3(0, 0, 0) };
    uint vbase = 0;
    uint vn = 0;
    uint3 tri = uint3(0, 0, 0);
    if (valid && virtual_cluster)
    {
        ByteAddressBuffer pages = ResourceDescriptorHeap[params.vgeo_pages];
        vertex_count = min(c.vertex_count, 128u);
        triangle_count = min(c.triangle_count, 128u);
        if (thread < vertex_count)
        {
            world[0] = mul(inst.transform, float4(vgeo_position(pages, c, thread), 1.0));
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
        if (thread < triangle_count)
        {
            StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[params.vertices];
            StructuredBuffer<uint> indices = ResourceDescriptorHeap[params.indices];
            [unroll]
            for (uint k = 0; k < 3; k++)
            {
                uint i = indices[chunk.first_index + thread * 3 + k] + chunk.base_vertex;
                world[k] = mul(inst.transform, float4(vertices[i].position, 1.0));
            }
            vbase = thread * 3;
            vn = 3;
            tri = uint3(thread * 3, thread * 3 + 1, thread * 3 + 2);
        }
    }
    ShadowVertex out_v[3];
    [unroll]
    for (uint k = 0; k < 3; k++)
    {
        float3 light = vsm_light_space(world[k]);
        float2 local = vsm_texel_coords(light, level) - page_origin;
        float2 p = tile + local;
        out_v[k].position = float4(p.x / atlas.x * 2.0 - 1.0, 1.0 - p.y / atlas.y * 2.0, saturate(vsm_depth(light)), 1.0);
        out_v[k].clip = float4(local.x, VSM_PAGE - local.x, local.y, VSM_PAGE - local.y);
    }
    SetMeshOutputCounts(vertex_count, triangle_count);
    [unroll]
    for (uint k2 = 0; k2 < 3; k2++)
    {
        if (k2 < vn)
        {
            verts[vbase + k2] = out_v[k2];
        }
    }
    if (thread < triangle_count)
    {
        tris[thread] = tri;
    }
}

// One group per page to render: a quad over its atlas tile at the far depth (0), drawn with the
// depth test off before the casters.
[outputtopology("triangle")]
[numthreads(1, 1, 1)]
void vsm_clear_ms(uint3 group : SV_GroupID, out vertices ShadowVertex verts[4], out indices uint3 tris[2])
{
    StructuredBuffer<uint> render = ResourceDescriptorHeap[params.render_list];
    uint index = group.y * MESH_DISPATCH_WIDTH + group.x;
    bool valid = index < min(render[0], pool());
    uint entry = render[valid ? index + 1 : 0];
    float2 tile = float2(vsm_slot_origin(entry >> PAIR_SLOT_SHIFT));
    float2 atlas = float2(vsm_atlas_pages_across() * VSM_PAGE, frame.vsm.y);
    SetMeshOutputCounts(valid ? 4 : 0, valid ? 2 : 0);
    if (valid)
    {
        [unroll]
        for (uint k = 0; k < 4; k++)
        {
            float2 p = tile + float2(k & 1, k >> 1) * VSM_PAGE;
            verts[k].position = float4(p.x / atlas.x * 2.0 - 1.0, 1.0 - p.y / atlas.y * 2.0, 0.0, 1.0);
            verts[k].clip = float4(1.0, 1.0, 1.0, 1.0);
        }
        tris[0] = uint3(0, 1, 2);
        tris[1] = uint3(1, 3, 2);
    }
}

// Depth only: nothing to write.
void vsm_ps(ShadowVertex v)
{
}
