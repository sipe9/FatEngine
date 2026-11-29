// The GPU scene (fe_render::scene_gpu): delta upload, frustum culling into per-mesh indirect
// draws, and the instanced draw itself. Everything is bindless; `params` are root constants,
// `frame` the per-frame constants (root CBV b1).
//
// Visible instance lists: mesh m owns slots [m * capacity, (m + 1) * capacity) of `visible`,
// and its DrawArgs.instance_count counts how many are filled.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<SceneParams> params : register(b0);
ConstantBuffer<SceneFrame> frame : register(b1);

static const uint INSTANCE_ALIVE = 1;

// Scatter upload: instances[update.index] = update.
[numthreads(64, 1, 1)]
void scatter(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.update_count)
    {
        return;
    }
    StructuredBuffer<InstanceUpdate> updates = ResourceDescriptorHeap[params.updates];
    RWStructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    InstanceUpdate u = updates[params.update_first + id.x];
    GpuInstance i;
    i.transform = u.transform;
    i.color = u.color;
    i.bounds = u.bounds;
    i.mesh = u.mesh;
    i.flags = u.flags;
    i.reserved = uint2(0, 0);
    instances[u.index] = i;
}

// Zeroes every slot of a new instance buffer (GPU memory starts undefined).
[numthreads(64, 1, 1)]
void clear(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.capacity)
    {
        return;
    }
    RWStructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuInstance zero = (GpuInstance)0;
    instances[id.x] = zero;
}

// One thread per mesh: empty draw for each mesh.
[numthreads(64, 1, 1)]
void cull_reset(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.mesh_count)
    {
        return;
    }
    StructuredBuffer<GpuMesh> meshes = ResourceDescriptorHeap[params.meshes];
    RWStructuredBuffer<DrawArgs> args = ResourceDescriptorHeap[params.args];
    DrawArgs a;
    a.draw = id.x;
    a.vertex_count = meshes[id.x].vertex_count;
    a.instance_count = 0;
    a.start_vertex = 0;
    a.start_instance = 0;
    args[id.x] = a;
}

bool sphere_visible(float4 s)
{
    // Mirrors fe_math::Frustum::intersects_sphere.
    float4 planes[6] = { frame.plane0, frame.plane1, frame.plane2, frame.plane3, frame.plane4, frame.plane5 };
    [unroll]
    for (uint p = 0; p < 6; p++)
    {
        if (dot(planes[p].xyz, s.xyz) + planes[p].w < -s.w)
        {
            return false;
        }
    }
    return true;
}

// One thread per instance slot: frustum test, then append to its mesh's draw.
[numthreads(64, 1, 1)]
void cull(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.slots)
    {
        return;
    }
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuInstance i = instances[id.x];
    if ((i.flags & INSTANCE_ALIVE) == 0 || i.mesh >= params.mesh_count || !sphere_visible(i.bounds))
    {
        return;
    }
    RWStructuredBuffer<DrawArgs> args = ResourceDescriptorHeap[params.args];
    RWStructuredBuffer<uint> visible = ResourceDescriptorHeap[params.visible];
    uint slot;
    InterlockedAdd(args[i.mesh].instance_count, 1, slot);
    visible[i.mesh * params.capacity + slot] = id.x;
}

struct VsOut
{
    float4 position : SV_Position;
    float3 normal : NORMAL;
    nointerpolation float3 color : COLOR0;
};

VsOut vs(uint vertex : SV_VertexID, uint instance : SV_InstanceID)
{
    StructuredBuffer<GpuMesh> meshes = ResourceDescriptorHeap[params.meshes];
    StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[params.vertices];
    StructuredBuffer<uint> visible = ResourceDescriptorHeap[params.visible];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuInstance inst = instances[visible[params.draw * params.capacity + instance]];
    SceneVertex v = vertices[meshes[params.draw].first_vertex + vertex];
    float3 world = mul(inst.transform, float4(v.position, 1.0));
    VsOut o;
    o.position = mul(frame.view_projection, float4(world, 1.0));
    // Uniform scale (fields) or near enough: the linear part keeps normals' direction.
    o.normal = mul((float3x3)inst.transform, v.normal);
    o.color = inst.color.rgb;
    return o;
}

float3 linear_to_srgb(float3 c)
{
    c = saturate(c);
    return select(c <= 0.0031308, c * 12.92, 1.055 * pow(c, 1.0 / 2.4) - 0.055);
}

float4 ps(VsOut input) : SV_Target
{
    float3 n = normalize(input.normal);
    float diffuse = saturate(dot(n, frame.light.xyz));
    float3 lit = input.color * (frame.light.w + (1.0 - frame.light.w) * diffuse);
    // Linear HDR scene color; the resolve pass encodes it for the frame.
    return float4(lit, 1.0);
}

// Full-screen background (depth untouched).
float4 background_vs(uint vertex : SV_VertexID) : SV_Position
{
    float2 uv = float2((vertex << 1) & 2, vertex & 2);
    return float4(uv * 2.0 - 1.0, 0.0, 1.0);
}

float4 background_ps() : SV_Target
{
    return float4(frame.background.rgb, 1.0);
}

// Scene color (linear) → frame texture (sRGB-encoded, like the overlay drawn over it). The
// tonemapper goes here (M6); golden tests compare the linear input (D-024).
float4 resolve_ps(float4 position : SV_Position) : SV_Target
{
    Texture2D<float4> scene_color = ResourceDescriptorHeap[params.scene_color];
    float3 c = scene_color.Load(int3(position.xy, 0)).rgb;
    return float4(linear_to_srgb(c), 1.0);
}
