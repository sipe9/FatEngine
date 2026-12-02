# Ground-Truth Validation (Reference Renderers)

| | |
|---|---|
| **Status** | Compare harness and first golden tests implemented (M2.8); CPU reference path tracer `fe_ref` and the analytic suite implemented (parallel track, during M3); GPU path tracer v1 implemented and agreeing with it |
| **Milestone** | M2 (image compare harness, HDR readback) · M3–M5 parallel track (reference path tracer v1, CPU reference) · M6+ (used by every rendering feature) · M9 (editor reference viewport) |
| **Crates** | `fe_ref` (CPU reference path tracer, analytic scenes, shared BSDF constants), `fe_render::reference` (GPU path tracer passes), `fetools.golden` (compare, reports) |
| **Depends on** | [RHI](rhi.md) (ray queries), [Shader pipeline](shader-pipeline.md), [Renderer](renderer.md) (GPU scene), [Asset pipeline](asset-pipeline.md) (test scenes) |
| **Used by** | [Lighting & shadows](lighting-and-shadows.md), [GI](global-illumination.md), [Virtual geometry](virtual-geometry.md), [Virtual texturing](virtual-texturing.md), [World streaming](world-streaming.md), materials, TAA/upscaling |
| **Tests** | [TESTING.md → Ground-truth validation](../TESTING.md#ground-truth-validation) |

Every real-time rendering feature is an approximation of something. This feature gives each approximation a **reference that is correct by construction**, so a test can measure how far the approximation is from the truth. We do not only check that today's output still matches yesterday's (golden images). See D-024.

## Goals
- A **reference path tracer** that renders the same scene as the real-time renderer: the same GPU scene, materials, lights, camera, units and exposure. Any difference in the image then comes from the real-time approximation, not from mismatched inputs.
- **Validate the validator.** The reference path tracer is itself checked against analytic results and an independent CPU implementation, so we never chase "errors" that are really bugs in the reference.
- A **brute-force mode** for every approximation that a path tracer cannot judge well (geometry LOD, texture streaming, world streaming, temporal reconstruction).
- Comparison metrics that are **noise-aware** and work on linear HDR. Thresholds are set per feature and per quality tier.
- References are **cached by content hash**, so CI does not re-render them unless their inputs change.
- The same path tracer serves **artists** as a reference viewport in the editor (M9). That keeps it maintained and trusted.

## Non-goals
- A production offline renderer. Speed matters only as far as it keeps tests and the editor viewport usable.
- Spectral rendering, participating media with multiple scattering, and caustics-heavy light transport in v1. Effects that the real-time renderer does not attempt are not validated.

## Design

### The validation pyramid
Each level validates the one above it.

| Level | What | Validates | Runs on |
|---|---|---|---|
| 1. Analytic | Scenes with a closed-form answer: **white furnace** (energy conservation of every BSDF), a uniform sky over a known BRDF (irradiance = π·L), a Lambertian plane under a point light (inverse-square + cosine), a diffuse sphere inside a uniformly emitting sphere | BSDF code, light units, sampling and PDF correctness of both path tracers | CPU (always), GPU |
| 2. CPU reference (`fe_ref`) | Small, deterministic, double-precision unidirectional path tracer in Rust. Tiny scenes only (Cornell box, material spheres, ≤ 100k triangles) | The GPU path tracer: the converged images must agree within noise bounds | Every CI runner, no GPU needed |
| 3. GPU reference path tracer | DXR inline ray queries in compute, progressive accumulation, runs on the real GPU scene | Real-time lighting, shadows, GI, reflections and materials | GPU runners, editor |
| 4. Brute-force feature references | Each approximating feature has a mode that turns the approximation off (see below) | Geometry, texture and world streaming, temporal features | GPU runners |

Published reference data (for example the measured Cornell box) is used where it exists, as an extra check on level 1–2.

### Shared inputs (what keeps the comparison honest)
- **BSDFs** live in one shader module (`brdf.slang` / HLSL) that the rasterizer and the GPU path tracer both use. The CPU reference has its own Rust implementation, and the level-1 analytic tests and CPU↔GPU agreement test hold the two together.
- **Scene:** the path tracer reads the same GPU scene buffers and material tables as the rasterizer. Its TLAS is built from the real instances at their **full-detail** source meshes (not virtual-geometry proxies), and textures are sampled at the mip that ray cones select.
- **Lights and units:** physical light units (lux, candela, nits) and the same exposure, given as a fixed EV in tests. Comparisons happen **before tonemapping**, in linear HDR (RGBA32F readback). FLIP is also reported on the tonemapped image, because it is perceptual.
- **Camera:** the same projection, with jitter off (or the same jitter sequence for temporal tests).
- **Determinism:** fixed seeds per pixel and sample index. The same commit renders the same reference bit for bit on the same GPU and driver.

### GPU reference path tracer (v1)
- Unidirectional path tracing with next-event estimation (light sampling + BSDF sampling combined with MIS). Russian roulette after a minimum depth. Maximum depth is configurable (validation uses a high depth, for example 32).
- Light types: punctual, area (rect, sphere, disk), directional with an angular size, sky (importance-sampled environment, later the physical atmosphere), and emissive triangles (area-weighted).
- Materials: the engine's shading models (GGX + multi-scatter energy compensation, clear coat, two-sided foliage, unlit), plus alpha masking via any-hit-style ray query candidate tests.
- Progressive accumulation in RGBA32F with a per-pixel variance estimate (Welford), so a test knows how converged a pixel is.
- **Feature masks** let it render only the term that a real-time feature computes: *direct only* (for shadows), *indirect diffuse only* (for GI), *specular only* (for reflections), *AO*, *albedo/normal*. That lets each feature be compared with exactly the part of the truth it is responsible for.
- Output: linear HDR EXR, plus variance and sample count.

### Brute-force feature references (level 4)
| Feature | Reference |
|---|---|
| Virtual geometry | Rasterize the full-detail source mesh with no cluster LOD → screen-space error and image difference must stay within the LOD error bound (≈1 px) |
| Virtual texturing | All pages fully resident at the correct mip (standard textures) → no visible difference after feedback has converged |
| World streaming / HLOD | The entire world loaded at full detail → difference bounded by the HLOD tier's error budget |
| VSM / shadows | Ray-traced shadows against the full-detail scene (path tracer, *direct only* mask) |
| GI | Path tracer, *indirect* mask, high sample count |
| TAA / upscalers | 64×–256× supersampled accumulation of the same frame with no temporal reuse |
| Clustered lighting | Brute-force loop over all lights (no culling) |
| Occlusion culling | Rendering with culling disabled → must be identical (culling never removes a visible object) |

### Comparison and thresholds
- Metrics:
  - **relMSE** on linear HDR, noise-corrected using the reference's variance estimate;
  - **FLIP** (HDR-FLIP on linear, LDR-FLIP after the standard tonemap);
  - max error within masks, for leak tests and occlusion tests.
- A noisy reference is not ground truth. A test refuses to compare against a reference whose estimated noise exceeds a set fraction of the test's own threshold.
- Thresholds are per test, per quality tier and per vendor class, are stored with the test, and must be tightened in review over time, not only loosened.
- `fe golden diff` (already planned in TESTING.md) shows the real-time image, the reference, FLIP and relMSE heat maps and the per-feature mask side by side in an HTML report.

### Reference cache
- **Reference key** = hash(scene cook keys + path tracer shader hash + settings + feature mask + resolution + sample count + seed).
- References are expensive (minutes per image), so they are rendered **once per key** and stored in the DDC / CI artifact store, not in Git. A nightly job regenerates any reference whose key changed. Pre-merge tests use cached references and fail with a clear "reference missing" message if one is not available, rather than rendering it in the merge gate.
- Regenerating references after a path tracer change requires that the analytic and CPU↔GPU tests pass first.

## Implemented (M2.8: compare harness)
- **Linear HDR output to compare:**
  - the scene renders into a linear `Rgba16Float` **scene color**, which `scene-resolve` tonemaps into the frame (M6.8);
  - the native GPU capture exports float textures as EXR (exact `HALF` for 16-bit floats, `FLOAT` for 32-bit; depth and `R32Float` as one channel);
  - `--gpu-capture-on-exit <dir>` writes the capture of the last frame (automation builds).
- **EXR** (`fe_platform::exr`): writes and reads uncompressed scanline files with `HALF`/`FLOAT` channels.
  - IEEE binary16 conversion rounds to nearest even; a test round-trips every finite half.
  - FLIP's own loader (tinyexr) reads the engine's files, which checks the writer independently.
- **`fetools.golden`:**
  - FLIP from NVIDIA's reference implementation (`flip-evaluator`, BSD-3; LDR on PNG, HDR on EXR).
  - relMSE = `mean(((t - r)^2 - var) / (r'^2 + 0.01))`. With a reference variance (path-traced references, later) the noise term is subtracted and `r'` is the 3x3 box-filtered reference; without one, `r' = r`.
  - The max absolute difference.
  - An HTML report with reference, test, FLIP and relMSE maps, written to `test-results/golden/` on every run.
- **Golden tests** (`<project>/Tests/golden/golden.toml`): each test names a map, a frame count and outputs with thresholds (`ldr`: FLIP; `hdr`: FLIP + relMSE).
  - References live in `Tests/golden/<test>/<vendor>/` (Git LFS), by vendor class (`warp`, `nvidia`, `amd`, `intel`).
  - `fe golden run` compares; `fe golden update` records references, which must be reviewed. `FE_GPU=auto` uses the local GPU's vendor class.
  - The suite also checks **parity**: editor-standalone must render the same linear scene color as packaged.
- **First tests:** `boot` (the 2D boot frame) and `instances1k` (scene color EXR + frame). On WARP they reproduce bit-exactly.
  - A deliberate ambient-light change (0.25 → 0.30) fails both outputs: HDR FLIP 0.023 and relMSE 8.7e-4 against limits of 0.002 and 1e-4.

## Implemented (parallel track: `fe_ref` CPU reference)
- **`fe_ref`** (`tools/ref`, tool crate, never in packaged builds) is a unidirectional path tracer in double precision:
  - Next-event estimation and BSDF sampling, combined with MIS (power heuristic).
  - Russian roulette after depth 5 and a maximum depth (32 by default).
  - Light-only and BSDF-only strategies for cross-checks.
  - Contribution masks by bounce count: **emitted** (0), **direct** (1) and **indirect** (2+). These are the CPU side of the GPU feature masks.
- **Determinism:** every pixel sample has its own counter-based random stream (splitmix64 seeded by seed, pixel and sample index). Renders are bit-identical for any thread count, and a test checks it.
- **Scene:**
  - **Shapes:** spheres and triangles in a binned-SAH BVH.
  - **Materials:**
    - **Lambert.**
    - **The standard metallic-roughness model:** GGX with height-correlated Smith, Schlick Fresnel with F0 = 0.04 for dielectrics, and Lambert diffuse weighted by `1 − F`. Sampling uses visible normals (Heitz 2018).
  - **Lights:**
    - **Emissive shapes:** chosen by power. Spheres are sampled by cone from outside and by area from inside; triangles by area.
    - **Point lights** (intensity) and **directional lights** (irradiance).
    - **A uniform sky,** sampled cosine-weighted.
  - **Units** follow the engine: metres, radiance, intensity, irradiance.
- **Camera:** the engine's pinhole projection (`Camera::from_engine`; a test projects rays through `fe_math::Camera::view_projection`). Box or pixel-center filter.
- **Output:** linear `FLOAT` EXR of the per-pixel mean, plus the **variance of the mean**, which is what `fetools.golden` subtracts as noise. A clamped sRGB PNG preview is also available.
- **`fe-ref render <scene> --out x.exr [--variance v.exr] [--png p.png] [--spp N] [--strategy mis|light|bsdf] [--terms emitted,direct,indirect] ...`** renders the built-in scenes: `furnace`, `sky-plane`, `point-plane`, `enclosure`, `enclosure-walls`, `cornell` and `spheres`.
- **Analytic suite (level 1, `cargo test -p fe_ref`):**
  - **Furnace:** a white furnace hides a perfect diffuser exactly; albedo scales it.
  - **Lambertian plane under a uniform sky:** ρL exactly.
  - **Point light over a plane:** every pixel matches `ρ/π · I cos θ / d²` to 1e-12.
  - **Diffuse sphere inside an emitting sphere:** ρ·Le, through area sampling from inside plus MIS.
  - **Reflective emitting enclosure:** `Le / (1 − ρ)`, which tests deep paths and roulette.
- **Consistency checks:**
  - **BSDFs:** reciprocity; densities integrate to ≤ 1; importance-sampled directional albedo equals an independent (θ, φ) quadrature.
  - **Lights:** each light's pdf matches its sampler.
  - **Strategies:** MIS, light-only and BSDF-only agree on the Cornell box within noise.
  - **Masks:** the emitted, direct and indirect terms sum to the full image.
  - **Cornell sanity:** pixels that see the light read exactly its radiance.
  - **Output:** EXR round trip.
- **Speed:** the 384² Cornell box at 1024 spp (151 M paths) takes 9 s on 16 threads.
- **Harness check** (Cornell box, `fetools.golden`, against a 4096 spp reference with its variance):
  - Another seed at 1024 spp: relMSE 2.2e-4 raw, 1.7e-4 noise-corrected. The remainder is the test image's own noise, as predicted (4× the reference's 4.8e-5).
  - The direct-only image scores 7.1e-2: a 400× separation.
