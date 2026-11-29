#pragma once

struct TriangleVertex
{
    float4 position : SV_Position;
    float3 color : COLOR0;
};

// Clip-space corners and colors; tests rasterize the same triangle on the CPU.
static const float2 TRIANGLE_POSITIONS[3] = { float2(-0.75, -0.75), float2(0.0, 0.75), float2(0.75, -0.75) };
static const float3 TRIANGLE_COLORS[3] = { float3(1, 0, 0), float3(0, 1, 0), float3(0, 0, 1) };

TriangleVertex triangle_vertex(uint index)
{
    TriangleVertex v;
    v.position = float4(TRIANGLE_POSITIONS[index], 0.5, 1.0);
    v.color = TRIANGLE_COLORS[index];
    return v;
}
