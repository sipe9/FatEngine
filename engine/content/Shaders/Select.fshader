{
  "format": "fe.shader",
  "schema_version": 1,
  "guid": "1bb10bfa-5995-4495-9f80-1b7a991dee88",
  "name": "Select",
  "notes": "Tools' selection in the visibility path: picking an instance under the cursor and outlining selected instances (fe_render::scene_gpu, editor viewports).",
  "source": "Select.hlsl",
  "max_permutations": 1,
  "entries": [
    {
      "name": "pick",
      "function": "pick",
      "stage": "compute"
    },
    {
      "name": "outline_vs",
      "function": "outline_vs",
      "stage": "vertex"
    },
    {
      "name": "outline_ps",
      "function": "outline_ps",
      "stage": "pixel"
    }
  ]
}
