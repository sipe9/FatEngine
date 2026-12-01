// Virtual geometry decoding (the layout of fe_asset::vgeo: positions bit-packed, octahedral
// normals and tangents, 16-bit UVs, 8-bit local indices; sections 4-byte aligned). Shared by the
// visibility buffer path (Visibility.hlsl) and the sun's shadow maps (Shadows.hlsl).
#pragma once

// A cluster list entry's chunk field with this bit set names a virtual cluster (GpuVCluster).
static const uint VGEO_CLUSTER = 0x80000000;
static const uint ATTR_TANGENTS = 1;
static const uint ATTR_UV0 = 2;

struct DecodedVertex
{
    float3 position;
    float3 normal;
    float4 tangent;
    float2 uv;
};

uint read_bits(ByteAddressBuffer pages, uint base, uint bit, uint count)
{
    if (count == 0)
    {
        return 0;
    }
    uint shift = bit & 31;
    uint2 w = pages.Load2(base + (bit >> 5) * 4);
    uint v = w.x >> shift;
    if (shift != 0)
    {
        v |= w.y << (32 - shift);
    }
    return count >= 32 ? v : v & ((1u << count) - 1);
}

float unsnorm(uint q, uint bits)
{
    int shift = 32 - bits;
    int s = ((int)(q << shift)) >> shift;
    return clamp((float)s / (float)((1u << (bits - 1)) - 1), -1.0, 1.0);
}

float3 oct_decode(float2 e)
{
    float z = 1.0 - abs(e.x) - abs(e.y);
    float x = e.x;
    float y = e.y;
    if (z < 0.0)
    {
        x = (1.0 - abs(e.y)) * (e.x < 0.0 ? -1.0 : 1.0);
        y = (1.0 - abs(e.x)) * (e.y < 0.0 ? -1.0 : 1.0);
    }
    return normalize(float3(x, y, z));
}

uint position_bits(GpuVCluster c)
{
    return (c.q_bits & 255) + ((c.q_bits >> 8) & 255) + ((c.q_bits >> 16) & 255);
}

uint positions_size(GpuVCluster c)
{
    return ((c.vertex_count * position_bits(c) + 7) / 8 + 3) & ~3u;
}

float3 vgeo_position(ByteAddressBuffer pages, GpuVCluster c, uint i)
{
    uint bx = c.q_bits & 255;
    uint by = (c.q_bits >> 8) & 255;
    uint bz = (c.q_bits >> 16) & 255;
    uint bit = i * (bx + by + bz);
    uint3 q = uint3(
        read_bits(pages, c.data_offset, bit, bx),
        read_bits(pages, c.data_offset, bit + bx, by),
        read_bits(pages, c.data_offset, bit + bx + by, bz));
    return c.origin + float3(c.q_min + q) * c.step;
}

DecodedVertex vgeo_vertex(ByteAddressBuffer pages, GpuVCluster c, uint i)
{
    DecodedVertex d;
    d.position = vgeo_position(pages, c, i);
    uint at = c.data_offset + positions_size(c);
    uint n = pages.Load(at + i * 4);
    d.normal = oct_decode(float2(unsnorm(n & 0xffff, 16), unsnorm(n >> 16, 16)));
    at += c.vertex_count * 4;
    d.tangent = float4(1.0, 0.0, 0.0, 1.0);
    if ((c.attributes & ATTR_TANGENTS) != 0)
    {
        uint w = pages.Load(at + i * 4);
        d.tangent = float4(oct_decode(float2(unsnorm(w & 0x7fff, 15), unsnorm((w >> 15) & 0x7fff, 15))), (w >> 31) != 0 ? -1.0 : 1.0);
        at += c.vertex_count * 4;
    }
    d.uv = float2(0.0, 0.0);
    if ((c.attributes & ATTR_UV0) != 0)
    {
        uint w = pages.Load(at + i * 4);
        d.uv = c.uv_min + float2(w & 0xffff, w >> 16) * c.uv_scale;
    }
    return d;
}

uint3 vgeo_triangle(ByteAddressBuffer pages, GpuVCluster c, uint t)
{
    uint streams = 1 + ((c.attributes & ATTR_TANGENTS) != 0 ? 1 : 0) + ((c.attributes & ATTR_UV0) != 0 ? 1 : 0);
    uint at = c.data_offset + positions_size(c) + c.vertex_count * 4 * streams;
    uint3 tri;
    [unroll]
    for (uint k = 0; k < 3; k++)
    {
        uint b = t * 3 + k;
        tri[k] = (pages.Load(at + (b & ~3u)) >> ((b & 3) * 8)) & 255;
    }
    return tri;
}
