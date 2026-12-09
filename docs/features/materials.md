# Materials (Layer Stacks, Graphs, Composition, Instances)

| | |
|---|---|
| **Status** | In progress: design (2026-12-08); the material table and runtime instances ([slice 1a](#implemented-slice-1a-the-material-table-and-runtime-instances-2026-12-08)); `.fmi` instance assets ([slice 1b](#implemented-slice-1b-material-instance-assets-2026-12-08)); per-placement material overrides ([slice 1c](#implemented-slice-1c-per-placement-material-overrides-2026-12-08)). Materials are still the M3.4/M6.2 metallic-roughness `.fmat` ([renderer.md](renderer.md#implemented-m34-meshes-from-assets-materials-simple-shading)) |
| **Milestone** | M6 (instances, shading bins, cooked stacks) · M8 (on-demand composition shared with terrain RVT) |
| **Crates** | `fe_material` (new: recipe model, graph compiler, CPU reference evaluator), `fe_render` (instance tables, classification, compose passes), `fe_cook` (material processor), editor (stack panel, graph editor) |
| **Depends on** | [Renderer](renderer.md) (visibility buffer, `vis-shade`), [Virtual texturing](virtual-texturing.md), [Shader pipeline](shader-pipeline.md), [Virtual geometry](virtual-geometry.md) (per-cluster materials, masked raster), [Terrain](terrain.md) (RVT layers) |
| **Decision** | [D-031](../DECISIONS.md) (proposed) |
| **Tests** | To be added to TESTING.md with the first slice |

## Summary

A material is a **recipe**. It is a layer stack, like BroStudio3D's composer, with an optional typed node graph feeding the stack's pins. FatEngine does not run that recipe per pixel. The compiler splits it in two:

1. **The texture part** is everything that depends only on the surface's UVs, the mesh's bakes and constant parameters. Layers, masks, noise, blends, wear and coats all live here. It becomes **virtual texture tiles**, either cooked to disk or composed on the GPU when feedback first asks for a tile. At runtime, a material with forty layers costs what a plain textured material costs: one VT stack lookup.
2. **The live part** is everything that must change per frame, per pixel position or per instance, such as wetness from world height, a tint, an emissive pulse, or a detail normal. It is a small generated function, run in `vis-shade` on top of the texture part.

Material instances are **rows of data**: an index into a GPU instance table and a parameter blob. Shading is classified into a few **bins** (shading model × live program), and each bin gets one indirect dispatch. The number of materials or instances changes neither the CPU cost nor the number of dispatches. That is what keeps virtual geometry fast: a frame with 10,000 material instances shades like a frame with ten.

## Goals

- **Composable.** Artists build materials from a calibrated library by stacking layers with masks and per-channel blends, and save stack fragments as reusable smart materials. A typed node graph handles what a stack can't express.
- **Procedural as a first-class source.** Noise, generator masks from mesh geometry, height blending and anti-repetition cost nothing per frame once composed. Procedural content has no native resolution, so texel density follows the camera, not a texture size chosen up front.
- **Fast instances.** Creating, editing or drawing an instance needs no shader compile, no pipeline, and no per-instance CPU work in the frame.
- **Bounded shading cost.** The cost of `vis-shade` depends on the bins on screen and their live code, not on layer counts or material counts.
- **One definition everywhere.** The same recipe drives visibility shading, the forward and translucent path, ray-tracing hits, the reference path tracer (D-024) and the editor's preview, from one function library.
- **Edits are live in the editor.** An edit recomposes only the visible tiles it affects, within a frame or two.

## Non-goals (v1)

- Full OpenPBR. v1 has a subset (below); subsurface, thin-film, transmission and the volume lobes come later.
- Unbounded per-pixel graphs. The live part has a cost budget, and the editor shows it.
- Importing Substance (`.sbsar`) or MaterialX graphs. MaterialX/OpenPBR import is a later slice; the parameter names are chosen now so it maps cleanly.
- Neural texture compression. Cooked VT tiles could adopt it later ("inference on load" transcodes to BCn when a tile is installed, which fits the M5.4 streamer); nothing here depends on it.
- Translucent and decal domains beyond what [renderer.md](renderer.md#materials) already plans. Decals are composed into terrain RVT with M8.

## What we take from BroStudio3D

BroStudio3D (`C:\Projects\WebModeler`, `docs/MATERIAL_COMPOSER.md`, `docs/MATERIAL_NODE_GRAPH.md`, `docs/OPENPBR.md`) has a mature authoring model. FatEngine keeps that model and changes where the result lives.

| BroStudio3D | FatEngine |
|---|---|
| Non-destructive layer stack: Material, Noise and Effect layers | Kept; layer sources listed below |
| Per-channel blend matrix (15 modes); normals blend by RNM with intensity and Y flip | Kept as is |
| Opacity masks (grayscale or key colour) and generator masks (height, cavity, edges from multi-scale curvature, HBAO occlusion), each with threshold, softness, scale, AO gate and grunge modulation; mask presets | Kept. Geometry inputs come from the engine's own mesh bakes, taken at full resolution from the virtual geometry source |
| Micro normals per layer | Kept |
| Thickness/coat: raises height, buries inherited normal detail, bevel normals at mask edges | Kept |
| Durable layers erode along a graph-level wear mask | Kept |
| Calibrated metallic-roughness library (about 14 presets), built-in grunge and micro-normal textures | Kept and extended; albedo validation against physical ranges |
| Hybrid graph: the stack is the composition tier (Layer nodes on a backbone); an expression tier of typed nodes feeds layer pins | Kept. Each node also gets an **evaluation domain** (texture or live), which the compiler infers |
| Compose into fixed-size textures per object by MRT ping-pong (albedo, ORM + height in A, normal) | **Changed:** compose into VT tiles on demand, at whatever density the camera needs, by compute |
| Expressions render to pooled intermediate textures, hash-deduplicated; fuse inline later | Texture-domain expressions run inside the compose program; live expressions compile to inline shader code from the start |
| Terminals: Material Output, Principled, Terrain Layer, OpenPBR 1.2 (41 parameters) | One terminal: an OpenPBR-named subset; the terrain layer is a stack used by the terrain's composition |
| Recipe-only serialization; lazy, dirty-driven recompose | Kept: the `.fmat` holds the recipe; tiles are a cache (cooked or composed) |
| Path tracer reads composed textures back | The reference path tracer evaluates the same compose program per hit on the CPU or reads the same tiles; the parity test covers both |

## Model

### The material asset

`.fmat` stays the material asset (JSON, D-008), moving to schema version 2. Version 1 files upgrade on read into a one-layer stack whose layer is today's factors and texture slots, so every existing material keeps rendering identically.

- **Domain:** opaque, masked, translucent, decal (as renderer.md plans).
- **Shading model:** `standard` (base + specular + optional coat), `unlit`, later `foliage` (thin translucency) and `subsurface`.
- **Stack:** the layers, bottom to top.
- **Graph:** expression nodes and the wires to stack pins and terminal pins.
- **Exposed parameters:** named, typed, with ranges. Instances override these.
- **Composition:** `auto`, `cooked` or `composed` (see [The texture part](#the-texture-part-cooked-or-composed-tiles)), and the virtual size of the composed texture.

### The layer stack

A layer is a **source**, a **mask**, a **blend** and a few modifiers.

- **Sources:**
  - Library material: a calibrated preset, itself a texture set or a stack.
  - Fill: constant values per channel.
  - Texture set: cooked textures, regular or virtual. Optionally hex-tiled (below).
  - Noise: value, gradient, cellular and fractal variants, in UV space or in object space.
  - Graph: a texture-domain expression wired to the layer's channels.
  - Smart material: a saved stack fragment, expanded in place.
- **Mask:** its own small stack of mask operations, combined by multiply, add, subtract, max or min:
  - Paint (a painted mask texture);
  - Opacity from a source channel;
  - Generators: height, cavity, edges, occlusion, thickness, world-up and position gradient, each with threshold, softness, scale and optional grunge;
  - **Height blend**: the layer's height against the height below it, with a contrast. Height blending gives sand in cracks and moss on tops without hand masks.
  - Graph: a texture-domain expression.
- **Blend:** per channel, one of BroStudio3D's 15 modes plus "pass through"; normals by RNM.
- **Modifiers:**
  - Opacity;
  - Micro normal;
  - Thickness/coat (height, burying, bevel);
  - Durability against the stack's wear mask;
  - UV transform (scale, rotation, offset, or triplanar in object space).

Channels are the terminal's inputs (below) plus **height**, which drives height blends, coat thickness and bevels and ends up in the VT stack for parallax and displacement later.

### The expression graph

The graph is BroStudio3D's expression tier: typed nodes (`float`, `vec2`, `vec3`, `vec4`, later `bool` and `int`) with typed pins, which feed layer pins, mask pins and terminal pins.

Every node is defined once in HLSL, as one function with a typed signature, in a shared node library (`Engine/Shaders/MaterialNodes`). The compose program, the live program and the CPU reference evaluator (`fe_material`) all call the same definitions. The CPU evaluator is HLSL-equivalent Rust kept honest by tests on the GPU, as `fe_render`'s CPU references are today.

**Evaluation domains** are the main addition. Each input node has a domain:

- **texture:** UV, mesh bakes (cavity, curvature, occlusion, thickness, object-space position and normal), constant and material parameters.
- **live:** world position, camera and view direction, time, vertex colour, per-instance parameters, screen position, and the composed channels read back.

Domains propagate through the graph: a node is live if any input is live. The compiler cuts the graph at the boundary. Texture-domain sub-graphs go into the compose program, and live sub-graphs go into the live program, which reads the composed channels as inputs. The artist never declares this. A pin can be **forced** live, like Gears of War 4's "live" layers, for instance to keep a parameter cheap to animate. Forcing makes the sub-graph run per pixel.

The editor shows the result. Every node and exposed parameter carries a **badge** (composed or live), and the material shows its live cost in instructions and texture samples against the budget.

### The terminal

One terminal, whose inputs are a subset of **OpenPBR 1.1**, so that the library, the reference path tracer and a later MaterialX import share names.

- `base_weight`, `base_color`, `base_metalness`, `base_diffuse_roughness` (later)
- `specular_weight`, `specular_roughness`, `specular_ior` (today's `specular` scale maps onto weight)
- `coat_weight`, `coat_roughness`, `coat_ior`, `coat_normal` (the `standard` model's coat lobe)
- `fuzz_weight`, `fuzz_color`, `fuzz_roughness` (later; cloth)
- `emission_luminance`, `emission_color`
- `geometry_normal`, `geometry_opacity` (masked domain), and the engine's extension `occlusion` (kept, as BroStudio3D keeps AO)

The generated `evaluate_material` returns a `MaterialOutputs` struct with these fields. `shading_surface` and `shade` (`SceneShading.hlsli`) take it in place of today's `SurfaceMaterial`, and the coat adds one lobe to `direct_light` and the ambient terms. Real-time layering approximates OpenPBR's vertical stack as Substrate and the OpenPBR reference implementations do: the coat attenuates the base by its Fresnel-weighted transmittance, with no energy loss beyond what the coat reflects.

## Evaluation

### The texture part: cooked or composed tiles

The compiler turns the stack and the texture-domain graph into a **compose program**: a compute shader that, given a tile (virtual texture, level, x, y), writes that tile's texels for every channel of the material's VT stack (base colour, normal, ORM + height, and emission when present).

- **Cooked:** the cooker runs the compose program over every tile at cook time (on the GPU, or on the CPU reference for WARP-free cooking) and stores the result as a normal cooked virtual texture: BCn tiles with borders, GDeflate, a mip tail (M5.1). At runtime this is exactly today's streaming VT. It suits finished, static materials with a bounded size.
- **Composed:** nothing is stored. When VT feedback (M5.3) asks for a tile the cache does not hold, the streamer schedules a **compose** in place of a read. A `vt-compose` pass runs the material's compose program for the batch of tiles and writes into the atlas. Parent-mip fallback (M5.4) covers the frame or two before the tile lands, and coarse tiles compose first, exactly as reads arrive coarsest first today.
- **Auto** (the default): composed in the editor, so edits are live. At cook time, cooked if the material's composed size is at most a project limit (4K by default) and it uses no live-only inputs; otherwise composed.

The composed form changes what procedural materials can do:

- **No native resolution.** A composed virtual texture can be enormous: up to 256K × 256K texels (the VT design limit), at 1,024 texels per metre that is 256 m before it repeats, and only the tiles on screen exist. Noise, cellular patterns and hex tiling are evaluated at the density the camera wants.
- **Anti-repetition is free at runtime.** Hex tiling ([Mikkelsen 2022](https://jcgt.org/published/0011/03/05/paper.pdf)) costs three samples per texture in the blend zones when done per pixel. Done inside the compose program, it is paid once per texel per tile and never per frame. The same holds for height blends, multi-scale curvature and anything else expensive.
- **Edits recompose only what is visible.** An edit bumps the material's compose generation, which marks its resident tiles stale. The streamer recomposes them, visible first, within the per-frame budget, and old tiles stay on screen until the new ones land.
- **One machine for terrain and decals.** Far Cry 4's adaptive virtual textures composed terrain layers and projected decals into VT pages at runtime ([GDC 2015](https://gdcvault.com/play/1021761/Adaptive-Virtual-Texture-Rendering-in)); Unreal's runtime virtual textures do the same with a material output node ([docs](https://dev.epicgames.com/documentation/unreal-engine/runtime-virtual-texturing-in-unreal-engine)). Terrain's M8 RVT is the same compose pass with a world-space tile mapping and a terrain stack as its program. A terrain layer is a material stack; terrain painting gives the masks.

**Budget and format.** Composing is bounded per frame like uploads: 32 tiles at first (half a million texels across all channels), raised if measurements allow. Composed tiles go into **uncompressed atlases**, separate from the BCn atlases of cooked tiles, with their own, smaller budget. The design first said RGBA8 for colour and ORM + height and RG8 or RG16 for normals. Slice 4 uses RGBA16F for every layer instead: a compute shader cannot write sRGB formats, and linear 8-bit colour bands in the darks. That costs 148 KB per tile per layer, so the default 32 MiB per layer holds 225 tiles, about 3.7 million texels per layer. GPU BC7/BC5 encoding of composed tiles is a later optimization (open question).

**Mesh-dependent inputs need unique UVs.** Generator masks read the mesh's bakes, which only line up with a texture laid out uniquely on that mesh. A material whose stack uses mesh inputs therefore composes per **(material, mesh)** pair, on the mesh's unique UV set (UV0 if it is non-overlapping, else a generated UV1, the way lightmapped engines do). A material that uses no mesh inputs composes once and repeats like any tiling texture. The cooker reports the pairs and their composed sizes. Meshes without unique UVs fall back to object-space triplanar masks (open question).

### Mesh bakes

At cook time each mesh used with mesh-dependent materials gets a **bake set**: cavity, multi-scale curvature, ambient occlusion, thickness and object-space normal and position. These are taken from the full-resolution source that the virtual geometry builder already has, into a virtual texture of its own on the unique UV set. Bakes are cooked assets with dependencies like any other (D-022). In the editor they are baked on first use and cached in the DDC.

### The live part

The live sub-graph compiles to a function:

```hlsl
MaterialOutputs evaluate_material(MaterialInputs i, ByteAddressBuffer params, uint param_offset)
```

`MaterialInputs` holds the surface (world position, normals, tangent, UVs and their derivatives, vertex colour, instance and primitive ids) and the composed channels, already sampled from the material's VT stack. A material with no live nodes gets the **standard** function: it returns the composed channels unchanged.

Rules that keep the live part fast in the visibility buffer:

- **Derivatives.** `vis-shade` has analytic UV derivatives (from its neighbour reconstruction), but no quad derivatives of arbitrary values. Live nodes that need the derivative of a computed value (a bump from a live height, filtered procedural noise) are refused by the compiler with a message, or moved to the texture domain. UV-based sampling with the surface's derivatives is allowed.
- **Texture samples** in live code go through `sample_material`, so they may be virtual and report feedback.
- **Cost budget:** a per-project limit on live instructions and samples, checked by the compiler. A material over the budget compiles but is flagged in the editor and in `fe ci` content checks.

## Instances and shading speed

### Instances are data

- A **material instance** is a row in the **material table**: `{ program: u16, flags: u16, params: u32 }` (8 bytes; a `vt_stack` field joins it with composed tiles). Its parameter values are a block in the same raw buffer, after the rows, laid out by its program's parameter layout. The standard program's block is today's `GpuMaterial`.
- An `.fmi` instance asset names a parent material and its overrides. An instance of an instance names that instance's parent and copies its overrides (the cooker resolves only an asset's direct references, so chains would need more than that).
- **Live-parameter overrides are free.** They change bytes in the material table, through the `scene-tables` copy, which uploads only the changed span. There is no compile, no PSO, and no per-draw state. Materials are chosen per submesh; an instance's material remap (slice 1c) points its submeshes at other materials or material instances, so a placement or entity can use its own without editing the mesh.
- **Composed-parameter overrides cost memory.** An instance that changes a composed parameter (a layer colour, a mask threshold) composes its own tiles, so it gets its own virtual texture: a new VT stack, not a new shader. The editor shows that on the parameter's badge, so artists can see when an override multiplies texture memory. Forcing the parameter live trades that memory for live cost.
- Virtual geometry already resolves every cluster's submesh to a scene material (M4.3). That index becomes an instance index, and nothing in the raster changes.

### Shading bins

Today `vis-shade` is one compute uber-shader over all pixels. Layered and graph materials would grow that shader for every pixel; register pressure lowers occupancy even where no pixel uses the new code. So shading splits into bins:

- A **program** is the compiled live function plus its shading model. Programs are deduplicated by the hash of the generated code. Parameters are not code, so every instance of a material shares its program, and so do all materials that have no live nodes.
- A **bin** is a program's shading kernel: `vis-shade`'s body specialized to one `evaluate_material` and one shading model. Every material without live code, which should be most of the world, falls into one of a few built-in bins: `standard`, `standard-coat` and `unlit`. Masked materials share their opaque bin, since alpha is resolved at raster.
- **Classification** (`vis-classify`, compute, after the visibility raster): each 8×8 tile reads its pixels' instances, maps them to bins, and appends itself to the list of every bin present, with a 64-bit mask of its pixels in that bin. The pass writes one set of indirect dispatch arguments per bin.
- **Shading:** one `ExecuteIndirect` per compiled bin, over its tile list. The CPU records the same number of dispatches every frame (the number of bins the loaded content compiled, capped by a project setting, 32 by default). While every material is on one program, classification is skipped and one dispatch shades every pixel (slice 2a measured classification at about 7% of `vis-shade`, more than bins save with one program). The number of instances or materials on screen does not change it, and an empty bin costs one empty indirect dispatch.
- This avoids the cost Unreal's Nanite compute materials hit. There, each material instance is prepared on the CPU as its own shading bin, and many instances cost 1.5–2 ms of CPU even when they are off screen ([Epic's optimization notes](https://forums.unrealengine.com/t/knowledge-base-nanite-compute-material-optimizations/2614693), [forum report](https://forums.unrealengine.com/t/nanite-cpu-performance-with-large-open-world-many-materials-even-when-nothing-is-visible/2533778)). Here instances never become bins. Only programs do, and most materials share one.
- **Work graphs** (D3D12, [NVIDIA's deferred shading study](https://developer.nvidia.com/blog/work-graphs-in-direct3d-12-a-case-study-of-deferred-shading)) could launch each bin's work straight from classification, without the indirect arguments. They stay an optional backend behind the same bins ([renderer.md open question](renderer.md#open-questions)); indirect dispatch is the baseline on every platform.

### Masked materials in the raster

The software and hardware rasters evaluate alpha before the visibility buffer exists. A masked material's opacity must therefore be either a channel of its composed VT stack (one sample, the common case) or a live expression within a small **alpha budget** (texture samples and arithmetic on UVs and parameters only). The compiler emits a separate alpha function per masked program. Virtual geometry already plans to flag masked clusters and bin them separately ([virtual-geometry.md](virtual-geometry.md)); those bins are keyed by alpha function.

### Ray tracing and the reference path tracer

- **RT hits** (`RtHit.hlsli`) switch on the hit's bin and call that bin's `evaluate_material`, sampling composed tiles at a coarse level without feedback (tail or resident ancestor). Bins with heavy live code may substitute the standard function in RT by a per-program flag.
- **The reference path tracer** evaluates the same programs. The parity test (D-024) renders a stack material through both and compares, as the BRDF tests do today.

### Performance targets

These are checked with `fe perf` (A/B, on a quiet machine) before each slice is called done.

- 10,000 material instances in a scene: CPU frame cost under 0.1 ms over 10 instances; no per-instance work in the frame.
- Classification: under 5% of `vis-shade` time at 1440p in `VGeoField`. (Slice 2a: not reachable as a separate pass on the RTX 5060 Ti, whose read of the whole visibility buffer alone is about 7%; with one program on screen classification is skipped.)
- With only the standard bin on screen, `vis-shade` is no slower than today's uber-shader.
- A 40-layer stack material, composed: shading time equal to a one-texture-set material (within noise); composition within its per-frame tile budget.

## Authoring improvements from current tools

What the survey of current tools adds beyond BroStudio3D, and where each lands:

| Idea | Seen in | Here |
|---|---|---|
| Materials as stacks of library materials with masks, cooked to keep runtime cost low | Gears of War 4's layered materials ([SIGGRAPH 2017](https://history.siggraph.org/wp-content/uploads/2022/09/2017-Talks-Penty_Gears-of-War-4-Creating-a-Layered-Material-System-for-60fps.pdf)) | The core model; composed tiles make "cooked" the default even for procedural layers |
| Horizontal mix and vertical layering of physically separate slabs | Unreal Substrate ([Advances 2023](https://advances.realtimerendering.com/s2023/2023%20Siggraph%20-%20Substrate.pdf), [docs](https://dev.epicgames.com/documentation/en-us/unreal-engine/overview-of-substrate-materials-in-unreal-engine)) | Horizontal mixing happens in composition, for free. Vertical layering is limited to the coat in v1, so pixels never carry several slabs through lighting |
| Standard parameter names and a layered physical model | OpenPBR 1.1 ([implementation notes](https://arxiv.org/html/2512.23696v2), [MaterialX PBR spec](https://github.com/AcademySoftwareFoundation/MaterialX/blob/main/documents/Specification/MaterialX.PBRSpec.md)) | The terminal's names; later MaterialX import |
| Composing terrain and decals into virtual texture pages at runtime | Far Cry 4 AVT; Unreal RVT | Composed tiles, shared with terrain M8 |
| Atomic GPU nodes for texture authoring, tileable by design | Substance Designer ([nodes](https://helpx.adobe.com/substance-designer/using/nodes-overview.html)), Houdini Copernicus ([COPs vs Designer](https://www.sidefx.com/docs/houdini/copernicus/substance_designer.html)) | Texture-domain nodes are compute functions; the same node runs in the editor and at cook |
| Smart materials that adapt to the mesh through generator masks | Substance Painter ([dynamic material layering](https://helpx.adobe.com/substance-3d-painter/features/dynamic-material-layering.html)) | Smart materials are stack fragments whose masks read mesh bakes |
| Hex tiling without histogram precomputation | [Mikkelsen 2022](https://jcgt.org/published/0011/03/05/paper.pdf), [demo](https://github.com/mmikk/hextile-demo) | A texture-set option, free once composed |
| Neural texture compression | NVIDIA RTX NTC ([research](https://research.nvidia.com/labs/rtr/neural_texture_compression/), [SDK](https://github.com/NVIDIA-RTX/RTXNTC)) | Not in v1; possible for cooked tiles later |

## Editor

- **Material editor panel** (first): the stack as a list with thumbnails; each layer's source, mask stack, blend matrix and modifiers; exposed parameters with their badges; the live cost against the budget.
- **Preview viewport**: an engine viewport (the existing viewport machinery) with a sphere, a cube, a plane or the selected mesh, and the library's lighting presets. It composes into the same tiles the level uses, so the preview and the level agree.
- **Graph editor** (later slice): a node canvas in the React UI, with the stack's layers as nodes on a backbone (BroStudio3D's layout). Types, domain badges and errors are shown on pins.
- **Library browser**: the calibrated presets and the project's smart materials.
- **Instances**: the inspector edits an instance's overrides; live overrides update without a recompose.

## Networking & replication

Presentation only. Materials and instances are content; nothing replicates. Gameplay that drives a live parameter (team colour, damage) replicates its own gameplay state, and the presentation sets the parameter from it (rules N1–N11 in [networking.md](networking.md)).

## Agent control & testability

- `material_info` (MCP): a material's program, bin, live cost, composition mode, VT stacks and composed tiles resident; and the frame's bins with tile counts.
- Debug views (renderer.md's list already has "material IDs"): material instance, bin, live cost heat map, composed-tile age (to see recomposition) and tile source (cooked or composed).
- Counters: `render.material_bins`, `render.vt_composed`, `render.vt_compose_queued`.
- Tests:
  - CPU: the compiler (domain inference, cuts, errors), parameter layouts, the CPU evaluator against fixtures;
  - GPU (WARP): compose program against the CPU evaluator per tile; classification against a CPU reference; a cooked and a composed stack render identically; v1 `.fmat` files upgrade and render as before; parity with the reference path tracer;
  - Editor auto steps: build a stack, change a layer, see the tiles recompose.

## Implemented (slice 1a: the material table and runtime instances, 2026-12-08)

- **The material table** (`fe_render::scene_gpu::MaterialTable`): one raw buffer, a `GpuMaterialInstance` row per material id (program in the low 16 bits, flags in the high 16, then the byte offset of its parameter block), then the blocks. The standard program's block is `GpuMaterial`, unchanged. Rows are reserved in powers of two (at least 64), so adding materials moves no blocks until the reserve grows.
- **Shaders** read materials through `load_material(table, id)` (`SceneShading.hlsli`) on the forward path, the visibility raster and material pass, and ray-tracing hits. The rasters' alpha-tested check reads the row's `MATERIAL_FLAG_MASKED` flag instead of the block. Every pass still takes one descriptor; only its view is raw.
- **Runtime instances** (`Scene::add_material_instance`, `Scene::set_material_param`, `MaterialParam`): an instance renders as its parent with its overrides applied and follows the parent's other changes, including hot reload (`Scene::set_material`). An instance of an instance becomes another instance of the same parent, overrides copied. The standard program's parameters are base colour, metallic, roughness, emissive, specular and each texture slot; alpha cutoff stays the parent's (it decides the masked flag).
- **Uploads follow changes:** the scene stamps each material with the version that last changed it, so the renderer rebuilds only those rows and blocks (all of them when the row reserve grows or textures arrive). The table is compared and staged only when it changed, and `GpuTable` (every scene table) uploads only the span from the first to the last changed byte when the buffer keeps its size. `SceneRenderer::table_upload_bytes` counts the bytes.
- **Verified:** golden images unchanged (`fe ci`). Unit: overrides, following the parent, instances of instances, hot reload, texture overrides. GPU (WARP, `tests/materials.rs`): among 202 materials, an instance follows its parent's colour, an override changes it on screen and uploads at most one block (16 bytes in the test), and the override survives the parent's later changes and its reload.

## Implemented (slice 1b: material instance assets, 2026-12-08)

- **Format** (`fe_cook::imported::MaterialInstanceSource`, `.fmi`, `fe.material_instance`): `parent` (a material) and optional overrides of base color, metallic, roughness, emissive and texture slots (`null` removes the parent's texture). Fields left out follow the parent. It is one of the editor's document kinds and in the generated schema (`editor/schema/assets.d.ts`).
- **Cook** (`MaterialInstanceProcessor`): the parent `.fmat` with the overrides, cooked as a plain `.cmat` (kind material), so placements, the loader and packaging need no change. The parent's file is a tracked dependency, so editing it recooks every instance; the instance's own texture overrides are checked as a material's are. A parent that is not a `.fmat`, or not in the project, is an error naming it.
- **Editor:** a material's context menu in Content has **New instance**, which writes `<Material> Instance.fmi` beside it pointing at it and starts a rename; Content shows instances as their own kind. Every material picker also offers instances. Duplicating an instance gives another instance of the same parent with the same overrides.
- **Hot reload:** editing a parent in editor builds reports its instances as changed too, so a running map picks up both.
- **SampleGame:** `Materials/RedGlossy.fmi`, the Cornell box's red with roughness 0.25. Maps use instances through placement overrides (slice 1c).
- **Verified:** cook (an instance takes its parent's values and textures with its overrides, a removed texture slot, a parent edit recooks it, its own bad texture override, a parent that is an instance and a dangling parent fail); reflection (the format agrees with serde, every `.fmi` fits its description and its hint ranges are the cooker's); hot reload (a parent's edit reports its instance and not an unrelated material); UI (New instance and the material picker); `fe-editor --auto` (336 steps) makes an instance from Rock's menu and checks its file and Details.

## Implemented (slice 1c: per-placement material overrides, 2026-12-08)

- **Maps:** a scene placement's `materials` lists overrides, `{from, to}`: every submesh of the scene's material `from` renders with `to`, a material or material instance. The cooked map (version 10) carries them as GUID pairs. Cook checks both materials are in the project and no material is overridden twice; validation (`map.material_override`) checks they are materials.
- **Instance remaps** (`Scene::set_instance_materials`, `Scene::instance_materials`): an instance's `(from, to)` material pairs, kept when the instance is set again. Lists with the same pairs are shared and kept for the scene's lifetime. `GpuInstance`'s spare words became `materials` (the first pair) and `material_count`.
- **The material table** gained a 16-byte header holding the byte offset of a remap region after the parameter blocks. Shaders map a material through `instance_material(table, inst, material)` (`SceneShading.hlsli`), which returns at once without a remap. It runs wherever a material is read: the forward vertex shader, the visibility culls' alpha-tested check (a remap to a masked material keeps the cluster off the software raster, which does not alpha test), the mesh shader, the material pass's triangle, and ray-tracing hits.
- **Ray tracing:** BLAS opacity follows the mesh's own materials, so an instance with a remap is `FORCE_NON_OPAQUE` in the TLAS (`TlasInstance::non_opaque`): ray queries test every hit with the material the instance renders. A change of remap rebuilds the TLAS.
- **Placement** (`fe_game::placement`): a placement's overrides are loaded with its scene and set on every instance it places, again when its scene reloads. An editor edit of the overrides remaps the same instances in place. An override of a material the scene does not use changes nothing. A replacement that does not load is an error, and the instances keep their materials. Hot reload of a replacement updates it in place like any material.
- **Editor:** the overrides are a list in a placement's Details. "Add" now gives new values' asset references the first asset of their kind (an empty reference is no GUID, so the editor refused items such as an override), and the pickers choose from materials and instances.
- **Not covered:** the reference path tracer (`RefMaterial`) renders a mesh's own materials. Overrides are per placement, not per scene node.
- **Verified:** unit (a remap's pairs, sharing, being kept across sets, and clearing; cook of the pairs and of incomplete or repeated overrides; a missing material fails the map's cook; validation of a non-material; placement: every instance remapped, edits in place, a scene reload, an unused override, a replacement that does not load). GPU (WARP, `tests/materials.rs`): on both scene paths, a small quad (the software raster's) renders a remapped colour, a remap to an alpha-tested material cuts it out, and an empty remap restores it. A ray query passes through a quad remapped to a cut-out material and hits it again once the remap is cleared. Both GPU tests fail with their fix taken out. `fe-editor --auto` (347 steps) adds an override to the stage's placement, picks the stone and RedGlossy, checks the map, and undoes it.

## Implemented (slice 2a: classification and shading bins, 2026-12-09)

- **Bins:** `vis-classify` (one group per 8×8 tile) gives each pixel its bin: the background, or the bin of its material's program (after the instance's remap), debug views in the standard bin. Each tile is appended to the list of every bin it has pixels in, with a 64-bit mask of those pixels. `vis-bin-args` turns each bin's tile count into its dispatch's group counts (two-dimensional, 1,024 wide, past 65,535 tiles). `vis-shade` then makes one indirect dispatch per bin; a thread shades its pixel if the tile's mask has it. Two bins so far: `background` and `standard` (`SHADING_BINS`). The buffers (`ShadingBins`: per bin its arguments and count, then the tile lists) persist, sized for every tile in every bin, and reach the shaders through `SceneFrame::bins`; `vis-clear` resets the counts.
- **Bins only with more than one program:** the material table records the programs its rows use. While every material is on the standard program, nothing is classified and `vis-shade` shades every pixel in one dispatch (`vis_shade`), as before. Classification reads the whole visibility buffer: 0.07 to 0.09 ms at 1440p on the RTX 5060 Ti (0.04 at 1080p), the same with the per-pixel material lookup skipped, so its floor is that read. With one program, bins cost that and saved less than it on the standard kernel (`GICornell` Medium and `GIInterior` with GI off: the binned kernel 10% slower; sky-heavy scenes up to 25% faster). `SceneRenderer::set_force_shading_bins` turns bins on regardless, for tests.
- **Measured** (`fe perf`, RTX 5060 Ti, against c63e974): with one program, `vis-shade` within 3% of the uber-shader on every map (run-to-run spread about 2%); the binned path's numbers above are from runs that binned every frame.
- **Since:** slice 2b added the `unlit` bin and 2c the `standard-coat` bin; bins beyond `SHADING_BINS` share the last.
- **Verified:** GPU (WARP, `tests/scene.rs`): with bins forced on, the depth scene and the mixed field render bit for bit as with one dispatch, and only then classify; at 4096 × 1040 (66,560 tiles) every pixel away from the cube is the background. The first fails with a bin's pixels skipped, the second with the tile index taken from one dimension. The visibility-against-forward and material tests pass unchanged.

## Implemented (slice 2b: the unlit program, 2026-12-09)

- **Asset:** `.fmat` has an optional `shading`, `standard` (absent) or `unlit`; cooked materials carry it (`ShadingModel`, `.cmat` version 2). Instances take their parent's. The glTF importer reads `KHR_materials_unlit`. The editor's Details shows it as a choice (from the schema).
- **What unlit shows:** the base colour (factor × texture × instance tint) plus the emissive, display-referred like emissive (exposure does not change it), through the atmosphere and fog. No light, shadows, GI, AO or reflections, and it hands no surface to the RT reflections.
- **Program 1** in the material table (`MATERIAL_PROGRAM_UNLIT`). A table with any unlit row turns shading bins on: the visibility path's third bin (`vis_shade_unlit`, `shade_surface<PROGRAM>` specialized to it; debug views stay in the standard bin). The forward path, ray-tracing hits and the scene reference tracer branch on the row's program: a hit on an unlit surface emits its colour (luminance at GI and probe hits, as emissive) and reflects nothing; the reference tracer's path ends there.
- **Measured** (`fe perf`, RTX 5060 Ti, against slice 2a): no SampleGame map uses an unlit material, so the maps run without bins; `vis-shade` within 3% and `gi-trace` unchanged. A first version re-sampled the emissive texture for unlit hits, which put a second copy of the texture sampling in every hit shader: `gi-trace` 11 to 13% slower in `GIInterior`. Hits now add the base colour to the emissive `surface_material` already sampled, and zero reflectance makes their lit terms zero without a branch.
- **Verified:** GPU (WARP, `tests/materials.rs`): on both scene paths an unlit quad shows its base colour plus emissive (sRGB 188 for linear 0.5) with the sun in front or behind it, while a lit quad beside it follows the sun, and the visibility path classifies; the hit-shading view shows the same colour (within 1 %) from both sun directions. Both fail with the unlit bin shading as standard or hits ignoring the program. Cook: a standard material's file has no `shading`, `unlit` cooks to the unlit model, an instance takes its parent's. Import: a glTF material with `KHR_materials_unlit` imports unlit.

## Implemented (slice 2c: the coat lobe, 2026-12-09)

- **Asset:** `.fmat` has optional `coat` (weight, 0 to 1; absent: 0) and `coat_roughness` (absent: 0.1); instances can override both. Cooked material version 3. Runtime instances take `MaterialParam::Coat` and `CoatRoughness`. glTF's `KHR_materials_clearcoat` is not imported (the `gltf` crate does not read it).
- **The lobe:** a dielectric GGX layer (F0 0.04, IOR 1.5) about the normal before normal mapping. It reflects `coat × F × D × V` and lets `1 − coat × E_c(v)` of the light through to the base, where `E_c` is its directional albedo from the BRDF table; no energy is lost beyond what the coat reflects. Ambient light uses the split sum for the coat too (the sky about its reflection; with probe GI, the irradiance along the base's reflection), occluded by the specular occlusion. RT reflections replace a share of the base's specular only, attenuated by the coat; the coat's own reflection stays ambient. Specular antialiasing widens the coat's lobe like the base's.
- **Program 2, `standard-coat`:** a material with a coat above 0. Its bin (`vis_shade_coat`) is the standard kernel with `shade<…, COAT>`; the standard bin compiles with the coat weight zero, so none of the coat's code is in it. The forward path reads the coat at run time. Ray-tracing hit shading (GI, the radiance cache, screen probes, RT reflections) drops the coat, as the design allows RT to substitute the standard program: a coated surface lights the scene as its base. The scene reference tracer keeps it and samples the coat lobe through its visible normals, picked with a probability between 0.1 and 0.5 by its albedo, and weighs each direction by the mixture's density.
- **Measured** (`fe perf`, RTX 5060 Ti, against slice 2b; no SampleGame map has a coated material): `vis-shade` unchanged. With the coat read at run time in hit shading, `gi-trace` was 11 to 14 % slower in `GIInterior` (and 8 % faster in `GICornell`: the hit shaders' code shape moves it both ways). Hits now drop the coat, and the compiled `vis_shade` and `gi_trace` are byte for byte the size they were at slice 2b (the standard bin within 4 bytes), so the coat's code is in neither.
- **Verified:** GPU (WARP, `tests/materials.rs`): a coated sphere under a uniform sky, on the visibility path's coat bin, against the scene reference (single scattering, energy compensation off): 0.9994 of the reference's light, 90th-percentile pixel error 3.4 % (a coat-free control 1.0033 and 2.3 %); the coat adds its reflection; the forward path within 3 % of the visibility path (the paths' specular antialiasing estimates the normals' variance differently; without it they agree within 1 %). The comparison fails with the base not attenuated by the coat (1.047) or the coat's sampling density doubled (1.097). Cook: a coat-free file writes no coat; an instance overrides the weight and takes its parent's roughness.

## Implemented (slice 3a: derived cooked assets, 2026-12-09)

- **Cooker:** a processor's output may carry **derived assets** besides its main one: assets generated from the same source, such as the textures a stack material bakes (slice 3b) or a mesh's bake set (slice 5). Each is a regular cooked asset with its own manifest entry, file and kind, so the runtime loads and streams it like any other and nothing at runtime knows where it came from. Its logical name is `<source>~<suffix>` (`~` is now reserved in asset names) and its GUID is a name-based GUID of the source's GUID and the suffix (BLAKE3, version 8 layout), so both stay the same from cook to cook and cooked references to it survive recooks. The cook database records each one's file and hash with its source: a source is up to date only while all its outputs are intact, a missing derived file recooks the source, and a derived asset the source stops generating is pruned. Worker processes send derived outputs as extra frames after the main one.
- **Editor builds:** cooking a source on the fly returns its derived assets too, and the editor's content keeps them by GUID until they are asked for (the source is always loaded first, since it references them). Hot reload of a derived asset when its source changes is left to slice 3b, the first processor that derives anything.
- **Verified:** cook tests (`tools/cook/src/tests.rs`): derived assets are listed under their GUIDs, names and kinds, nothing recooks when nothing changed, a deleted derived file recooks its source, a dropped one is pruned and the incremental output matches a clean cook; the GUID is pinned; bad and duplicate suffixes and `~` in a source name are refused; an on-the-fly cook returns the same derived bytes as the project cook. The worker response round-trips derived frames (`executor.rs`). The up-to-date test fails with derived outputs left out of the intact check.

## Implemented (slice 3b: baked layer stacks, 2026-12-09)

- **The recipe:** `.fmat` takes an optional `layers` list. The material's own values and textures are the stack's base (the one-layer upgrade, with no change to existing files: the schema stays at version 1 and a file without `layers` cooks exactly as before). Each layer has:
  - **a source:** `fill` (constant values, occlusion and emission included) or `texture_set` (factors times textures, as a material's own are, tiled by a `transform` of scale and offset);
  - **a mask:** inputs combined in order onto a mask that starts at 1 (multiply by default, or add, subtract, max, min). An input is a channel of a linear texture (optionally inverted, remapped by a `range`; equal ends make a hard threshold, and it can be tiled), the source's own alpha, or a constant;
  - **an opacity**, which scales the mask;
  - **a blend per channel:** normal, multiply, add, subtract, screen, overlay, darken, lighten or pass-through, for base colour (RGB; alpha stays the material's), metallic, roughness, occlusion and emission. Normals combine by reoriented normal mapping by default (the layer's detail follows the shape below), or replace, or pass through.

  ```json
  "layers": [
    { "name": "Moss",
      "source": { "type": "texture_set", "base_color": [1, 1, 1, 1], "metallic": 0, "roughness": 1,
                  "textures": { "base_color": { "texture": "…", "uv": 0 } },
                  "transform": { "scale": [4, 4], "offset": [0, 0] } },
      "mask": [ { "type": "texture", "texture": "…", "channel": "g", "range": [0.4, 0.6] } ],
      "blend": { "normal": "replace" } }
  ],
  "bake_size": [2048, 2048]
  ```
- **`fe_material`** (new crate, tools only) holds the model and the CPU evaluator: bilinear, wrapping samples of full-resolution images in linear light, the blends, masks and RNM, and a bake over UV 0 to 1 split across threads. It is plain `f32` arithmetic per texel, so a bake does not depend on the thread count or the machine. The cooker resolves a file into its model; the HLSL node library and the GPU compose program (slice 3c) will be held to the same results.
- **The bake:** the material processor reads and decodes every texture the stack uses (all tracked inputs, so editing one recooks the material) and bakes the stack at `bake_size`, or by default at the size of the largest texture it reads times its tiling (at most 4096; 4 if it reads none). It writes the result as derived textures of the material (slice 3a): `base_color`, `orm` (occlusion, roughness, metallic), `normal` if the stack reads a normal map, and `emissive`, divided by its peak, if it emits. The cooked material binds them with identity factors, its emissive factor the peak, and the orm texture to the occlusion slot as well when the stack has occlusion. The textures encode through the DDC under a key of their texels, so an unchanged bake is never encoded twice. An instance of a stack material bakes the stack with its overrides into textures of its own.
- **Not yet:** specular and height textures in a stack, texture coordinate set 1, mip-aware sampling of tiled textures (the bake reads level 0, so a layer tiled far beyond the bake size aliases), virtual-texture output (slice 3d) and an editor panel for the stack (slice 3e, done: the Stack panel).
- **Editor builds:** cooking a material on the fly keeps its baked textures, and hot reload follows them. When a material changes, or anything it reads (a texture of its stack; an instance's parent), the watch drops its baked textures and reports them, and loading one bakes the material again. Textures reload before materials, so a reloaded texture cannot be stale.
- **Verified:** `fe_material` unit tests (sampling at texel centres and wrapping; every blend formula and mixing by coverage; RNM keeps either side when the other is flat; hidden, half and full layers; pass-through channels and the base's alpha; masks: inversion, ranges, hard thresholds and every combine; source alpha; texture sets with tiling; bakes identical on 1, 4 and 64 threads). Cook tests (`imported_tests.rs`): half red over the base gives linear (0.6, 0.2, 0.3) in every texel of the baked base colour and halfway roughness and metallic in the orm texture, bound with identity factors; nothing recooks when nothing changed and an incremental cook matches a clean one; a tiled texture set with a normal map and a mask texture plus an emitting, occluding fill bake all four textures at the default size (32 for a 16-texel normal map tiled twice), with the peak emission as the factor and the orm texture in both slots; a new image for either texture rebakes; an instance bakes its own (half red over its yellow); a colour texture as a mask, set 1 and a backwards range are refused. Content test (`fe_game`, editor): a stack material's baked texture loads after the material, an edit reports it, and the next load bakes again; it fails with the watch's invalidation removed.

## Implemented (slice 3c: the compose kernel, 2026-12-09)

- **The compose program** (`fe_material::program`): a stack encoded as flat `u32` words with fixed-size records (a header, the base source, one record per layer with its opacity, blends and mask range, then the mask inputs), floats as their bits, and a table of the images its texture slots name (an image used twice is one slot). It holds no file names or GUIDs, so slice 4 can store it in a cooked material and bind the slots to whatever textures are streamed in.
- **The node library** (`Engine/Shaders/MaterialNodes.hlsli`): the stack's operations in HLSL, one function per counterpart in `fe_material` (the reference): the bilinear, wrapping sample of a float texture by `Load` at full resolution, the nine blends, reoriented normal mapping, the texture-set source, mask coverage and the stack's evaluation.
- **The kernel** (`Engine/Shaders/Compose.hlsl`, entry `compose`, root constants `ComposeParams`): evaluates the program at a rectangle of texels of an image over UV 0 to 1 and writes base colour, orm, normal and emission into four RGBA float UAVs at a destination offset, which is what a virtual-texture tile needs in slice 4. Every thread reads the same program, so the interpreter's branches do not diverge.
- **Departure from the design:** the design compiles each material into its own compute shader. For stacks alone an interpreter over the program is enough (one pipeline, no per-material compiles, edits upload words). Generated code comes with the expression graph (slice 6), whose nodes call the same library.
- **Not yet:** the cooker still bakes on the CPU (deterministic on every machine, WARP-free); the kernel has no caller outside the tests until slice 4. Inputs are float textures: composing from block-compressed, streamed textures (and sampling them through the virtual-texture page table) is slice 4's.
- **Verified:** GPU tests (`tools/gpu_tests/tests/compose.rs`, WARP, and on the RTX 5060 Ti with `FE_TEST_GPU=hardware`): a 13×9 compose of a stack using both sources, all nine blends, all three normal modes, every mask input and combine, inverted and remapped channels, tiling with offsets, a hard threshold and unbounded emission matches the CPU bake within 1e-4 (relative above 1) in every channel; four uneven tiles compose the same texels bit for bit; a stack without textures composes its fills. Breaking the overlay formula, RNM or the mask range in the HLSL fails the comparison by 0.3 to 0.4. A unit test pins the program's layout and slot sharing.

## Implemented (slice 3d, first part: noise and height blends, 2026-12-09)

- **Noise masks:** a mask input `noise` of kind `gradient` (Perlin-style, the default), `value` or `cellular` (the distance to the nearest scattered point, Worley F1), `period` cells across UV 0 to 1 each way (1 to 1024, default 4), `octaves` (1 to 8) each at double the frequency and `gain` times the amplitude, a `seed`, then inverted and remapped by `range` as a texture channel is. The lattice wraps at the period, so the noise repeats exactly once per UV unit and a baked texture tiles without a seam. It is integer hashing and polynomials only (eight fixed gradient directions, the quintic fade; cellular takes one square root), so the HLSL computes the same values as the CPU.

  ```json
  "mask": [ { "type": "noise", "kind": "cellular", "period": [8, 8], "octaves": 2, "range": [0.3, 0.5] } ]
  ```
- **Height:** every source has a height (0 to 1) that the stack carries like its other channels: a fill's `height` (default 0), a texture set's height texture times its `height_scale` (default 1; 0 without a height texture), and the material's own height texture for the base. Height textures are now allowed in a stack (specular still is not). A layer's `blend.height` says how its height meets the height below (normal by default). The height is not baked: nothing renders it yet.
- **Height blends:** a mask input `height_blend` shows the layer where it stands above the stack below: ½ where the layer's height plus `offset` (-1 to 1) equals the height below, reaching 1 (or 0) `0.5 / contrast` above (or below) it (`contrast` default 8, at most 1000). Moss settles in the low parts of a height-mapped stone this way, and a raised offset climbs higher.
- **The program** is version 2: a source record carries its height (a texture set's scale) and height texture slot in its two spare words, a layer record its height blend, and mask records the two new kinds (noise packs its kind, octaves, period, gain and seed into the texture input's words). The node library has the same noise and height functions as `fe_material`.
- **Verified:** `fe_material` unit tests (each noise kind stays in [0, 1], repeats when UV moves by whole units, is continuous across the wrap and across cell edges, varies by place and seed and changes with octaves; gradient noise is ½ on the lattice and value noise its hash there; a height blend shows a layer over the low side of a height map and not the high side, the height follows the layer, an offset raises it over the high side, a texture set without a height texture stands at 0; the program layout of heights, noise and height blends). The GPU compose test now has every noise kind, height blends against a height-mapped base and the height blend modes, still within 1e-4 on WARP and the RTX 5060 Ti; changing a noise hash constant, the gradient scale, the octave frequency step, the sign of the height offset or the word the height blend mode is read from fails it. Cook tests: a 6×6 bake of a fill at height ½ height-blended over a height map low on the left and high on the right is the fill on the left three columns and the base on the right, texel for texel; a cellular noise mask leaves both the layer and the base in the bake, the same on a clean cook; out-of-range periods and octaves, a zero contrast and a specular texture are refused; a noise or height-blend mask written with only its type takes the defaults and writes them back out.

## Implemented (slice 3d, second part: hex tiling and virtual bakes, 2026-12-09)

- **Hex tiling** (after Mikkelsen, "Practical Real-Time Hex-Tiling", JCGT 2022): a texture set's optional `hex` blends each point from three reads of its textures, one per corner of the lattice triangle the point falls in, each read shifted and (with `rotate`, the default) turned by its corner's hash, with the corners' barycentric weights raised to `sharpness` (1 to 16, default 4) and normalized. Normal maps are turned back into the surface's frame per read before the three are blended and renormalized. `cells` (1 to 1024 each way, default 4) is lattice cells per UV unit of the material.

  ```json
  "source": { "type": "texture_set", "…": "…", "transform": { "scale": [6, 6], "offset": [0, 0] },
              "hex": { "cells": [8, 8], "sharpness": 6 } }
  ```
- **Departure from Mikkelsen:** the lattice is the square grid split along a diagonal (a sheared hex grid, each corner with six neighbours) instead of an equilateral one, because an equilateral grid cannot repeat across a square, and this one wraps at `cells` so the baked texture still tiles. Rotations are sixteenths of a turn from a fixed table, so the GPU uses the same sines and cosines as the CPU. Weights are plain barycentrics (no luminance-weighted blending), so three reads of a high-contrast texture blend toward grey between corners; a higher sharpness keeps the transitions narrow.
- **Virtual bakes:** `bake_virtual` on a stack material cooks every baked texture as a virtual texture (tiled, streamed by feedback). The size must be square, a power of two and at least 256; by default it is the largest side the stack reads rounded up to one. The baked textures share a size, so they stream as one stack of the material's (M5.5), and the runtime samples them through its virtual-texture path with no change. Editor builds cook them on the fly with their tiles in the texture's bytes.
- **The program** is version 3: a source record is 32 words, the hex settings (`cells`, `sharpness`, `rotate`, `seed`; 0 cells for none) after the height words, and the layer record's words are named from the end of its source in the node library.
- **Verified:** `fe_material` unit tests (the three weights sum to 1 and the reads repeat a whole UV unit on; a corner reads alone; rotations off and varying; the hexed set is continuous across the triangles' diagonals, the cells' edges and the wrap; near a corner a cosine height ramp's normal points down the slope as the turned texture lays it out, which fails with the normal turned the wrong way; the rotation table is sixteenths of a turn). The GPU compose test adds a rotated hex set with a normal map and an unrotated one at sharpness 1, and a 48×48 compose over 16×16 cells that uses all sixteen rotations (checked on the CPU), within 1e-4 on WARP and the RTX 5060 Ti; a wrong unrotation sign, offset hash, rotation index, weight power, dropped transform offset or one wrong table entry fails it. Cook tests: a virtual bake defaults to 256 (for a 16-texel normal map tiled twice) with all three textures virtual; 300² and 256×512 and a virtual bake without layers are refused; a hexed set bakes differently from plain tiling and the same on a clean cook; zero cells and sharpness 17 are refused; `"hex": {}` takes the defaults. Content test (`fe_game`, editor): a virtual bake loaded on the fly carries its tile section.

## Implemented (slice 3e, first part: the calibrated library, 2026-12-09)

- **The library** (`Engine/Materials/Library`, engine content, so every project has it): 19 presets, plain materials of measured values. Base colour (linear sRGB) and metalness come from the [physicallybased.info](https://physicallybased.info) database: the metals aluminium, brass, chromium, copper, gold (its red, 1.059 there, clamped to 1), iron, silver, stainless steel and titanium, and the dielectrics bone, brick, charcoal, concrete, grey card, marble, porcelain, rubber (its tyre), sand and snow. Roughness is the database's for rough dielectrics; where it lists a polished 0 (metals, marble, porcelain) the preset takes a working value (0.1 to 0.5) that an instance can override. No textures yet: grunge comes from the noise masks, and built-in grunge and micro-normal textures are later work.
- **Material sources:** a layer's source can be `material`, another material's own values and textures (a preset, any material without layers, or an instance of one, flattened over its parent), tiled by a `transform` and optionally hex tiled. The bake resolves it into the equivalent texture set, reading the material as a tracked input, so editing a preset rebakes every stack using it. Its shading, coat and alpha are the stack material's. Refused: a material with layers of its own (no nesting yet), the material itself, anything that is not a material.

  ```json
  { "name": "Gold leaf", "source": { "type": "material", "material": "<Engine/Materials/Library/Gold>" },
    "mask": [ { "type": "noise", "kind": "cellular", "period": [6, 6], "range": [0.3, 0.35] } ] }
  ```
- **References through materials:** a processor could resolve only the assets its own file names; it now also resolves what a referenced material or material instance names, transitively. A stack resolves the textures of the materials its layers use, and an instance of a stack material those of its parent's stack (which failed before when the stack read textures).
- **Albedo validation** (`material.albedo`, a warning in `fe validate`): a base colour that no texture multiplies (the material's own, a fill's, an untextured set's) must be within measured ranges: a dielectric's linear luminance between 0.01 and 0.9 (charcoal is about 0.02, fresh snow 0.85), a metal's at least 0.3 (titanium's is about 0.4). Partly metallic values (mask transitions) are not checked; `Validation.toml` sets the ranges. SampleGame's materials and the library pass.
- **Verified:** cook tests (`imported_tests.rs`): a layer using `Mat/Mat` bakes byte for byte as the texture set of its values and textures; editing the material rebakes the stack; an instance with a roughness override stands in for it (the baked roughness follows); a material with layers, the material itself and a texture are refused; an instance of a stack that reads a texture bakes (both fail with references resolved only directly). Validation tests: a white and a pitch-black dielectric, a dark metal and a white fill warn; charcoal, gold, a textured and a half-metallic colour do not; the range is configurable; every library preset is valid, untextured, fully metallic or not, and passes the rule.

## Implemented (slice 3e, second part: MaterialLab, 2026-12-09)

- **The map** (`Maps/MaterialLab`): the LightingLab hall without its 1,000 point lights, with its sample spheres swapped by per-placement overrides (slice 1c). The metal row shows six library presets (gold, copper, brass, aluminium, iron, chromium); the back row shows six stack materials from `Materials/Stacks`; the brick wall is a seventh stack. SampleGame dollies the camera along the rows and back (`material_lab_camera`: a 4-second hold at each end, 20 seconds in all).
- **The stacks**, one per feature of slice 3:
  - `RustedIron`: rust in gradient noise over the iron preset's values, with pits in cellular noise.
  - `GoldLeaf`: the Gold preset as a material source over concrete, masked by cellular and gradient noise.
  - `HexBricks`: the brick material as a source, hex tiled without rotation.
  - `PaintedSteel`: chipped blue paint in value noise over stainless steel, with the normal passed through.
  - `SnowAndStone`: snow over stones by a height blend, broken up by noise.
  - `VeinedMarble`: veins as a band of gradient noise, two masks combined by `min`.
  - `MossyBricks`: moss in gradient noise over the bricks, for the wall.

  All are within the albedo ranges (`fe validate`: no warnings).
- **Verified:** the `materiallab` golden at tick 30, on one WARP core (with all cores the virtual shadow map pages differ from run to run). Its editor-standalone/packaged parity limit is FLIP 0.002 (`parity_flip_mean`), not 0.001. The two builds cook byte-identical content (checked with `fe-cook cook --config editor`), but their frames differ by half-float steps across the whole image; LightingLab shows the same at tick 2 (FLIP 0.0015), together with different virtual texture requests. This is an open item in [STATUS.md](../STATUS.md). SampleGame has a unit test for the camera's holds and dolly.

## Implemented (slice 3e, third part: the Stack panel, 2026-12-09)

- **The panel:** a material with layers shows a Stack panel above its properties, in its tab and in Details. The material's colour is at the top. Below it, one row per layer, top layer first, with the base last. Each row has three thumbnails (the stack up to that layer, the layer's source alone, and where it shows: its mask with opacity included, as grey), its name, its source kind, its mask count and its opacity. Up and down reorder the layers as one undoable edit. A layer's name selects it in the properties and scrolls to it.
- **Thumbnails are the bake's:**
  - `Stack::previews` (`fe_material`) evaluates the stack once per texel, as `Stack::bake` does, and keeps each layer's source, coverage and running result.
  - `fe_cook::material_previews` resolves material sources and reads textures with the bake's own code (`material_bake::previews`), from the document's value. It works on unsaved edits too, since references resolve from the value rather than the file on disk.
  - Its session does not refuse duplicate GUIDs elsewhere in the project, which would stop a cook (`Session::lenient`).
  - Base colour only for now, at 96 texels, in sRGB.
- **Off the UI thread:**
  - The UI asks with `material_previews {doc, key, size}` once edits have settled for 200 ms.
  - The session keeps the latest ask per document. The host bakes it on a worker thread from the document as it stands (`editor/app/src/previews.rs`), one bake per document at a time; a newer ask replaces one still waiting.
  - The answer is a `material_previews` event with PNG data URLs, or the stack's error, which the panel shows in red.
  - Ask keys rise across panels, so a tab and Details showing one material both take the newest answer.
- **Verified:**
  - `fe_material`: each layer's source, coverage (noise varying within opacity, a constant quarter) and running result. The last layer's result is the bake's colour; the first's is the bake of the stack without the second layer.
  - `fe_cook`: an unsaved stack with a material layer previews the same as the texture set the bake resolves it to; a duplicate GUID elsewhere does not stop it; a missing material is the bake's error.
  - `fe_editor`: thumbnails are sRGB PNGs of the linear colour; a document's bakes run one at a time and the latest waiting ask wins.
  - IPC: only the latest ask per document is queued; non-materials and sizes out of range are refused; the answer carries the key and the error.
  - `fe-editor --auto` opens `RustedIron.fmat`, waits for Pits over Rust over the base with all eight thumbnails, moves Rust up (the model's order follows and the panel rebakes), undoes, and shows Pits (selected in the properties).
- **Not yet:** the other channels (roughness, metallic, normal, height) as thumbnails, dragging rows to reorder, adding and removing layers from the panel (the properties below do it), the live cost against the budget and the preview viewport (slice 4).

## Implemented (slice 4, first part: composed tiles in the renderer, 2026-12-09)

- **Composed stacks** (`fe_render`):
  - `Scene::add_composed_stack(size, program)` adds a stack whose tiles the GPU composes. The program is the compose program's words plus the scene's regular textures its slots name.
  - It returns four virtual textures: base colour, ORM, normal and emission. `ComposedStack::textures` puts them in a material's slots, and the factors stay as the material sets them.
  - `Scene::set_compose_program` replaces the program, which is how live edits will arrive.
  - The renderer needs the kernel: `enable_compose(Engine/Shaders/Compose)`. Without it a composed stack draws nothing.
- **Their own pool** (`vtex`, `vtex_stream`):
  - Composed tiles go into four RGBA16F atlases, one per layer, with their own slots: 32 MiB per layer by default, 15 × 15 slots, set with `set_compose_cache`. Cooked atlases keep theirs.
  - The streamer has a slot pool for each kind. A composed stack's tiles queue for composing instead of reading, coarsest first, and `TileStreamer::compose` hands out at most 32 a frame. Eviction is the same LRU, within the pool.
- **The `vt-compose` command list:**
  - Each frame's composes are one command list, submitted before the frame's, like tile uploads. It is one 17 × 17-group dispatch per tile, over its 136 texels with the 4-texel border.
  - The border wraps: the kernel now takes texels modulo the image size.
  - The tail (the levels that fit one tile) is a regular RGBA16F texture per layer, composed whole, mip by mip, when the program arrives.
- **Levels read matching mips:** each texture read takes the source mip whose texel spacing first reaches the output texel's (scaled by the source's tiling), so coarse levels do not alias. A texture of one mip, as the CPU bake reads, reads as before, and the slice 3 GPU tests still match the bake.
- **Encoded as materials sample them:** with `COMPOSE_ENCODE` the kernel writes the normal's XY as a normal map stores them, so the shading paths treat a composed stack like any texture set.
- **Generations:**
  - A new program recomposes the tail at once and bumps the stack's generation. That marks its resident tiles stale; they keep drawing.
  - A request that finds a stale tile queues it again, and it is recomposed in its own slot (the page table does not change). Only what views ask for recomposes.
  - `VtStats` counts `composes` and `stale`. A stale requested tile counts as missing, so `settled` means current.
- **Verified:**
  - Unit (`vtex_stream`): composed tiles take their own pool, compose coarsest first within the budget and never read; nothing queues before the program arrives; a new generation recomposes only requested tiles, in their slots, once even when asked twice; page entries stay valid through 300 frames of random requests, generations and evictions over a read stack and two composed ones.
  - GPU (`vtex.rs`, WARP): on both scene paths, a composed stack of a 1024² texture renders like the texture itself, within the M5.2 parity limits (close up: mean 0.02, worst 1 code). It counts 84 tiles in 225 slots, composes 20 for the views and reads none. After a live edit to half the base colour, the views recompose their 20 tiles and match the texture under a half base colour factor.
- **Not yet:** cooked materials choosing composed (`auto`, `cooked`, `composed`) and the game loading the kernel (next part); live edits from the editor; the material panel and preview; composing from virtual (streamed) source textures, since program slots must name regular textures.

## Implemented (slice 4, second part: composed materials in the game, 2026-12-09)

- **`compose` on `.fmat`:** `auto` (the default), `cooked` or `composed`, for materials with layers.
  - `composed` cooks no textures. The cooked material (format 4) carries a `ComposedStack`: the size, the compose program and the textures its slots read, with identity factors.
  - The size is `bake_size` (square and a power of two) or the largest side the stack reads, rounded up to a power of two between 256 and 4096. `bake_virtual` does not apply.
  - The program's textures must not be virtual (the kernel reads them whole), and the cooker refuses one that is.
  - `auto` still bakes when cooked. The editor composing it, so edits are live, is the next part.
- **Cooked textures read back as the bake reads images:**
  - A program texture table entry carries read flags beside its SRV index. `MAT_TEXTURE_NORMAL_MAP` turns a BC5 normal map's X and Y back into the unit vector. `MAT_TEXTURE_GRAY` spreads a one-channel BC4 image's R to G and B.
  - The cooker sets them from each texture's usage (`ComposeRead`). The CPU bake reads the source images in the same terms.
- **The game:**
  - Placement adds a composed material's textures regular, one stack per material, and binds the stack's layers in its slots.
  - On hot reload, a material of the same size keeps its stack and takes the new program, so the renderer recomposes only what views show. A changed source texture is added again and the stack reads the new one. Another size makes another stack.
  - The game, editor views and shader hot reload load `Engine/Shaders/Compose`.
- **Verified:**
  - Cook (`fe_cook`): a composed stack cooks its program with three slots (colour as read, normal map, gray), no derived textures, identity factors, size 256 by default and 512 as asked. Non-square sizes, `bake_virtual`, virtual sources and `compose` without layers are refused. `cooked` bakes as before.
  - `fe_game` placement: a composed material adds its source and the stack's four layers. A same-size edit changes the program of the same stack, with the material's textures unchanged. A source texture edit gives the program the new texture. A new size makes a new stack.
  - GPU (`compose.rs`, WARP): a normal map stored as BC5 stores it and a gray image stored in R alone, read with their flags, compose as the CPU bake of the original images within 1e-4.
  - By hand on the RTX 5060 Ti, MaterialLab with HexBricks switched to `composed`: the frame matches the baked one by eye, and the stack's 84 page entries all point at composed tiles (levels 1 and 2, 10 slots) at tick 30. The HexBricks change was reverted, since goldens use the baked stacks.
- **Not yet:** a golden or map that uses a composed stack; the editor composing `auto` stacks and live edits; the panel and preview.

## Work breakdown

Each slice ends with its exit test and, where it touches shading speed, an `fe perf` A/B.

1. **Instances as data.** (a) ✅ The material table (rows and parameter blocks), runtime instances with overrides, uploads of the changed span only; no visual change. (b) ✅ `.fmi` instance assets: cook, editor, hot reload. (c) ✅ Per-placement material overrides, so a map can use an instance without editing the mesh. `.fmat` v2 with the one-layer upgrade moves to slice 3, where layers first mean something.
2. **Classification and bins.** (a) ✅ `vis-classify` and indirect shading per bin (background and `standard`), measured against the uber-shader; bins only when materials use more than one program. (b) ✅ `unlit`. (c) ✅ `standard-coat` (the coat lobe).
3. **Cooked stacks.** (a) ✅ Derived cooked assets: one source cooks to several assets with stable GUIDs. (b) ✅ `fe_material`'s recipe model and a CPU evaluator; `.fmat` `layers` (fill and texture-set sources, masks, blends, normals blended by reoriented normal mapping) over the material's own values; the material processor bakes a stack into derived textures that the cooked material references. (c) ✅ The HLSL node library and the GPU compose program, matched against the CPU evaluator. (d) ✅ Noise masks, height blends, hex tiling and cooked virtual-texture output. (e) ✅ The calibrated library (material sources, albedo validation), the MaterialLab map of presets and stacks, and the editor's Stack panel with baked thumbnails.
4. **Composed tiles.** (a) ✅ The `vt-compose` pass, compose scheduling in the streamer, uncompressed composed atlases, generation-based invalidation. (b) ✅ Cooked materials in compose mode and the runtime wiring. (c) Live edits in the editor. (d) The material editor panel and preview.
5. **Mesh bakes and generator masks.** Bake sets from the virtual geometry source, unique UVs, (material, mesh) composition, smart materials.
6. **The expression graph and live programs.** Typed nodes, domain inference, codegen of `evaluate_material`, live budgets, masked alpha functions.
7. **Graph editor UI.**
8. **Terrain and decals** composed through the same pass (with terrain M8).

## Open questions

- **Unique UVs:** generate UV1 at import (xatlas-style) for every mesh whose UV0 overlaps, or only for meshes used with mesh-dependent materials? And is object-space triplanar an acceptable fallback for masks?
- **Composed tile compression:** encode BC7/BC5 on the GPU after composition (memory ×4 smaller, extra compute per tile), or keep composed atlases uncompressed and small? Decide from the memory measurements in slice 4. Slice 4a stores RGBA16F: 4 layers × 32 MiB for 225 tiles; BC7 would hold 8× the tiles in the same memory.
- **Determinism:** compose programs must give the same texels on WARP and on hardware for golden images; floating-point differences in noise may need integer hashing throughout.
- **Instance memory:** a cap or a warning when composed-parameter overrides create many virtual textures?
- **Bin cap:** what happens past 32 programs: refuse at cook, or fold the extras into an uber-bin that switches on program id?
- **Live derivatives:** is refusing derivative-needing live nodes too strict for effects artists want (live parallax from a live height)? Neighbour re-evaluation in `vis-shade` would cost the live part three times.
- **Displacement:** composed height is available; tessellated or VG-level displacement is a separate feature.
