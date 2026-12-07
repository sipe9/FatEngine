// The 2D overlay: solid rectangles, distance-field text, anti-aliased lines and triangles from a
// DrawList, one instanced draw (six vertices per instance).
// Output is sRGB-encoded into a UNORM target (blending in gamma space, like the CPU canvas it
// replaces), so solid colors match `fe_platform::draw::linear_to_srgb8` exactly.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<OverlayParams> params : register(b0);

struct VsOut
{
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
    float4 color : COLOR0;
    nointerpolation uint kind : KIND;
};

// Two triangles per quad.
static const float2 CORNERS[6] = {
    float2(0, 0), float2(1, 0), float2(0, 1),
    float2(0, 1), float2(1, 0), float2(1, 1)
};

VsOut vs(uint vertex : SV_VertexID, uint instance : SV_InstanceID)
{
    StructuredBuffer<OverlayInstance> instances = ResourceDescriptorHeap[params.instances];
    OverlayInstance quad = instances[params.first + instance];
    float2 corner = CORNERS[vertex];
    float2 pixel = lerp(quad.rect.xy, quad.rect.zw, corner);
    float2 uv = lerp(quad.uv.xy, quad.uv.zw, corner);
    if (quad.kind == 2)
    {
        // A line: a quad around the segment, a pixel wider on each side for the edge's
        // coverage; uv = (half width, distance from the centre line).
        float2 a = quad.rect.xy;
        float2 b = quad.rect.zw;
        float2 d = b - a;
        float len = length(d);
        float2 t = len > 1e-4 ? d / len : float2(1.0, 0.0);
        float2 n = float2(-t.y, t.x);
        float reach = quad.uv.x + 1.0;
        float across = (corner.y * 2.0 - 1.0) * reach;
        pixel = lerp(a - t * 0.5, b + t * 0.5, corner.x) + n * across;
        uv = float2(quad.uv.x, across);
    }
    else if (quad.kind == 3)
    {
        // A triangle: the first three vertices; the second triangle collapses to a point.
        pixel = vertex == 0 || vertex > 2 ? quad.rect.xy : vertex == 1 ? quad.rect.zw : quad.uv.xy;
        uv = 0.0;
    }
    VsOut o;
    o.position = float4(pixel / params.viewport * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = uv;
    o.color = quad.color;
    o.kind = quad.kind;
    return o;
}

float3 linear_to_srgb(float3 c)
{
    c = saturate(c);
    return select(c <= 0.0031308, c * 12.92, 1.055 * pow(c, 1.0 / 2.4) - 0.055);
}

float4 ps(VsOut input) : SV_Target
{
    // Sampled unconditionally: gradients stay defined for every pixel of the quad.
    Texture2D<float> atlas = ResourceDescriptorHeap[params.atlas];
    SamplerState linear_clamp = SamplerDescriptorHeap[params.sampler];
    float distance = atlas.Sample(linear_clamp, input.uv);
    float width = max(fwidth(distance) * 0.75, 1.0 / 255.0);
    float coverage = smoothstep(0.5 - width, 0.5 + width, distance);
    float alpha = input.color.a;
    if (input.kind == 1)
    {
        alpha *= coverage;
    }
    else if (input.kind == 2)
    {
        alpha *= saturate(input.uv.x + 0.5 - abs(input.uv.y));
    }
    if (params.linear_scale > 0.0)
    {
        // HDR (M6.8): linear scRGB, white at paper white.
        return float4(saturate(input.color.rgb) * params.linear_scale, alpha);
    }
    return float4(linear_to_srgb(input.color.rgb), alpha);
}

// A full-screen triangle (the HDR10 encode).
float4 fullscreen_vs(uint vertex : SV_VertexID) : SV_Position
{
    float2 uv = float2((vertex << 1) & 2, vertex & 2);
    return float4(uv * 2.0 - 1.0, 0.0, 1.0);
}

// HDR10 (M6.8; fe_render::exposure::pq_encode): the scRGB frame (`params.atlas`) to PQ-encoded
// Rec. 2020 for an R10G10B10A2 swapchain.
float3 pq_encode(float3 nits)
{
    static const float m1 = 0.1593017578125;
    static const float m2 = 78.84375;
    static const float c1 = 0.8359375;
    static const float c2 = 18.8515625;
    static const float c3 = 18.6875;
    float3 y = pow(saturate(nits / 10000.0), m1);
    return pow((c1 + c2 * y) / (1.0 + c3 * y), m2);
}

float4 hdr10_ps(float4 position : SV_Position) : SV_Target
{
    Texture2D<float4> frame = ResourceDescriptorHeap[params.atlas];
    float3 nits = max(frame.Load(int3(position.xy, 0)).rgb, 0.0) * 80.0;
    static const float3x3 to_2020 = float3x3(
        0.627404, 0.329283, 0.043313,
        0.069097, 0.919540, 0.011362,
        0.016391, 0.088013, 0.895595);
    return float4(pq_encode(mul(to_2020, nits)), 1.0);
}
