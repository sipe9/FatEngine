// Layout parity probe: writes LayoutProbe::expected(i) (Rust, fe_render::types) for every
// element, so tests can read the buffer back as the Rust struct and compare field by field.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<ProbeParams> params : register(b0);

[numthreads(32, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    if (i >= params.count)
    {
        return;
    }
    RWStructuredBuffer<LayoutProbe> probes = ResourceDescriptorHeap[params.output];
    float f = float(i);
    LayoutProbe p;
    p.position = float3(f, f + 0.5, f + 0.25);
    p.id = i * 3 + 1;
    p.color = float4(f * 0.125, 1.0, 2.0, 3.0);
    p.scale = float2(f * 2.0, -f);
    p.flags = 0xA0000000u | i;
    p.transform = float3x4(
        1.0, 2.0, 3.0, f,
        4.0, 5.0, 6.0, f + 1.0,
        7.0, 8.0, 9.0, f + 2.0);
    p.offset = int3(-int(i), int(i), 7);
    probes[i] = p;
}
