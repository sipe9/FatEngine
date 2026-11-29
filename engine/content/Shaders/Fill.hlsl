// Fills a buffer with an arithmetic pattern: the first engine shader, used by GPU tests and the
// startup GPU self-test. Bindless: the output buffer is a descriptor index in the root constants.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<FillParams> params : register(b0);

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.count)
    {
        return;
    }
    RWByteAddressBuffer output = ResourceDescriptorHeap[params.output];
#if FILL_SQUARES
    output.Store(id.x * 4, params.base + id.x * id.x * params.stride);
#else
    output.Store(id.x * 4, params.base + id.x * params.stride);
#endif
}
