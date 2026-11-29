// Inline ray query smoke test: one ray per output element, cast along +Z through a grid over
// the unit square; writes the hit instance's InstanceID() + 1, or 0 for a miss.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<RayQueryParams> params : register(b0);

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.width || id.y >= params.height)
    {
        return;
    }
    RaytracingAccelerationStructure scene = ResourceDescriptorHeap[params.tlas];
    RWByteAddressBuffer output = ResourceDescriptorHeap[params.output];
    RayDesc ray;
    ray.Origin = float3((id.x + 0.5) / params.width, (id.y + 0.5) / params.height, -1.0);
    ray.Direction = float3(0.0, 0.0, 1.0);
    ray.TMin = 0.0;
    ray.TMax = 10.0;
    RayQuery<RAY_FLAG_FORCE_OPAQUE> query;
    query.TraceRayInline(scene, RAY_FLAG_NONE, 0xFF, ray);
    query.Proceed();
    uint result = query.CommittedStatus() == COMMITTED_TRIANGLE_HIT ? query.CommittedInstanceID() + 1 : 0;
    output.Store((id.y * params.width + id.x) * 4, result);
}
