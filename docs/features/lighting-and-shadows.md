# Lighting & Shadows

| | |
|---|---|
| **Status** | Not started |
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

### Exposure and tonemapping
- Histogram-based auto exposure with physical camera settings (EV100, aperture, shutter, ISO).
- AgX or ACES tonemapping (selectable), HDR10/scRGB output with display-mapping (paper white, peak nits).

## Performance targets (v1, RTX 3070-class at 1440p)
- VSM for 1 directional light in a static scene, fully cached: ≤ 0.5 ms. With a fast camera rotation: ≤ 2.5 ms.
- Clustered lighting with 1,000 visible local lights (unshadowed): ≤ 1.5 ms.

## Work breakdown
1. Physical light units + BRDF (GGX + multi-scatter energy compensation)
2. Clustered light culling + deferred shading
3. VSM: page table, marking, allocation, rendering, sampling (directional first)
4. VSM caching + invalidation
5. Local light VSM
6. SMRT soft shadows + contact shadows
7. Sky atmosphere + volumetric fog
8. Exposure + tonemapping + HDR output

## Open questions
- Should rect lights get LTC shadows (VSM sampling with penumbra) or only RT shadows?
