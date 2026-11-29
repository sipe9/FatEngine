// One colored triangle, drawn with a vertex shader (vertex pulling from SV_VertexID) or a mesh
// shader. Both paths must produce the same image (GPU tests compare them).
#include <Engine/Shaders/Test/TriangleCommon.hlsl>

TriangleVertex vs(uint vertex : SV_VertexID)
{
    return triangle_vertex(vertex);
}

[outputtopology("triangle")]
[numthreads(3, 1, 1)]
void ms(uint thread : SV_GroupThreadID, out vertices TriangleVertex verts[3], out indices uint3 tris[1])
{
    SetMeshOutputCounts(3, 1);
    verts[thread] = triangle_vertex(thread);
    if (thread == 0)
    {
        tris[0] = uint3(0, 1, 2);
    }
}

float4 ps(TriangleVertex input) : SV_Target
{
    return float4(input.color, 1.0);
}
