{
  "format": "fe.shader",
  "schema_version": 1,
  "guid": "4db0667b-117e-4e12-9b33-80e2b8e33b59",
  "name": "Overlay",
  "notes": "2D overlay: rectangles and distance-field text (fe_render::overlay).",
  "source": "Overlay.hlsl",
  "max_permutations": 1,
  "entries": [
    {
      "name": "fullscreen_vs",
      "function": "fullscreen_vs",
      "stage": "vertex"
    },
    {
      "name": "hdr10_ps",
      "function": "hdr10_ps",
      "stage": "pixel"
    },
    {
      "name": "vs",
      "function": "vs",
      "stage": "vertex"
    },
    {
      "name": "ps",
      "function": "ps",
      "stage": "pixel"
    }
  ]
}