- **Found:** the glTF dielectric mixing is not energy conserving at grazing angles (1.095 of a 0.95 base color at roughness 0.3, 74°). The test bounds it (see open questions).

## Implemented (parallel track: GPU reference path tracer v1)
- **`fe_render::reference::ReferenceTracer`** renders with `Engine/Shaders/Reference`: one compute thread per pixel, inline `RayQuery` against a TLAS (one BLAS of every triangle).
  - Progressive: N samples per dispatch, bounded submissions. A Welford running mean and M2 per pixel (`float4`, with valid and invalid sample counts) give the mean and the variance of the mean.
- **Mirrors `fe_ref` step by step:** the same splitmix64 per-sample streams and the same order of random numbers, light choice (uniform over lights, emissive triangles by power, cosine-weighted sky), MIS weights, roulette, strategies and contribution masks.
  - The materials live in **`Engine/Shaders/ReferenceBsdf.hlsl`**, a port of `fe_ref::bsdf`, and the seed of the shared engine BSDF module (the rasterizer adopts it with M6 shading).
  - Ray origins are offset with the Wächter-Binder method (Ray Tracing Gems ch. 6).
- **Input:** v1 takes its own scene, `ReferenceScene`: world-space triangles, the `fe_ref` materials, point, directional and sky lights. Reading the real GPU scene and material tables comes with the M3/M6 renderer.
  - `fe_ref::gpu` converts `fe_ref` scenes: spheres become 1280-triangle icospheres, and the CPU renders the same tessellation when the two are compared.
