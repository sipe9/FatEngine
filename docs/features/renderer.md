# Renderer (Render Graph, GPU-driven Pipeline, Materials, Post)

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M2 (graph, GPU scene) · M6 (materials, post, upscaling) |
| **Crates** | `fe_render` |
| **Depends on** | [RHI](rhi.md), [Shader pipeline](shader-pipeline.md) |
| **Used by** | [Virtual geometry](virtual-geometry.md), [Virtual texturing](virtual-texturing.md), [Lighting & shadows](lighting-and-shadows.md), [GI](global-illumination.md) |
| **Tests** | [TESTING.md → Renderer](../TESTING.md#renderer) |

## Goals
- Build a **render graph** that handles automatic barriers, transient resource aliasing, async compute scheduling and pass culling.
- Run a **GPU-driven** pipeline: a persistent GPU scene, GPU culling, and indirect / mesh shader dispatch. The CPU cost should not depend on how many instances the scene contains.
- Use a **visibility buffer** architecture: geometry is rasterized once and materials are shaded afterwards. This suits virtual geometry, where triangles are tiny.
- Provide the frame features a modern renderer needs: HDR, physically based materials, temporal upscaling, post-processing and debug views.

## Design

### Render graph
- Each frame, passes declare which resources they read and write (with usage). The graph compiles that into an execution order, barriers (enhanced barriers), aliased transient memory and queue assignment.
- Passes record command lists in parallel jobs.
- Resources can be **imported** (persistent: GPU scene, VT caches, VSM pages, GI probes) or **transient** (lifetime is one frame).
- Built-in GPU timestamps for each pass go to Tracy and to the perf test JSON.
- A debug UI shows the graph, resource lifetimes and timing.

### GPU scene
- Persistent GPU buffers for instances (transform as camera-relative `f32` 3×4 + previous frame transform, bounds, mesh/material references, flags), meshes and materials.
- Only changes are uploaded each frame (scatter-upload compute pass). Freed slots go on free lists.
- Instance culling runs on the GPU: frustum, then **two-pass HZB occlusion**. Pass 1 tests against the previous frame's HZB; pass 2 re-tests objects that failed against the HZB rebuilt from pass 1.

### Frame pipeline (target, M6)
```
GPU scene update
→ instance culling (two-pass HZB) → virtual geometry cluster culling
→ raster to visibility buffer (HW mesh shader + SW compute raster), depth
→ VT feedback / VSM page marking (from visibility buffer)
→ material classification (tile binning by material)
→ material shading (compute, per material tile) → G-buffer (thin) or direct shade
→ VSM render → lighting (clustered, deferred)
→ GI + reflections → composite
→ translucency (forward, clustered lights, GI probe lookup)
→ volumetric fog, sky/atmosphere
→ TAA / upscaler (DLSS / FSR / XeSS) → post (bloom, exposure, tonemap AgX/ACES, color grading LUT)
→ UI → present
```

### Materials
- Node-based material graphs in the editor that compile to shader functions (`evaluate_material(surface_inputs) -> MaterialOutputs`).
- Shading models: default lit (GGX + multi-scatter), subsurface (later), clear coat, two-sided foliage, unlit.
- Material domains: opaque, masked (alpha test, supported in the virtual geometry SW raster), translucent and decal.
- Material instances (parameter overrides) need no shader recompiles.
- All material textures are sampled through [virtual texturing](virtual-texturing.md) or as regular bindless textures (UI, small textures).

### Upscaling and anti-aliasing
- Our own TAA/TAAU as the baseline, always available.
- An upscaler plug-in interface for DLSS (Streamline), FSR and XeSS.
- Motion vectors for everything (including virtual geometry and animated vertices), plus reactive and transparency masks.

### Debug views
- Wireframe, cluster/triangle IDs, LOD level, overdraw, VT page residency, VSM pages, GI probes, light complexity, material IDs, mip level and NaN detection.

## Work breakdown
1. Render graph core (+ tests on a mock backend)
2. Swapchain, frame pacing, frames-in-flight management
3. GPU scene + instance culling + indirect draws (pre-virtual-geometry path)
4. Two-pass HZB occlusion
5. Visibility buffer + material classification + compute material shading
6. Material graph → shader codegen
7. Post stack + TAA + upscaler interface
8. Debug views and render graph visualizer

## Open questions
- Thin G-buffer vs fully deferred material evaluation in lighting: decide from measurements in M6.
- Should we use work graphs (D3D12) for culling and material dispatch? They are not portable yet, so keep them as an optional optimization.
