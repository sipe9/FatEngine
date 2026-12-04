# Lighting & Shadows

| | |
|---|---|
| **Status** | Lighting v1 done (M6, [plan](../STATUS.md#m6-plan-lighting); exit demo `LightingLab`, M6.9): physical lights, exposure and the BRDF (M6.1); specular antialiasing from normal maps (M6.2); clustered lights and map lighting (M6.3); virtual shadow maps for the sun (M6.4); shadow page caching and local light shadows (M6.5); soft and contact shadows (M6.6); sky, atmosphere and height fog (M6.7); auto exposure, tonemapping, temporal antialiasing and upscaling, HDR output (M6.8); volumetric fog (M7.8) |
| **Milestone** | M6 |
| **Crates** | `fe_render` (lighting module) |
| **Depends on** | [Renderer](renderer.md), [Virtual geometry](virtual-geometry.md) |
| **Tests** | [TESTING.md → Lighting & shadows](../TESTING.md#lighting--shadows) |

## Goals
- **Physically based direct lighting:** directional, point, spot and rect area lights (LTC), with physical units (lux, lumen, candela, nits) and photometric profiles (IES).
- **Virtual Shadow Maps (VSM):** very high resolution shadows with consistent texel density, cached between frames and rendered with virtual geometry.
- **Many lights:** clustered light culling, so thousands of lights cost only what each pixel's local lights cost.
- A physically based **sky and atmosphere**, **volumetric fog** and **auto exposure**.

## Implemented (M6.1: physical lights and the BRDF)
- **Lights in photometric units** (`fe_render::lighting`, on `Scene`):
  - `Scene::sun`: a directional light, illuminance in lux and a tint.
  - `Scene::lights`: point and spot lights (`LocalLight`), luminous power in lumens. A point light's intensity is `lm / 4π` cd; a spot light is a point light masked by its cone (`saturate(cos · scale + offset)²` between the inner and outer half-angles), so changing the cone does not change its brightness. Illuminance falls off with the inverse square of the distance, times a smooth window `saturate(1 − (d/r)⁴)²` that reaches 0 at the light's range (0: unlimited).
  - `Scene::sky`: a uniform sky luminance in nits that lights every surface from the whole hemisphere (no occlusion yet; GI brings it). It is the reference path tracer's uniform sky, so the two compare directly.
  - In M6.1 every local light is evaluated for every pixel, uploaded each frame through the upload ring; clustered culling comes with M6.3.
- **Exposure:** `Scene::exposure` multiplies shading, which writes pre-exposed luminance into the half-float scene color (`exposure_from_ev100`: `1 / (1.2 · 2^EV100)`). Emissive stays display-referred until materials carry luminance; the background is display-referred too unless the scene has an atmosphere (M6.7), whose sky is drawn pre-exposed. The resolve pass still only encodes sRGB; M6.8 brings the tonemapper.
- **Defaults keep the M3 look:** EV100 15, a sun of `0.75 π / exposure` lux (about 92,650 lux) and a sky of `0.25 / exposure` nits (about 9,830 nits) give the default material exactly the old `color · (0.25 + 0.75 N·L)`. The `boot` and `instances1k` goldens did not change.
- **The BRDF** (`shade()` in `SceneShading.hlsli`, both scene paths) is the reference path tracer's standard material:
  - GGX with height-correlated Smith visibility and Schlick Fresnel, over a Lambertian diffuse weighted by `1 − F` (per light direction, as the reference).
  - glTF's specular factor scales the dielectric Fresnel: `f0 = lerp(0.04 · specular, base, metallic)`, `f90 = lerp(specular, 1, metallic)`. With specular 1 this is exactly the reference; with specular 0 (the default material) a dielectric has no specular lobe.
  - **The sky** is integrated exactly with a 32 × 32 lookup table over view angle and roughness (`lighting::dfg_table`, computed once on the CPU by stratified VNDF sampling, 128 × 128 strata per entry): the GGX albedo split by Fresnel (`f0 · x + f90 · y`) and the share of a uniform sky a `1 − F`-weighted Lambertian lobe loses (`z`, independent of roughness). A unit test checks it against (θ, φ) quadrature of the reference formulas to 2e-3.
  - **Multiple-scattering energy compensation** (Fdez-Agüera 2019): the specular lobe is scaled by `1 + f0 (1 / E − 1)` with `E` the white single-scattering albedo from the table. On by default (`SceneRenderer::set_energy_compensation`).
  - **Geometric specular antialiasing** (Tokuyoshi & Kaplanyan 2019, Filament's constants): the screen-space variance of the interpolated normal widens the lobe (`α² += min(2 · 0.15 · variance, 0.2)`). The forward path takes the normal's `ddx`/`ddy`; the visibility path interpolates the normal one pixel right and down, as it does for UV derivatives.
- **Verified** (`tools/gpu_tests/tests/lighting.rs`, WARP):
  - **Against the GPU reference path tracer:** spheres of four materials (rough and glossy dielectric, rough and glossy metal) lit by a sun, a point light and the sky, the same tessellation with flat normals, direct lighting only, energy compensation off. Per-pixel χ² against the reference's variance is 0.97–1.07 and the image means agree within 0.3%.
  - **White furnace:** a white rough metal sphere under a white sky reflects 0.9999 with energy compensation (0.41 single scattering).
  - **Local lights:** a white Lambertian surface under a point light shows `lm / 4π / d² / π` at two distances (within 2%), nothing past the range; a spot light is full on its axis and dark outside its cone.

## Implemented (M6.9: the `LightingLab` exit demo)
- **Content** (`projects/SampleGame/SourceArt/LightingLab/make_lab.py`, three imports; all with `--forward -z`, since the generator's −Z is north):
  - **The hall and the samples:** a hall (20 × 6 × 5 m, open to the south) with a normal-mapped brick wall, and two rows of six spheres on plinths: a red dielectric and a gold metal, roughness 0.05 to 1.
  - **The courtyard floor:** 40 × 40 m of flagstones in a 4096² virtual texture.
  - **The sculpture:** a rippled copper torus of 120,000 triangles of virtual geometry.
- **The map** (`Maps/LightingLab`): the atmosphere, the sun from a summer afternoon at 45° north, auto exposure, and a `light_field` of 1,000 point lights (200 lm, 4 m range, 1 m up); AgX and TAA are the game's defaults.
- **The script** (SampleGame's `lab_shot`): four 240-tick shots, each giving the camera, the time of day (the sun) and a frame label:
  - **`static`:** a still view.
  - **`pan`:** a dolly along the rows.
  - **`rotation`:** two full turns in 4 s.
  - **`dusk`:** 21:30, the sun below the horizon, high over the lights.
- **Frame labels** (`Scene::frame_label`, new): the GPU profiler keeps each frame's samples under its label too. Perf reports give `gpu_pass_ms_by_label`, leaving out each label's first 60 frames (the cut).
  - **Per-frame cost:** `fe perf` computes it for passes from their means weighted by how many of the label's frames ran them. Shadow invalidation runs only when something moved, so a sum of medians would overstate it.
- **Targets** (`fe perf`: `LightingLab.lab_static_vsm_ms`, `lab_rotation_vsm_ms`, `lab_dusk_lights_ms`; reported, not gated) and **measured** (RTX 5080, 2560 × 1440, packaged, `fe perf run`):

  | Target | Limit | Measured |
  |---|---|---|
  | Sun shadow passes, still camera, cached | 0.5 ms | 0.11 ms |
  | Sun shadow passes, fast rotation | 2.5 ms | 0.12 ms |
  | Light culling plus material shading, 1,000 local lights on screen (dusk) | 1.5 ms | 1.29 ms |

  These were measured on an RTX 5080, not the RTX 3070-class reference GPU.
- **Golden:** `lightinglab` (WARP, the still shot at tick 30) passes packaged, and editor-standalone gives the same scene color.
- **Not yet:** an interior that is actually enclosed (the sky lights everything until GI, M7), local light shadows in the demo, and emissive light fixtures.

## Implemented (M6.8, part 3: HDR output)
- **Modes** (`fe_render::exposure::HdrOutput`, `GpuPresenter::set_output`, called before the scene is enabled):
  - **SDR** (default): tonemapped, sRGB, 8 bits.
  - **scRGB:** linear half floats in Rec. 709, 1.0 = 80 nits.
  - **HDR10:** PQ-encoded Rec. 2020 in `Rgb10A2Unorm` (new RHI format).
  - **Swapchain:** for a window, the presenter makes the swapchain in the mode's format and sets its colour space (`Swapchain::set_color_space`, new in the RHI, which fails if the display path cannot present it). Composition swapchains (the editor) stay SDR. `Swapchain::hdr_display` reports whether the window's display has HDR on, with its peak.
- **The frame** in HDR modes is scRGB in half floats, so the overlay blends in linear light. The overlay writes linear colour times paper white over 80 (`OverlayParams::linear_scale`).
  - **scRGB** copies the frame to the swapchain.
  - **HDR10** adds an `hdr-encode` pass (`hdr10_ps` in `Overlay.hlsl`): nits to Rec. 2020, then PQ.
  - **Screenshots** of HDR frames come back as SDR, paper white to white.
- **Display mapping** (`resolve_ps`; CPU reference `fe_render::exposure::display_nits`): pre-exposed light times paper white (200 nits by default). Luminance above paper white rolls off smoothly towards the peak (1,000 by default): `paper + (peak − paper)(1 − e^{−(L − paper)/(peak − paper)})`, colours scaled with it. Without a tone curve; since M6.12 AgX and ACES have HDR forms that reach the peak.
- **Game:** `--hdr off|scrgb|hdr10`, `--paper-white <nits>`, `--peak-nits <nits>`. If the display cannot show the mode, the game logs it and stays SDR. Both modes start in a window on this machine (whose display does not report HDR, so Windows converts); the picture itself was not checked on an HDR display.
- **Verified** (`tools/gpu_tests/tests/hdr.rs`, offscreen on WARP):
  - **scRGB:** the frame is the CPU display mapping of the captured scene color over 80 nits, within 0.09% (448 pixels above paper white), and the overlay's white is paper white.
  - **HDR10:** the encoded output equals the CPU's Rec. 2020 PQ encoding of the frame to the 10-bit value (0 of 1023 apart).
  - **Screenshots:** an HDR screenshot's paper white is 255.

## Implemented (M6.8, part 2: temporal antialiasing and upscaling)
- **Jitter:** with TAA (`SceneRenderer::set_taa`; the visibility path) the projection is offset by a sub-pixel Halton (2, 3) sequence of 8 positions. The jitter goes into the matrix every pass uses (culling, raster, shading rays, shadow marking), so nothing else needs to know about it.
- **Motion vectors** (`velocity`, a render-size `Rgba16Float` texture written by `vis-shade`): each pixel's screen movement since the previous frame, in uv, with both frames' jitter taken out.
  - **Moving instances:** the scatter upload writes each moved instance's previous transform into a per-slot `GpuMotion` record stamped with the renderer frame. Shading uses it when the stamp is the current frame, so instances that stopped moving have no motion, and no copy of the instance buffer is kept.
  - **Static geometry** reprojects through the previous camera. The background reprojects as a direction (camera rotation only).
- **Resolve** (`taa_resolve` in `Scene.hlsl`, pass `taa`, at the output size):
  - **Filter:** each output pixel filters this frame's 3 × 3 nearest samples with a Gaussian approximating Blackman-Harris, centred on where the jittered samples actually fell.
  - **History:** the history is reprojected through the velocity (bilinear) and scaled by the exposure ratio, since it is pre-exposed.
  - **Clipping:** the history is clipped in YCoCg to the samples' mean ± 1.25 σ (variance clipping).
  - **Blend:** 10% of this frame, weighted by inverse luminance so fireflies do not dominate. History is dropped off screen, on a new instance buffer, and when the sizes change. Two history textures alternate; the resolve pass tonemaps the new one.
- **Temporal upscaling** (`set_render_scale`, 0.5 to 1; `--render-scale`): the scene renders at the scaled size, and the resolve works in output pixels. Distances to samples are measured in output pixels, and a frame's weight shrinks with its nearest sample's (sparser samples, more history).
- **Defaults:** the renderer's is off (GPU tests read exact frames); the game's is on (`--taa on|off`). Golden images capture the jittered `scene color` (deterministic per frame) and the antialiased frame; all were recorded again.
- **Measured** (RTX 5080, 2560 × 1440): `taa` about 0.08 ms with the GPU busy (`VGeoField`). Light scenes leave the GPU in a low power state, where every pass times slower, so TAA's cost there, and the upscaler's saving, were not measured reliably on this machine.
- **Verified** (`tools/gpu_tests/tests/taa.rs`):
  - **Motion vectors** of a floor under a moving, turning camera, and of a tile that moved that frame, match a CPU reprojection within 6e-5 uv (2,928 floor and 59 tile pixels).
  - **Edges:** against a 4 × 4 supersampled reference of a slanted bright quad, TAA's mean error is 0.0047, against 0.0086 aliased; from a half-size render (a quarter of the samples) it is 0.0084.
  - **No ghosting:** a bright tile moving about a pixel a frame leaves no trail (at most 0.000 where it was 4 to 19 frames before) and shows at full value where it is.
- **Not yet:** the forward path had no TAA until M6.12; there is no sharpening; no depth-based dilation of motion vectors at object edges; and no reactive mask for transparent or emissive animation. Shadow map ray tracing (D-028) can now build on TAA.

## Implemented (M6.8, part 1: auto exposure and tonemapping)
- **Tonemapping** (`fe_render::exposure::Tonemapper`, the resolve pass): AgX (Sobotka's: inset into the AgX working space, a log2 encoding over [−12.47, 4.03] EV around middle grey, the polynomial fit of its contrast curve that Blender and three.js use, outset, then the display's 2.2 power) or ACES (Hill's fit of the RRT and sRGB ODT), then sRGB encoding. `fe_render::exposure::tonemap` is the CPU reference.
  - **Defaults:** the renderer's default is a plain clamp (the old resolve, which GPU tests read colours through). The game's default is AgX (`--tonemap agx|aces|none`).
  - **Debug views skip the tone curve** (they are colours, not light).
  - Golden tests keep comparing the linear scene color (D-024); every scene golden's LDR frame was recorded again for AgX.
- **Auto exposure** (`fe_render::exposure::AutoExposure`, `Scene::auto_exposure`; off unless a map or `--exposure auto` asks for it):
  - **Histogram:** the `exposure` pass bins every pixel's luminance into 128 bins over log2 nits from −12 to 20. Pixels are divided by the exposure they were written with, since shading writes pre-exposed scene color. Each bin also sums its pixels' positions inside the bin, so the average is exact rather than quantized to a bin.
  - **Readback:** a readback per frame slot, as for the streaming feedback.
  - **Target:** the CPU takes the mean log luminance of the pixels between the 50th and 95th percentiles and exposes it to middle grey (0.18, times `2^compensation`), within an EV100 range (−4 to 20 by default).
  - **Adaptation:** a fixed fraction of the remaining EV per rendered frame: 5% brightening, 2.5% darkening, about 1.5 s and 3 s at 60 frames per second. The first measurement is taken as it is.
  - **Frame-based, not time-based:** adaptation counts rendered frames, so golden images stay deterministic.
  - **Reported:** `render.exposure_ev100_x100`; `SceneRenderer::exposure`.
- **Maps** (cooked map version 8): `auto_exposure` (`{}` for the defaults; `min_ev100`, `max_ev100`, `compensation`), starting from `ev100`. `--exposure auto|<EV100>` overrides. `Maps/Sky` uses auto exposure.
- **Without an atmosphere** the background is display-referred (not exposed), so auto exposure over a bare background measures it as light of `background / exposure` nits. Auto exposure is meant for scenes whose every pixel is light (an atmosphere or geometry).
- **Measured** (RTX 5080, 2560 × 1440, `Maps/Sky`): the `exposure` pass 0.023 ms, its readback copy 0.005 ms; `scene-resolve` with AgX 0.025 ms.
- **Verified** (`tools/gpu_tests/tests/image.rs`):
  - For each tonemapper the frame equals the CPU tone curve of the captured scene color, sRGB-encoded, to the 8-bit value (0 of 255 apart).
  - A uniformly lit floor is exposed to 0.18 within 1%.
  - After a tenfold brightening the exposure darkens monotonically and settles within 2%.
  - A dark scene stops at the range's minimum EV.
  - Unit tests: percentiles ignore extremes, the uniform case is exact, adaptation rates, and the curves are monotonic and bounded.

## Implemented (M7.8: volumetric fog)
- **The volume** (`fe_render::fog`, `SceneRenderer::set_volumetric_fog`): the height fog's medium in froxels of 16 × 16 pixels (half a light cluster's tile) × 64 slices to 128 m, quadratic in view depth (thin near the camera, about as deep as wide far away), the slices side by side in one half-float texture. It runs on the visibility path for a scene with height fog; debug views turn it off. The game turns it on with probe GI (`--volumetric-fog on|off`).
- **Injection** (`fog_inject`, a thread per froxel): one sample at a point of the froxel that moves every frame (Halton 2, 3, 5) takes the medium there (extinction `density · exp(−falloff · (y − height))`, scattering that times the albedo) and the light arriving there:
  - the sun through its virtual shadow maps: a bilinear 2 × 2 tap in the level whose texels match the froxel's width, a coarser level where that page is missing;
  - the local lights of the sample's light cluster, shadowed ones through their shadow views the same way;
  - the ambient light (below).

  A Henyey-Greenstein phase weighs the sun and the local lights. Froxels store physical light (not exposed), at most 60,000 per metre.
- **Ambient light:** with probe GI, the probes' irradiance up and down averaged into radiance, `(E↑ + E↓) / 2π`, blended into the sky's average past the clipmap, so fog indoors is as dark as the room. The probes' light varies slowly, so it is evaluated on a grid of half the froxels on each axis (`fog_ambient_update`) and interpolated for each sample. Without GI it is the sky's average.
- **Shadow pages:** `vsm_mark_fog` marks the pages the froxels need, a sphere per froxel at the level (or mip) matching it and the next coarser one, so the volume reads real depths and not only the pages the screen's pixels marked.
- **History:** each frame's sample blends into the froxel's history, reprojected from the previous frame, keeping 0.9. The froxels are in world space, so camera motion, or a cut to elsewhere, reprojects what earlier frames lit correctly. What makes the history wrong is light that changed under it, so it starts over when the distant light jumps (`lighting::DistantLight::changed_abruptly`: the sun turning more than 1° or its light or the sky changing more than 25 % in a frame) or the medium changes. Probe GI restarts on the same jumps ([global-illumination.md](global-illumination.md#implemented-m78-the-probes-start-over-when-the-light-jumps)).
- **Integration** (`fog_integrate`, a thread per froxel column): front to back, each slice's in-scattering integrated exactly for a medium constant over the slice (`σs · L · (1 − T) / σt`, Hillaire 2015). Each froxel then holds the light scattered towards the camera up to its far side (pre-exposed) and the transmittance there.
- **Applied** (`fog-apply`, after the reflections' composite): each pixel becomes `colour · T + S` with the volume read at its depth (trilinear, each slice clamped to its froxels' centres). Past 128 m the analytic height fog continues (`height_fog_segment`), so the far fog looks as before; the background reads the volume to its end, then the analytic fog. While the volume is on, the height fog in shading (`apply_atmosphere`, `sky_background`) stands aside.
- **Measured** (RTX 5060 Ti, 2560 × 1440, `Maps/Sky` with probe GI): `fog-ambient` 0.038 ms, `fog-inject` 0.087 ms, `fog-integrate` 0.02 ms, `fog-apply` 0.095 ms and `vsm-mark-fog` 0.032 ms, about 0.27 ms in all. `vis-shade` is unchanged (0.40 against 0.43 ms). Evaluating the probes per froxel instead of on the coarse grid cost 0.31 ms in `fog-inject` alone.
- **Verified** (`tools/gpu_tests/tests/volumetric_fog.rs`, WARP, every surface black so a pixel shows only the fog in front of it):
  - With nothing shadowing it, the volume matches the analytic height fog it replaces: mean ratio 0.997 (worst pixel 1.5 %) for constant fog, 0.999 (1.6 %) with a falloff of 0.3.
  - A light shaft: under a roof with a hole the sun lights only the fog in the shaft. Rays through it see 0.96 of the light integrated on the CPU, rays past it 1.007 of the ambient alone.
  - A point light's light in the fog follows the inverse square law (0.998 of the CPU's integral, worst pixel 2.2 %).
  - A closed room with probe GI: the fog inside is at 0.26 % of the height fog's glow from the sky and the sun.
  - A converged view changes 0.6 % from frame to frame (limit 1 %).
  - The sun going out (a cut to after sunset) shows the next frame: the first frame equals the settled fog, where keeping the history left it at 1.98×. With probe GI and a sunlit floor, the next frame is dark where the probes' old light left 0.44.
- **Found on the way:** `LightingLab`'s cut from the afternoon to its dusk shot, with dense fog and slow frame pacing (frame capture), metered 8 EV too bright. The probes held daylight for a few frames after the cut, the froxels' history kept it for a second, and auto exposure followed it down. Both now start over on the jump.
- **Not yet:** the medium is the height fog only (no local fog volumes or noise); no fog past 128 m is shadowed; the history has no neighbourhood clamp, so a light moving fast leaves a short trail in the fog; translucency (none yet) will read the volume.

## Implemented (M6.7: sky, atmosphere and height fog)
- **The atmosphere** (`fe_render::atmosphere::Atmosphere`, `Scene::atmosphere`): Hillaire's model (EGSR 2020) with the Earth of the paper by default. A planet 6,360 km in radius under a 100 km shell holds Rayleigh scattering, Mie scattering and absorption (Cornette-Shanks phase, g = 0.8) and an ozone layer, plus a ground albedo (0.3). The planet's up is +Y; the world's origin sits `origin_altitude` metres above the ground.
- **Lookup tables** (`Atmosphere.hlsli`, `AtmosphereLuts.hlsli`; one GPU buffer of `float4`, about 1.2 MB, sampled bilinearly by hand), each for a sun of 1 lux outside the atmosphere:
  - **Transmittance** (256 × 64, Bruneton's (r, μ) parameterization) and **multiple scattering** (32 × 32: Hillaire's isotropic Ψ_ms, 64 directions per entry). Pass `sky-luts`, run only when the atmosphere's values change.
  - **Sky view** (192 × 108, finer towards the horizon and the sun; the ground's light below the horizon), the **aerial perspective** volume (32 × 32 froxels × 32 slices to 32 km, quadratic in depth), a **prefiltered environment** (64 × 32 latitude-longitude in six levels, GGX lobes of roughness 0 to 1 by 64 Hammersley samples) and the **irradiance** (order-2 spherical harmonics of the environment, convolved with the cosine lobe). Pass `sky`, every frame.
  - **Float32 at the planet's surface:** a metre is below float32's resolution at 6,360 km, so whether a ray meets the ground is decided from its angle (Bruneton's test), not by intersecting the sphere. Before that fix the ground row of the multiple scattering table was black and the sky 8% too dark.
- **The sun through the atmosphere:** with an atmosphere, `Sun::illuminance` is what reaches the top of it (maps default to `SOLAR_ILLUMINANCE`, 128,000 lux). Each frame the CPU integrates the transmittance from the camera towards the sun (`Atmosphere::sun_transmittance`, 128 steps). The sun lights the scene with that (so it reddens and dims towards the horizon), and shadows turn off when it sets.
- **Sky lighting** replaces the uniform `Scene::sky` when there is an atmosphere. Specular takes the environment prefiltered around the reflection, at the lobe's roughness (the split sum with M6.1's DFG table). Diffuse takes the irradiance over π. Both are scaled by the sun's illuminance outside the atmosphere and by the material's occlusion (no other occlusion until GI). With a uniform sky both reduce to M6.1's exact integral, so every map without an atmosphere renders exactly as before.
- **Background:** the sky view in the direction of each pixel (both scene paths, from `sky_background`), plus the sun's disc: its illuminance over its solid angle (`Sun::angular_diameter`), through the transmittance. Values are clamped to 60,000, within half-float range.
- **Aerial perspective:** surfaces are attenuated and gain in-scattered light from the volume, applied in `shade` after lighting (`apply_atmosphere`).
- **Height fog** (`fe_render::atmosphere::HeightFog`, `Scene::fog`, with or without an atmosphere): exponential in height (`density · exp(−falloff · (y − height))`), integrated analytically along the view ray. It scatters in the sky's average luminance (the uniform sky, or the irradiance's first coefficient) and the sun's light at the camera through a Henyey-Greenstein phase, times its albedo, without shadows (volumetric fog, M7.8, shadows it). The background is fogged up to the atmosphere's ground, or up to 100 km.
- **Time of day** (`fe_render::atmosphere::TimeOfDay`): the sun's direction from a latitude, a day of the year and the local solar hour: declination from the day, hour angle from the solar time, no equation of time. North is −Z and east is +X, turned by `north` degrees.
- **Maps** (`settings.lighting`, cooked map version 7): `atmosphere` (`{}` for the Earth's; optional `ground_albedo`, `altitude` in metres, and `haze`, which scales the aerosols), `time_of_day` (`latitude`, `day`, `hour`, `north`; not together with `sun_direction`) and `fog` (`density`, `height`, `falloff`, `color`, `anisotropy`). Command line: `--atmosphere on|off`, `--fog on|off`, `--time-of-day <hours>` (`apply_sky_args`).
- **`Maps/Sky`:** the glTF stage on a summer evening at 60° north (18:30, the sun about 16° up in the west-north-west), with the atmosphere and light fog at EV100 15, and a WARP golden image. The launcher adds noon, dusk and uniform-sky variants.
- **Measured** (RTX 5080, 2560 × 1440, `Maps/Sky`): the `sky` pass costs 0.053 ms. The material pass costs 0.127 ms against 0.088 ms with `--atmosphere off` (sky lighting, aerial perspective and fog). `sky-luts` runs only when the atmosphere changes.
- **Verified** (`tools/gpu_tests/tests/sky.rs`, against `fe_render::atmosphere::ReferenceSky`, the same model integrated on the CPU in f64 from exactly integrated transmittance):
  - The transmittance table is within 0.005 of the CPU integral.
  - The multiple scattering table up to 50 km, ground row included, is within 4%.
  - The sky behind the scene through both paths is within 5% per sample: means of 0.4% (sun 45°), 0.4% (sun 8°) and 0.14% (from 2 km up, ground included). Both paths draw the same sky.
  - A white Lambertian floor shows the reference sky's irradiance (quadrature over the hemisphere) plus the sun through the atmosphere, within 0.4%.
  - A black wall in fog shows exactly `1 − T` of a uniform sky, as does the background over 100 km.
  - The white furnace and every earlier lighting test and golden image are unchanged.
- **Not yet:** volumetric fog and shadowed in-scattering (M7.8, above), clouds, the moon and stars, sky lighting occluded by anything but material occlusion (GI, M7), a camera above the atmosphere (it is held inside), and exposure that follows the sky (auto exposure, M6.8).

## Implemented (M6.12: HDR tone curves and TAA in the forward path)
- **HDR tone curves** (`fe_render::exposure::hdr_tonemap`, the resolve pass in scRGB and HDR10):
  - **The curve:** AgX and ACES keep their shape but reach the display's peak instead of paper white: `peak · T(c / s)`. The scale `s` (`hdr_curve_scale`, solved on the CPU each frame and passed in `SceneFrame::display.w`) puts middle grey at the SDR curve's nits.
  - **In log-log:** the curve moves up and to the right, and the headroom holds `log2 s` more stops of highlights. At a 1,000-nit peak with 200-nit paper white that is 2.3 stops for AgX and 1.5 for ACES (3.7 and 2.7 at 4,000 nits).
  - **Middle grey** stays at 43 and 21 nits. A pre-exposed value of 8 shows at 704 and 867 nits, where the SDR curves flatten near 190.
  - **Identical to SDR** with the peak at paper white.
  - `none` and debug views keep the plain display mapping (M6.8).
  - The game's default AgX now applies with `--hdr`.
- **TAA in the forward path:**
  - **Vertex shader:** `vs` also passes where each vertex was last frame. That is the instance's previous transform from the same `GpuMotion` records `vis_shade` reads, when it moved this frame.
  - **Pixel shaders:** with TAA the draw and the background use `ps_motion` and `background_motion_ps`, which write the velocity as a second render target. Depth testing therefore keeps the visible surface's velocity.
  - **Shared formula:** the velocity formula is `screen_velocity` in `SceneShading.hlsli`, shared with `vis_shade`.
  - **Render target only when needed:** the velocity texture is a render target only for the forward path, because D3D12 wants a render target cleared before it is written as a UAV.
  - **Same as the visibility path from there on:** jitter, resolve and upscaling.
- **Verified:**
  - **Unit tests:** the HDR curves keep middle grey within 0.1%, are monotonic, stay at or below the peak and reach it, still separate highlights the SDR curve has flattened, and equal the SDR curve with no headroom.
  - **GPU, HDR curves** (`hdr.rs`): the scRGB frame equals `hdr_tonemap` of the captured scene color within 0.1% for AgX and ACES. 524 pixels are well above what the SDR curve shows, and the brightest reach 997 and 1,000 nits.
  - **GPU, TAA** (`taa.rs`): each test runs on both paths with the same results. Motion vectors match a CPU reprojection within 6e-5 uv. The edge error is 0.0047 against 0.0086 aliased, and 0.0084 upscaled from half size. A moving tile leaves no trail.

## Implemented (M6.11: local light shadow priorities and cube face edges)
- **Priorities** (`shadow_views.rs`, `ShadowViews::assign` from `SceneRenderer::prepare`): each frame the shadowed lights are ranked, and the 64 views go to the highest that fit (a point light needs six, a spot light one). A light whose range does not reach the view frustum gets none. The rest rank by the screen their range covers, `(range / distance)²` (capped within a quarter of the range), times the square root of their lumens. Before M6.11 the views went to the first shadowed lights in the scene's order.
- **Steadiness:** a light holding views ranks 1.5 times higher (`HOLD_BOOST`), so two lights at about the same priority do not trade views as the camera moves. A light that drops out keeps its views for 30 frames (`HOLD_FRAMES`) while nothing ranked above it needs them. A light keeps its view indices while it holds views, so its cached pages survive other lights coming and going. New lights take the first free run of indices; held lights are packed again only when the free indices are too scattered for a point light. Unused indices below the last one hold a view that frees its pages every frame and that no pass touches (its near plane is beyond everything).
- **Cube face edges:** a point light's faces are 10% wider than the 90° at which they meet (`CUBE_FACE_TAN_HALF` = 1.1). Shading and marking still pick the face by the major axis, so a filter near a face edge reads real depths in the face's guard band instead of clamping to the edge. The band is 1/22 of a face: the full marking margin (11 texels) down to mip 4, about half of it in mip 5, the coarsest. Point light texels are 10% coarser for it.
- **Reading the neighbouring face instead** (taps that leave a face remapped through the ray's direction, with depths rescaled to the face's axis) was built first and removed. It was as exact, but made the whole material pass about 15% slower (`VGeoField` 0.87 to 0.99 ms at 1440p, without a local light; `LocalShadows` 0.24 to 0.28 ms). That is a static cost of the code in the shader, not of running it. The guard band leaves shading as it was.
- **Verified:**
  - **Unit tests** (`shadow_views.rs`):
    - The nearest lights get the views, and spot lights fill what point lights leave.
    - Lights out of view get none, and a brighter light ranks higher.
    - Held lights keep their indices while others come and go, and close priorities do not trade views as the camera steps.
    - A light leaving the view keeps its views for 30 frames, after which they go to lights that need them.
    - Scattered free indices are packed for a point light.
    - **A walk down a corridor:** rows of two wall lights and a dimmer middle one, for ten sets of views, with the camera swaying 0.3 m. Each light gains and loses its views at most once and the four highest always have views. Without the hysteresis, the wall lights trade views at every sway.
  - **GPU** (`shadows.rs`, `point_light_faces_meet_without_a_seam`):
    - A hard point light's shadow across a face edge matches the ray cast (0 of 500 edge pixels wrong).
    - A soft point light (0.4 m radius) whose penumbra crosses the edge matches a spot light at the same place: mean difference 0.06, 43 of 961 pixels apart by more than 0.2. With 90° faces the difference is 0.12, with 230 of 948 apart, because the penumbra is cut off at the edge.
  - Goldens are unchanged.

## Implemented (M6.10: soft shadows on TAA)
- **Temporal sampling** (`shadow_temporal`, `shadow_noise` in `SceneShading.hlsli`): with TAA on (a velocity texture this frame), the interleaved gradient noise that rotates the Poisson disc and offsets contact shadow steps moves every frame (Jimenez's offset of 5.588238 pixels per frame), and TAA averages it. The blocker search then takes five taps (the sample and every fourth disc point), the filter eight (every second point) and contact shadows four steps. Without TAA (the renderer's default, the forward path) the counts stay at nine, sixteen and eight.
- **Coarse levels by light size** (`vsm_soft_levels` in `Vsm.hlsli`): a light marks and filters only the coarser levels its widest penumbra needs: blockers up to 50 m before the receiver for the sun (`SOFT_MAX_DISTANCE`), a radius times 9 for local lights (blockers as near as a tenth of the distance). With no coarser level needed the blocker search runs in the pixel's own level. The real sun (0.53°) then marks no extra levels in most views; the 6° sun of the penumbra test still gets them. Penumbrae wider than that bound are clamped to it.
- **Measured** (RTX 5060 Ti, 2560 × 1440, TAA on, the game's default): the `VGeoField` material pass 0.85 ms with soft and contact shadows (1.26 ms in M6.6; 0.64 ms with hard shadows), its shadow passes 0.15 ms (0.18). `Instances1k` shadow passes 0.14 ms (0.27). On WARP the `instances1k` golden takes 34 s again (91 s since M6.6): its spinning cubes had invalidated large coarse pages every frame.
- **Verified** (`shadows.rs`): on TAA the penumbrae of plates 1.5 and 4.5 m up measure 0.158 and 0.450 m against 0.147 and 0.441 m for a disc light, the cube's shadow is exact (12 pixels differ, lit pixels away from edges undimmed), contact shadows find 98 of 105 near-contact pixels with no false positives; without TAA every result is unchanged. Page marking matches the CPU's rule for coarse levels.

## Implemented (M6.6: soft shadows)
- **Light sizes:** `Sun::angular_diameter` (the real sun's 0.53° by default; `sun_angle_degrees` in maps) and `LocalLight::radius` (metres, 0 by default; `radius` on map lights). A size of 0 keeps the hard 3 × 3 filter of M6.4–M6.5. `--soft-shadows off` forces hard shadows.
- **Contact-hardening filter** (D-028; `sun_soft_visibility` and `local_soft_visibility` in `SceneShading.hlsli`):
  - **Blocker search:** nine taps (the sample and eight points of a Poisson disc, rotated per pixel by interleaved gradient noise) one level or mip coarser, 8 texels around the sample, keep those nearer the light than the receiver.
  - **Penumbra:** from the blockers' mean distance. The sun: `Δz · tan(angular radius)` in light space. A local light: `radius · (d − d_blocker) / d_blocker` at the receiver.
  - **Filter:** 16 Poisson taps over the penumbra, in the level (mip) where it spans at most 8 texels, up to three levels coarser; at least a texel, so hard edges stay antialiased.
  - **Receiver plane depth bias:** each tap compares against the receiver's plane at that tap (the sun: the plane's depth gradient in light space; a local light: where the ray through the tap meets the plane), so wide kernels on slopes stay free of acne.
  - **Marking:** soft lights mark the pixel's level and the three coarser ones, with an 11-texel margin.
- **Contact shadows** (`contact_shadow`; `--contact-shadows on|off`, and off with `--shadows off`): eight steps towards the sun (0.3 m) or a shadowed local light (0.3 m or half its distance) through the visibility buffer's depth. A step that passes behind a surface by more than a bias and less than 0.2 m beyond it shadows the pixel. The bias grows with the pixel's footprint and with grazing view angles, so flat surfaces do not shadow themselves. Visibility path only.
- **Measured** (RTX 5060 Ti, 2560 × 1440, material pass `vis-shade`; hard shadows without contact shadows in brackets): `VGeoField` 1.26 ms (0.62), `Instances1k` about 0.5 ms (0.30), `LocalShadows` 0.27 ms (0.19). Marking doubles for soft lights (0.06 to 0.12 ms in `VGeoField`). On WARP the `instances1k` golden takes about 90 s instead of 20.
- **Verified** (`tools/gpu_tests/tests/shadows.rs`):
  - **Contact hardening:** under a 6° sun, plates 1.5 m and 4.5 m up cast penumbrae with 10–90% widths of 0.154 and 0.464 m, against 0.147 and 0.441 m for a disc light (`0.687 · 2h · tan α / cos²θ`).
  - **Soft local light:** a 0.5 m radius more than doubles a spot light's partial shadow (201 to 508 pixels) and shrinks the umbra (593 to 411), which remains.
  - **Contact shadows**, with shadow maps off: 97 of 105 plane pixels whose ray to the sun hits a cube within 0.2 m go dark, none of 71,765 unblocked ones.
  - The hard-shadow tests keep their results with the default sun (13–14 pixels of 62,451 differ); page marking matches a CPU computation for hard and soft lights; the normal map test is unchanged (contact shadows do not touch flat surfaces).
- **Page pool** (fixed after M6.6 shipped, when shadows broke at 4K): soft lights mark four levels, so a 4K frame needs about 1,400 pages and overflowed the 1,024-page pool, dropping pages in no particular order. The pool is now sized for the render size by default (`auto_shadow_pool`: 1,024 pages at 1080p, 1,280 at 1440p, 2,560 at 4K; `--shadow-pool <MiB>` sets it). A pool still too small drops the finest pages first (needed pages are allocated by level, coarsest first), and the soft filter's blocker search falls back to the first coarser level it has, so shadows blur rather than break. Verified: with a 16-page pool for a view needing 34, the four coarsest levels are held whole and the shadow keeps 616 of its 622 pixels.
- **Not yet:** shadow map ray tracing and temporal accumulation (with TAA, M6.8; D-028), penumbrae wider than three coarser levels allow, contact shadows in the forward path.

## Implemented (M6.5: local light shadows)
- **Views:** a local light with `shadows` (`LocalLight::shadows`, `"shadows": true` on a map light) gets perspective views (`GpuShadowView`, `LocalLight::shadow_views`): a spot light one, covering its cone up to a 75° half-angle; a point light six, its cube faces (+X, −X, +Y, −Y, +Z, −Z, picked by the major axis; 10% wider than 90° since M6.11). The frame holds up to 64 views (`MAX_SHADOW_VIEWS`); since M6.11 they go to the lights that matter most, and further shadowed lights stay unshadowed. Views are reversed and infinite: depth is `near / w`, `w` the distance along the view's axis, the near plane 1% of the range (5 to 50 cm).
- **Pages:** each view is a 4096² virtual map of 128² pages with six mips (32 × 32 pages down to one). Its page table entries follow the sun's, so local pages share the physical pool, the atlas, allocation, the render list and caching with the sun.
- **Marking:** each pixel walks its froxel's lights (the clustered lists of M6.3). For each shadowed light that reaches it, it marks the pages of that light's view at the mip whose texels match the pixel's footprint at that distance, with the sun's filter margin.
- **Rendering:** culling tests instances against each local page's frustum (four side planes from the view's clip rows, the near plane, the light's range). Expansion picks virtual geometry clusters with the error measured in that page's texels at the cluster's distance from the light. The mesh shader maps vertices into the atlas tile linearly in clip space, so perspective and depth carry over, and the hardware clips at the near plane.
- **Sampling:** in the light loop of shading, a shadowed light's falloff is multiplied by `local_visibility`: the same 3 × 3 filter, normal offset and depth bias as the sun, in the marked mip, with coarser mips as fallback. Taps stay on their face (since M6.11 a face reaches past its edge, so taps there read real depths).
- **Caching:** a view whose light moved, turned or changed shape (or that is new at its index) forgets its pages (`SHADOW_VIEW_RESET`), and views past the frame's count are dropped. Moved instances invalidate the local pages their bounds project onto, per view and mip.
- **Measured** (RTX 5060 Ti, 2560 × 1440): `Maps/LocalShadows`, two spot lights and a point light (eight views): 0.09 ms of shadow passes cached (marking 0.05 of it), 0.29 ms with `--shadow-cache off`; all shading 0.16 ms.
- **`Maps/LocalShadows`:** the glTF stage at night, a shadowed spot light on each pedestal and a low shadowed point light between them, with a golden image.
- **Not yet:** soft shadows (M6.6); a priority for the 64 views and seamless cube face edges (both M6.11).

## Implemented (M6.5: shadow page caching)
- **Pages persist:** the page table, a record per physical page and the depth atlas live across frames (`ShadowCache` in `scene_gpu.rs`). A page's contents depend only on its absolute position: page coordinates in light space, and depth measured from an origin that follows the camera in 250 m steps along the light. The page table is therefore indexed by absolute page coordinates wrapped into each level's 128 × 128 (`vsm_table_index`). As the camera moves, pages that stay in the clipmap keep their entries; a wrapped entry that now stands for a different absolute page is freed (`vsm_update`).
- **Allocation keeps what it can:** a needed page that is cached is used as it is, and rendered again only if dirty. Pages not yet cached take physical pages in this order: free ones, ones unused for 8 frames, then recently used ones (what they held is evicted). Only the pages on this frame's render list are cleared (a quad each, depth test off) and rasterized; culling and expansion see only those pages.
- **Invalidation:**
  - **Moved instances:** the scatter upload writes every changed instance's old and new bounding spheres (unchanged transforms are skipped, so colour changes cost nothing). `vsm_invalidate` marks dirty the cached pages each sphere covers in every level.
  - **Everything resets** when the light direction or the depth origin changes, when the instance buffer is recreated, after a frame without shadows (changes may have gone unseen), or with caching off (`--shadow-cache off`, which renders every needed page every frame).
  - **Virtual geometry streaming:** pages rendered while streaming has not settled may hold coarser stand-in clusters. They are marked provisional and rendered again once streaming settles, or every 8 frames while pages keep arriving.
- **Measured** (RTX 5060 Ti, 2560 × 1440, medians, p95 in brackets):
  - `VGeoField` (a camera flying over 4,096 virtual geometry instances): 0.12 ms (0.20) cached, against 0.69 ms (1.33) with `--shadow-cache off`. Marking is 0.06 ms of that; the raster drops from 0.36 to 0.01 ms.
  - `Instances1k` (some instances move every frame): 0.12 ms against 0.33 ms.
  - Both meet the 0.5 ms target for a static scene, with the camera moving. On WARP the `VGeoField` golden went from 87 to 25 s.
- **Verified** (`tools/gpu_tests/tests/shadows.rs`): a static view renders no pages; moving a cube renders only pages its old or new bounds cover (10 of 16 here), and the shadow follows exactly; moving the camera 5 m renders only pages new to the clipmap (2 of 16); turning the sun renders every page (20 of 20). Every step's image passes the ray-cast shadow check. Goldens are unchanged.
- **Not yet:** a caster whose mesh data changes in place (a hot-reloaded mesh, with the same instance transform and mesh slot) keeps its old shadow until something else invalidates those pages. Animated (skinned) casters arrive with the animation milestone and will invalidate their bounds every frame.

## Implemented (M6.4: virtual shadow maps for the sun)
- **Clipmap** (`Vsm.hlsli`): 16 levels, each a 16K × 16K virtual map in 128 × 128 pages of 128 × 128 texels, in the sun's light space. Level 0 is 16 m across (1 mm texels); each level doubles, so level 15 covers 524 km. Every level is centred on the camera, snapped to its own page grid in absolute light space, so a surface keeps its page as the camera moves. Depth covers ±1,000 m along the light around the camera, reversed like the scene's depth (nearer the sun larger, cleared to 0).
- **Passes** (`Shadows.hlsl`, in the visibility path after the raster passes, before shading):
  - **Marking** (`vsm-mark`): each pixel with geometry rebuilds its world position from the visibility buffer's depth, picks the level whose texels match its screen footprint and marks the pages under its sample plus a 3-texel margin (the filter's reach).
  - **Allocation** (`vsm-allocate`): every marked page gets a physical page in the depth atlas (1,024 pages of 128², 64 MiB, `set_shadow_pool`) through a page table (`valid | slot`) and a slot list of each slot's virtual page. Pages past the pool are left out, and shading falls back to a coarser level.
  - **Culling** (`vsm-cull`): every live instance lists the allocated pages its bounding sphere meets as (instance, page) pairs. It walks its page rectangle in every level, or the slot list when that is shorter, so a large caster near the camera does not visit thousands of fine pages.
  - **Expansion** (`vsm-expand`): one group per pair. A regular mesh gives all its 64-triangle chunks. A virtual geometry mesh walks its BVH and picks clusters with the visibility path's LOD rule, with the error measured in the page's texels (a cluster is fine enough within 1 texel). The projection is orthographic, so the cut depends only on the level and the instance's scale. Selection refines only resident groups, as the camera's does, and culls nodes and clusters to the page.
  - **Raster** (`vsm-render`): a depth-only mesh shader, one group per (chunk or cluster, page) item, writes into the page's atlas tile. Clip distances keep triangles inside the page, and there is no face culling, so open meshes cast too.
- **Sampling** (`sun_visibility` in `SceneShading.hlsli`): the pixel's level (the same choice as marking), a normal offset of 1.5 texels and a depth bias of 1 texel, then 3 × 3 percentage-closer filtering. If a tap's page is missing, sampling moves to the next coarser level. The sun term is multiplied by the result (the visibility path; forward shading stays unshadowed).
- **Measured** (RTX 5060 Ti, 2560 × 1440, every page rendered every frame): `VGeoField` 0.65 ms (marking with the page clear 0.06, culling 0.16, expansion 0.07, raster 0.36 with a p95 of 0.83), `Instances1k` 0.29 ms. That meets the 2.5 ms uncached target; the 0.5 ms static target needs M6.5's caching. On WARP the 4,096-instance `VGeoField` golden takes 87 s for 60 frames.
- **Verified** (`tools/gpu_tests/tests/shadows.rs`): page marking matches a CPU computation of each pixel's level and pages exactly. A cube and a virtual geometry sphere over a plane shadow exactly the pixels whose ray to the sun they block (CPU ray casts; 13 and 2 differing pixels away from the shadow's edge), with no acne. The sphere casts through its clusters. Goldens: `instances1k`, `meshes`, `vgeofield`, `vtgallery` re-recorded with shadows.
- **Options:** `--shadows on|off` (default on), `--shadow-debug levels` (the clipmap level each pixel samples, darkened where shadowed). The library hot reloads.
- **Not yet:**
  - Local lights' shadow maps (M6.5).
  - Soft shadows (M6.6).
  - Shadow casting from the forward path.
  - Shadow page requests for virtual geometry streaming: casters use what the camera made resident.
  - Alpha-tested casters (masked materials cast as opaque).

## Implemented (M6.3: many lights)
- **Clustered light culling** (`light_cull` in `Scene.hlsl`, the `light-cull` pass before shading in both scene paths): the screen is cut into froxels of 32 × 32 pixels × 32 depth slices, logarithmic in view depth from the near plane to the far plane.
  - One compute group per screen tile: its threads first test every light against the tile's four side planes and the depth range (the survivors go to group memory, up to 1,024 per tile), then each thread takes one depth slice and keeps the lights whose sphere (centre and range) meets the slice's view-space box.
  - Each froxel gets an `(offset, count)` record into one light index list (a count pass, one atomic allocation, a write pass), sized for 16 lights per froxel on average; anything beyond the tile limit or the list's room is dropped and counted.
  - Lights without a range meet every froxel (give local lights a range to cull them).
  - The records and the list are persistent buffers per render size, read through bindless views in the frame constants (`SceneFrame::clusters`, with the camera basis in `view_right/up/forward` and the slice parameters in `cluster_depth`).
- **Shading** finds its froxel from the pixel position and the view depth and loops over that froxel's lights only (the M6.1 loop over every light is gone).
- **Lights in maps** (`settings.lighting` in `*.fmap`, cooked into `MapSettings::lighting`): the sun's direction, illuminance and tint, the sky's luminance and the exposure (EV100), each optional; explicit point and spot lights (`lights`: position, lumens, tint, range, an optional cone); and a seeded `light_field` (`fe_render::lighting::LightField`: count, extent, height, lumens, range) for many-light scenes. The cooker validates every value and names the field it refuses.
- **Debug view:** `--light-debug count` colours each pixel by its froxel's light count (blue few, green, yellow, red at 512, white beyond).
- **`Maps/Lights1k`:** the `Instances1k` field at night lit by 1,000 coloured point lights with 8 m ranges (EV100 4), with a WARP golden image.
- **Measured** (RTX 5060 Ti, 2560 × 1440, `Maps/Lights1k`, 1,000 lights, mostly 32–128 per froxel): `light-cull` 0.60 ms, `vis-shade` (all material shading) 0.49 ms: 1.09 ms against the 1.5 ms target. The tile pass loops over every light per tile: a coarser first level (or depth-bounded tiles from the visibility buffer) would cut it for scenes with many more lights.
- **Verified** (`tools/gpu_tests/tests/lighting.rs`): every froxel's list, read back from a capture, holds exactly the lights a brute-force CPU assignment finds (in f64 with a 0.1% radius margin either way), for 400 random lights with ranges and 2 unlimited ones; nothing is dropped and the allocation counts every entry. The local-light falloff and cone tests and the reference comparison run through the clustered path. Unit tests cover the light field's determinism and bounds and the map lighting's parsing, defaults, validation and canonical form.

## Implemented (M6.2: specular antialiasing from normal maps)
- **A roughness companion per normal map** (D-027; `fe_asset::texture::RoughnessCompanion`): the texture processor keeps the mean of level 0's unit normals under each mip texel (not renormalized). Its length `r` gives the von Mises–Fisher concentration `κ = (3r − r³) / (1 − r²)` and the roughness that spread is worth, `Δα² = 0.5 / κ`. Each companion texel stores `(Δα²)^¼` in BC4 (8 bits keep small values), starting at the normal map's level 1, so it is half the normal map's size.
- **Shading** samples the companion with the normal map's coordinates and gradients (its size makes the hardware pick the matching level), fades it in across levels 0 to 1 (level 0 has no spread; the level comes from the UV derivatives and the normal map's size, which the material record carries), and adds `Δα²` to `α²` before the lighting. It composes with the geometric specular antialiasing of M6.1 and with any roughness source (constant, roughness map, metallic-roughness map).
- **Not yet:** virtual normal maps (no companion), anisotropic lobes (MIPNet, M11).
- **Verified:**
  - **Cook:** a flat normal map's companion is 0; columns tilted ±45° give exactly the companion of `r = cos 45°` (within 8-bit quantization); color, linear and mip-less textures get none.
  - **GPU** (`tools/gpu_tests/tests/lighting.rs`): a glossy plane with a fine random-bump normal map, minified about 6× at a grazing view, against a 12 × 12 supersampled render without the companion (the bumps resolved). Without the companion the bumps average to a flat mirror and the sun's highlight comes out 2.3 times too bright (mean error 2.34 of the reference); with it the error is 0.52.
- **WARP:** calling `GetDimensions` on the normal texture in the material pass broke WARP (black frames, no error) in one map; the material record carries the normal map's size instead.

## Design

### Light culling
- Clustered (froxel) light lists built on the GPU each frame. They are shared by deferred shading, forward translucency and volumetric fog.
- Optional later: ReSTIR DI for extreme many-light scenes using RT shadow rays.

### Virtual Shadow Maps
_The directional light's clipmap, marking, allocation, rendering and filtering (M6.4), page caching and local light shadows (M6.5), soft and contact shadows (M6.6) are implemented (above). Shadow map ray tracing waits for TAA (D-028)._
- **Directional lights:** a clipmap of 16K × 16K virtual shadow maps (one per clipmap level), split into 128 × 128 pages.
- **Local lights:** a virtual cube map (6 × 16K virtual faces) or a single page-table view for spot lights.
- **Page marking:** a pass over the visibility buffer/depth marks the shadow pages each screen pixel needs, at the right resolution.
- **Page cache:** pages stay valid across frames for static geometry and static lights. They are invalidated when instances move, so the cost is proportional to what changed.
- **Rendering:** the virtual geometry culling and raster run per shadow view, targeting only the marked, uncached pages (depth-only, SW + HW raster).
- **Filtering:** contact-hardening soft shadows (a PCSS-style filter in v1, shadow map ray marching after TAA: D-028), plus screen-space contact shadows.
- **Non-virtual geometry** (skinned, deforming) renders into the same VSM pages through the traditional raster path.
- **RT shadows:** an optional higher-quality path for area lights, using inline ray queries.

### Atmosphere and environment
_The sky atmosphere, sky lighting, aerial perspective and height fog are implemented (M6.7, above), volumetric fog too (M7.8, above); clouds are later._
- Precomputed-LUT sky atmosphere (transmittance, multi-scattering, sky-view LUTs) that updates dynamically with time of day.
- Volumetric fog through froxel integration, with temporal reprojection. Lights and shadows (VSM) are sampled into the froxels.
- Clouds: later (volumetric raymarching).
- Reflection captures / sky lighting are fed by the GI system (see [global-illumination.md](global-illumination.md)).

### Specular antialiasing (normal and roughness mips)
_Implemented in M6.1 (geometric) and M6.2 (from normal maps, as a roughness companion per normal map rather than a bake into roughness maps: D-027)._ The original analysis follows.
Averaging normals into a mip loses how spread out they were, so detailed normal maps turn into mirror-like surfaces at a distance and sparkle (Toksvig 2004). The M3.3 texture processor renormalizes normal mips (required by BC5, which stores only X and Y) and box-filters roughness, so the variance is not kept anywhere yet. Deferred to M6, where the BRDF is defined, as two complementary parts:
- **Cook time: normal variance baked into roughness.** For each mip, fit a von Mises–Fisher lobe to the normals under the texel's footprint and add the equivalent GGX roughness to the paired roughness map, which is filtered as α² (variance), not as perceptual roughness. Reference: Neubelt & Pettineo, *Crafting a Next-Gen Material Pipeline for The Order: 1886* (SIGGRAPH 2013); background in Han et al., *Frequency Domain Normal Map Filtering* (SIGGRAPH 2007) and LEAN/CLEAN mapping (Olano & Baker 2010/2011). Open design point: the roughness map's mips depend on the normal map the material pairs it with, while a processor has one output per asset; either a roughness texture names its normal map in its settings, or materials get derived textures (multi-output processors). Materials with constant roughness and a normal map need a generated roughness texture.
- **Shading time: geometric specular antialiasing** from screen-space normal derivatives (Kaplanyan et al., *Filtering Distributions of Normals for Shading Antialiasing*, HPG 2016; Tokuyoshi & Kaplanyan, I3D 2019), which covers curvature, silhouettes and magnification that texture mips cannot.
- **Later (M11): evaluate MIPNet** (Gauthier et al., *MIPNet: Neural Normal-to-Anisotropic-Roughness MIP Mapping*, SIGGRAPH Asia 2022; code: github.com/AlbanGauthier/mipnet_neural_mipmap). It learns normal + anisotropic roughness mips that preserve appearance better than the analytic methods, but needs anisotropic GGX, extra roughness channels and neural inference in the cooker that stays byte-deterministic for the shared DDC (D-026).

### Exposure and tonemapping
_Auto exposure, AgX/ACES tonemapping and HDR10/scRGB output are implemented (M6.8, above); the HDR tone curve followed in M6.12; physical camera settings beyond EV100 follow._
- Histogram-based auto exposure with physical camera settings (EV100, aperture, shutter, ISO).
- AgX or ACES tonemapping (selectable), HDR10/scRGB output with display-mapping (paper white, peak nits).

## Performance targets (v1, RTX 3070-class at 1440p)
- VSM for 1 directional light in a static scene, fully cached: ≤ 0.5 ms. With a fast camera rotation: ≤ 2.5 ms.
- Clustered lighting with 1,000 visible local lights (unshadowed): ≤ 1.5 ms.

## Work breakdown
1. Physical light units + BRDF (GGX + multi-scatter energy compensation), with specular antialiasing (cook-time normal-variance → roughness bake, geometric specular AA)
2. Clustered light culling + deferred shading
3. VSM: page table, marking, allocation, rendering, sampling (directional first)
4. VSM caching + invalidation
5. Local light VSM
6. SMRT soft shadows + contact shadows
7. Sky atmosphere + volumetric fog
8. Exposure + tonemapping + HDR output

## Open questions
- Should rect lights get LTC shadows (VSM sampling with penumbra) or only RT shadows?