- **`fe-ref render <scene> --gpu`** (or `--warp`) gives the same outputs as the CPU path.
  - The RTX 5060 Ti renders the 512² Cornell box at 2048 spp in 0.8 s (670 M paths/s; the CPU takes 33 s).
  - Its image average equals the CPU's to five digits.
- **Tests** (`tools/gpu_tests/tests/reference.rs`, WARP by default, `FE_TEST_GPU=hardware` on a real GPU):
  - **Analytic:** a GPU white furnace (every pixel 1 ± 1e-5), point light over a plane (analytic per pixel to 1e-4), and a reflective enclosure converging to `Le / (1 − ρ)`.
  - **Bit-identical repeat renders.**
  - **The CPU↔GPU agreement test (Cornell box, independent seeds):** χ² per pixel is 0.965 for the full image and 0.961 for direct light only (~1 when the two estimate the same image; any bias raises it), and the image averages agree within 1σ.
- Not yet: textures, smooth shading normals, sphere and area-light primitives, reading the engine's GPU scene, the reference cache, and `fe golden reference`.
- **The rasterizer adopted the reference BSDF in M6.1** (lighting-and-shadows.md): its direct lighting of the standard material matches this tracer per pixel (χ² ≈ 1), with multiple-scattering energy compensation as the one deliberate addition (off for the comparison).

