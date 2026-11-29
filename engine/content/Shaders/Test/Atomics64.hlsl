// 64-bit atomics under contention: every thread InterlockedMax64s its key into one slot and
// counts itself with InterlockedAdd. Tests check the maximum key and the count.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<AtomicsParams> params : register(b0);

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.count)
    {
        return;
    }
    RWByteAddressBuffer output = ResourceDescriptorHeap[params.output];
    // Spread the maximum across the high and low words: key(i) = i << 32 | (i * 7 + 3).
    uint64_t key = (uint64_t(id.x) << 32) | uint64_t(id.x * 7u + 3u);
    uint64_t previous;
    output.InterlockedMax64(0, key, previous);
    uint ignored;
    output.InterlockedAdd(8, 1, ignored);
}
