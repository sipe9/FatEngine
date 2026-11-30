// The GPU scene (fe_render::scene_gpu): delta upload, frustum culling into per-draw indexed
// indirect draws, and the instanced draw with simple material shading. Everything is
// bindless; `params` are root constants, `frame` the per-frame constants (root CBV b1).
//
// Draws: every submesh of every mesh is a draw (`GpuDraw`). Culling appends each visible instance to every draw of its mesh, at
// the draw's `visible_offset`, and counts it in that draw's `DrawArgs.instance_count`.
#include <Engine/Shaders/Generated/GpuTypes.hlsl>

ConstantBuffer<SceneParams> params : register(b0);
ConstantBuffer<SceneFrame> frame : register(b1);

static const uint INSTANCE_ALIVE = 1;
static const uint NO_TEXTURE = 0xFFFFFFFF;
static const float PI = 3.14159265358979;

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

GpuDraw load_draw(uint draw)
{
    StructuredBuffer<GpuDraw> draws = ResourceDescriptorHeap[params.draws];
    return draws[draw];
}

// One thread per draw: an empty indexed draw. The base vertex is added in the vertex shader
// (SV_VertexID does not include it).
[numthreads(64, 1, 1)]
void cull_reset(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.draw_count)
    {
        return;
    }
    GpuDraw d = load_draw(id.x);
    RWStructuredBuffer<DrawArgs> args = ResourceDescriptorHeap[params.args];
    DrawArgs a;
    a.draw = id.x;
    a.index_count = d.index_count;
    a.instance_count = 0;
    a.start_index = d.first_index;
    a.base_vertex = 0;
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

// One thread per instance slot: frustum test, then append to every draw of its mesh.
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
    StructuredBuffer<GpuMesh> meshes = ResourceDescriptorHeap[params.meshes];
    RWStructuredBuffer<DrawArgs> args = ResourceDescriptorHeap[params.args];
    RWStructuredBuffer<uint> visible = ResourceDescriptorHeap[params.visible];
    GpuMesh m = meshes[i.mesh];
    for (uint k = 0; k < m.draw_count; k++)
    {
        uint draw = m.first_draw + k;
        uint slot;
        InterlockedAdd(args[draw].instance_count, 1, slot);
        visible[load_draw(draw).visible_offset + slot] = id.x;
    }
}

struct VsOut
{
    float4 position : SV_Position;
    float3 world : POSITION;
    float3 normal : NORMAL;
    // Tangent and bitangent sign (MikkTSpace).
    float4 tangent : TANGENT;
    float2 uv : TEXCOORD0;
    nointerpolation float3 color : COLOR0;
    nointerpolation uint material : MATERIAL;
};

VsOut vs(uint vertex : SV_VertexID, uint instance : SV_InstanceID)
{
    StructuredBuffer<SceneVertex> vertices = ResourceDescriptorHeap[params.vertices];
    StructuredBuffer<uint> visible = ResourceDescriptorHeap[params.visible];
    StructuredBuffer<GpuInstance> instances = ResourceDescriptorHeap[params.instances];
    GpuDraw d = load_draw(params.draw);
    GpuInstance inst = instances[visible[d.visible_offset + instance]];
    SceneVertex v = vertices[d.base_vertex + vertex];
    float3 world = mul(inst.transform, float4(v.position, 1.0));
    VsOut o;
    o.position = mul(frame.view_projection, float4(world, 1.0));
    o.world = world;
    // Uniform scale (fields, imported scenes) or near enough: the linear part keeps normals'
    // and tangents' directions.
    o.normal = mul((float3x3)inst.transform, v.normal);
    o.tangent = float4(mul((float3x3)inst.transform, v.tangent.xyz), v.tangent.w);
    o.uv = v.uv;
    o.color = inst.color.rgb;
    o.material = d.material;
    return o;
}

float4 sample_texture(uint texture, float2 uv)
{
    Texture2D<float4> t = ResourceDescriptorHeap[texture];
    SamplerState s = SamplerDescriptorHeap[frame.sampler];
    return t.Sample(s, uv);
}

