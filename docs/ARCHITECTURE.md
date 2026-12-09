# Architecture Overview

This document describes how the engine is put together. Individual systems are covered in [features/](features/README.md), and the reasons behind each choice are recorded in [DECISIONS.md](DECISIONS.md).

## Guiding principles

1. **Data-oriented and GPU-driven.** The CPU prepares data and the GPU decides what to draw: culling, LOD selection and draw generation all run on the GPU.
2. **Strict layering.** The runtime never depends on the editor or the cooker. The editor and cooker depend on the runtime.
3. **Three data states.** Source assets → intermediate (editor) data → cooked (platform) data. Only cooked data ships.
4. **Determinism where it is cheap.** Cooking is deterministic and content-addressed. Simulation is fixed-step.
5. **Platform code is isolated.** All OS and graphics API specifics sit behind traits, so NDA console code can live in separate repositories.
6. **Everything is testable headless.** Every system can run without a window, and where possible without a GPU (see [TESTING.md](TESTING.md)).
6b. **Three run modes, tested from day one** (D-019, [build-targets.md](features/build-targets.md)):
    - PIE (in the editor).
    - Editor-standalone: an editor-build client with its own window, using uncooked data cooked on demand.
    - Packaged standalone: runtime code only, staged cooked data.
    Editor-standalone and packaged run on every merge from M1, against the [SampleGame](../projects/SampleGame/README.md) project.
6c. **Networking-ready from day one.** Simulation is separate from presentation. Input arrives as per-tick commands, time comes from ticks, identity is stable, components are classified for replication, and systems declare where they run. Implementation comes in M13 (D-021, [networking.md](features/networking.md)).
6d. **Agent-controllable from day one.** Every run mode hosts an MCP server. Agents and tests drive the engine with real input and observe it through captures and state queries (D-020, [agent-control-mcp.md](features/agent-control-mcp.md)).
7. **Rust for anything that ships or is performance-critical; Python for glue.** Heavy asset processing (mesh clustering, texture compression) is Rust, exposed to Python through PyO3 when scripting needs it. The only other language is TypeScript, and only for the editor UI frontend (D-007).

## Layer diagram

```
┌────────────────────────────────────────────────────────────────────────┐
│ Applications:  SampleGame / games   fe-editor   fe-cook (CLI)   samples│
│ Agent control: fe_mcp server (in every non-shipping process) ◀── fe-mcp│
├────────────────────────────────────────────────────────────────────────┤
│ Editor layer:  editor UI · undo/redo · asset browser · world editing   │  (editor only)
│ Tool layer:    importers · asset processors · cooker · DDC             │  (editor + cooker)
├────────────────────────────────────────────────────────────────────────┤
│ Gameplay:      ECS/world · gameplay framework · physics · anim · audio │
│ Rendering:     renderer · virtual geometry · virtual texturing · GI    │
│                · lighting & shadows · render graph · GPU scene         │
│ World:         world partition · streaming · HLOD · terrain            │
│ Content:       runtime asset registry · package loader · runtime I/O   │
├────────────────────────────────────────────────────────────────────────┤
│ RHI:           fe_rhi (traits) → d3d12 | vulkan | metal | console(*)   │
│ Platform:      fe_platform (traits) → win64 | linux | macos | console(*)│
│ Core:          memory · jobs · math · containers · logging · profiling │
│                · reflection · serialization · config/cvars             │
└────────────────────────────────────────────────────────────────────────┘
(*) console backends live in separate private repositories
```

## Proposed repository layout

