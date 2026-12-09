# Renderer (Render Graph, GPU-driven Pipeline, Materials, Post)

| | |
|---|---|
| **Status** | In progress: presentation (M2.2), pipeline cache, GPU profiler and self-test (M2.4), GPU 2D overlay + text (M2.5), render graph + native GPU capture (M2.6), GPU scene with GPU culling and indirect draws (M2.7), linear HDR scene color (M2.8), meshes from assets with bindless material textures and simple shading (M3.4), the visibility buffer with mesh-shader raster and compute material shading (M4.2), virtual geometry clusters in it (M4.3), two-pass HZB occlusion (M4.4), software raster for small clusters (M4.5); physical lights, exposure and the reference BRDF in shading (M6.1, [lighting-and-shadows.md](lighting-and-shadows.md)), clustered light culling (M6.3), virtual shadow maps (M6.4–M6.6), sky and atmosphere (M6.7), auto exposure, AgX/ACES tonemapping, TAA with temporal upscaling and HDR10/scRGB output (M6.8) |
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

## Implemented (3D debug lines, 2026-12-08)
- **`fe_render::debug::DebugDraw`** (`Scene::debug`): a list of world-space segments for one frame, with helpers for boxes, circles, spheres, capsules, arrows, crosses and axes. The game loop empties it before each `present`, so whatever is added there is drawn that frame: no handles, nothing to remove.
- **The `debug-lines` pass** (library `Engine/Shaders/Debug`) runs after the scene resolve and before the selection outline, as one instanced draw with six vertices per line. Each segment is cut at the near plane, then widened in screen space into a quad of constant pixel width (1.5 px by default) with an anti-aliased edge, and alpha blended over the resolved frame at output size. It projects with the frame's view-projection minus TAA's jitter, so lines stand still.
- **X-ray:** in the visibility path each pixel of a line compares its depth with the visibility buffer's. Behind a surface it is drawn at a quarter of its alpha (`DebugDraw::HIDDEN_ALPHA`); a small relative bias keeps lines lying on a surface solid. The forward path has no depth to compare and draws every line in full.
- **Colour** is linear RGB, encoded to sRGB for SDR output and scaled to paper white for HDR output.
- **Editor:** the viewport's Show menu (grid, selection bounds, lights) draws with them ([editor.md](editor.md#implemented-twenty-first-slice-3d-lines-in-the-viewport)).
- **Physics:** `fe_game::physics_debug::draw_world` outlines a `PhysicsWorld`'s bodies coloured by how they move (static grey, kinematic orange, awake green, asleep blue), with optional velocity arrows ([physics.md](physics.md#implemented-debug-draw-of-bodies-2026-12-08)).
- **Not yet:** the lines are always compiled in, not behind `dev_tools` ([build-targets.md](build-targets.md)); there are no depth-tested-only or screen-space (2D) variants, and no text labels in 3D.

## Implemented (M2.2: presentation)
- **`fe_render::GpuPresenter`:** each frame, it waits for its frame-in-flight slot (2 slots) and rasterizes the `DrawList` on the CPU canvas (temporary, until GPU 2D in M2.5). It writes the pixels into the slot's upload buffer, copies them into a persistent **frame texture**, and for windows copies the frame texture into the current swapchain back buffer and presents it.
- **Screenshots** read the frame texture back from the GPU (with `FLIP_DISCARD`, a presented back buffer may not be read). So agents' and tests' screenshots are what the GPU produced.
- **Headless runs with a GPU** (`--gpu warp|auto`) use the same path without a swapchain (`d3d12-offscreen`). Runs without a GPU keep the CPU/GDI presenter (`software`).
- **Resize** follows the surface's client size: the presenter waits for the GPU, resizes the swapchain, and retires the old frame texture and upload buffers through deferred destruction. Minimized windows (size 0) skip frames.
- **Vsync:** `--vsync on|off`. The default is on for visible windows and off for hidden windows and headless runs. Without vsync, frames tear where the display allows it.
- `engine_info.presenter` reports `d3d12-swapchain`, `d3d12-offscreen` or `software`. Stats: `render.frames`, `render.occluded`, `render.upload_bytes`, `rhi.retired_pending`.

