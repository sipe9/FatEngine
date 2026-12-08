// Debug lines over the resolved frame (fe_render::debug): world-space segments, projected with
// the camera, drawn as anti-aliased quads a constant width in pixels (six vertices per line,
// one instanced draw), alpha blended.
//
// In the visibility path each pixel of a line compares its depth with the visibility buffer's
// (reversed depth: larger is nearer): behind a surface it is drawn at `hidden` of its alpha, so
// shapes read through walls without hiding what is in front.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<DebugLineParams> params : register(b0);
ConstantBuffer<SceneFrame> frame : register(b1);

// The frame's view-projection without TAA's jitter: lines go over the resolved frame.
float4 project(float3 world)
{
    float4 c = mul(frame.view_projection, float4(world, 1.0));
    c.xy -= params.jitter * c.w;
    return c;
}

static const uint NONE = 0xffffffff;

struct VsOut
{
    float4 position : SV_Position;
    // x: half the width in pixels; y: distance from the centre line in pixels.
    float2 edge : TEXCOORD0;
    float4 color : COLOR0;
};

// Two triangles per quad: x along the segment, y across it.
static const float2 CORNERS[6] = {
    float2(0, 0), float2(1, 0), float2(0, 1),
    float2(0, 1), float2(1, 0), float2(1, 1)
};

VsOut lines_vs(uint vertex : SV_VertexID, uint instance : SV_InstanceID)
{
    StructuredBuffer<GpuDebugLine> lines = ResourceDescriptorHeap[params.lines];
    GpuDebugLine seg = lines[params.first + instance];
    float4 a = project(seg.a.xyz);
    float4 b = project(seg.b.xyz);

    VsOut o;
    o.color = seg.color;
    o.edge = 0.0;
    // Clip w is the distance along the view direction: cut the segment at the near plane, or
    // drop it when it lies wholly behind.
    float near = params.near * 1.001;
    if (a.w < near && b.w < near)
    {
        o.position = float4(0.0, 0.0, -1.0, 1.0);
        return o;
    }
    if (a.w < near)
    {
        a = lerp(a, b, (near - a.w) / (b.w - a.w));
    }
    else if (b.w < near)
    {
        b = lerp(b, a, (near - b.w) / (a.w - b.w));
    }

    float2 size = float2(params.target_size);
    float2 pa = (a.xy / a.w * float2(0.5, -0.5) + 0.5) * size;
    float2 pb = (b.xy / b.w * float2(0.5, -0.5) + 0.5) * size;
    float2 d = pb - pa;
    float len = length(d);
    float2 t = len > 1e-4 ? d / len : float2(1.0, 0.0);
    float2 n = float2(-t.y, t.x);
    float half_width = seg.a.w;
    // A pixel more on each side for the edge's coverage, half a pixel past each end.
    float reach = half_width + 1.0;
    float2 corner = CORNERS[vertex];
    float across = (corner.y * 2.0 - 1.0) * reach;
    float2 pixel = lerp(pa - t * 0.5, pb + t * 0.5, corner.x) + n * across;
    // Depth (z / w) is linear in screen space.
    float depth = lerp(a.z / a.w, b.z / b.w, corner.x);
    o.position = float4(pixel / size * float2(2.0, -2.0) + float2(-1.0, 1.0), depth, 1.0);
    o.edge = float2(half_width, across);
    return o;
}

float3 linear_to_srgb(float3 c)
{
    c = saturate(c);
    return select(c <= 0.0031308, c * 12.92, 1.055 * pow(c, 1.0 / 2.4) - 0.055);
}

float4 lines_ps(VsOut input) : SV_Target
{
    float alpha = input.color.a * saturate(input.edge.x + 0.5 - abs(input.edge.y));
    if (params.vis != NONE)
    {
        int2 v = int2(input.position.xy * float2(params.vis_size) / float2(params.target_size));
        v = clamp(v, int2(0, 0), int2(params.vis_size) - 1);
        Texture2D<uint2> vis = ResourceDescriptorHeap[params.vis];
        uint2 value = vis[v];
        // Background (0) hides nothing.
        if (value.y != 0 && input.position.z < asfloat(value.y) * (1.0 - params.depth_bias))
        {
            alpha *= params.hidden;
        }
    }
    if (alpha <= 0.0)
    {
        discard;
    }
    float3 c = params.linear_scale > 0.0 ? input.color.rgb * params.linear_scale
                                         : linear_to_srgb(input.color.rgb);
    return float4(c, alpha);
}
