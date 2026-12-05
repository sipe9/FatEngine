// Tools' selection in the visibility buffer path (fe_render::scene_gpu, editor.md): what a click
// or the cursor hits, and an outline around the instances marked selected (INSTANCE_SELECTED),
// fainter around those marked hovered (INSTANCE_HOVERED).
//
// Both read the frame's visibility buffer: a pixel's payload names a visible cluster
// (payload >> 7), whose entry in the visible cluster list names the instance slot. Only the
// nearest surface is in the buffer, so the outline follows what is seen (parts of a selected
// instance behind something else are not outlined).
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<SelectParams> params : register(b0);

static const uint INSTANCE_SELECTED = 2;
static const uint INSTANCE_HOVERED = 4;
static const uint NOTHING = 0xffffffff;

// The instance slot at visibility buffer pixel `p`, or NOTHING (background, outside).
uint slot_at(int2 p)
{
    if (any(p < 0) || any(p >= int2(params.vis_size)))
    {
        return NOTHING;
    }
    Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
    uint2 value = vis[p];
    if (value.y == 0)
    {
        return NOTHING;
    }
    StructuredBuffer<VisCluster> clusters = ResourceDescriptorHeap[params.clusters];
    return clusters[value.x >> 7].instance;
}

// One thread: the instance under `pick_pixel` and its depth, as pick `pick_index`.
[numthreads(1, 1, 1)]
void pick(uint3 id : SV_DispatchThreadID)
{
    RWStructuredBuffer<uint> o = ResourceDescriptorHeap[params.pick];
    int2 p = int2(params.pick_pixel);
    uint slot = slot_at(p);
    uint depth = 0;
    if (slot != NOTHING)
    {
        Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
        depth = vis[p].y;
    }
    o[params.pick_index * 2] = slot;
    o[params.pick_index * 2 + 1] = depth;
}

// What target pixel `p` shows: 2 a selected instance, 1 a hovered one, 0 anything else.
uint mark_at(int2 p)
{
    int2 v = int2((float2(p) + 0.5) * float2(params.vis_size) / float2(params.target_size));
    uint slot = slot_at(v);
    if (slot == NOTHING)
    {
        return 0;
    }
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    uint flags = instances[slot].flags;
    return (flags & INSTANCE_SELECTED) != 0 ? 2 : (flags & INSTANCE_HOVERED) != 0 ? 1 : 0;
}

float4 outline_vs(uint vertex : SV_VertexID) : SV_Position
{
    float2 uv = float2((vertex << 1) & 2, vertex & 2);
    return float4(uv * 2.0 - 1.0, 0.0, 1.0);
}

// Over the resolved frame, alpha blended: the colour on pixels next to a selected instance's
// (within `width`), a light tint on the instance's own; the same at `hover` of the alpha for a
// hovered instance (a selected one keeps its look). An instance's own pixels are not outlined
// by its neighbours of a weaker mark.
float4 outline_ps(float4 position : SV_Position) : SV_Target
{
    int2 p = int2(position.xy);
    uint center = mark_at(p);
    if (center == 2)
    {
        return float4(params.color.rgb, params.color.a * params.fill);
    }
    int w = max(1, int(params.width + 0.5));
    int h = max(1, w / 2);
    static const int2 RING[8] = {
        int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1),
        int2(1, 1), int2(-1, 1), int2(1, -1), int2(-1, -1)
    };
    uint near = 0;
    [unroll]
    for (uint k = 0; k < 8; k++)
    {
        int2 d = RING[k] * (k < 4 ? w : h);
        near = max(near, mark_at(p + d));
        if (k < 4 && w > 1)
        {
            near = max(near, mark_at(p + RING[k]));
        }
    }
    if (near > center)
    {
        return float4(params.color.rgb, params.color.a * (near == 2 ? 1.0 : params.hover));
    }
    if (center == 1)
    {
        return float4(params.color.rgb, params.color.a * params.hover * params.fill);
    }
    discard;
    return 0;
}
