{
  "format": "fe.shader",
  "schema_version": 1,
  "guid": "6b3c2a71-4e5d-4f0a-9c8b-2d7e1f5a3c94",
  "name": "Shadows",
  "notes": "Virtual shadow maps for the sun (M6.4, caching M6.5): a page table and atlas kept across frames, page marking from the visibility buffer, allocation that keeps cached pages, invalidation by moved instances, caster culling into (instance, page) pairs, expansion into chunk and virtual cluster items (orthographic cluster LOD), depth-only mesh-shader raster of the pages to render (fe_render::scene_gpu).",
  "source": "Shadows.hlsl",
  "max_permutations": 1,
  "entries": [
    {
      "name": "vsm_update",
      "function": "vsm_update",
      "stage": "compute"
    },
    {
      "name": "vsm_invalidate",
      "function": "vsm_invalidate",
      "stage": "compute"
    },
    {
      "name": "vsm_mark",
      "function": "vsm_mark",
      "stage": "compute"
    },
    {
      "name": "vsm_mark_fog",
      "function": "vsm_mark_fog",
      "stage": "compute"
    },
    {
      "name": "vsm_allocate_a",
      "function": "vsm_allocate_a",
      "stage": "compute"
    },
    {
      "name": "vsm_allocate_b",
      "function": "vsm_allocate_b",
      "stage": "compute"
    },
    {
      "name": "vsm_allocate_c",
      "function": "vsm_allocate_c",
      "stage": "compute"
    },
    {
      "name": "vsm_render_args",
      "function": "vsm_render_args",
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
      "name": "vsm_clear_ms",
      "function": "vsm_clear_ms",
      "stage": "mesh"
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