```
FatEngine/
├─ Cargo.toml                # workspace
├─ rust-toolchain.toml
├─ engine/                   # runtime crates (ship in the game)
│  ├─ core/        fe_core        memory, jobs, containers, logging, cvars
│  ├─ math/        fe_math        glam re-exports, bounds, frustum, camera (M2.7); f64 world types (D-014)
│  ├─ reflect/     fe_reflect     #[derive(Reflect)]: descriptions of types' JSON form (D-029)
│  ├─ platform/    fe_platform    traits + win64 backend (others behind features)
│  ├─ rhi/         fe_rhi         RHI traits and common types
│  ├─ rhi_d3d12/   fe_rhi_d3d12
│  ├─ rhi_vulkan/  fe_rhi_vulkan  (M12)
│  ├─ io/          fe_io          asset loading (async handles), sources, package reader, I/O scheduler
│  ├─ asset/       fe_asset       runtime asset types: GUIDs, cooked formats, content manifest
│  ├─ render/      fe_render      render graph, GPU scene, materials, post
│  ├─ vgeo/        fe_vgeo        virtual geometry runtime
│  ├─ vtex/        fe_vtex        virtual texturing runtime
│  ├─ gi/          fe_gi          global illumination
│  ├─ world/       fe_world       ECS world, partition, streaming, HLOD
│  ├─ physics/     fe_physics     rigid bodies, queries, rollback state (the API game code uses)
│  ├─ physics_jolt/ fe_physics_jolt Jolt (third_party/jolt) behind our C layer (D-011)
│  ├─ anim/        fe_anim
│  ├─ audio/       fe_audio
│  ├─ automation/  fe_automation  agent/test capabilities: input injection, capture, queries
│  ├─ mcp/         fe_mcp         in-process MCP server (rmcp), feature `automation`
│  └─ game/        fe_game        app framework, main loop, run modes
├─ shaders/                  # shader sources (shared struct defs generated)
├─ tools/
│  ├─ cook/        fe_cook        cooker CLI + asset processors (Rust)
│  ├─ import/      fe_import      importers (glTF, FBX via ufbx, images)
│  ├─ ddc/         fe_ddc         derived data cache
│  ├─ material/    fe_material    material recipes: layer stack model, CPU evaluator (D-031)
│  ├─ py_bindings/ fe_py          PyO3 bindings to tool crates
│  └─ py/          fetools        Python package: `fe` CLI, fe-mcp broker, CI, test reports
├─ editor/
│  ├─ app/         fe_editor      editor executable, UI host, viewport compositing
│  ├─ model/       fe_editor_model documents, commands, undo, scripting API
│  ├─ ipc/         fe_editor_ipc  messages, session, state mirror + TypeScript codegen
│  ├─ schema/      (generated)    assets.d.ts, assets.schema.json, ipc.d.ts (D-029)
│  └─ ui/          (TypeScript)   React + Vite frontend; src/ipc: IPC client + state mirror
├─ projects/
│  └─ SampleGame/            # dummy game project: own workspace, uses public engine API,
│                            # tested in editor + standalone mode (D-019)
├─ samples/                  # small engine feature samples
├─ tests/                    # cross-crate integration, golden references, perf baselines
└─ docs/
```

## Data flow: content pipeline

```
 DCC tools (Blender, Maya, Houdini, Substance, Photoshop)
        │  .gltf/.fbx/.usd/.png/.exr/.psd
        ▼
 ┌─────────────┐  import   ┌────────────────────────┐  cook (per platform)  ┌──────────────────┐
 │ Source files │ ───────▶ │ Intermediate assets     │ ───────────────────▶ │ Cooked packages   │
 │ (source ctl) │          │ text metadata + binary  │   DDC (content-      │ binary, aligned,  │
 └─────────────┘          │ bulk sidecars, GUID refs │   addressed cache)   │ compressed, mmap  │
                          │ edited by fe-editor      │                      │ loaded by runtime │
                          └────────────────────────┘                      └──────────────────┘
```

See [asset-pipeline.md](features/asset-pipeline.md) and [runtime-io-and-packaging.md](features/runtime-io-and-packaging.md).

## Frame structure (runtime)

```
Frame N (main/game thread)          Frame N-1 (render thread)         GPU (N-2)
───────────────────────────         ─────────────────────────         ─────────
input → simulation (fixed step) →   build render graph from           execute
streaming decisions → extract       extracted snapshot → record
render snapshot (immutable)         command lists in parallel jobs
```

- **Pipelining:** game → render → GPU, with up to two frames in flight. The render thread only reads the extracted snapshot, so no locks are needed against the simulation.
- **Jobs:** a single work-stealing job system (see [core.md](features/core.md)) is used by every system. There are no ad-hoc threads, except for I/O and platform threads.
- **GPU timeline per frame:** GPU scene update → instance and cluster culling → visibility buffer raster → VT feedback / VSM page marking → material shading → lighting + shadows → GI → translucency → post / upscaling → UI. See [renderer.md](features/renderer.md).

## Coordinate system and units

- Right-handed, **Y-up**, 1 unit = 1 meter, forward = −Z. _(Proposed: confirm in D-016.)_
- World positions are `f64` (`DVec3`). Rendering is camera-relative in `f32`. See [world-streaming.md](features/world-streaming.md).
- Reverse-Z with an infinite far plane for all perspective projections.

## Cross-cutting concerns

| Concern | Approach |
|---|---|
| Reflection & serialization | serde reads and writes values (canonical JSON for intermediate data, D-008). `#[derive(Reflect)]` in `fe_reflect` describes the JSON form (fields, variants, docs, editor hints) for the editor inspector, the generated TypeScript, validation and later Python bindings (D-029) |
| Errors | `thiserror` in libraries and `anyhow` in tools/apps. Runtime panics are reserved for programmer errors |
| `unsafe` | Allowed in core, RHI, platform and I/O crates only. Every `unsafe` block needs a `// SAFETY:` comment. Higher-level crates use `#![forbid(unsafe_code)]` where feasible |
| Profiling | Tracy (CPU zones + GPU timestamps), PIX markers on Win64 |
| Config | Layered config (default → platform → project → user → command line) and runtime console variables (cvars) |
| Versioning | Every serialized format carries a schema version and has migration code paths, which are tested (see TESTING.md) |