## Implemented (M7.2: the reference on the scene)
- **The reference path tracer on real maps** (`DebugView::Reference`, `--rt-debug reference`; global-illumination.md): it traces the scene renderer's own TLAS, geometry and materials, and lights them with the scene's sun, local lights, sky and atmosphere. Every GI check from M7.3 on compares against it on the same scene.
- **Agreement with `ReferenceTracer`** (`rt_hit.rs`): on the same triangles it matches this tracer per pixel. Direct light on spheres gives χ² 1.03 and 1.07, and every bounce in a Cornell box lit by a point light gives χ² 1.007 with mean ratio 1.0004.

## Platform notes
- The GPU path tracer depends on D-003 (inline ray queries), so it is available on every supported GPU. WARP supports DXR, but slowly, so CI without a GPU runs only levels 1–2.
- Vulkan (`VK_KHR_ray_query`) and Metal ray tracing come with M12. The CPU reference is platform-independent.

## Networking & replication
Not applicable: presentation and test infrastructure only, no simulation state. A dedicated server never builds it (the reference passes live behind the renderer, which servers do not link).

## Agent control & testability
- MCP `render_reference` tool (dev/automation builds): render the current view with the path tracer (`samples`, `feature_mask`, `max_depth`) and return EXR + PNG + variance stats. `render_compare` returns the metrics against the real-time frame.
- `fe golden reference <test>` renders or fetches a cached reference. `fe golden diff` produces the report.
- The editor's reference viewport mode is drivable over MCP like any other viewport setting (M9).

