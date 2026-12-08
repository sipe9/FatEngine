{
  "format": "fe.shader",
  "schema_version": 1,
  "guid": "b27282b8-4748-4cac-8df4-4b14dbdfd0e0",
  "name": "Debug",
  "notes": "Debug lines over the resolved frame (fe_render::debug): world-space segments, anti-aliased, faint where a surface in the visibility buffer hides them.",
  "source": "Debug.hlsl",
  "max_permutations": 1,
  "entries": [
    {
      "name": "lines_vs",
      "function": "lines_vs",
      "stage": "vertex"
    },
    {
      "name": "lines_ps",
      "function": "lines_ps",
      "stage": "pixel"
    }
  ]
}
