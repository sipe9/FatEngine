# Lighting & Shadows

| | |
|---|---|
| **Status** | In progress (M6): planned in [STATUS.md](../STATUS.md#m6-plan-lighting), M6.1 (physical lights and the BRDF) next |
| **Milestone** | M6 |
| **Crates** | `fe_render` (lighting module) |
| **Depends on** | [Renderer](renderer.md), [Virtual geometry](virtual-geometry.md) |
| **Tests** | [TESTING.md → Lighting & shadows](../TESTING.md#lighting--shadows) |

## Goals
- **Physically based direct lighting:** directional, point, spot and rect area lights (LTC), with physical units (lux, lumen, candela, nits) and photometric profiles (IES).
- **Virtual Shadow Maps (VSM):** very high resolution shadows with consistent texel density, cached between frames and rendered with virtual geometry.
- **Many lights:** clustered light culling, so thousands of lights cost only what each pixel's local lights cost.
- A physically based **sky and atmosphere**, **volumetric fog** and **auto exposure**.

## Design

### Light culling
- Clustered (froxel) light lists built on the GPU each frame. They are shared by deferred shading, forward translucency and volumetric fog.
- Optional later: ReSTIR DI for extreme many-light scenes using RT shadow rays.

### Virtual Shadow Maps
- **Directional lights:** a clipmap of 16K × 16K virtual shadow maps (one per clipmap level), split into 128 × 128 pages.
- **Local lights:** a virtual cube map (6 × 16K virtual faces) or a single page-table view for spot lights.
- **Page marking:** a pass over the visibility buffer/depth marks the shadow pages each screen pixel needs, at the right resolution.
- **Page cache:** pages stay valid across frames for static geometry and static lights. They are invalidated when instances move, so the cost is proportional to what changed.
- **Rendering:** the virtual geometry culling and raster run per shadow view, targeting only the marked, uncached pages (depth-only, SW + HW raster).
- **Filtering:** contact-hardening soft shadows via shadow map ray marching (SMRT-style) for penumbra, plus a screen-space contact shadow pass.
- **Non-virtual geometry** (skinned, deforming) renders into the same VSM pages through the traditional raster path.
- **RT shadows:** an optional higher-quality path for area lights, using inline ray queries.

### Atmosphere and environment
- Precomputed-LUT sky atmosphere (transmittance, multi-scattering, sky-view LUTs) that updates dynamically with time of day.
- Volumetric fog through froxel integration, with temporal reprojection. Lights and shadows (VSM) are sampled into the froxels.
- Clouds: later (volumetric raymarching).
- Reflection captures / sky lighting are fed by the GI system (see [global-illumination.md](global-illumination.md)).

### Specular antialiasing (normal and roughness mips)
Averaging normals into a mip loses how spread out they were, so detailed normal maps turn into mirror-like surfaces at a distance and sparkle (Toksvig 2004). The M3.3 texture processor renormalizes normal mips (required by BC5, which stores only X and Y) and box-filters roughness, so the variance is not kept anywhere yet. Deferred to M6, where the BRDF is defined, as two complementary parts:
- **Cook time: normal variance baked into roughness.** For each mip, fit a von Mises–Fisher lobe to the normals under the texel's footprint and add the equivalent GGX roughness to the paired roughness map, which is filtered as α² (variance), not as perceptual roughness. Reference: Neubelt & Pettineo, *Crafting a Next-Gen Material Pipeline for The Order: 1886* (SIGGRAPH 2013); background in Han et al., *Frequency Domain Normal Map Filtering* (SIGGRAPH 2007) and LEAN/CLEAN mapping (Olano & Baker 2010/2011). Open design point: the roughness map's mips depend on the normal map the material pairs it with, while a processor has one output per asset; either a roughness texture names its normal map in its settings, or materials get derived textures (multi-output processors). Materials with constant roughness and a normal map need a generated roughness texture.
- **Shading time: geometric specular antialiasing** from screen-space normal derivatives (Kaplanyan et al., *Filtering Distributions of Normals for Shading Antialiasing*, HPG 2016; Tokuyoshi & Kaplanyan, I3D 2019), which covers curvature, silhouettes and magnification that texture mips cannot.
- **Later (M11): evaluate MIPNet** (Gauthier et al., *MIPNet: Neural Normal-to-Anisotropic-Roughness MIP Mapping*, SIGGRAPH Asia 2022; code: github.com/AlbanGauthier/mipnet_neural_mipmap). It learns normal + anisotropic roughness mips that preserve appearance better than the analytic methods, but needs anisotropic GGX, extra roughness channels and neural inference in the cooker that stays byte-deterministic for the shared DDC (D-026).

### Exposure and tonemapping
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