## Work breakdown
1. ✅ **M2.8:** float (RGBA16F/32F) readback and EXR write. `fetools.golden`: FLIP + relMSE, HTML diff report, threshold files. The linear scene color before `scene-resolve` is the render graph's reference hook.
2. ✅ **M3–M5, parallel track:** `fe_ref` CPU path tracer + analytic scene suite (white furnace, uniform sky, point light, emitting enclosures, Cornell box). Still to do: an automated harness check in `fe test`, and the CPU↔GPU agreement test with item 3.
3. ✅ **M3–M5, parallel track:** GPU path tracer v1 (ray queries, NEE + MIS, the engine BSDF module, progressive accumulation + variance, feature masks), agreeing with the CPU reference. Next: the real GPU scene, materials with textures and smooth normals, and the reference cache.
4. **M4 / M5:** brute-force modes for virtual geometry and virtual texturing.
5. **M6 / M7:** shadow, lighting and GI ground-truth suites. Reference cache in the DDC + nightly regeneration.
6. **M8:** streaming and HLOD brute-force references.
7. **M9:** editor reference viewport (progressive, interactive) and MCP `render_reference`.

## Open questions
- Is our own CPU path tracer enough as an independent check, or should a third renderer (for example PBRT-v4, via a scene exporter) also be used for the level-2 scenes? Leaning: own CPU reference first, PBRT export for a few scenes if CPU↔GPU disagreements turn out hard to diagnose.
- Should the path tracer support the virtual geometry clusters as BLAS geometry (to validate cluster-level RT for GI later)? Decide in M7.
- **Diffuse/specular coupling of the standard material:** the glTF form (`diffuse × (1 − F(v·h))`) gains up to ~10% energy at grazing angles on low-roughness dielectrics, which `fe_ref` measured. The engine BSDF module (GPU path tracer, M6 shading) should pick an energy-conserving, reciprocal coupling, for example one based on the specular directional albedo, together with multi-scatter compensation. `fe_ref` follows, and its energy test becomes ≤ 1 for every material.
