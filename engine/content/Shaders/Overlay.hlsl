// The 2D overlay: solid rectangles and distance-field text from a DrawList, one instanced draw.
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
    VsOut o;
    o.position = float4(pixel / params.viewport * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = lerp(quad.uv.xy, quad.uv.zw, corner);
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
    float alpha = input.color.a * (input.kind == 1 ? coverage : 1.0);
    return float4(linear_to_srgb(input.color.rgb), alpha);
}