## Implemented (M4.2: visibility buffer)
- **The default scene path** (`ScenePath::Visibility`; `--scene-path forward` keeps the M2.7/M3.4 path, which stays for A/B comparisons). Library `Engine/Shaders/Visibility`, with its own 16-dword root constants (`VisParams`); the material shading moved into `SceneShading.hlsli`, shared by both paths.
- **Clusters everywhere:** every submesh is split into **chunks** of at most 64 contiguous triangles (`GpuChunk`). That is how regular meshes enter the cluster pipeline that virtual geometry clusters join in M4.3.
- **Passes:**
  - `vis-clear` zeroes the visibility buffer and the cluster count.
  - `cull-clusters`: one thread per instance, frustum test, then every chunk of its mesh goes into the **visible cluster list** (`VisCluster`: instance and chunk), with one atomic per instance. Visible instances are still counted per draw, so the statistics match the forward path.
  - `cluster-args` writes the mesh dispatch's group counts: 2D past 65,535 groups.
  - `vis-raster`: one mesh-shader group per visible cluster, one thread per triangle. The pixel shader does a **64-bit atomic max** of `depth << 32 | cluster << 7 | triangle` into an `R32G32_UINT` texture viewed as `RWTexture2D<uint64_t>`. Under reversed depth, nearer is larger, so the max keeps the nearest surface with no depth buffer and no render target. Alpha-tested pixels simply do not write.
  - `vis-raster-sw` (since M4.5): clusters small on screen (at most 32 pixels by default) are rasterized in compute into the same visibility buffer with the same rules and atomics. They sit in a second region of the visible cluster list, so shading reads both alike ([virtual-geometry.md](virtual-geometry.md#implemented-m45-software-raster)).
  - `vis-shade` (compute, 8×8): reads each pixel's cluster and triangle, transforms its three vertices, and intersects the pixel's camera ray with the triangle's plane for exact perspective barycentrics. It repeats that one pixel right and one down for screen-space UV derivatives (`SampleGrad`), then shades with the material code the forward path uses. Empty pixels get the background. When materials use more than one program (D-031), `vis-classify` sorts 8×8 tiles into shading bins first and `vis-shade` is one indirect dispatch per bin ([materials.md](materials.md#implemented-slice-2a-classification-and-shading-bins-2026-12-09)).
- **Limits:** 2²⁵ visible clusters (the visibility buffer's cluster bits); the list is sized from the live instances' chunk counts every frame.
- **RHI additions:** `Format::Rg32Uint`, dispatch-mesh command signatures, target-less graphics pipelines (UAV-only pixel shaders) and `begin_render_size`.
- **Parity:** the golden references recorded with the forward path pass on the visibility path (FLIP 0.00013–0.00038, relMSE ≤ 1.9e-6). A WARP GPU test compares both paths pixel by pixel on a depth scene, a 3,000-instance field and an 80,000-instance field (more than 65,535 visible clusters, a 2D dispatch).

## Implemented (M3.4: meshes from assets, materials, simple shading)
- **The scene owns meshes, materials and textures** (`fe_render::scene::Scene`):
  - `add_mesh`, `add_material` and `add_texture` return ids and queue the data for the GPU, the same delta model as instances. The built-in meshes are added the same way (ids 0–2), and `MaterialId::DEFAULT` is their material.
  - `fe_render::mesh::{MeshData, MaterialData}` convert cooked assets (`from_asset`); textures go in as cooked `TextureAsset`s.
  - The scene counts live instances per mesh.
- **Geometry:** every mesh is indexed; built-ins are drawn through the same path.
  - One vertex buffer (`SceneVertex`: position, normal, tangent with sign, uv; 48 bytes) is pulled in the vertex shader, and one `u32` index buffer is bound for **indexed `ExecuteIndirect`** (`D3D12_DRAW_INDEXED_ARGUMENTS` plus the draw-index root constant).
  - New meshes are appended and the buffers rebuilt before the next frame (synchronous; streaming comes with M3.5).
  - The base vertex is added in the vertex shader, because `SV_VertexID` does not include it.
- **Draws:** every submesh is a draw (`GpuDraw`: index range, base vertex, material, mesh).
  - Culling appends each visible instance to every draw of its mesh. Each draw's visible list is sized by the live instances of its mesh, so the transient visible buffer follows the instance count, not draws × capacity.
  - The draw and material tables live in GPU buffers, re-uploaded through a `scene-tables` copy pass **only when their bytes change** (new meshes or materials, or instance counts that move a list). A steady frame uploads neither. Shaders read them per instance, vertex and pixel, so they must not sit in upload memory.
- **Textures:** uploaded with every cooked mip (BC4/BC5/BC7, sRGB variants, RGBA8) from one buffer at aligned offsets, then read bindless through a 16× anisotropic wrap sampler.
- **Materials** (`GpuMaterial`): metallic-roughness factors, bindless indices of the base color, normal, metallic-roughness, roughness, metallic, occlusion and emissive textures (or none), an alpha cutoff (masked materials) and a specular scale.
- **Simple shading** until M6: one directional light and a constant ambient, Lambert diffuse plus GGX specular (Smith-Schlick visibility, Schlick Fresnel), occlusion on the ambient term, emissive.
  - **Normal maps:** BC5 X and Y, Z reconstructed. Maps are green-up and texture coordinates start at the top left (D-016), so MikkTSpace's bitangent `w · (N × T)` points down the image and the map's +Y is its negation. A GPU test locks this in.
  - With no textures, no metal and specular 0 (the default material) the formula is exactly the M2.7 one, so instance fields look as before.
- **Maps place scene assets:** `settings.scenes` lists scenes with a transform (uniform scale) and optional material overrides ([materials.md](materials.md#implemented-slice-1c-per-placement-material-overrides-2026-12-08)).
  - The map processor checks that each one resolves to a scene.
  - At map load the engine (`fe_game::placement`) loads every scene with its meshes, materials and textures, once each by GUID: packaged builds through the manifest (`ContentManifest::find_guid`), editor-standalone through `fe_cook::cook_asset_on_the_fly`.
  - Nodes become instances (keys from `PLACED_KEY_BASE`), and games get the placed bounds in `InitContext::placed_bounds`.
  - Logged as `scenes placed` with the counts.
- **SampleGame `Meshes` map:** the helmet and suit side by side, orbited by the camera. Editor-standalone and packaged captures are pixel-identical; the WARP golden `meshes` covers it.
- **Not yet:**
  - double-sided materials (drawn single-sided) and alpha blending (drawn opaque), which come with the M6 material domains;
  - a second UV set in materials (the shader samples `uv0`);
  - non-uniform scale (normals use the instance's linear part);
  - specular antialiasing (M6, [lighting-and-shadows.md](lighting-and-shadows.md#specular-antialiasing-normal-and-roughness-mips));
  - texture streaming (VT, M5) and async loading (M3.5).

## Implemented (M2.8: linear scene color)
- The scene draws into a transient linear **`Rgba16Float` scene color**. The pass `scene-resolve` converts it into the sRGB frame texture, and the overlay draws on top.
- The resolve tonemaps (AgX or ACES; HDR outputs map to nits instead) after TAA, with auto exposure measured from the scene color (M6.8). Golden tests and the reference path tracer compare the linear scene color, before tonemapping (D-024; [reference-validation.md](reference-validation.md)).

## Implemented (M2.7: GPU scene, GPU culling, indirect draws)
- **`fe_render::scene::Scene`** (CPU side, backend-neutral) is the scene the frame draws:
  - **Instances:** each is a built-in mesh, a transform and a color, keyed by a caller-chosen `u64`.
  - **Slots:** the GPU layout of every slot (`GpuInstance`, 96 bytes) is mirrored on the CPU, with a free list.
  - **Change tracking:** every change marks its slot dirty, oldest first and deduplicated. Setting an identical instance changes nothing.
  - **Frame settings:** the camera (`fe_math::Camera`), background and light.
- **Instance fields:** a map's optional `instance_field` (count, seed, spacing) populates the scene procedurally, identically on every machine and at constant density. This is how the `Instances*` maps are built.
- **Built-in meshes** (`fe_render::mesh`): cube, sphere and cone. They are non-indexed triangle lists with outward normals, counter-clockwise from outside; a test checks the winding and closed volumes.
- **`fe_render::scene_gpu::SceneRenderer`** adds these passes to the render graph:
  - `scene-clear` (new buffer only), then `scene-upload`: delta upload. Only dirty slots go up, at most 37,449 per frame (the rest follow next frame), and a scatter compute shader writes them into the persistent instance buffer. The buffer grows in powers of two.
  - `cull-reset` → `cull`: one GPU thread per slot runs the frustum test on the instance's world-space bounding sphere, mirroring `fe_math::Frustum::intersects_sphere`.
    - Visible instances are appended to their mesh's list (`capacity` slots per mesh), counted atomically in that mesh's `DrawArgs`.
    - The draw args and visible lists are render-graph transients.
  - `scene`: a full-screen background, then **one `ExecuteIndirect` with one draw per mesh**.
    - The command signature writes the mesh index into a root constant; vertices are pulled bindlessly.
    - Depth is a transient `D32_FLOAT`, reversed (cleared to 0, `GreaterEqual`), and back faces are culled.
  - `scene-stats`: copies the draw args to a per-frame-slot readback buffer. Stat `render.visible_instances` (also `render.instances`, `render.instance_updates`).
- **Per-frame CPU work does not depend on the instance count:**
  - one dirty-list walk;
  - the frame constants;
  - six passes, with no per-instance CPU work.
- **The overlay draws over the scene:** while the scene is active, the draw list's clears are ignored and the overlay starts transparent.
- **Engine integration:**
  - `PresentContext::scene` exposes the scene to games; it lives across frames.
  - The map's `clear_color` is the background.
  - `--map <name>` starts another map.
  - `Engine/Shaders/Scene` hot reloads.
  - SampleGame's 3D maps fly a scripted camera (a function of the tick) and spin 64 cubes every frame.
- **Not yet:**
  - **HZB occlusion culling** (two-pass) in this forward path: none (frustum only). The visibility path has it since M4.4.
  - Mesh assets, materials and LODs (M3/M4/M6). Positions are `f32` (D-014 later).
  - Previous-frame transforms (motion vectors): the scatter upload records moved instances' previous transforms per frame (M6.8).

## Implemented (M2.6: render graph)
- **`fe_render::graph::RenderGraph`** describes one frame:
  - **Resources:** transient textures and buffers (`create_texture`, `create_buffer`) live for one frame. Imported ones (`import_texture`, `import_buffer`) come with the state they start in and the state the graph must leave them in.
  - **Passes:** `add_pass(name)` declares each use (`TextureUse`: `RenderTarget`, `Sampled`, `Storage`, `CopySource`, `CopyDest`; `BufferUse`: `ShaderRead(view)`, `Storage(view)`, `CopySource`, `CopyDest`, `Indirect`), optionally `side_effect()`, and a recording callback.
  - The callback gets a `PassContext`: the command list plus `res` for the pass's textures, buffers, RTVs and bindless SRV/UAV indices.
- **Compilation is backend-neutral** and is tested without a GPU. Placement sizes come from a `PlacementOracle`; on D3D12 that is `GetResourceAllocationInfo`. It does five things:
  - **Validation:** use kinds, texture usage flags, one use per resource per pass, and no transient read before it is written.
  - **Culling,** from the end of the frame: a pass survives if it has side effects, writes an imported resource, or writes something a surviving later pass uses. Culled callbacks never run.
  - **Barriers:** each resource's state is tracked pass by pass, and exactly the needed Enhanced Barrier transitions are emitted. Dependent storage (UAV) accesses also get UAV→UAV barriers, and imported resources end in their final state.
  - **Lifetimes:** from first to last surviving use.
  - **Transient memory:** transients are packed greedily into slots per heap category (buffers, render-target textures, other textures). Transients with disjoint lifetimes share a slot.
- **Execution on D3D12** (`RenderGraph::execute`):
  - A `TransientPool` keeps one heap per slot across frames. Placed resources and their views are cached by slot and description, and released after 8 unused frames.
  - Each transient's first use in a frame is an aliasing barrier: wait for all earlier work, `UNDEFINED` layout, discard.
  - Every pass is a PIX event and a GPU profiler scope; profiler pass names are now strings.
- **The presenter records through the graph:** the frame texture and back buffer are imported, and the passes are `overlay` and `blit`, so GPU timings are unchanged.
- **Native GPU capture (D-025 layer 1):** see [gpu-capture.md](gpu-capture.md).
- **Not yet:**
  - Passes run in declaration order, with no reordering, async compute queue or parallel recording; those come when frames have enough passes to benefit (M2.7+).
  - Barriers are recorded one per call; batching them is a later optimization.
  - The debug visualizer is still to come.

## Implemented (M2.5: GPU 2D overlay and text)
- **`overlay::OverlayRenderer`:** draws the frame's `DrawList` on the GPU.
  - Clears, rectangles and text become `OverlayInstance` quads (64 bytes, `GpuStruct`) in the upload ring, read through a bindless structured buffer.
  - One instanced draw of `Engine/Shaders/Overlay` renders them, with alpha blending in draw-list order.
  - The shader writes sRGB-encoded values into the BGRA8 frame texture, blending in gamma space like the CPU canvas it replaces. Solid shapes match the CPU canvas within one sRGB step (tested).
  - Every frame starts with a full-screen background quad instead of a render-target clear.
- **Text:**
  - The cooked font `Engine/Fonts/Mono` (JetBrains Mono, OFL) is a signed-distance-field atlas baked at 48 px with a 6 px spread, so one atlas serves any size crisply.
  - The pixel shader antialiases with screen-space derivatives.
  - Layout puts the baseline at `y + ascent × scale` (like the GDI text it replaces); missing characters draw as `?`.
- **The GPU presenter no longer uses the CPU canvas.** The frame texture is a render target, and the profiler times `overlay` and `blit`. The CPU/GDI canvas remains only for the software presenter (`--gpu none`, headless without a GPU).
- **Shader hot reload** of `Engine/Shaders/Overlay` rebuilds the overlay pipeline (log `pipelines rebuilt`). Missing overlay assets (minimal test content) fall back to the software presenter.
- **Perf** (RTX 5060 Ti, 1920×1080): see the M2.5 change log entry in STATUS.md.

## Implemented (M2.4)
- **`PipelineCache`:** compute pipelines keyed by (library, entry, permutation), validated against the library digest. On shader hot reload, `refresh` rebuilds a library's pipelines (log `pipelines rebuilt library=… count=…`) and old ones are released after the GPU is done. A failed rebuild keeps the previous pipelines.
- **`GpuProfiler`:** per-pass GPU timings from timestamp queries, one query range per frame in flight, harvested when the slot comes around again. Rolling median/p95 per pass, every scope also a PIX event, optional recording of every sample. The presenter times `upload` and `blit`. MCP `engine_stats.gpu_pass_ms` reports them.
- **GPU self-test at startup:** the cooked `Engine/Shaders/Fill` library runs through the pipeline cache with a bindless UAV, and all 256 values are checked on the CPU. It covers cooked shaders, the root signature, descriptors, barriers and readback, in both run modes, on WARP and hardware (`gpu self-test passed`).
- **`--perf-report <file>`:** CPU frame times, frame intervals and per-pass GPU timings after 120 warm-up frames, as JSON. `fe perf run` / `fe perf compare` aggregate and compare them (TESTING.md → Performance gate).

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
The material system's design (layer stacks, the expression graph, composed VT tiles, instances as data and shading bins) is in [materials.md](materials.md) (D-031, proposed). The bullets below are the original intent it refines.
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
1. ✅ Render graph core (+ tests without a GPU) (M2.6); async compute and parallel recording later
2. ✅ Swapchain, frame pacing, frames-in-flight management
3. ✅ GPU scene + instance culling (frustum) + indirect draws (pre-virtual-geometry path) (M2.7)
4. ✅ Two-pass HZB occlusion (M4.4, in the visibility path: instances and virtual geometry clusters; see [virtual-geometry.md](virtual-geometry.md#implemented-m44-bvh-traversal-two-pass-hzb-occlusion))
5. 🟨 Visibility buffer + material classification + compute material shading (visibility buffer and compute shading: M4.2; material classification by tile: M6)
6. Material graph → shader codegen
7. Post stack + TAA + upscaler interface
8. Debug views and render graph visualizer

## Open questions
- Thin G-buffer vs fully deferred material evaluation in lighting: decide from measurements in M6.
- Should we use work graphs (D3D12) for culling and material dispatch? They are not portable yet, so keep them as an optional optimization.
