{
  "format": "fe.shader",
  "schema_version": 1,
  "guid": "55a7aebe-cf37-47bf-b241-587f76ce662e",
  "name": "Visibility",
  "notes": "Visibility buffer path (M4.2-M4.6): cluster culling, BVH LOD selection over resident pages with page requests, two-pass HZB occlusion, mesh-shader and compute (software) raster with 64-bit atomics, compute material pass (in shading bins, classification and one indirect dispatch per bin, when materials use more than one program) and debug views (fe_render::scene_gpu).",
  "source": "Visibility.hlsl",
  "max_permutations": 1,
  "entries": [
    {
      "name": "vis_clear",
      "function": "vis_clear",
      "stage": "compute"
    },
    {
      "name": "cull_clusters",
      "function": "cull_clusters",
      "stage": "compute"
    },
    {
      "name": "vinstance_args",
      "function": "vinstance_args",
      "stage": "compute"
    },
    {
      "name": "select_clusters",
      "function": "select_clusters",
      "stage": "compute"
    },
    {
      "name": "retest_clusters",
      "function": "retest_clusters",
      "stage": "compute"
    },
    {
      "name": "occlusion_args",
      "function": "occlusion_args",
      "stage": "compute"
    },
    {
      "name": "cluster_args",
      "function": "cluster_args",
      "stage": "compute"
    },
    {
      "name": "hzb_build",
      "function": "hzb_build",
      "stage": "compute"
    },
    {
      "name": "vis_ms",
      "function": "vis_ms",
      "stage": "mesh"
    },
    {
      "name": "vis_sw",
      "function": "vis_sw",
      "stage": "compute"
    },
    {
      "name": "vis_ps",
      "function": "vis_ps",
      "stage": "pixel"
    },
    {
      "name": "vis_shade",
      "function": "vis_shade",
      "stage": "compute"
    },
    {
      "name": "vis_classify",
      "function": "vis_classify",
      "stage": "compute"
    },
    {
      "name": "vis_bin_args",
      "function": "vis_bin_args",
      "stage": "compute"
    },
    {
      "name": "vis_shade_background",
      "function": "vis_shade_background",
      "stage": "compute"
    },
    {
      "name": "vis_shade_standard",
      "function": "vis_shade_standard",
      "stage": "compute"
    },
    {
      "name": "vis_shade_unlit",
      "function": "vis_shade_unlit",
      "stage": "compute"
    },
    {
      "name": "vis_shade_coat",
      "function": "vis_shade_coat",
      "stage": "compute"
    },
    {
      "name": "vis_gi_gather",
      "function": "vis_gi_gather",
      "stage": "compute"
    },
    {
      "name": "vis_screen_probe_place",
      "function": "vis_screen_probe_place",
      "stage": "compute"
    },
    {
      "name": "vis_gtao_depth",
      "function": "vis_gtao_depth",
      "stage": "compute"
    },
    {
      "name": "vis_gtao",
      "function": "vis_gtao",
      "stage": "compute"
    },
    {
      "name": "vis_gtao_blur",
      "function": "vis_gtao_blur",
      "stage": "compute"
    },
    {
      "name": "fog_ambient_update",
      "function": "fog_ambient_update",
      "stage": "compute"
    },
    {
      "name": "fog_inject",
      "function": "fog_inject",
      "stage": "compute"
    },
    {
      "name": "fog_integrate",
      "function": "fog_integrate",
      "stage": "compute"
    },
    {
      "name": "fog_apply",
      "function": "fog_apply",
      "stage": "compute"
    }
  ]
}
