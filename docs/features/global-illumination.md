# Global Illumination (Runtime, Dynamic)

| | |
|---|---|
| **Status** | In progress: [M7 plan](../STATUS.md#m7-plan-global-illumination) (M7.1–M7.8 done of M7.1–M7.9) |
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

### v2 (brought forward from M11, proposed 2026-12-05): screen probes and a sparse world radiance cache
_Replaces the probe clipmap. Proposed, not started; D-009 is revised to match. The detailed design (data layouts, passes, budgets, requirements and checks) is [research/gi-v2-design.md](../research/gi-v2-design.md)._

**Stability first, and game ready:** the image must not flicker, also under fast camera motion (fast strafes, quick turns, flicks), and the cost must be fixed and predictable. Every cause of flicker seen in v1 and in other GI solutions has a rule in the design (no per-sample change detector, independent low-discrepancy rays per probe, stable probe placement, smooth level blends, a cache kept warm all around the camera), and a temporal instability metric (each frame against the previous one reprojected through the motion vectors) measures it along fixed camera paths at every step.

**No light leaks:** v1 leaks (in `GIOutdoor` at sunset the hall's back wall gets blotchy light under the roof that the path tracer does not show). In v2 screen probes sit on the lit surface and take light only from their own rays, pixels blend only probes on their plane that the depth buffer shows unobstructed, rays are read from the cache only at hit surfaces, and cache cells whose samples disagree split. Checked by a sealed thin-walled box in full sun, a floor continuing under a wall, and tighter in-shade limits against the reference.

**Why v1 is replaced, not extended:** its probes are dense, uniform grids that scroll with the camera. Most probes sit in air or inside solid ground and add nothing, and coverage ends at a fixed distance from the camera (about 60 m across and 28 m tall with `GIOutdoor`'s settings), past which shading falls back to unoccluded sky light. That fallback edge moves with the camera and shows as a band. Cells several metres wide leak light through thin walls, and the stability rests on finely tuned change detection (the 2026-12-05 fix rounds). More cascades would push the edge out but keep every one of these problems.

**The design:** GI where the surfaces are, at a density that follows the screen, with no edge.
1. **Screen probes** (near and far field, everything on screen):
   - **Placement:** one probe per 16 × 16 pixel tile, on a visible surface pixel of the tile (from the visibility buffer's depth and normal, the pixel picked with a jitter each frame). Tiles whose depth or normals vary get extra probes at 8 × 8 (an appended list, within a budget). Anything visible gets probes at any distance.
   - **Tracing:** 64 rays a probe (8 × 8 octahedral radiance) by inline ray queries, importance-sampled from the probe's reprojected radiance last frame times the cosine lobe. Rays trace to their hit (misses take the sky). Hits are shaded as now (`RtHit.hlsli`: direct light with shadow rays, emission), with the world cache's light at the hit for the further bounces.
   - **Filtering:** temporal, by reprojecting each probe's world position into last frame's probes (rejected on depth, normal and disocclusion), with a hysteresis driven by measured variance. Then spatial, over neighbouring probes weighted by plane distance, normal and angle error, so each probe's 64 rays act like many more.
   - **Gather:** per pixel, the four nearest probes' irradiance (from the filtered radiance), weighted by plane distance and normal; where no probe fits, the world cache. GTAO keeps the small-scale occlusion.
2. **World radiance cache** (multiple bounces, the far end of rays, volumes):
   - **A sparse spatial hash grid:** an entry is a cell of world space plus a normal octant, allocated when a ray or a pixel first asks for it, in a fixed table (for example 2^20 entries), evicted when unused for a number of frames.
   - **Cells grow with distance from the camera** (size doubling per distance band, with the band boundary jittered per lookup so it never shows as an edge). There is no outer limit: the cache covers whatever rays reach.
   - **Updates:** screen-probe rays write their hits' light into the entries at the hit, and a budget of entries traces a few rays of its own each frame, so entries no probe looks at still converge. Lights switching show at once in rays and reach the cache within a few updates.
   - **Leaks:** cells near the camera are small, the normal's direction keeps the two sides of a wall apart, lookups are biased along the normal, and a cell whose samples disagree (coplanar floors on either side of a wall) splits into finer cells.
3. **Reflections** read the world cache at their hits (in place of the probe clipmap). Rough surfaces past the reflection threshold use the screen probes' radiance along the reflection.
4. **Volumetric fog and translucency** read the world cache by position (the octants averaged).
5. **ReSTIR GI** (Epic): per-pixel reservoirs of indirect samples with temporal and spatial reuse, on top of the screen probes.

**Steps** (each with its tests, `fe ci --quick` and a commit; the clipmap stays until step 4 replaces it):
0. **Measuring first** (done): the temporal instability metric and `fe gi-stability` along fixed camera paths, leak scenes as GPU tests, limits in shade in `fe gi-reference` with a sunset demo, and v1's numbers on all of them (below, "GI v2 step 0").
1. **World radiance cache:** the hash table, allocation, distance bands, update rays, a debug view; shading reads it directly. GI then reaches every distance (coarsely), which fixes the edge first.
2. **Screen probes:** placement, tracing with the cache at the end of rays, temporal filtering, the per-pixel gather.
3. **Quality of the screen probes:** adaptive placement, importance sampling, spatial filtering.
4. **Everything else on the new caches:** reflections, fog and translucency; the probe clipmap and its change detection are removed.
5. **Tiers, cost and the exit demos:** Low, Medium and High against their targets, the three demos against the reference, and new checks for coverage at any distance (GI present on a surface 500 m away) and for stability with a moving camera (frame-to-frame change along a fixed camera path).
6. **ReSTIR GI** for Epic.

**Checks carried over:** the white furnace (multiple bounces converge to their prediction), the Cornell box against the reference after a light switches, sky occlusion, no leaks through 0.25 m walls, and a still view stable from frame to frame.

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

## Implemented (M7.2: hit shading and the reference on real scenes)
- **Rays through the scene** (`Engine/Shaders/RtHit.hlsli`):
  - **Hits as surfaces:** a hit's instance is `InstanceID()` (its slot) and its draw `GpuMesh::first_draw + GeometryIndex()`. Its triangle comes from the scene's index and vertex buffers (frame constants carry an index buffer view), transformed by the instance like the raster. Vertex normals decide which side is the front, so meshes wound against their normals still shade.
  - **Alpha test:** submeshes of alpha-tested materials are not opaque in their BLAS. Ray queries test candidate hits against the base colour's alpha at the ray cone's footprint. A mesh whose materials change their alpha test builds its BLAS again.
  - **Ray origins:** offset off the surface (Wächter & Binder). That is enough while rays start on the proxy triangles they hit; rays from raster surfaces onto proxies come with M7.3.
- **One material evaluation for hits:** the raster's `shade` is split into `surface_material`, `shading_surface` and `sky_light`, and hits use the same pieces.
  - **Texture level:** a ray cone gives the footprint (isotropic, at least a minimum the caller sets: hit shading reads materials at a low mip).
  - **Virtual textures:** read from their mip tail, with no tiles and no feedback (the reference's primary hits read the resident tiles).
  - **Emissive:** display-referred on screen, as the raster's; luminance when it lights other surfaces.
- **Direct light at hits** (`rt_direct`):
  - **The sun:** over its disc, with a shadow ray. With an atmosphere it is scaled by the transmittance towards the sun from the hit, relative to the camera's.
  - **Local lights:** the strongest shadowed lights get a shadow ray each, within a budget (`SceneRenderer::set_rt_light_budget`, 4 by default, at most 8). One more light, picked from the rest in proportion to its light, stands for all of them, so the result stays unbiased. Lights that cast no shadows need no ray (`GpuLight::flags`).
  - **The sky:** the raster's split-sum sky light, unoccluded (the probes' misses give it occlusion from M7.3).
- **Lights near a hit** (`fe_render::rt_lights`):
  - **The grid:** a world-space grid of the lights whose range reaches each cell, made on the CPU each frame. It covers the ranged lights' bounds within 256 m of the camera, in 16 × 8 × 16 cells. Lights without a range are in a global list.
  - **Exact:** no ranged light reaches a point outside its cells. When the camera's reach cuts lights off, hit shading sees only the global lights outside the grid, and the reference looks at every light there.
- **Debug views:** `--rt-debug shading` (`DebugView::RtShading`) shows primary rays shaded as hits are, then the atmosphere as the raster. The raster keeps shading under every ray traced view, so auto exposure measures the scene.
- **The reference path tracer on the scene** (`--rt-debug reference`, `DebugView::Reference`, `SceneReference`): it reads the scene's TLAS, geometry, materials (the shading model's BRDF, single scattering), sun, local lights, sky and atmosphere instead of its own scene description.
  - **Estimator:** next event estimation for the sun and every local light the light grid gives a vertex, with shadow rays. Emissive surfaces and the sky are found by BSDF sampling, which is unbiased but slow for small emitters. BSDF sampling and Russian roulette as `ReferenceBsdf.hlsl`.
  - **Accumulation:** a running mean and Welford sums per pixel. It starts over when the view, lights, materials, settings or the TLAS change, or an instance moves. Samples are stored divided by their exposure, so auto exposure does not restart it.
- **Measured** (RTX 5060 Ti, 1080p, about 2.1 M primary rays):
  - **Hit shading of primary rays:** 0.17 ms (`LocalShadows`), 0.20 ms (`Sky`, with the atmosphere), 0.51 ms (`VGeoField`, 4,097 instances), 2.0 ms (`LightingLab`, 1,000 point lights). Without the light grid `LightingLab` took 15.9 ms.
  - **The reference, one sample per pixel:** 0.26 ms (`LocalShadows`), 0.32 ms (`Sky`), 2.0 ms (`VGeoField`), 11.6 ms (`LightingLab`, where every vertex sees dozens of lights).
  - **Surface cache decision:** hit shading costs about 0.1–1 ns a hit, and the probes trace far fewer rays than primary rays. So v1 keeps hit shading; a surface cache stays a v2 option for quality, not cost.
- **Verified** (GPU, `rt_hit.rs`):
  - **Against the raster:** hit shading of primary rays matches the forward raster's shading of the same frame within 1 % + 0.001 at all 10,208 pixels away from edges. The scene has a textured box with mips, a glossy metal box, an emissive box, an alpha-tested quad with a hole and a ground, under a uniform sky and unshadowed point and spot lights. Worst pixel: 0.3 % off.
  - **Direct light against the reference:** with a sun and shadowed point lights, hit shading with a budget for every light equals the reference's direct light at every pixel. With a budget of one light, the mean of 48 frames converges to it (χ² 1.13, mean ratio 0.99998).
  - **The reference against `ReferenceTracer` (D-024) on the same triangles:**
    - Direct light on spheres of the standard material (sun, point light, sky): χ² 1.03 and 1.07.
    - Every bounce in a Cornell box lit by a point light: χ² 1.007, mean ratio 1.0004.
  - **Unit tests:** every point the light grid covers lists every light that reaches it; the camera bounds the grid.

## Implemented (M7.3: one probe cascade)
- **Probes** (`fe_render::gi`, `Engine/Shaders/Probes.hlsli`; `SceneRenderer::set_gi`, `--gi on`, off by default, turns ray tracing on):
  - **The grid:** `GiSettings::probes` probes (24 × 12 × 24 by default in M7.3; M7.5 changed the defaults) `spacing` metres apart (2 m), placed around the camera on multiples of the spacing. When the camera crosses a cell the grid moves and the probes start over; the clipmap scrolls them instead (M7.5).
  - **Storage:** each probe's irradiance (lux, octahedral, 8 × 8 texels) and visibility (mean and mean squared distance, 16 × 16), each tile with a one-texel border copied across the octahedron's edges so bilinear filtering wraps, in two half-float atlases. **Decision (the open question):** octahedral irradiance rather than spherical harmonics. Glossy lookups come from RT reflections (M7.7), not from the probes.
- **Each frame** (graph passes `gi-trace`, `gi-irradiance`, `gi-visibility`, before shading):
  - **Tracing:** every probe traces `rays` rays (128 by default) with inline ray queries. The rays are a spherical Fibonacci set turned by a random rotation each frame.
  - **What the rays see:** a hit's light comes from M7.2's hit shading without the sky: direct light with shadow rays, plus emission. A miss sees the sky, so the sky term gets occlusion. A ray that hits a back face marks the probe as seeing inside geometry.
  - **Update:** irradiance is π times the cosine-weighted mean radiance of the rays; visibility is the mean distance and mean squared distance under a cos⁵⁰ lobe, with misses at 1.5 spacing diagonals. Both blend with the stored values by the hysteresis (0.97). After a reset the first updates are a running mean, so the first frame already holds a full estimate.
  - **Probes inside geometry:** the share of a probe's rays that hit back faces is stored with its irradiance. Shading skips probes where it is at least a quarter, an early part of M7.5's probe states.
- **Shading** (both scene paths): the probes' light replaces the sky's where the grid covers a point, fading to the sky over the grid's last cell.
  - **The eight probes around the point** (DDGI): the point is moved off its surface along the geometric normal (0.05 spacings) and towards the viewer (0.2). Each probe is weighted trilinearly, by the direction to it against the normal, and by Chebyshev visibility from its distances. Small weights are crushed.
  - **Diffuse:** the irradiance along the normal. **Specular:** the irradiance along the reflection, as the incoming light until RT reflections (M7.7): blurred, but occluded, so interiors no longer reflect the sky.
- **GI debug view:** `--gi-debug irradiance` (`DebugView::Gi`) shows the probes' irradiance on white diffuse surfaces.
- **Measured** (RTX 5060 Ti, 1080p, all 6,912 probes × 128 rays every frame):
  - **Tracing:** `gi-trace` 0.10 ms (`Sky`), 0.24 ms (`VGeoField`), 1.1 ms (`LightingLab`, 1,000 point lights at the hits).
  - **Update:** `gi-irradiance` 0.12 ms and `gi-visibility` 0.36 ms on every map. A thread per interior texel with the border copied from group memory halved them, from 0.27 and 0.55.
  - **Shading:** reading the probes adds 0.03 ms to `vis-shade` on `Sky`.
  - **The budget:** M7.5's per-frame ray budget updates a share of the probes each frame.
- **Verified** (GPU, `gi_probes.rs`; unit tests in `fe_render::gi`):
  - **A uniform sky with no geometry:** every texel of every probe holds π times the sky's luminance within 0.2 %, and its visibility saturates.
  - **An emissive white furnace:** inside a closed box whose walls glow with luminance Le, every probe holds π·Le from its first update. Probes half a metre outside the walls are marked inside geometry. The walls shade to Le + albedo · Le (emission plus one bounce) within 0.07 %.
  - **A Cornell box lit by a point light** (the probes' indirect light against the reference's one bounce, in 8 × 8 pixel blocks):
    - At 8 cm spacing (about 7 probes across the box): mean ratio 1.05, median block error 9 %, 90th percentile 22 %.
    - At 4 cm the errors drop to 7.5 % and 16 %, so most of what is left is probe resolution. The worst blocks are the upper back wall near the light, where the bounced light changes fastest.
  - **Unit tests:** the ray set covers the sphere evenly, the octahedral mapping round-trips, border texels continue across the octahedron's edges, the grid centres on the camera and snaps, and the settings stay within the atlases' limits.

## Implemented (M7.4: bounces, emissive light, adaptive hysteresis)
- **Bounces:** from the second update after a reset, a probe ray's hit adds the previous frame's probe light at the hit (`GI_HISTORY`), so every frame adds a bounce and the probes converge on the multi-bounce answer. Before there is a history, hits get the sky as far as the grid does not cover them.
- **Emissive light:** emissive surfaces light the scene through the probe rays that hit them. No light sampling of emitters: few of a probe's rays find a small one, so its light is noisy at first and converges over frames.
- **Inside geometry:** the share of a probe's rays that hit back faces moved from the irradiance's alpha to the visibility's blue channel.
- **Adaptive hysteresis** (`gi_irradiance` in `Scene.hlsl`): a texel keeps its history (0.97) while the light is steady and drops it when the light changes. Three detectors are measured against noise, and the largest wins:
  - **Noise:** each frame's noise comes from split samples: the rays are halved four ways by the bits of their index, and the halves' difference gives the variance with the rays' stratification respected. The level is the larger of the running noise and this frame's noise, at least 0.1 % of the light.
  - **Per texel:** this frame's change and its drift (a running mean of changes, which noise averages out of) against the texel's noise.
  - **Per probe:** the same for the probe's mean light over its 64 texels, its noise from the texels' split differences averaged (so their shared rays count).
  - **Per neighbourhood:** the 3 × 3 × 3 probes' drifts summed against their noise. A switched light moves a whole region coherently, its noise is partly independent between probes, so this sees gaps far below a texel's noise (which is 26 to 55 % of its light in a Cornell box). It uses last frame's statistics only: each probe writes them into one of two corner texels of its history tile, alternating by frame parity, so neighbours (other groups of the dispatch) are read deterministically, and firing does not depend on this frame's sample.
  - **Hysteresis:** `h · (1 − smoothstep(2, 4, change))`.
- **What sets the response:** probe rays read the previous frame's probes, so after a light goes off the old light leaves through the bounces at the scene's bounce gain per frame even without any history: in the Cornell box about four frames to within 15 %, noisily. Detection keeps the history dropped while the change is coherent and lets the probes settle without that noise.
- **The probes' converged answer** is about 6 % above the reference in the Cornell box (the M7.3 one-bounce overestimate, carried through the bounces). Fixed hysteresis gets there only slowly (1.00 at 32 frames, 1.05 at 100, 1.06 at 300), which is why earlier checks at 32 frames read 1.00.
- **Measured** (RTX 5080, 1080p, 6,912 probes): `gi-irradiance` 0.126 ms on `Sky` (0.099 ms with per-texel detection only); `gi-visibility` 0.17 ms; `gi-trace` 0.07 ms on `Sky`, 0.57 ms under `LightingLab`'s 1,000 lights.
- **Verified** (`gi_probes.rs`):
  - **Furnace:** the emissive white furnace converges within 0.8 % of π·Le / (1 − ρ) at the probes and 0.3 % of Le / (1 − ρ) at the walls, and goes dark (0.006 % left) 12 frames after its emission goes off.
  - **Light switched off:** the Cornell box lit by two point lights, 16 frames after one goes off, against the reference's multi-bounce indirect light of the one left: mean ratio 1.08, median block error 9.9 %, 90th percentile 23 %. The response after the switch:

    | Frames after | 1 | 2 | 4 | 8 | 16 | 24 |
    |---|---|---|---|---|---|---|
    | Per-texel detection (the WIP) | 1.84 | 1.81 | 1.72 | 1.44 | 1.23 | 1.16 |
    | All three detectors | 1.89 | 1.67 | 1.35 | 1.14 | 1.08 | 1.10 |
    | No history at all (the floor) | 1.61 | 1.39 | 1.15 | 1.11 | 1.10 | 1.14 |

  - **Ceiling light:** the Cornell box lit only by its own emissive ceiling light, after 64 frames, against the full reference (2,048 samples): mean ratio 1.08, median block error 13 %, 90th percentile 28 %.
- **Findings:** [research/gi-m7.4.md](../research/gi-m7.4.md) (how the detection was arrived at).

## Implemented (M7.5: the clipmap)
- **Cascades** (`GiSettings::cascades`, 4 by default, at most 6; `--gi-cascades`): grids of `probes` probes each (16 × 8 × 16 by default), cascade k's probes `spacing` · 2^k apart (1 m by default: 16 m across for the finest cascade, 128 m for the fourth). Each grid is centred on the camera and snapped to its own spacing. The probe states and the atlases hold every cascade (cascade k's tiles are rows `probes.z · k` onwards). Each frame's cascade records (origin cell, spacing, period: `GpuGiCascade`) go through the upload ring.
- **Scrolling:** a probe's storage slot is its world cell modulo the grid size (`gi::storage_coord`). As the camera moves, the probes that stay keep their slots, tiles and history. Each slot's state (`GpuProbe`, a persistent buffer) records the cell it holds, so a slot whose cell differs has just entered the grid and starts over: offset 0, a running mean from its first update. The CPU tracks nothing per probe, and M7.3's whole-grid reset is gone.
- **Per-probe hysteresis:** each probe's own update count gives its running mean (`gi_probe_hysteresis`), in place of one count for the whole grid. Shading skips a probe until its first update in its new cell.
- **The schedule** (pass `gi-schedule`, a thread per probe; `GiSettings::period`): cascade k's probes update every 2^k frames, staggered by slot, so a frame updates about 1.9 grids' worth of probes for four cascades. Probes that just entered the grid update every frame, as do probes whose light changed at their last update (M7.4's per-probe detector) and probes in their first frames. Inactive probes update eight times less often. Unscheduled probes' groups return at once in the trace and update passes; every probe is dispatched, so results stay deterministic.
- **Relocation** (in `gi_visibility`, DDGI):
  - **Inside geometry** (at least a quarter of a probe's rays hit back faces): the probe moves out through the nearest back face, plus 0.2 spacings.
  - **Near a surface** (within 0.2 spacings): it moves away from the nearest surface.
  - **Limits:** at most 0.45 spacings from its cell per axis. Tracing and shading use the moved position (`gi_probe_world`).
- **Inactive probes:** a probe still inside geometry after relocation is flagged inactive. Shading skips it (as M7.3 already skipped probes inside geometry), and it updates less often.
- **Shading across cascades** (`gi_light`): the finest cascade that covers a point gives its light, blended into the next coarser one over its edge cell, and past the coarsest one's edge into the sky. Ray hits read the probes the same way, so a far hit takes its bounce light from a coarse cascade.
- **Measured** (RTX 5080, 1080p, the default four cascades, 8,192 probes, about 3,840 updated a frame):

  | Map | Schedule | Trace | Irradiance | Visibility |
  |---|---|---|---|---|
  | `Sky` | 0.003 ms | 0.10 ms | 0.085 ms | 0.13 ms |
  | `VGeoField` | 0.003 ms | 0.36 ms | 0.083 ms | 0.13 ms |
  | `LightingLab` (1,000 lights at the hits) | 0.003 ms | 0.59 ms | 0.072 ms | 0.12 ms |

  M7.4's single cascade of 6,912 probes, every probe every frame, cost about 0.37 ms on `Sky`.
- **Verified** (`gi_clipmap.rs`; unit tests in `fe_render::gi`):
  - **Scrolling:** after the camera crosses one cell of the finest cascade, every slot holds its cell, the probes that stayed keep their update counts, and exactly the entering slab (4 × 8 probes) starts over. The coarser cascades, whose cells the camera did not leave, keep everything.
  - **The schedule:** with nothing changing, cascades 0 to 3 update exactly 256, 128, 64 and 32 of their 256 probes a frame.
  - **Thin walls:** a closed room whose walls and roof are 0.1 m thick (a tenth of the probe spacing), under a sky of 1 nit, stays at 0.70 % of the open ground's light inside on the RTX 5080. On WARP it is 4.7 %: its acceleration structures let some rays through thin slabs' edges, so the limit there is 6 % (2 % on hardware).
    - **Grid extent matters:** the finest cascade must cover the room. With a grid only 4 probes high, the floor and the roof shaded from the 2 m cascade, whose probes straddle the walls, and 47 % leaked.
  - **An outdoor scale:** a 40 m wall 60 m away shades the ground at its foot, seen from 20 m up, 23 to 34 m off (probes 8 × 8 × 8 from 2 m).
    - **Four cascades:** within 9 % of the reference (1.09 on the RTX, 1.02 on WARP).
    - **One cascade:** that ground is left open to the sky (1.27 and 1.18).
  - **Temporal stability:** a converged static view (sky light around boxes on the ground, which the probes darken by 24 %) changes by 0.18 % of its light from one frame to the next (0.38 % on WARP).
  - **Single cascade:** the M7.3–M7.4 checks pass unchanged with one cascade (uniform sky, furnace, Cornell switch-off at 1.09, ceiling light 1.09).
  - **Unit tests:** every cascade centres on the camera and snaps to its spacing, and slots follow world cells (unique within a grid, the same for a cell in the grid before and after it moves).
- **Not yet:** a ray budget in rays per frame (the periods set it now), coarse cascades not reaching beyond the finest one's vertical extent (`probes.y` 8 covers 8 m at 1 m spacing), relocation that resets a probe's history when it moves far, and probe classification of empty space (no nearby geometry).

## Implemented (M7.6: GTAO)
- **Ground-truth ambient occlusion** (`fe_render::gtao`; passes `gtao` and `gtao-blur` on the visibility path, before `vis-shade`): Jimenez et al.'s horizon-based visibility, cosine-weighted, the small-scale occlusion the probes (1 m apart) cannot resolve.
- **Inputs:** the visibility buffer's depth at half resolution (a texel per 2 × 2 pixels); normals from the neighbouring pixels' positions (on each axis the neighbour nearer in depth).
- **Horizons:** 2 slices per texel and 8 steps a side by default (`GtaoSettings::slices`, `steps`), out to 1 m (`radius`, at most 15 % of the screen height), occluders fading out from 0.385 of the radius.
  - **The slices turn uniformly around the view vector**, the measure GTAO's integral assumes, and each is marched along its projection on the screen. Uniform angles on the screen are not uniform around the view vector away from the screen's centre: a plane seen at a grazing angle came out up to 20 % occluded.
  - **Samples interpolate depth bilinearly between pixels**, which is exact on planes; snapping them to pixel centres moves them off the slice and occludes planes by a few percent. Across a depth edge (a 10 % spread) a sample takes the nearest pixel.
  - **Noise:** the slices' rotation follows a 4 × 4 pattern and the steps' offset interleaved gradient noise. With TAA both advance each frame, so TAA accumulates them.
- **Blur:** 5 × 5 texels with weights ½, 1, 1, 1, ½ per axis (exactly one period of the pattern), weighted by depth. One texel's estimate is not clamped before the blur, since clamping biases the mean dark.
- **Shading:** upsampled bilinearly with depth weights. GTAO combines with the material's occlusion (the smaller of the two) and occludes the ambient light, the sky's or the probes'. The diffuse lobe goes through the multiple-bounce fit (by the surface's diffuse colour) and the specular lobe through specular occlusion (Lagarde). Direct light is not occluded; it has shadows. Ray hits and the forward path take no GTAO.
- **Settings:** off in the renderer by default (`SceneRenderer::set_gtao`); in the game on with probe GI (`--ao on|off`).
- **Measured** (RTX 5080, 1080p, probe GI on): `gtao` 0.035 ms on `Sky` (mostly sky) and 0.19 ms on `LightingLab`, plus `gtao-blur` 0.013 ms. `vis-shade` showed no cost beyond run-to-run variance (0.67 to 0.85 ms between runs).
- **Verified** (`gtao.rs`, on WARP and the RTX 5080):
  - **An open plane** stays open (mean raw visibility 0.9995).
  - **A step 0.25 m high**, seen from 1.8 m: the floor in front of it matches the analytic form factor, (1 + x / √(x² + h²)) / 2:
    - **With 8 slices and 32 steps:** within 0.013 from 2 to 30 cm.
    - **At the default settings:** brighter by 0.02 to 0.044, never darker. Sparse steps miss some of the wall's top edge; a CPU model of the same sampling gives the same values.
  - **Shading:** the sky's light near the step falls as the multiple-bounce fit of the form factor says (0.84 against 0.81), and the sun's light does not change at all.
- **Not yet:** a thickness heuristic (thin occluders occlude as if solid behind), bent normals, GTAO on the forward path, and AO for the specular lobe from probe visibility (M7.7).

## Implemented (M7.7: RT reflections)
- **Which surfaces** (`fe_render::reflections`, `SceneRenderer::set_reflections`; the visibility path without debug views): surfaces up to `max_roughness` 0.35 (perceptual, the lobe's after specular antialiasing) get ray traced reflections. Below `fade_from` 0.25 the reflections replace the ambient specular light (the probes' or the sky's) entirely; in between they fade into it.
- **Hand-over:** `vis-shade` drops that share of the ambient specular lobe and leaves two things for each pixel:
  - **Surface** (full resolution): shading normal, lobe roughness and distance.
  - **Weight:** the split-sum specular weight × the reflections' share × specular occlusion (GTAO's when on, else the material's) × the atmosphere's transmittance.
- **Rays** (`rt-reflect`, half resolution, one per texel): a GGX visible-normal sample of the lobe through the TLAS, with a ray cone for texture footprints.
  - **Hits:** shaded as probe rays are (direct light with shadow rays, emission, the probes' light from earlier frames around them).
  - **Misses:** see the sky without the sun's disc, which the direct light's specular lobe already covers.
- **Temporal denoiser** (`reflect-temporal`): a running mean up to 32 frames.
  - **History:** the surface reprojected with the previous camera, bilinear over texels whose depth agrees within 5 %.
  - **Clipping:** to the new rays' 3 × 3 neighbourhood (mean ± 1.5σ for mirrors, up to 5.5σ at the roughness limit), widened by the history's own spread over time (a luminance second moment).
  - **Why the widening:** a box from the new rays alone clipped glossy lobes' tails away, since they come from rare rays. Their reflections came out 60–90 % too dark below the reflected objects.
- **Spatial denoiser** (`reflect-spatial`): a Gaussian over the lobe's blur as the camera sees it, weighted by depth (2 %) and normal (cos³²).
  - **Radius:** α · d / ((L + d) · texel angle), where d is the rays' mean hit distance and L the surface's distance. That keeps contacts sharp, gives mirrors none, and lets misses blur by the lobe's angle. Half of that, at most 4 texels; wider while young.
  - **What it replaced:** a radius from the hit distance alone smeared mirrors next to sky misses.
- **Composite** (`reflect-composite`): upsampled by depth and normal, times the weight, into the scene colour before TAA and exposure.
- **Settings:** off in the renderer by default; in the game on with probe GI (`--reflections on|off`).
- **Measured** (RTX 5080, 1080p, probe GI on): on `LightingLab` (a few smooth spheres), `rt-reflect` 0.092 ms plus 0.054 ms for the denoisers and the composite; on `Sky` 0.08 ms in all. Rays are traced only from surfaces below the threshold.
- **Verified** (`rt_reflections.rs`, against the reference path tracer on the scene with one bounce off the floor, WARP and the RTX 5080):
  - **A mirror-like metal floor (roughness 0.05)** under a black sky reflects two sunlit boxes: light 1.02 of the reference, a 6.5 % L1 error over 4 × 4 blocks. The reflection's interior matches exactly; the half-resolution edges make the error.
  - **A glossy floor (0.2)** after 48 frames: light 1.015 of the reference, block error 7.3 %, including the lobe's long tails below the boxes.
  - **An open mirror floor under a uniform sky:** within 0.1 % of the reference, and identical to the split-sum sky specular it replaces.
  - **Rough surfaces (0.6)** are left exactly as they were.
  - **Stability:** a converged glossy view changes by 0.53 % from frame to frame.
- **Not yet:**
  - **Reprojection** from the hit (virtual image) rather than the surface, so mirrors stay sharp under camera motion instead of relying on the clipping.
  - **Object motion** in the reprojection (the velocity texture).
  - **Pixel coverage:** rays from every pixel of each 2 × 2 over frames rather than one.
  - **Forward path:** reflections there.
  - **Probe-visibility specular occlusion** for rougher surfaces (GTAO's specular occlusion is used).
  - **Lighting changes** in glossy reflections are followed over the running mean (up to 32 frames) rather than detected.

## Implemented (M7.8: the probes start over when the light jumps)
- **Why:** the adaptive hysteresis (M7.4) follows light that changes over frames, but a cut from a sunlit afternoon to after sunset changes every probe at once. Kept probes went on lighting the scene with daylight for a few frames, and the volumetric fog's history ([lighting-and-shadows.md](lighting-and-shadows.md#implemented-m78-volumetric-fog)) carried that for a second.
- **What:** each frame the renderer compares the distant light with the last frame's (`lighting::DistantLight`: the sun's illuminance and direction, the uniform sky). When it jumps (the sun turning more than 1°, or its light or the sky changing more than 25 % in one frame), the frame sets `GI_RESTART`: `gi_schedule` gives every probe zero updates of its own, so every probe is updated that frame from its own rays alone (as a probe entering the grid is), and the rays' hits read no old probes (no `GI_HISTORY`; they get the sky where the grid would cover them, as on the first frame). The bounces come back over the next frames as after any reset. A day passing in real time changes far less per frame and keeps the history.
- **Cost:** the frame of a jump updates every probe (as the first frame does); other frames are unchanged.
- **Verified** (`volumetric_fog.rs`): a white floor in the sun lights fog through the probes; the frame after the sun goes out (no sky) is dark: mean 0, against 0.44 without the restart (6.7 while lit).

## Implemented (M7.9: the exit demos)
_Done: the three demos meet their targets in `fe perf`; M7 is complete (`milestone-m7`)._
- **GI settings per map** (`settings.lighting.gi` in `.fmap`, cooked map version 9): `spacing` (0.05 to 8 m, default 1) and `cascades` (1 to 6, default 4). A map with them turns probe GI on in the game (and with it GTAO, RT reflections and volumetric fog) unless `--gi off`; `--gi-spacing` and `--gi-cascades` override the map's.
- **Emission strength:** the glTF importer reads `KHR_materials_emissive_strength`, so an emitter brighter than 1 nit per channel imports as authored.
- **Emission units:** an emitter seen directly is display-referred (added after exposure, so a 1-nit panel shows as 1 on screen at any exposure), in raster and in the reference alike. The light it casts, through the probes and the reference's bounces, is its value in nits. The two agree with each other; physically based emitters seen directly are an open item.
- **`fe gi-reference run [--demo NAME]`** (`tools/py/src/fetools/gi_reference.py`; on the GPU, not in `fe ci`): for each demo in `Tests/reference/reference.toml`, a packaged development build renders the map at 640 × 360 with probe GI (`frames` ticks) and under `--rt-debug reference` (`reference_frames` ticks, one sample per pixel a tick). It compares the linear scene colours by 16 × 16 pixel block means per channel, over blocks above 2 % of the 95th percentile block, against the demo's limits on the images' mean ratio and on the median and 90th percentile block error. Block means average the reference's noise away; leaks, missing bounces and missing colour bleeding cover blocks. Results and captures go to `test-results/gi-reference/`.
- **`GICornell`:** the Cornell box at ten times its size, lit only by its ceiling panel (no sun or sky). 600 frames at the Medium tier against 16,384 reference samples (RTX 5060 Ti): mean ratio 0.978, median block error 5.4 %, 90th percentile 20 % (limits 5 %, 8 %, 25 %).
  - **Where the error is:** the floor and the walls' bottoms near the opening, and the base of the tall block. From the camera 3.5 m out, the finest cascade (0.5 m, 8 × 4 × 8 m) ends at the opening, so those surfaces take the 1 m cascade. A spacing of 0.35 m did no better.
  - **Walls need thickness:** with one-sided walls of no thickness the 90th percentile was 24 % and the red wall 60 to 150 % too bright near the opening. Probes outside the box see too few back faces to count as inside geometry, and their light (or darkness) reached the inside faces. The walls are now 0.2 m slabs behind the measured faces.
- **`GIInterior`:** a 6 × 3 × 5 m room with 0.25 m walls, lit by the sun and a uniform sky through a 1 m window, with a door to the outside and a shadowed ceiling lamp. SampleGame's 24-second cycle opens the door (6 s), switches the lamp on (12 s) and shuts both (18 s). The map places the room at (0.13, 0.07, 0.11), off the probe lattice, and boxes that meet overlap by 5 mm. Against 16,384 reference samples per moment (RTX 5060 Ti, with the gather pass):
  - **The window alone** (held at tick 300): mean ratio 0.992, block error median 4.1 %, 90th percentile 16.7 %.
  - **The door open** (tick 700): 0.974, 4.7 %, 15 %. **The lamp on** (tick 1000): 1.000, 4.1 %, 13.5 %.
  - **Convergence after a change:** 40 frames after the door and the lamp shut, GI matches the window moment's reference (mean ratio 1.024, median 6.9 %, 90th percentile 17 %). Before the content change and the gather pass, 10 and 20 frames were 7 % bright and 30 frames 2 %.
  - **No leaks:** the closed room (0.25 m walls) shows none at the window moment's limits.
- **`GIOutdoor`:** a courtyard with a hall on its north side (`make_outdoor.py`, after the `LightingLab` hall but solid: 0.3 m walls and roof), the roof running on 3 m as a portico on five columns, a terracotta wall on the east side, a sphere on a plinth and a block, under the atmosphere's sun and sky with auto exposure. SampleGame moves the sun through a summer day at 45° north, 6:00 to 20:00 in 48 s, seen from the courtyard's south-east. The sun stays out of view until after 18:00: its disc is most of a frame's light, and at 17:30 it put the reference comparison's mean ratio at 1.055 while every other block matched. Against 16,384 reference samples per moment (RTX 5060 Ti):
  - **Held at 9:00, 13:00 and 17:30:** mean ratios 1.003, 0.997 and 0.999; block error medians 0.8 %, 0.4 % and 0.3 %; 90th percentiles 5.7 %, 2.7 % and 3.8 %. Outdoors the sky and the sunlit surfaces fill most blocks, and both renders get those right. **In shade**, on surface blocks under a quarter of the brightest (lit by GI and the sky only; measured apart from the tool): GI / reference 0.990, 0.978 and 0.976; medians 3.3 %, 4.3 % and 3.0 %; 90th percentiles 8.6 %, 8.5 % and 8.6 %.
  - **Following the sun:** at 13:00 with the sun moving every tick since 6:00, against the held noon reference: mean ratio 1.012, median 1.8 %, 90th percentile 2.6 % (in shade 1.001, 3.5 %, 6.9 %). The probes' history does not visibly lag the sun.
- **Holding a moment** (`--hold-at <tick>`): the game presents that tick for every later frame, so an animated map can be held for the reference (which accumulates from the moment's last change, the door's or the lamp's) and for GI's converged result. `reference.toml` takes `hold_at`, and `reference_hold_at` for the reference alone.
- **Placed nodes** (`InitContext::placed_nodes`, `fe_game::PlacedNode`): the scene nodes a map placed, with their names, instance keys, meshes and transforms, so a game can find one by name and move it with `Scene::set`. Hot reload of its scene places it again under a new key.
- **Quality tiers** (`gi::GiQuality`, `--gi-quality low|medium`, default medium): Low traces 64 rays a probe, updates every probe a third as often (`GiSettings::update_period` 3: cascade k every 3 · 2^k frames), gives GTAO one slice, and traces no reflections (the probes' light along the reflection, and the sky past them). Medium is the M7.5–M7.7 defaults. Flags for single settings (`--gi-rays`, `--reflections`, `--ao`) still override the tier.
- **The cost of a tier** is how much longer the GPU frame is than the same view's with GI off: the GPU profiler's `frame` timing (M7.9), from the first pass's start to the last one's end, so passes the GPU overlaps count once. It includes what GI adds to material shading. Per-pass sums are kept as `gi_passes_ms`.
- **Timings need a busy GPU:** until 2026-12-05 `fe perf` ran windowed maps paced to the 60 Hz tick, so the GPU worked 2 to 4 ms of each 16.7 ms frame and set its clock from the load: 975 to 2,242 MHz across the tiers of one map, against 2,715 to 2,767 MHz unpaced. A lighter frame ran slower: `vis-shade` measured 1.56 ms at Low and 1.23 ms at Medium, and GTAO's timing and Low's cost switched between runs. `fe perf` now runs unpaced (`--pace off`): over three full runs each tier's cost varied by at most 0.13 ms (Low's by 0.09 ms), where paced runs of `GIInterior` at Low ranged from 1.35 to 1.86 ms.
- **Optimizations:**
  - **GTAO's taps** read a half-resolution copy of the depth (`gtao-depth`: R32F, texel i holding pixel 2i; an eighth of the visibility buffer's bytes) instead of four 8-byte visibility buffer texels each. Taps up to a sixth of the screen apart stayed out of the cache: `gtao` went from 0.78 to 0.35 ms at 1440p, and `gtao.rs` passes unchanged.
  - **The probe gather in shading** computes the base cell's storage slot once per cascade (each corner wraps by one compare instead of six integer modulos) and the octahedral points of the normal and the reflection once instead of per probe, and keeps its eight-probe loop a loop. With GTAO and reflections on, `vis-shade` went from 2.11 to about 1.5 ms. The rest is about 0.2 ms fixed plus 0.12 ms a probe at 1440p.
  - **`vis-shade` is sensitive to registers:** AO and reflections together cost 0.47 ms more in it than either alone, and skipping the sky's light where the probes cover a pixel made it 0.7 ms slower. Measure every change to it at both tiers.
  - **The gather pass** (`gi-gather`, `vis_gi_gather`, before `vis-shade` on the visibility path): the probe lookup moved out of material shading, where it ran at that shader's occupancy, into its own pass at half resolution. Each texel takes the nearest of its 2 × 2 pixels, so thin objects in front keep their own light. It writes the diffuse lobe's irradiance with the coverage and the specular lobe's (`Rgba16Float`, scaled like the atlas), plus the view depth and normal it was gathered at. Shading (`gi_gathered`) reads the four texels around each pixel bilinearly. Each texel's weight falls as its depth departs from the pixel's and with the eighth power of the cosine between their normals, so light does not cross a crease, where depth is continuous. Where no texel fits, the best one is used. `shade<GRAD, GATHERED>` leaves the probe lookup out of `vis_shade` at compile time; the forward path keeps it.
    - **The gather sees the interpolated vertex normal:** indirect light no longer follows normal maps.
    - **Measured** on `GIInterior` at 1440p: `vis-shade`'s share of GI fell from 1.6 to 0.43 ms, and `gi-gather` costs 0.30 ms. At full resolution the pass cost 0.98 ms (0.22 ms of it fetching the triangle), and the tier costs fell only 0.2 to 0.3 ms. Unrolling the probe loop or dropping the specular sample barely moved it, so the half resolution does the work. Without the normal weight the upsampling stair-stepped one face's light onto the next along convex edges. With the normal in octahedral 16-bit and a `pow`, Low was 1.53 ms. Ten bits an axis and three multiplies brought it to 1.48 ms.
- **Measured** (RTX 5060 Ti, 2560 × 1440, `fe perf` unpaced: the median of three interleaved runs; it reports `GICornell.gi_low_ms` and `gi_medium_ms`). Targets: Low 1.5 ms, Medium 3 ms.
  - **`GICornell`** (a third of the screen is the black outside): Low 0.84 ms, Medium 1.60 ms.
  - **`GIInterior`** (the room fills the screen; its whole cycle, 1,440 frames): Low 1.27 ms, Medium 2.31 ms.
  - **`GIOutdoor`** (its whole day, 2,880 frames): Low 0.97 ms, Medium 2.22 ms.
  - These are the M7 exit result (`perf/results/20261205-0920-…`); earlier full runs agreed within 0.13 ms. One run in which other programs shared the GPU put `GIInterior` at Low at 1.75 ms: check that the machine is idle before measuring. Paced, before the gather pass, `GIInterior` measured 2.33 and 3.46 ms and `GICornell` 1.47 and 2.45 ms; paced numbers ran high and unsteady (above), so they compare only roughly.
- **Goldens:** `gicornell`, `giinterior` (the window moment) and `gioutdoor` (6:00) at tick 16 on WARP (the probe rays take seconds a frame there), with editor-standalone and packaged parity. With all CPU cores WARP renders GI in one of two modes from run to run (its own threading; the RTX 5060 Ti is bit-identical), so these goldens run WARP on one core (`warp_single_core`, about 3 min a test): an open item in [STATUS.md](../STATUS.md).

## Implemented (GI v2 step 0: measuring v1)
_Done 2026-12-06: the measurements v2 is judged by ([gi-v2-design.md](../research/gi-v2-design.md), R3 and R5), and v1's numbers on them._
- **The temporal instability metric** (`stability_measure` in `Scene.hlsl`, after TAA): each output pixel compares the frame the player sees with the one before (TAA's history), reprojected through TAA's velocity, as the absolute difference of l / (1 + l) of the pre-exposed luminance, over pixels whose previous position was on screen. 16 × 16 groups write sums; the frame's mean (on 0..255) is read back a few frames later. `SceneRenderer::set_stability_metric`, `take_stability`.
- **`--camera-path <FILE>`** (`fe_game::camera_path`): the camera follows keys (`tick`, `position`, `yaw` and `pitch` in degrees, linear between keys) instead of the game, keeping the game's lens. **`--stability-report <FILE>`** (`fe_game::stability`): the metric of every measured frame by tick, as JSON (`fe.stability` v1). Both need a dev or automation build.
- **`fe gi-stability run [--only DEMO[/PATH]]`** (`tools/py/src/fetools/gi_stability.py`, on the GPU, not in `fe ci`): each path in `Tests/stability/stability.toml` runs packaged at 1280 × 720 with probe GI and with GI off (`--gi off --ao on --reflections on --volumetric-fog on`). A path is a start pose and segments of velocities in the camera's frame, keyed every tick; the camera holds the start until `settle` ticks after the hold. It reports the mean over the moving ticks (and the 95th percentile and the worst frame) and over the last second still before them, and the ratio to GI off against `ratio_limit` (R3: 1.25). Results go to `test-results/gi-stability/`.
- **v1 along the paths** (RTX 5060 Ti; GI on against GI off, mean change while moving; still: the second before):

  | Path | Moving | GI off | Ratio | Still (GI off) |
  |---|---|---|---|---|
  | `gioutdoor/walk` (1.5 m/s) | 0.151 | 0.055 | 2.75x | 0.039 (0.011) |
  | `gioutdoor/strafe` (8 m/s) | 0.383 | 0.249 | 1.54x | 0.024 (0.007) |
  | `gioutdoor/flight` (20 m/s) | 0.233 | 0.143 | 1.63x | 0.005 (0.004) |
  | `gioutdoor/turn` (30°/s) | 0.099 | 0.018 | 5.41x | 0.034 (0.006) |
  | `gioutdoor/quick-turn` (360°/s) | 0.090 | 0.020 | 4.45x | 0.103 (0.004) |
  | `gioutdoor/flicks` (90° in 0.1 s) | 0.044 | 0.017 | 2.64x | 0.035 (0.010) |
  | `giinterior/walk` | 1.292 | 0.114 | 11.3x | 0.522 (0.025) |
  | `giinterior/strafe` | 1.418 | 0.541 | 2.62x | 0.649 (0.025) |
  | `giinterior/turn` | 0.872 | 0.059 | 14.9x | 0.533 (0.023) |
  | `giinterior/quick-turn` | 1.208 | 0.119 | 10.2x | 0.533 (0.023) |
  | `giinterior/flicks` | 0.904 | 0.068 | 13.3x | 0.522 (0.025) |
  | `gicornell/strafe` | 0.186 | 0.006 | 31.1x | 0.069 (0.003) |
  | `gicornell/flicks` | 0.063 | 0.003 | 21.2x | 0.116 (0.003) |

  Every path is over R3. `GIInterior` is noisy even still (0.52, R2 asks for 0.05), as the 2026-12-05 measurements with the editor showed. The first strafe ran through the terracotta wall: the path files keep clear of geometry.
- **In shade in `fe gi-reference`** (R5): every demo also reports surface blocks (the GI capture's `gtao_depth`, 0 on the sky) under a quarter of the brightest surface block, by luminance: the ratio and the median and 90th percentile block error. `shade_median_block` and `shade_p90_block` make them limits. `fetools.golden.load_exr_channels` reads any channel of the engine's EXRs (FLIP's loader gives RGB only).
- **`gioutdoor-sunset`:** `GIOutdoor` at 18:00 (tick 2469), the sun 16° up, the hall and the portico in shade, with R5's limits in shade (median 5 %, 90th percentile 12 %).
- **v1 in shade** (RTX 5060 Ti; ratio, median, 90th percentile): `gicornell` 0.972, 3.8 %, 14.4 %; `giinterior` window 0.987, 5.4 %, 16.2 %, door 0.952, 5.3 %, 14.9 %, lamp 1.005, 4.5 %, 13.3 %, converge 1.038, 7.1 %, 17.0 %; `gioutdoor` morning 0.994, 3.3 %, 8.8 %, noon 0.989, 0.9 %, 5.6 %, evening 0.975, 2.9 %, 8.8 %, following the sun 1.006, 1.4 %, 4.9 %, sunset 0.960, 2.1 %, 13.7 %. The sunset fails its limit; the overall figures of every demo are as in M7.9. These differ from the M7.9 in-shade figures, measured by hand per channel.
- **Leak tests** (`tools/gpu_tests/tests/gi_leaks.rs`, R5, ignored while v1 fails them; WARP): GI's own light (the frame with probe GI minus the frame without, sun only, so the direct sun cancels) at the demos' 0.5 m spacing. A sealed 2 m box with 0.05 m walls standing on sunlit ground must stay below 0.5 % of the ground outside: v1 lets in 3.4 % on WARP and 6.2 % on the RTX 5060 Ti. A 4 × 3 × 4 m room with 0.2 m walls standing on ground that runs on under them, lit through its door: GI's light on its floor must be within 10 % of the reference's indirect light: v1's is 1.39 times it on both (light from probes outside the walls reaches the floor inside).

## Implemented (GI v2 step 1, in progress: the world radiance cache)
_Started 2026-12-06 ([gi-v2-design.md](../research/gi-v2-design.md), step 1 with its "as built" notes). Off by default; `--gi-cache on` lights shading from it in place of the probes._
- **The table** (`RadianceCache.hlsli`, `fe_render::radiance_cache::CacheSettings`, `CacheTable` in `scene_gpu.rs`): 2^20 slots of 32-bit key fingerprints (0 empty, 1 a tombstone) and 48-byte `GpuCacheEntry` payloads, linear probing over at most 8 slots. An entry is a world cell at a level (0.25 m cells within 4 m of the camera, twice the size each level after) facing one of six axis directions, and holds the irradiance a surface there facing that way gets.
- **Lookups** (`cache_light`, called by `gi_light` when `GI_CACHE` is set): the two levels around the point's distance blended by the fraction (the next coarser where they are not trusted yet), each trilinear over the 8 cells around the point offset half a cell along the normal, the axes blended by the squared normal (an ambient cube). Neighbours are weighted by how near their surface point lies to the shaded surface's plane. Trust comes from an entry's updates (4 for full trust); what is not trusted falls back to the sky. The gather (`vis_gi_gather`) allocates the entries it misses and marks those it reads.
- **Passes** (`cache_clear`, `cache_reset`, `cache_maintain`, `cache_cut`, `cache_relist`, `cache_update`, `cache_commit`, `cache_warm` in `Scene.hlsl`): the sweep (entries unused for 120 frames become tombstones) and the update list (young entries, then old ones at a rate from the budget, 32 K entries a frame); each listed entry traces 8 cosine rays from its surface point, hit-shaded with the cache (a bounce a frame), back faces left out, into a running mean of up to 256 updates; 16 K warm rays a frame from the camera over the sphere allocate entries at their hits. Update rays allocate secondary entries at their hits; a secondary entry's rays only read.
- **Deterministic** (the same frames give the same table whatever order threads run in; bit-identical pictures on the RTX 5060 Ti):
  - A lookup that inserts or reads an unplaced entry *claims* it (`cache_claim`, a 64-bit word per slot, `InterlockedMax`): the view's lookups (the gather's pixels, the screen probes' own points) win, then the point nearest the cell's centre. `cache_maintain` places the entry from its winning claim at the next frame's start; until then lookups count it missing.
  - **Leases**: a placed entry opens for a frame every 8 (at a phase from its key). Primary lookups whose point lies on its own surface (on its plane within a quarter of a cell, facing the same way; in the screen probes' and warm rays' passes also with nothing between on a short ray) confirm it, the others claim it; unconfirmed, it moves to the best claim at the next `cache_maintain`, its history reset unless it is the same surface (the same plane). The first version measured a quarter cell from the entry's point, not from its plane: lookups across the rest of the cell on the same wall claimed it, and entries kept moving and starting over (the Cornell box through the cache fell to a mean ratio of 0.84; fixed 2026-12-07). Cells across the foot of a wall or a door's jambs, first placed on the far side (the editor starts outside the map), so move to the side the view's rays reach; seen from both sides, they stay.
  - `cache_update` writes into a results buffer and `cache_commit` writes the entries, so no ray reads an entry while it is updated. Rays are seeded from the entry's key, its update count and the frame (with the count alone an entry past 256 updates traced the same 8 rays at every update and settled on their estimate: blotches a cell wide).
  - An insert that loses its slot to another key looks again (four times at most).
  - An update list fuller than the budget is cut by key hash, not by arrival: `cache_maintain` counts candidates in 1,024 buckets (young entries in the lower half), `cache_cut` finds the bucket where the budget runs out, `cache_relist` lists the buckets below it.
- **Tests** (`tools/gpu_tests/tests/gi_cache.rs`, WARP, visibility path): the emissive furnace converges to Le / (1 − ρ) within 0.7 % after 200 frames; walls 30 m and 450 m away lit only by the sunlit ground in front of them both get the infinite plane's light (0.117 and 0.116 for 0.119: R1, light at 500 m, where v1 stopped at about 60 m); the Cornell box's ceiling light through the cache against the reference (mean ratio 0.92, median block error 0.10, 90th percentile 0.32).
- **Along the R3 paths** (RTX 5060 Ti, `fe gi-stability run --gi-mode cache`; moving mean, ratio to GI off, v1's ratio; still):

  | Path | Moving | Ratio | v1 | Still (v1) |
  |---|---|---|---|---|
  | `gioutdoor/walk` | 0.081 | 1.47x | 2.75x | 0.013 (0.039) |
  | `gioutdoor/strafe` | 0.352 | 1.41x | 1.54x | 0.008 (0.024) |
  | `gioutdoor/flight` | 0.182 | 1.27x | 1.63x | 0.004 (0.005) |
  | `gioutdoor/turn` | 0.023 | 1.26x | 5.41x | 0.008 (0.034) |
  | `gioutdoor/quick-turn` | 0.028 | 1.37x | 4.45x | 0.012 (0.103) |
  | `gioutdoor/flicks` | 0.019 | 1.15x | 2.64x | 0.013 (0.035) |
  | `giinterior/walk` | 0.150 | 1.32x | 11.3x | 0.048 (0.522) |
  | `giinterior/strafe` | 0.616 | 1.14x | 2.62x | 0.055 (0.649) |
  | `giinterior/turn` | 0.053 | 0.90x | 14.9x | 0.044 (0.533) |
  | `giinterior/quick-turn` | 0.108 | 0.91x | 10.2x | 0.044 (0.533) |
  | `giinterior/flicks` | 0.068 | 1.00x | 13.3x | 0.047 (0.522) |
  | `gicornell/strafe` | 0.125 | 20.9x | 31.1x | 0.041 (0.069) |
  | `gicornell/flicks` | 0.031 | 10.2x | 21.2x | 0.042 (0.116) |

  Five paths are within R3 (v1: none), and every still view is calmer. `GICornell`'s ratios stay large because GI off leaves almost nothing there (the open question on R3's floor in the design).
- **What the numbers miss:** read directly per pixel, the cache is blotchy where a few of a cell's rays find a small bright patch (`GIInterior`'s sun patches): each 0.25 m cell's noise shows and stays, so the frame-to-frame metric does not see it. Step 2's screen probes, with the cache at their rays' ends, fix it.
- **`fe gi-stability video DEMO/PATH --modes probes,cache,screen`**: renders one path in two or three GI modes (`--capture-frames`) and writes them side by side (in the order given; the HUD cropped) to `test-results/gi-video/<demo>-<path>-<modes>.mp4` with ffmpeg; the default is v1's probes next to the screen probes. `--gi-mode` on `fe gi-stability run` and `fe gi-reference run` picks what they measure: `screen` (the default, as the game's), `cache` or `probes` (v1's, `--gi-screen-probes off`); results in `test-results/gi-stability-<mode>/` and `gi-reference-<mode>/` (v1's without the suffix).
- **Not yet:** the debug view, entries that split where their samples disagree, a better fallback than the sky, a fast response to light changes (R4), the leak tests and `fe gi-reference` on the cache, and its cost in `fe perf`.

## Implemented (GI v2 step 2: screen probes)
_2026-12-06 ([gi-v2-design.md](../research/gi-v2-design.md), step 2 with its plan against AMD's GI-1.0 and id Tech 8, and its "as built" notes). On by default since the same day, in the game and the editor's viewports, wherever GI is on (the cache under them turns v1's probe clipmap off; reflections, fog and GTAO read the cache). `--gi-screen-probes off` gives v1's probes, `--gi-cache on` the cache alone, `--gi-debug irradiance` v1's probes' view; `--gi-quality` still sets reflections and GTAO._
- **Placement** (`vis_screen_probe_place`, `fe_render::screen_probes`): one probe per 16 x 16 pixel tile, a `GpuScreenProbe` (position, geometric normal, depth). Last frame's probe that lands in a tile and is still what its pixel shows keeps its exact position (GI-1.0's reprojection), so probes never move while the camera holds; a tile with none picks the pixel nearest the centre of the lowest-hashed power-of-two cell its pixels show.
- **Trace** (`screen_probe_trace`, a 64-thread group per probe): the best of last frame's probes around the reprojected position (plane distance under the cell size of about 8 pixels, normals within 18°), its cells re-aimed at their hit points from the new position (GI-1.0's parallax correction). Then 64 rays over an 8 x 8 octahedral hemisphere, half spread evenly and half guided by each cell's light (GI-1.0's and Lumen's guiding), jittered within their cells, hit-shaded with direct light and the world cache (allocating entries), misses taking the sky. The cells keep a running mean of up to 48 frames (id Tech 8's frame counter), their mean hit distance and their light's mean direction; a probe with no history starts from the cache at two frames' weight.
- **Filter and irradiance** (`screen_probe_filter`): each cell averaged with the same direction's cells of the neighbouring tiles' probes on its plane, where they see the hit point within 10° of their own direction (Lumen's test), then convolved into a 6 x 6 octahedral irradiance map per probe along the cells' light directions (L2 spherical harmonics made walls lit at grazing angles up to 1.6 times too bright).
- **Gather** (`vis_gi_gather`, `screen_probe_light`): the four probes around each half-resolution pixel, bilinear times GI-1.0's weights (depth similarity times normal agreement to the 8th, nothing past the cell size from the pixel's plane); where they fit poorly the ring of 12 around them; where those too fit poorly, the world cache.
- **Cost** (`fe perf`'s `screen` runs, 2560 x 1440, RTX 5060 Ti, the GPU frame against GI off): `GICornell` 1.95 ms, `GIInterior` 2.90 ms, `GIOutdoor` 2.19 ms, within R6's High budget of 5 ms and near v1's Medium (1.82, 2.38, 2.26). Ray ends (the screen probes' rays and the cache's update rays) read the cache with one sample (`cache_light_sampled`: level, corner and axis at random by the full lookup's weights) rather than the full trilinear lookup, which had been 85 % of the trace and made it 4.85 to 7.59 ms ([gi-v2-design.md](../research/gi-v2-design.md) has the table).
- **Tests** (`tools/gpu_tests/tests/gi_screen_probes.rs`, WARP): the emissive furnace within 0.6 % after 320 frames; the Cornell box's ceiling light against the reference (mean ratio 1.06, median block error 0.16, 90th percentile 0.32); a still view's frame-to-frame change 0.5 % of its light; a half of the box revealed when a black panel goes, lit on its first frame at 0.98 of its converged light (R9). `gi_leaks.rs` runs its two scenes with screen probes (no longer ignored): the sealed box lets in 0.00 % (v1 3.4 %, limit 0.5 %), the floor under the walls gets 1.04 of the reference's light after 480 frames (v1 1.39, limit within 10 %; the cache with a 32-update history so the bounces converge within the run, and a 32-bounce reference: 8 bounces fall 19 % short in a room of albedo 0.8, which had made GI's rising light look like a leak).
- **Along the R3 paths** (RTX 5060 Ti, `fe gi-stability run --gi-mode screen`; moving mean and ratio to GI off with the per-pixel history below, the ratio as step 2 was committed, the cache alone's ratio; still, GI off's):

  | Path | Moving | Ratio | As committed | Cache | Still (GI off) |
  |---|---|---|---|---|---|
  | `gioutdoor/walk` | 0.080 | 1.45x | 1.87x | 1.47x | 0.012 (0.011) |
  | `gioutdoor/strafe` | 0.353 | 1.42x | 1.48x | 1.41x | 0.007 (0.007) |
  | `gioutdoor/flight` | 0.175 | **1.22x** | 1.35x | 1.27x | 0.004 (0.004) |
  | `gioutdoor/turn` | 0.030 | 1.66x | 3.92x | 1.26x | 0.007 (0.006) |
  | `gioutdoor/quick-turn` | 0.040 | 1.98x | 5.12x | 1.37x | 0.013 (0.004) |
  | `gioutdoor/flicks` | 0.025 | 1.50x | 2.68x | 1.15x | 0.012 (0.010) |
  | `giinterior/walk` | 0.136 | **1.19x** | 2.57x | 1.32x | 0.037 (0.025) |
  | `giinterior/strafe` | 0.588 | **1.09x** | 1.43x | 1.14x | 0.045 (0.025) |
  | `giinterior/turn` | 0.048 | **0.82x** | 2.90x | 0.90x | 0.033 (0.023) |
  | `giinterior/quick-turn` | 0.164 | 1.38x | 4.13x | 0.91x | 0.031 (0.023) |
  | `giinterior/flicks` | 0.116 | 1.70x | 4.46x | 1.00x | 0.038 (0.025) |
  | `giinterior/mouse-look` | 0.136 | **1.22x** | | | 0.040 (0.034) |
  | `giinterior/seams` | 0.041 | 1.78x | | | 0.029 (0.007) |
  | `gicornell/strafe` | 0.111 | 18.6x | 48.8x | 20.9x | 0.023 (0.003) |
  | `gicornell/flicks` | 0.052 | 17.3x | 56.4x | 10.2x | 0.021 (0.003) |

  R2 holds (every still view under 0.05). Five paths meet R3 (as committed: none), better than the cache alone on most. The turns and flicks are still over it: new probes' noise that the history's 16 frames and clamp do not fully hide. `seams` is near its still level (0.029); `GICornell`'s ratios are large because with GI off it barely changes at all (0.003 to 0.006).
- **How the still views got there** (`GIInterior`'s flicks path, still view; `GICornell`'s): one ray a cell and a 24-frame mean, 0.219 and 0.355; with the 3 x 3 filter 0.148 and 0.220; with guided rays 0.122 and 0.123; a 48-frame mean 0.100 and 0.075; probes kept rather than picked again 0.049 and 0.038. Holding the probes still (no traces) left 0.019: the gather and the cache add almost nothing.
- **After a fly-through in the editor** (the same day): turning the camera showed dots and blotches all over the view, unacceptable for a shooter; the door's jamb and the ceiling's seams had bright blotches. Shots modelled on the editor (a 120°/s yaw, a 150°/s mouse-look with the pitch wandering, 40° aiming flicks; moving mean, `GIInterior`, RTX 5060 Ti), and what each change did:

  | Change | Yaw | Mouse-look | Flicks |
  |---|---|---|---|
  | As committed in step 2 | | 0.47 | 0.19 |
  | A young probe traces 4 rounds of 64 rays (2 under 8 frames); the filter weighs probes by history and widens to 5 x 5 under 12 frames | 0.30 | 0.35 | 0.15 |
  | The gather's kernel follows each probe's own pixel, not its tile's (a probe sliding across a tile no longer jumps) | 0.29 | 0.34 | 0.15 |
  | **A per-pixel history of the gathered light** (below) | **0.12** | **0.14** | **0.08** |
  | The world cache alone, for comparison | 0.10 | 0.10 | 0.06 |

  Warping each frame of the pure yaw onto the next by the rotation alone, the change left over went from 0.36 to 0.16 (the cache alone: 0.17): what is left is at geometry edges, with faint low-frequency mottling on the walls mid-turn. The door's jamb and the ceiling's seams are clean in the still shots too (the cache alone stays blotchy there).
- **The per-pixel history** (`gi_temporal` in `vis_gi_gather`; Lumen's screen-space temporal filter, id Tech 8's per-pixel accumulation): each half-resolution pixel keeps its diffuse light (32-bit floats; in half floats a 1/16 blend stalls short of its target by up to 0.8 %, which failed the furnace), its frame count, normal and depth, two `Rgba32Uint` textures alternating. Each frame reprojects the pixel's point through the previous camera, takes the four history pixels bilinearly where the normal is within about 25° and the depth within 3 %, clamps their luminance to within 1.25x of this frame's (a light switched off is followed at once to within that; turning noise is a few percent) and blends at 1/frames, up to 16. Every pixel of a turning view reprojects exactly, so the new probes' noise is averaged out where it used to show.
- **The debug view** `--gi-debug screen-probes` (and the editor's view menu, "GI screen probes"): each probe as a dot coloured by its history (red: no history of its own, orange under 8 frames, yellow under 24, green), and per pixel which source the gather used: gray the probes around, magenta the farther ring, blue the world cache. Turning at 150°/s, about a third of the view's probes are under 24 frames old; the door's frame and the ceiling's seams take the ring and the cache.
- **Not yet:** R3 and R4 (R4 untested with screen probes: the per-pixel history's clamp keeps it from adding 16 frames' lag, the probes' own 48-frame mean still lags), adaptive probes where the gather takes the ring and the cache (door frames, seams), the zoom shimmer reported at about 15 m (a wheel-dolly shot from 15 m outside into the room did not show it), the full 7 x 7 filter, ray redistribution to new probes, the screen-space step at ray ends, adaptive probes for thin features (where the gather falls back to the cache), the cost in `fe perf`.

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
| High | v2 screen probes + world radiance cache | RT half-res, roughness < 0.5 | ≤ 5.0 ms |
| Epic | v2 + ReSTIR GI, more rays | RT full-res | ≤ 8.0 ms |

v1 has Low and Medium (M7.9, `--gi-quality`): their settings and measured costs are in [M7.9](#implemented-m79-the-exit-demos). A tier's cost counts the probes' share of material shading as well as the GI passes.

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
- Should a surface cache (cards/atlas) replace hit shading in v2 for better quality and cost? Decide based on the v1 hit-shading cost we measure. **M7.2:** about 0.1–1 ns a hit (2.0 ms for 2.1 M primary rays under 1,000 lights): v1 keeps hit shading, and the cache is a v2 question of quality.
- Spherical Gaussians or SH for probes instead of octahedral irradiance, to support directional (glossy) lookups? **M7.3:** octahedral irradiance; glossy lookups come from RT reflections (M7.7).
