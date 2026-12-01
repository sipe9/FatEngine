{
  "format": "fe.shader",
  "schema_version": 1,
  "guid": "6b3c2a71-4e5d-4f0a-9c8b-2d7e1f5a3c94",
  "name": "Shadows",
  "notes": "Virtual shadow maps for the sun (M6.4): page marking from the visibility buffer, page allocation, caster culling into (instance, page) pairs, expansion into chunk and virtual cluster items (orthographic cluster LOD), depth-only mesh-shader raster into the page atlas (fe_render::scene_gpu).",
  "source": "Shadows.hlsl",
  "max_permutations": 1,
  "entries": [
    {
      "name": "vsm_clear",
      "function": "vsm_clear",
      "stage": "compute"
    },
    {
      "name": "vsm_mark",
      "function": "vsm_mark",
      "stage": "compute"
    },
    {
      "name": "vsm_allocate",
      "function": "vsm_allocate",
      "stage": "compute"
    },
    {
      "name": "vsm_cull",
      "function": "vsm_cull",
      "stage": "compute"
    },
    {
      "name": "vsm_pair_args",
      "function": "vsm_pair_args",
      "stage": "compute"
    },
    {
      "name": "vsm_expand",
      "function": "vsm_expand",
      "stage": "compute"
    },
    {
      "name": "vsm_args",
      "function": "vsm_args",
      "stage": "compute"
    },
    {
      "name": "vsm_ms",
      "function": "vsm_ms",
      "stage": "mesh"
    },
    {
      "name": "vsm_ps",
      "function": "vsm_ps",
      "stage": "pixel"
    }
  ]
}
