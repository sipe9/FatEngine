# Global Illumination (Runtime, Dynamic)

| | |
|---|---|
| **Status** | Planned: [M7 plan](../STATUS.md#m7-plan-global-illumination) (M7.1–M7.9) |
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

## Key technical challenges
| Challenge | Plan |
|---|---|
| RT geometry ≠ rendered geometry (virtual geometry) | Proxy meshes with conservative self-intersection bias. Screen-space tracing first (hi-Z) for fine detail near the camera |
| TLAS updates for large, streamed worlds | TLAS rebuilt per frame from visible + nearby instances (bounded count), BLAS built when meshes stream in, compacted, with a BLAS memory budget |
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
