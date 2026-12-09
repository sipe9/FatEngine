// The compose kernel (D-031): evaluates a material's compose program for a rectangle of texels
// and writes the stack's channels. Slice 3c checks it against the CPU bake; slice 4 composes
// virtual-texture tiles (with their wrapping borders) and mip tails with it.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>
#include <Engine/Shaders/MaterialNodes.hlsli>

ConstantBuffer<ComposeParams> params : register(b0);

// fe_render::types::COMPOSE_ENCODE: the normal as a normal map stores it.
static const uint COMPOSE_ENCODE = 1;

[numthreads(8, 8, 1)]
void compose(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.count.x || id.y >= params.count.y)
    {
        return;
    }
    // Wrapping, so a tile's border repeats the opposite edge of the image.
    uint2 texel = (params.origin + id.xy) % params.size;
    // Texel centres over UV 0 to 1 of the whole image, as fe_material::Stack::bake.
    float2 uv = float2(((float)texel.x + 0.5) / (float)params.size.x,
                       ((float)texel.y + 0.5) / (float)params.size.y);
    MatProgram p;
    p.words = ResourceDescriptorHeap[params.program];
    p.textures = ResourceDescriptorHeap[params.textures];
    p.footprint = 1.0 / (float)max(params.size.x, params.size.y);
    MatSurface s = mat_evaluate(p, uv);
    uint2 dst = params.dst + id.xy;
    RWTexture2D<float4> base_color = ResourceDescriptorHeap[params.base_color];
    RWTexture2D<float4> orm = ResourceDescriptorHeap[params.orm];
    RWTexture2D<float4> normal = ResourceDescriptorHeap[params.normal];
    RWTexture2D<float4> emissive = ResourceDescriptorHeap[params.emissive];
    base_color[dst] = s.base_color;
    orm[dst] = float4(s.occlusion, s.roughness, s.metallic, 1.0);
    normal[dst] = (params.flags & COMPOSE_ENCODE) != 0 ? float4(s.normal * 0.5 + 0.5, 1.0) : float4(s.normal, 1.0);
    emissive[dst] = float4(s.emissive, 1.0);
}
