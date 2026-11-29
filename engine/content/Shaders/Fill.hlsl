// Fills a buffer with an arithmetic pattern. The first engine shader: used by GPU tests and
// as the first compute dispatch while the bindless pipeline is brought up (M2.4).
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<FillParams> params : register(b0);
RWByteAddressBuffer output : register(u0);

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.count)
    {
        return;
    }
#if FILL_SQUARES
    output.Store(id.x * 4, params.base + id.x * id.x * params.stride);
#else
    output.Store(id.x * 4, params.base + id.x * params.stride);
#endif
}