float3 linear_to_srgb(float3 c)
{
    c = saturate(c);
    return select(c <= 0.0031308, c * 12.92, 1.055 * pow(c, 1.0 / 2.4) - 0.055);
}

// Simple shading until the lighting milestone (M6): one directional light plus a constant
// ambient, Lambert diffuse and GGX specular. With no textures, no metal and `specular` 0 (the
// built-in meshes' default material) it is exactly `color * (ambient + (1 - ambient) * N.L)`.
float4 ps(VsOut input) : SV_Target
{
    StructuredBuffer<GpuMaterial> materials = ResourceDescriptorHeap[params.materials];
    GpuMaterial m = materials[input.material];

    float4 base = m.base_color * float4(input.color, 1.0);
    if (m.base_color_texture != NO_TEXTURE)
    {
        base *= sample_texture(m.base_color_texture, input.uv);
    }
    if (m.alpha_cutoff > 0.0 && base.a < m.alpha_cutoff)
    {
        discard;
    }

    float3 n = normalize(input.normal);
    if (m.normal_texture != NO_TEXTURE)
    {
        // BC5: X and Y; Z is reconstructed. Maps are green-up (+Y towards the top of the image).
        // With texture coordinates from the top left (D-016), MikkTSpace's bitangent
        // w * (N x T) points down the image, so the map's +Y is its negation.
        float2 xy = sample_texture(m.normal_texture, input.uv).rg * 2.0 - 1.0;
        float z = sqrt(saturate(1.0 - dot(xy, xy)));
        float3 t = normalize(input.tangent.xyz - n * dot(n, input.tangent.xyz));
        float3 b = cross(n, t) * input.tangent.w;
        n = normalize(t * xy.x - b * xy.y + n * z);
    }

    float roughness = m.roughness;
    float metallic = m.metallic;
    if (m.roughness_texture != NO_TEXTURE)
    {
        roughness *= sample_texture(m.roughness_texture, input.uv).r;
    }
    if (m.metallic_texture != NO_TEXTURE)
    {
        metallic *= sample_texture(m.metallic_texture, input.uv).r;
    }
    if (m.metallic_roughness_texture != NO_TEXTURE)
    {
        float4 mr = sample_texture(m.metallic_roughness_texture, input.uv);
        roughness *= mr.g;
        metallic *= mr.b;
    }
    float occlusion = 1.0;
    if (m.occlusion_texture != NO_TEXTURE)
    {
        occlusion = sample_texture(m.occlusion_texture, input.uv).r;
    }
    float3 emissive = m.emissive.rgb;
    if (m.emissive_texture != NO_TEXTURE)
    {
        emissive *= sample_texture(m.emissive_texture, input.uv).rgb;
    }

    float3 l = frame.light.xyz;
    float ambient = frame.light.w;
    float ndl = saturate(dot(n, l));
    float3 diffuse = base.rgb * (1.0 - metallic);
    float3 lit = diffuse * (ambient * occlusion + (1.0 - ambient) * ndl);

    float3 f0 = lerp(0.04 * m.specular, base.rgb, metallic);
    if (any(f0 > 0.0))
    {
        float3 v = normalize(frame.camera.xyz - input.world);
        float3 h = normalize(l + v);
        float ndv = max(dot(n, v), 1e-4);
        float ndh = saturate(dot(n, h));
        float vdh = saturate(dot(v, h));
        float a = max(roughness * roughness, 2e-3);
        float a2 = a * a;
        float d = ndh * ndh * (a2 - 1.0) + 1.0;
        float distribution = a2 / (PI * d * d);
        float k = a * 0.5;
        float visibility = 0.25 / ((ndv * (1.0 - k) + k) * (ndl * (1.0 - k) + k));
        float3 fresnel = f0 + (1.0 - f0) * pow(1.0 - vdh, 5.0);
        // The light's irradiance is normalized like the diffuse term's (N.L = 1 gives the base
        // color), hence the factor PI; the ambient adds a crude specular share.
        lit += PI * distribution * visibility * fresnel * ndl * (1.0 - ambient);
        lit += f0 * ambient * occlusion;
    }
    lit += emissive;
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
