{
  "format": "fe.shader",
  "schema_version": 1,
  "guid": "43d5081f-3226-48c1-8f52-f72984c13d59",
  "name": "Triangle",
  "notes": "Vertex and mesh shading reference triangle (GPU tests compare both paths).",
  "source": "Triangle.hlsl",
  "max_permutations": 1,
  "entries": [
    {
      "name": "vs",
      "function": "vs",
      "stage": "vertex"
    },
    {
      "name": "ms",
      "function": "ms",
      "stage": "mesh"
    },
    {
      "name": "ps",
      "function": "ps",
      "stage": "pixel"
    }
  ]
}
