{
  "format": "fe.shader",
  "schema_version": 1,
  "guid": "55c24879-a7d1-4164-9bd8-5f1e6605be86",
  "name": "Scene",
  "notes": "GPU scene: delta upload, frustum culling into indirect draws, instanced draw (fe_render::scene_gpu).",
  "source": "Scene.hlsl",
  "max_permutations": 1,
  "entries": [
    {
      "name": "taa_resolve",
      "function": "taa_resolve",
      "stage": "compute"
    },
    {
      "name": "stability_measure",
      "function": "stability_measure",
      "stage": "compute"
    },
    {
      "name": "rt_debug",
      "function": "rt_debug",
      "stage": "compute"
    },
    {
      "name": "rt_shading",
      "function": "rt_shading",
      "stage": "compute"
    },
    {
      "name": "rt_reference",
      "function": "rt_reference",
      "stage": "compute"
    },
    {
      "name": "rt_reflect",
      "function": "rt_reflect",
      "stage": "compute"
    },
    {
      "name": "reflect_temporal",
      "function": "reflect_temporal",
      "stage": "compute"
    },
    {
      "name": "reflect_spatial",
      "function": "reflect_spatial",
      "stage": "compute"
    },
    {
      "name": "reflect_composite",
      "function": "reflect_composite",
      "stage": "compute"
    },
    {
      "name": "gi_schedule",
      "function": "gi_schedule",
      "stage": "compute"
    },
    {
      "name": "gi_trace",
      "function": "gi_trace",
      "stage": "compute"
    },
    {
      "name": "gi_irradiance",
      "function": "gi_irradiance",
      "stage": "compute"
    },
    {
      "name": "gi_visibility",
      "function": "gi_visibility",
      "stage": "compute"
    },
    {
      "name": "cache_clear",
      "function": "cache_clear",
      "stage": "compute"
    },
    {
      "name": "cache_reset",
      "function": "cache_reset",
      "stage": "compute"
    },
    {
      "name": "cache_maintain",
      "function": "cache_maintain",
      "stage": "compute"
    },
    {
      "name": "cache_cut",
      "function": "cache_cut",
      "stage": "compute"
    },
    {
      "name": "cache_relist",
      "function": "cache_relist",
      "stage": "compute"
    },
    {
      "name": "cache_update",
      "function": "cache_update",
      "stage": "compute"
    },
    {
      "name": "cache_commit",
      "function": "cache_commit",
      "stage": "compute"
    },
    {
      "name": "cache_warm",
      "function": "cache_warm",
      "stage": "compute"
    },
    {
      "name": "screen_probe_trace",
      "function": "screen_probe_trace",
      "stage": "compute"
    },
    {
      "name": "screen_probe_filter",
      "function": "screen_probe_filter",
      "stage": "compute"
    },
    {
      "name": "exposure_clear",
      "function": "exposure_clear",
      "stage": "compute"
    },
    {
      "name": "exposure_histogram",
      "function": "exposure_histogram",
      "stage": "compute"
    },
    {
      "name": "atmosphere_transmittance",
      "function": "atmosphere_transmittance",
      "stage": "compute"
    },
    {
      "name": "atmosphere_multiscatter",
      "function": "atmosphere_multiscatter",
      "stage": "compute"
    },
    {
      "name": "atmosphere_sky_view",
      "function": "atmosphere_sky_view",
      "stage": "compute"
    },
    {
      "name": "atmosphere_aerial",
      "function": "atmosphere_aerial",
      "stage": "compute"
    },
    {
      "name": "atmosphere_environment",
      "function": "atmosphere_environment",
      "stage": "compute"
    },
    {
      "name": "atmosphere_irradiance",
      "function": "atmosphere_irradiance",
      "stage": "compute"
    },
    {
      "name": "light_cull_reset",
      "function": "light_cull_reset",
      "stage": "compute"
    },
    {
      "name": "light_cull",
      "function": "light_cull",
      "stage": "compute"
    },
    {
      "name": "clear",
      "function": "clear",
      "stage": "compute"
    },
    {
      "name": "scatter",
      "function": "scatter",
      "stage": "compute"
    },
    {
      "name": "cull_reset",
      "function": "cull_reset",
      "stage": "compute"
    },
    {
      "name": "cull",
      "function": "cull",
      "stage": "compute"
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
    },
    {
      "name": "ps_motion",
      "function": "ps_motion",
      "stage": "pixel"
    },
    {
      "name": "background_motion_ps",
      "function": "background_motion_ps",
      "stage": "pixel"
    },
    {
      "name": "background_vs",
      "function": "background_vs",
      "stage": "vertex"
    },
    {
      "name": "background_ps",
      "function": "background_ps",
      "stage": "pixel"
    },
    {
      "name": "resolve_ps",
      "function": "resolve_ps",
      "stage": "pixel"
    }
  ]
}
