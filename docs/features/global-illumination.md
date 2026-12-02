# Global Illumination (Runtime, Dynamic)

| | |
|---|---|
| **Status** | In progress: [M7 plan](../STATUS.md#m7-plan-global-illumination) (M7.1 done of M7.1–M7.9) |
| **Milestone** | M7 (v1: probe clipmap + reflections) · M11 (v2: final gather, ReSTIR) |
| **Crates** | `fe_gi` |
| **Depends on** | [Renderer](renderer.md), [RHI](rhi.md) (ray queries, AS), [Virtual geometry](virtual-geometry.md) (proxy meshes), [Virtual texturing](virtual-texturing.md) (low mips for hit shading), [Lighting & shadows](lighting-and-shadows.md) |
| **Tests** | [TESTING.md → Global illumination](../TESTING.md#global-illumination) |

## Goals
- **Fully dynamic** diffuse GI and specular reflections. Nothing is baked, and lighting reacts to moving lights, time of day, moving objects and level changes (doors opening, destruction).
- **Multi-bounce** indirect light, sky occlusion and emissive surfaces acting as light sources.
- Works in large open worlds (camera-centered, no per-level setup) and in interiors without heavy light leaking.
- Scalable quality tiers with predictable cost.

## Non-goals (v1)
- Software tracing for hardware without RT (D-003 / D-009).
- Caustics, and refraction through translucency (beyond simple approximations).

## Approach (D-009)

GI is built in two stages. Each stage ships something usable, and v2 reuses everything from v1.

### v1 (M7): RT probe clipmap + RT reflections
- **Irradiance probe clipmap:** 4–6 nested cascades of probe grids centered on the camera (e.g. 32³ probes per cascade, with spacing doubling per level).
  - Each probe stores **irradiance** (octahedral, ~8×8 texels, RGB11 / RGB16F) and **visibility** (mean distance + mean squared distance, ~16×16 texels). The visibility data is used for Chebyshev-test leak prevention.
  - Each frame, a budgeted subset of probes traces N rays (e.g. 128–256) with **inline ray queries** against the TLAS (proxy meshes from virtual geometry, plus the traditional meshes).
  - **Hit shading:** a simplified material (albedo from a low VT mip or the material's average, plus emissive) + direct lighting with shadow-ray visibility (or a VSM lookup when inside the view) + **previous-frame probe irradiance at the hit**. This gives infinite bounces that converge over time.
  - Probe relocation (pushing probes out of geometry) and probe states (inactive inside walls) to reduce leaks.
  - Probes are updated using temporal hysteresis that adapts when lighting changes quickly.
- **Sampling on screen:** per-pixel trilinear probe interpolation with visibility weighting and normal bias. Combined with **SSAO / GTAO** to add small-scale occlusion.
- **Reflections:** RT reflections for roughness below a threshold (e.g. < 0.4), traced at half resolution, hit-shaded like the probes (with probe GI for the indirect term), and denoised spatio-temporally. Rough surfaces fall back to probe irradiance / a prefiltered sky.
- **Sky:** sky visibility is part of the probe rays (misses sample the sky), so sky occlusion works dynamically.

### v2 (M11): Screen-space final gather + ReSTIR
- **Screen probes:** adaptive placement (e.g. one probe per 16×16 pixel tile, plus extra probes where depth or normals change). They trace rays importance-sampled from the previous frame's radiance and the BRDF.
- Rays trace the TLAS for short distances, then **fall back to the v1 probe clipmap** as a world-space radiance cache for long distances. This avoids noise from long rays and keeps the cost bounded.
- **ReSTIR GI** temporal and spatial resampling of sample paths to cut variance.
- Denoising: temporal accumulation with reprojection and history rejection, followed by a spatial filter guided by depth, normals and roughness.
- Reflections and diffuse GI share traces and radiance caches.
- Translucency and volumetric fog keep sampling the probe clipmap.

## Implemented (M7.1: ray tracing the scene)
- **The scene's acceleration structures** (`fe_render::rt_scene::RtScene`, owned by the scene renderer; `SceneRenderer::set_ray_tracing`, `--ray-tracing on`):
  - **A BLAS per mesh:** one geometry per submesh, so `GeometryIndex()` is the submesh and the draw is `GpuMesh::first_draw + GeometryIndex()`. Opaque for now (alpha test comes with hit shading). Virtual geometry meshes use their proxy mesh.
  - **When BLASes are built:** once an instance of the mesh is in the TLAS selection, nearest meshes first, at most 2M triangles a frame (the first build of a frame always runs).
  - **Compaction:** every BLAS is built compactable. Its compacted size is read back when the frame slot comes around, and the BLAS is copied into a buffer of that size. The copy runs even when the size is no smaller (WARP), so there is one path and the size is checked.
  - **Memory budget** (`set_rt_blas_budget`, 512 MiB by default): BLAS memory is counted in the 64 KiB granules placed buffers take. A build past the budget evicts the BLASes unused for longest; ones in this frame's TLAS never go. When nothing can go, the build waits.
- **The TLAS:**
  - **Which instances:** the live instances nearest the camera (distance to their bounding sphere), at most the instance budget (`set_rt_instance_budget`, 65,536 by default), ordered by slot. `InstanceID()` is the instance's slot.
  - **Kept up to date cheaply:** the selection works from a mirror of each slot's bounds and mesh, fed by the instance updates the scatter upload already gets, so a frame touches only what changed. The mirror is filled from the scene when ray tracing starts or resumes.
  - **Selecting when instances exceed the budget:** if every live instance fits, all are in. Otherwise the selection is gathered over 8 frames, a share of the slots each frame, skipping slots farther than 1.5 times the last selection's farthest plus 4 m.
  - **Rebuild, refit or keep:**
    - Left alone while nothing changes.
    - Refitted while only transforms change, at most 60 times in a row.
    - Built when instances come, go or change mesh, and whenever a BLAS was built, compacted or evicted, since a new BLAS may sit at a freed one's address.
  - **Upload:** instance descriptions go through its own upload ring.
- **One graph pass:** `rt-build` does the compaction copies, BLAS builds, compacted size readback and the TLAS build or refit, with its own barriers for the BLASes. The TLAS is a graph resource (`BufferUse::AccelerationStructureBuild` there, `BufferUse::AccelerationStructure` in passes that trace). Frame constants carry its view (`SceneFrame::rt`).
- **RT debug view** (`DebugView::RayTraced`, `--rt-debug instances`; both scene paths, turns ray tracing on):
  - A primary ray per pixel through the TLAS (`rt_debug` in `Scene.hlsl`), shown in place of the scene color without TAA.
  - Each instance gets a colour hashed from its slot, darker near triangle edges; the alpha is the slot + 1.
- **Measured** (RTX 5060 Ti, 1080p):
  - **Compaction** shrinks BLASes 2.8×: `VGeoField`'s 3 proxy BLASes 1,108 → 394 KiB, `LightingLab`'s 17 meshes 3,293 → 1,143 KiB (1,920 KiB allocated in granules).
  - **TLAS work:** a build of 65,536 instances costs 0.50 ms and a refit 0.25–0.29 ms; static scenes keep the TLAS (no pass).
  - **Debug view:** 0.32 ms (`VGeoField`) and 0.23 ms (`LightingLab`).
  - **CPU:** `Instances100k` +0.5 ms a frame and `Instances1M` +1.3 ms (median), with the budget's 65,536 nearest of 1M in the TLAS.
- **Verified:**
  - **Unit tests:** every live instance selected while they fit; past the budget the nearest gathered over frames (also after the camera moves 50 km); keep, refit or build decisions; eviction order.
  - **GPU** (`rt_scene.rs`, both scene paths), on boxes (rotated, scaled), a ground quad and a virtual geometry mesh with compacted BLASes:
    - At all 18,271 pixels away from silhouettes, the instance the RT view hits is the one a CPU ray cast through the same triangles hits.
    - It covers what the raster covers, and its colours are the instances'.
    - With room for one instance the TLAS holds the nearest. With room for two BLASes, a walk past four meshes evicts the ones left behind.
    - A moving instance refits the TLAS (and the refitted TLAS has it where it moved), a static scene keeps it, and a new instance builds it.

## Key technical challenges
| Challenge | Plan |
|---|---|
| RT geometry ≠ rendered geometry (virtual geometry) | Proxy meshes with conservative self-intersection bias. Screen-space tracing first (hi-Z) for fine detail near the camera |
| TLAS updates for large, streamed worlds | TLAS of the nearest instances within an instance budget, kept, refitted or built per frame; BLAS built when an instance needs it, compacted, with a BLAS memory budget (M7.1) |
| Light leaking | Visibility (Chebyshev) weighting, probe relocation, wall thickness guidance for content, and screen probes in v2 |
| Lag when lighting changes | Adaptive hysteresis, prioritized probe updates near changes, and screen-space gathers in v2 |
| Hit shading cost | Low-res VT mips, simplified material evaluation, direct light from a cached shadow term |

## Quality tiers
| Tier | Diffuse | Reflections | Target GPU cost @ 1440p (RTX 3070-class) |
|---|---|---|---|
| Low | Probe clipmap (reduced updates), GTAO | Probe / sky fallback | ≤ 1.5 ms |
| Medium | Probe clipmap, GTAO | RT half-res, roughness < 0.3 | ≤ 3.0 ms |
| High | v2 screen probes + clipmap | RT half-res, roughness < 0.5 | ≤ 5.0 ms |
| Epic | v2 + ReSTIR GI, more rays | RT full-res | ≤ 8.0 ms |

## Work breakdown
_The M7 plan in [STATUS.md](../STATUS.md#m7-plan-global-illumination) orders v1 into steps M7.1–M7.9: the scene's TLAS (1), hit shading and the reference path tracer on real scenes (2, item 9 here), one cascade (3), bounces and emissive light (4), the clipmap (5), GTAO (6), reflections (7), volumetric fog (8), the exit demos (9)._

1. TLAS management (instance selection, BLAS lifecycle, budgets) and an RT debug view
2. Single-cascade probe grid: trace, hit shading, irradiance + visibility update, sampling
3. Clipmap cascades + camera scrolling + probe relocation/states
4. Multi-bounce via the previous-frame probes; emissive surfaces
5. RT reflections + denoiser
6. GTAO integration and composite
7. (v2) Screen probes + world cache fallback
8. (v2) ReSTIR GI + denoising
9. Reference path tracer (offline/debug mode) for ground-truth comparisons. **It is needed early for testing.**

## Open questions
- Should a surface cache (cards/atlas) replace hit shading in v2 for better quality and cost? Decide based on the v1 hit-shading cost we measure.
- Spherical Gaussians or SH for probes instead of octahedral irradiance, to support directional (glossy) lookups?
