# Decision Log

Short architecture decision records. Each entry is **Accepted**, **Proposed** (a recommendation waiting for sign-off) or **Open** (options are listed, but no recommendation is final yet). To change an accepted decision, add a new entry that supersedes it.

---

## D-001: Rust for runtime, editor and cooker; Python for tooling — **Accepted**
- The runtime, editor, cooker and asset processors are written in Rust. Python handles build/CI orchestration, test reporting, DCC plugins, batch scripting and editor automation.
- Python never ships in the game runtime.
- Performance-critical processing stays in Rust and is exposed to Python through PyO3 (`fe_py`).
- Amended by D-007: the editor **UI frontend** is TypeScript. TypeScript is limited to `editor/ui`; all editor logic stays in Rust.

## D-002: Win64 / D3D12 is the first platform — **Accepted**
- Vulkan (Linux), Metal (macOS) and console backends come in M12. The RHI is designed with these backends in mind from day one.

## D-003: Minimum hardware baseline is DirectX 12 Ultimate — **Accepted** (2026-11-29)
- D3D12 feature level 12_2, Shader Model 6.6+ (dynamic resource indexing, 64-bit atomics), mesh shaders, DXR 1.1 inline ray queries and sampler feedback (optional use).
- This roughly means NVIDIA Turing (RTX 20) / AMD RDNA2 / Intel Arc and newer. All current-generation consoles meet the equivalent bar.
- **Why:** virtual geometry (64-bit atomics, mesh shaders) and the GI design (hardware RT) both depend on it. Supporting older hardware would double the renderer.
- **Consequence:** no non-RT GI fallback in v1. Low-end machines get a reduced GI tier (see D-009).
- **Addendum (M2.1):** the checked baseline also requires 64-bit atomics on typed **and** descriptor-heap resources (bindless virtual geometry raster), resource binding tier 3, and **Enhanced Barriers** (a driver requirement on qualifying GPUs). `fe gpu` / `fe doctor` report each adapter against it.
  - Observed: an RTX 5060 Ti meets it. A current Intel integrated GPU (FL 12_2, DXR 1.1) is rejected for missing typed 64-bit atomics, so `auto` correctly skips it on hybrid machines.
  - **WARP** (FL 12_1, otherwise complete) is accepted below the baseline, with a warning, only when selected explicitly (`--gpu warp`). It is the test device for CI machines without a GPU and is never picked by `auto`.

## D-004: Custom RHI, not wgpu — **Accepted** (2026-11-29, M2.1)
- A thin, explicit, bindless-first RHI with D3D12, Vulkan and Metal backends.
- **Why:** we need mesh shaders, ray queries, bindless heaps, 64-bit atomics, async compute and console backends. A general-purpose portability layer either doesn't expose these features or adds overhead and validation we don't want.
- Use `gpu-allocator` for memory suballocation and the `windows` crate for D3D12.
- **Dispatch (M2.1):** static, one backend per build. `fe_rhi` holds the backend-neutral types (adapters, capabilities, baseline, errors); `fe_rhi_d3d12` is the D3D12 backend. The renderer selects the backend with a `cfg`-gated type alias, so there are no trait objects on hot paths. A `dyn` test wrapper is added only if a mock backend needs it (render graph tests, M2.6).

## D-005: Shader language — **Accepted** (2026-11-29): HLSL 2021 + DXC through M11; cross-platform language revisited at the start of M12
- **Decision:** engine shaders are HLSL 2021 at Shader Model 6.6, compiled to signed DXIL by DXC from the Windows SDK. This is the shader language and compiler for all D3D12 work (M2–M11), not only bring-up. The cooked format stores DXIL.
- **Evidence (M2.3):**
  - DXC 1.8.2502 compiles everything D-003 requires (SM 6.6 `ResourceDescriptorHeap` bindless, 64-bit atomics, mesh shaders, inline ray queries) to signed DXIL in 15–30 ms per entry point.
  - Compiles are deterministic, so cook-on-the-fly and packaged libraries are byte-identical.
  - Slang (the earlier proposal) also produces DXIL through DXC's `dxcompiler.dll`/`dxil.dll`, so it would add nothing for D3D12.
  - Running the downloaded Slang toolchain was not approved for evaluation, and the project owner chose to stay on HLSL + DXC until M12.
- **Revisit at the start of M12** (Vulkan for Linux, Metal for macOS), before any backend work:
  - (a) Slang for all targets;
  - (b) HLSL with DXC's SPIR-V output plus `metal-shaderconverter` (DXIL → Metal).
  - Criteria: SPIR-V and Metal output quality for the then-existing shaders (virtual geometry raster, GI, materials), compile speed, mesh shader and ray query support per target, and how much source divergence each option needs.
- **Keeping the door open until then:** sources avoid constructs Slang cannot read. `fe_shader` isolates the compiler behind one wrapper (sandbox, includes, DDC keys, cook `Tool` dependency), so another backend is an addition rather than a rewrite.

## D-006: ECS is `bevy_ecs`, used standalone behind the `fe_world` facade — **Accepted** (2026-11-29)
- **Considered:** (a) `bevy_ecs` as a standalone crate; (b) a custom archetype ECS; (c) an actor/component model without ECS.
- **Why (a):** it is mature, fast archetype/sparse-set storage with change detection, queries, events and declared system access, all of it battle-tested. Writing our own would take months and give little in return at this stage.
- **How we use it:**
  - Engine and gameplay code use only the `fe_world` facade, never `bevy_ecs` types directly. The exceptions are `Component`/`Resource` derives, which the facade re-exports.
  - The `bevy_ecs` version is pinned. Upgrades are deliberate tasks.
  - System scheduling: v1 uses its schedule executor. If that conflicts with `fe_core::jobs` (thread oversubscription, priorities), we write a custom executor that runs systems on our job system using the access metadata `bevy_ecs` provides.
- **Revisit if:** upgrade churn costs more than about one week per quarter, or profiling shows that ECS overhead blocks our targets. The facade keeps option (b) open.

## D-007: Editor UI is a web-technology frontend (TypeScript + React) over a Rust editor core — **Accepted** (2026-11-29)
- **Considered:** (a) `egui`; (b) Slint; (c) web UI with the Rust core; (d) Qt.
- **Why (c):** this is the most capable and flexible modern UI stack. It also matches how current professional desktop tools are built (VS Code, Figma, many DCC and game tools):
  - A large component ecosystem: docking layouts, node graph editors (e.g. React Flow) for materials, animation graphs and scripting, virtualized trees and tables for outliners and asset browsers with 100k+ items, curve editors, charts.
  - Professional look and full theming. Accessibility and high-DPI handled by the browser engine.
  - Fast iteration (hot module reload of UI without restarting the editor).
  - Easy to hire for and to extend: tool UIs can be added by technical artists.
  - Future options open up: browser-based remote editing, and multi-user sessions, since the UI already talks to the core over messages.
- **Architecture:**
  - The **Rust editor core** (`fe_editor`) owns everything: documents, commands/undo, asset DB, world, the renderer and Python scripting.
  - The **UI** (`editor/ui`, TypeScript + React + Vite) holds no authoritative state. It sends commands and renders the state the core sends back.
  - IPC: typed messages. TypeScript types are **generated from Rust** (`fe_reflect` → `.d.ts`), so the two sides cannot drift apart. Bulk data (thumbnails, previews) is served through a custom URL scheme (`fe://`).
  - **Viewports** are native D3D12 swapchains rendered by the engine and composited with the web UI. The UI never renders 3D.
- **Costs we accept:** a third language (TypeScript, limited to the UI) and a web toolchain (Node and npm; pnpm was the plan, npm ships with Node) in the editor build. Viewport/UI compositing also needs careful engineering (D-018).
- **Rejected:** egui (fast to build, but limited in widget richness, theming and the polished UX we want); Slint (declarative and good, but a much smaller ecosystem, with no mature docking or node graph components); Qt (professional, but Rust bindings are clumsy and it adds licensing considerations).

## D-019: Three run modes, with packaged and editor-standalone tested from day one — **Accepted** (2026-11-29)
- **PIE** (game inside the editor, M9). **Editor-standalone**: the editor build running the game as a separate client process with its own window and the real startup flow, using uncooked intermediate data cooked on demand. No cook/package step. Available from M1, and from M9 also via the editor's **Play → Standalone** / `fe-editor --game`. **Packaged standalone**: game code only, staged cooked data, isolated from the source tree (M1). See [build-targets.md](features/build-targets.md).
- The packaged build has no editor or tool code (enforced by a dependency firewall check). It is built with a separate Cargo invocation to avoid feature unification.
- A `test` configuration (shipping optimizations + automation hooks) is the basis for packaged CI and the official performance numbers.
- Every runtime integration, GPU, golden, perf and soak test runs in **editor-standalone and packaged** modes (and in PIE from M9) unless marked otherwise. Image parity between modes is itself tested.
- The tests run against **SampleGame** ([projects/SampleGame](../projects/SampleGame/README.md)), a dummy game project in its own Cargo workspace that uses only the public engine API. Each milestone's exit demo is a SampleGame map.

## D-020: MCP is the automation and agent-control protocol, built in from M1 — **Accepted** (2026-11-29)
- Every run mode (editor, editor-standalone, packaged `test`/`development`) hosts an in-process **MCP server** (Rust `rmcp`, Streamable HTTP on localhost with a per-session token). A **`fe-mcp` broker** (Python, stdio) is the single entry point agents register. It builds, launches, attaches to and proxies instances. See [agent-control-mcp.md](features/agent-control-mcp.md).
- Agents control the engine **like a user**: input is injected into the platform input event queue (the real input path), and the editor web UI receives browser-level input. Agents observe through screenshots, UI trees and reflection-based state queries.
- **One protocol for agents and tests.** `fe test` is an MCP client, and agent sessions can be recorded and replayed as regression tests.
- **Safety:** compiled out of shipping builds; permission tiers (observe / interact / edit / destructive); agent edits go through the normal undo stack and are tagged in the logs.
- **Why built in from the start:** retrofitting observability and input injection later is expensive. Building it in now also gives agent-assisted development and testing from the first milestone.

## D-021: Networking-ready from day one; implementation deferred — **Accepted** (2026-11-29)
- Target model: server-authoritative state replication with client-side prediction, using listen and dedicated servers. Implementation in M13.
- **From M1, all code follows the ground rules N1–N11** in [networking.md](features/networking.md), among them:
  - Simulation and presentation are separate.
  - Input reaches the simulation as per-tick input commands.
  - Gameplay uses tick-based time and seeded RNG only.
  - Entity identity is stable.
  - Every component is classified for replication through reflection attributes.
  - Shared gameplay state changes through events/commands.
  - Physics state can be snapshotted and rolled back.
  - Systems declare where they run.
- Every feature doc carries a "Networking & replication" section (see the [template](features/README.md)).
- **Why:** retrofitting replication into a single-player architecture is one of the most expensive rewrites in engine development. These rules cost little now and also improve determinism, replays and testing.

## D-022: Incremental cooking with complete dependency tracking, from the first processor — **Accepted** (2026-11-29)
- **Only what changed is recooked**, plus everything that depends on it, transitively. A clean cook and an incremental cook must give byte-identical output.
- **Tracking is complete by construction:**
  - Processors cannot read inputs directly. Every input (source files, other assets) goes through the `CookContext`, which records it as a dependency, together with its content hash or the dependency asset's key.
  - Reads outside the project are rejected.
  - Untracked inputs are therefore impossible, not just discouraged.
- **Change detection uses content hashes** (BLAKE3), not timestamps. Touching a file without changing it recooks nothing.
- **Each asset gets a cook key:** hash(processor id + processor version + output format version + platform + config + all recorded dependencies). The key is also the future DDC key ([asset-pipeline.md](features/asset-pipeline.md)).
- **Cook database:** a JSON file next to the output. It holds per asset: processor and versions, key, dependencies with hashes, and the output file with its hash.
  - If the database is missing, incompatible or corrupt, the cook falls back to a full cook.
  - If an output file is missing or modified, that asset is recooked.
  - Assets that were removed have their outputs deleted.
  - **The cooker deletes only files it wrote** (review, 2026-11-29). The output directory must not overlap the inputs. A ledger (`.fecook`) in it lists the last cook's outputs, and only those are pruned, after a successful cook. A non-empty directory the cooker does not own is refused, also with `--force`. Staging copies only the manifest and the files it lists.
- **Cook-on-the-fly** (editor-standalone) runs the same processors through the same context, so both paths track dependencies the same way.
- **Why now:** retrofitting dependency tracking onto processors that read files freely is error-prone. Builds then go stale silently, or teams fall back to always doing full cooks.

## D-023: Parallel cooking: multi-thread now, multi-process and multi-machine by design — **Accepted** (2026-11-29)
- **Two phases:**
  1. **Plan:** each processor declares the assets it depends on (`asset_dependencies`, a cheap and tracked step; reused from the cook DB when none of the asset's files changed). That gives a DAG, and cycles are reported with their full path.
  2. **Execute:** workers cook every asset whose dependencies are finished. Processors are `Sync`, and only declared dependencies can be used.
- **Executors** share one work unit: `CookJob` (asset name, processor ID, platform, config, dependency keys) → `JobResult` (record + bytes). The job is serializable, and `execute_job` is everything a worker runs.
  - **Threads** (implemented, `--jobs N`, default one per core).
  - **Processes** (implemented in M3.8, `--processes`). `fe-cook worker` reads jobs on stdin and writes results on stdout. Its benefits are crash isolation (a crashing job is retried once in a fresh worker, then reported by asset) and memory-heavy processors.
  - **Remote machines** (planned after M3): a coordinator sends jobs to `fe-cook` agents on networked machines.
- **Why remote works with this design:**
  - **Inputs:** processors read only through `CookContext` → `InputSource`. A remote agent's `InputSource` fetches files by project path from the coordinator or a content-addressed store, checked against the recorded hash, so it never needs a checkout. Tracking stays identical.
  - **Outputs:** go to the shared DDC (content-addressed by output hash). The coordinator merges records into the cook DB.
  - **Results are reusable across machines:** any machine (or CI) that has already cooked the same inputs leaves a DDC entry that everyone else reuses. This needs a two-level DDC key: an action key (processor, versions, settings, name, declared dependency keys, primary source hash) → recorded file dependencies → output.
- **Determinism:** output, manifest and cook DB are byte-identical for any worker count or scheduling order (tested). Errors are reported deterministically: the failure of the alphabetically first asset is returned.

## D-024: Rendering is validated against ground truth, with a reference path tracer at its core — **Accepted** (2026-11-29)
- **Every approximating rendering feature gets a reference that is correct by construction.** Its tests measure the distance to that reference, not only regressions against yesterday's golden image ([reference-validation.md](features/reference-validation.md)).
- **A validation pyramid,** where each level checks the one above it:
  1. analytic scenes (white furnace, uniform sky, …);
  2. a small deterministic CPU path tracer (`fe_ref`, runs in CI without a GPU);
  3. a GPU path tracer (DXR ray queries) that renders the **same** GPU scene, materials (one shared BSDF module), lights and units as the real-time renderer;
  4. brute-force modes per feature (full-detail mesh for virtual geometry, fully resident textures for VT, whole world loaded for streaming, supersampled accumulation for TAA, no culling for occlusion culling).
- **Comparisons are in linear HDR, noise-aware** (relMSE corrected by the reference's variance, plus FLIP), with thresholds per feature, tier and vendor class. References are cached by a content key and regenerated nightly, never in the merge gate.
- **Why:** golden images only catch change, not error. GI, shadows and streaming approximations can be wrong from their first commit, and a golden image would bless that. A path tracer that shares the real scene and BSDF code makes "how wrong is this?" measurable. The CPU reference and analytic tests stop us from trusting a buggy reference.
- **Schedule:** the compare harness lands in M2, and path tracer v1 on a parallel track during M3–M5, so it is trusted **before** lighting (M6) and GI (M7) are built against it. It also becomes the editor's reference viewport in M9.

## D-025: Automated GPU frame capture — **Accepted** (2026-11-29): native capture manifest + PIX (D3D12) + RenderDoc (Vulkan)
- **Goal:** agents and tests capture a frame and automatically get every pass, draw/dispatch, pipeline state, buffer, texture and barrier exported as JSON + images, with no human in a GPU debugger ([gpu-capture.md](features/gpu-capture.md)).
- **Layers:**
  1. an **engine-native capture** from the render graph (pass/resource manifest, direct resource dumps), available everywhere including WARP CI;
  2. **PIX for Windows** for full D3D12 captures (programmatic capture through `WinPixGpuCapturer.dll`, headless export through `pixtool`);
  3. **RenderDoc** (in-app API + Python replay API) for Vulkan in M12, and on D3D12 where its feature coverage suffices.
- **Why:** only PIX keeps up with every D3D12 feature D-003 relies on (DXR, mesh shaders, Enhanced Barriers). RenderDoc has the best scripting API and is the Vulkan standard. The native layer makes common questions cheap and tool-independent, and names everything for the external tools.
- **Schedule:** native layer with the render graph (M2.6); PIX/RenderDoc automation before M6 (lighting and GI debugging need it); RenderDoc/Vulkan with M12.

## D-026: BCn encoder — **Accepted** (2026-11-30): `texture-compressor`, scalar build
- **Decision:** the cooker block-compresses textures with the pure-Rust `texture-compressor` crate (MIT OR Apache-2.0), built **without** its SIMD feature: no unsafe code and no runtime CPU dispatch. BC7 for color (Quality preset), BC5 for normal maps and BC4 for single-channel data (Balanced). The crate is pinned exactly; its name, version and presets are part of every texture DDC key (`texture_cook::ENCODER`), so changing the encoder recooks textures and never mixes outputs.
- **Evidence (M3.3 bake-off, 2026-11-30):** SampleGame's helmet (4K) and suit (2K) maps, one harness, 32 threads, quality as PSNR after decoding with an independent decoder (bcdec):

  | Encoder | BC7 helmet time / PSNR | BC7 suit PSNR | BC5 helmet PSNR (p99 normal error) | BC4 helmet AO PSNR |
  |---|---|---|---|---|
  | `intel_tex_2` (ISPC) basic / slow | 0.40 s / 56.79, 1.38 s / 57.95 | 53.35 / 53.54 | 45.17 (5.6°) | 46.05 |
  | `block_compression` (Rust port of ISPC) basic / slow | 2.6 s / 56.78, 8.8 s / 57.95 | 53.35 / 53.54 | 45.17 (5.6°) | 46.05 |
  | **`texture-compressor`** balanced / quality | 0.11 s / 57.20, **0.10 s / 58.48** | 53.56 / **53.67** | **46.64 (4.8°)** balanced | **47.69** balanced |

  - Every encoder was byte-identical across runs and thread splits. `texture-compressor` forced to its scalar, SSE4.1 and AVX2 backends gave identical bytes in all 12 cases.
  - `intel_tex_2` ships prebuilt ISPC kernels compiled with `fast-math` for SSE2/SSE4/AVX/AVX2 and picks one at runtime, so its output may differ between CPUs, which would poison a shared DDC. `block_compression` matches ISPC bit for bit on BC4/BC5 but is 6–7× slower on BC7. `texpresso` has no BC7.
- **Why scalar:** the measured cost was at most 2× on one texture and none on the rest, and the DDC hides encode time after the first cook. It removes the only unsafe code and makes ARM (M12) output identical by construction rather than by testing.
- **Risks:** the crate is young (0.2.x). The encoder sits behind `fe_cook::texture_cook`, so replacing it is local. JPEG decoding determinism across CPUs is unverified (current content is PNG).
- **Revisit** if cook times demand SIMD (verify byte identity on every CI architecture first), or when VT tiles (M5) or BC6H for HDR sources need features the crate lacks.

## D-027: Specular antialiasing from normal maps — **Accepted** (2026-12-01): a roughness companion per normal map
- **Decision:** the texture processor gives every regular normal map with mips a **roughness companion**: a BC4 chain (RGBA8 when the size is not a multiple of 4) starting at the normal map's level 1, each texel `(Δα²)^¼`, the GGX roughness the spread of the level-0 normals beneath it is worth (`Δα² = 0.5 / κ`, κ the vMF concentration from their mean's length). Shading samples it with the normal map's coordinates and adds `Δα²` to the material's `α²` (fading in across level 0 to 1). Virtual normal maps get none yet.
- **Rejected: baking the variance into roughness maps** (the M6 plan's first idea, Neubelt & Pettineo 2013). A roughness map would have to name its normal map, a roughness map shared by materials with different normal maps would conflict, and materials with a constant roughness would need generated roughness textures (multi-output processors). The companion depends on the normal map alone, so it works with any roughness source.
- **Cost:** one extra BC4 sample per pixel of normal-mapped materials, and memory of an eighth of the normal map (half resolution, half the bytes per texel of BC5).
- **The constant:** matching lobe shapes gives 2 to 2.9, but that ignores masking, which dims a widened lobe at grazing views. Against a supersampled reference at a grazing view the error is lowest at 0.5 (0.52 of the reference; 0.59 at 0.3, 0.61 at 1.0, 0.82 at 2.5, 2.34 without), so 0.5. (First chosen as 1.0 in M6.2 from a sweep that still used `GetDimensions`, which misbehaves on WARP; corrected in M6.3.)
- **Revisit** with MIPNet (M11, anisotropic roughness), or if the extra sample shows in the material pass's cost.

## D-028: Soft shadows — **Accepted** (2026-12-01, revisited 2026-12-02): a contact-hardening filter, accumulated by TAA; shadow map ray tracing deferred
- **Decision:** soft shadows (M6.6) filter the virtual shadow maps with a contact-hardening, PCSS-style lookup. Nine taps search for blockers one level (mip) coarser; their mean distance and the light's size (the sun's angular diameter, a local light's radius) give the penumbra; 16 Poisson taps filter it in the level where it spans at most 8 texels (up to three levels coarser). Taps compare against the receiver's plane (receiver plane depth bias). Screen-space contact shadows (eight steps through the visibility buffer's depth) add detail below a shadow texel.
- **Deferred: shadow map ray tracing (SMRT)**, the M6 plan's first choice (as in Unreal's virtual shadow maps). It traces a few rays per pixel towards points of the light and relies on temporal accumulation to hide its noise; without TAA (M6.8) a few rays look noisy and enough rays cost too much. The filter is stable per frame (a fixed per-pixel rotation of the Poisson disc, which TAA will average).
- **Verified:** penumbra widths match `2h · tan(α) / cos²θ` within 15% for occluders 1.5 m and 4.5 m up under a 6° sun; contact shadows find 97 of 105 near-contact pixels with no false positives.
- **Cost** (RTX 5060 Ti, 1440p): the material pass of `VGeoField` from 0.62 to 1.26 ms (soft shadows and contact shadows), `Instances1k` from 0.30 to about 0.5 ms. On WARP the `instances1k` golden went from about 20 to 90 s.
- **Revisited in M6.10 (2026-12-02): temporal accumulation of the filter, SMRT deferred again.** On TAA the Poisson disc's rotation moves every frame and TAA averages it, so the blocker search takes five taps and the filter eight (contact shadows four steps instead of eight); without TAA the counts stay. Each light marks only the coarser levels its penumbrae can need (blockers up to 50 m away for the sun, a tenth of the distance for local lights), so a small light such as the real sun marks no extra levels; four levels had made dynamic casters invalidate large coarse pages every frame (the `instances1k` golden on WARP: 91 s, now 34 s). The `VGeoField` material pass: 0.85 ms at 1440p with soft and contact shadows (1.26 ms before, 0.64 ms with hard shadows); penumbra widths on TAA still within 3% and 8% of a disc light's. SMRT was not prototyped: both targets were met, and at this sample budget its samples along rays cover the penumbra less evenly than the filter's area samples. It stays the option if overlapping or thick occluders show visible errors.

## D-029: Reflection — **Accepted** (2026-12-03): our own `fe_reflect`, describing types; serde reads and writes values
- **Decision:** `#[derive(Reflect)]` (`fe_reflect`) produces a static description of a type: its fields and enum variants, which fields are optional, doc comments, and editor hints (`#[reflect(range = 0.0..=1.0, unit = "lux", widget = "color", category = "Sun")]`). Values are still read and written by serde, as they already are for intermediate assets and as the editor model edits them (JSON trees, D-008). Reflection is a description of the JSON that serde produces.
- **It matches serde exactly:** the derive reads serde's own attributes (`rename_all`, `default`, `skip_serializing_if`, `tag`, `transparent`, ...), and refuses ones it doesn't model, so a description can't silently disagree with the file format. Tests check every cooker source type's description against what serde accepts and writes, and against every SampleGame asset.
- **Uses:** the editor inspector's property schemas, the TypeScript types generated for the UI (checked in, with a staleness test), and later Python bindings and the networking attributes (D-021).
- **Rejected: `bevy_reflect`.** It adds runtime reading and writing of values and its own serialization: a second system next to serde that the editor doesn't need, since it edits JSON. It describes Rust's view of a type rather than its JSON form, its attribute support is less direct, and it would be one more crate to keep in step with Bevy releases (only `bevy_ecs` is today, D-006). Its main advantage, direct integration with `bevy_ecs` components, isn't needed: a component can be edited as JSON through serde too.
- **Changes core.md work item 7:** no reflection-driven serializers. Text stays serde + canonical JSON. A binary or bit-packed format, if replication needs one, is decided then. Versioning stays `schema_version` plus migrations in the cooker.
- **Revisit** if the editor needs live, typed access to values that serde can't give cheaply (for example per-frame tweaking of many ECS components in PIE).

## D-030: Authored rotations — **Accepted** (2026-12-04): Euler degrees as typed, one conversion in `fe_math`
- **Decision:** rotations people author (map placements today) are stored as Euler angles in degrees `[x, y, z]`, exactly as typed: any value, so 1200° stays 1200° and animation or interaction never sees a flip or a reset. The order is roll about Z, then pitch about X, then yaw about Y (glam's `EulerRot::YXZ`, the camera's), in D-016's right-handed, Y-up frame.
- **One conversion:** `fe_math::rotation_from_euler_degrees` turns them into the runtime quaternion, in `f64`, after reducing each angle to `[0, 360)` (angles a whole turn apart cook to the identical quaternion; 360 cooks exactly as 0). The cooker is its only caller today, and anything that previews an authored rotation (the editor's viewport) must call it too, so a placement looks the same authored, in editor-standalone and packaged: there is no second mapping to drift.
- **Imported rotations stay quaternions:** glTF nodes (`SceneNode.rotation`) keep what the DCC tool exported, so a re-import changes nothing. The inspector shows them as degrees (a TypeScript mirror of the conversion, checked against the same numbers as `fe_math`'s test) and writes a degree edit back as the quaternion the file stores, so what cooks is still exactly what is stored. The degrees typed are kept for display while the quaternion is still theirs.
- **Format:** `fe.map` schema version 2. The cooker upgrades version 1 files on read (`map_source::upgrade`: quaternion to degrees with `fe_math::euler_degrees_from_rotation`), and the editor runs the same function when it opens one (the document then opens unsaved, and saving writes version 2). The sample maps were migrated.
- **Rejected:** quaternions in authored files (unreadable, and a typed angle can't survive the round trip); degrees converted in more than one place (the editor's view and the cook could disagree, which is the class of bug this avoids).

## D-018: Editor UI host / viewport compositing — **Accepted** (2026-11-29): (a) WebView2 composition on Win64, host-routed viewport input, CEF as the macOS/Linux fallback
- Options:
  - (a) **WebView2 in composition mode** (Win64). Engine swapchains and the web UI are composited as DirectComposition visuals, so web popups can overlap viewports. Lightweight, since it uses the system WebView2. macOS and Linux need a separate host (WKWebView / WebKitGTK), which means different browser engines.
  - (b) **CEF off-screen rendering** with accelerated shared textures. The engine composites the UI texture itself. The Chromium engine is identical on every desktop platform and there are no overlap problems, but the editor gets ~150 MB larger and input forwarding is more complex.
- **Spike:** a docking UI with two 3D viewports, a dropdown overlapping a viewport, a resize stress test, input latency of ≤ 1 frame, and 4K at 144 Hz. Done early so the editor schedule is not at risk.
- **Spike result (M2.9, [spikes/d018-ui-host.md](spikes/d018-ui-host.md)):** (a) was prototyped on the real stack (`tools/ui_spike`) and met every criterion it could measure.
  - Web popups overlap viewports (verified in a capture of the composited window).
  - 925 window resizes in 6 s ran without errors (frame p99 13 ms).
  - Input latency is 1 frame when the host routes viewport input. Routed through the web UI it is 2 frames, so the host must route it.
  - 4K full screen holds the monitor's 120 Hz with large headroom.
- **(b) was assessed on measured facts:**
  - CEF's runtime is 412 MB unpacked, versus nothing extra for WebView2, which ships with Windows 11.
  - OSR needs full input translation and shared-texture compositing.
- **CEF stays the fallback for macOS and Linux (M12)**, where WebView2 does not exist. The host design (the UI reports rectangles, the host routes viewport input) works with either.

## D-008: Intermediate asset format — **Accepted** (2026-11-29): JSON text + binary sidecars
- Each asset is a **JSON text file** with a stable GUID, plus optional **binary sidecar** files for bulk data (vertices, pixels).
- **Why JSON over RON:** three toolchains read and write intermediate data: Rust (editor, cooker), TypeScript (editor UI) and Python (tooling, DCC scripts). All three have native, mature JSON support; RON is effectively Rust-only.
- **Canonical form, so diffs stay clean:**
  - UTF-8, LF line endings, 2-space indent, one field per line, trailing newline.
  - Field order follows the schema declaration order, not key sorting.
  - Floats use shortest round-trip formatting.
  - Writers always produce the canonical form, and CI checks that load → save is byte-identical.
- **Header fields** in every asset: `format` (e.g. `"fe.map"`), `schema_version`, `guid`.
- JSON has no comments. Use a `notes` field where an asset type wants human commentary.
- Assets refer to each other by GUID, never by path. Worlds use **one file per entity/actor** to reduce merge conflicts.
- Text files must diff and merge cleanly in source control.

## D-009: GI strategy — **Proposed**
- Hardware-RT-first. v1: an RT-updated irradiance probe clipmap (DDGI-style) plus RT reflections. v2: a screen-space probe final gather with ReSTIR GI, using the probe clipmap as the far field / cache.
- **Revision proposed (2026-12-05):** v2 is brought forward and replaces the probe clipmap altogether: screen probes on the visible surfaces for the near and far field, and a sparse world-space radiance cache (a hash grid whose cells grow with distance from the camera, allocated where rays and pixels ask) for the far end of rays, multiple bounces, reflections and volumes. The uniform clipmap spends most of its probes in air and inside geometry and ends at a fixed distance from the camera. See [global-illumination.md](features/global-illumination.md#v2-brought-forward-from-m11-proposed-2026-12-05-screen-probes-and-a-sparse-world-radiance-cache).
- Low tier: probe GI at reduced update rate and SSAO, with no RT reflections.
- No software SDF tracing in v1. It can be reconsidered if a target platform lacks HW RT.

## D-010: Virtual texturing uses software indirection — **Proposed**
- A page table texture plus a physical tile cache, instead of hardware tiled/reserved resources.
- **Why:** portable across all backends, predictable cost, no tile-mapping API overhead.

## D-011: Physics engine — **Accepted** (2026-12-08): Jolt Physics, through our own C layer
- **Decision:** Jolt (v5.7.0 in the spike) is the physics backend, built from pinned sources with the `cc` crate in double precision (`JPH_DOUBLE_PRECISION`, D-014) and cross-platform deterministic mode (`JPH_CROSS_PLATFORM_DETERMINISTIC`). Rust calls it through a small `extern "C"` layer of our own covering only what we use, not the third-party `rolt`/`joltc-sys` bindings (still on Jolt 5.0). Its threads run on `fe_core::jobs` through a `JPH::JobSystemWithBarrier` implementation. Game code sees only the `fe_physics` API.
- **Why:** the D-011 spike ([results](features/physics.md#d-011-spike-box3d-against-jolt-2026-12-08)) ran the same scenes on Box3D v0.1.0 and Jolt. Both repeat exactly across runs and worker counts, keep f64 positions, and re-run bit-exactly after a restore. Jolt's `SaveState`/`RestoreState` are public and take a filter, so prediction saves only the bodies it re-simulates (N9); Box3D has no public save/restore, and the spike's patch over its internal snapshot saves the whole world (16 MB and 13.6 ms with 20,000 statics, against Jolt's 1.2 MB and 3 ms without a filter). Jolt also settled the pile sooner, held its result far from the origin, and already has the character controller, ragdolls, soft bodies and vehicles in the goals, used in shipped games.
- **Considered:**
  - (a) Jolt: chosen.
  - (b) Box3D (Erin Catto, MIT, a C17 engine announced June 2026): a C API, small, fast, deterministic, double-precision positions and task callbacks that fit `fe_core::jobs`. Not chosen for now: alpha (v0.1), whole-world snapshots only, 64-bit desktop only, no soft bodies or 6-DOF joint. Worth another look at 1.0, so `fe_physics` stays narrow enough to swap backends.
  - (c) Rapier (pure Rust): dropped before the spike. Whole-world snapshots, fewer features, slower in large scenes.
  - (d) Custom: no.
- **Cost accepted:** a C++ build of Jolt's 153 files on every platform, and a C function for each call we use.
- **Not the backend:** a GPU solver (AVBD) cannot run headless or roll back (N9), and it is not deterministic across GPUs. It remains a candidate for later visual-only effects physics; see [physics.md](features/physics.md#later-gpu-effects-physics-avbd).

## D-012: Source control is Git + Git LFS — **Accepted** (2026-11-29, "for now")
- Code, docs, intermediate **text** assets and world files go in regular Git, where they diff and merge (D-008).
- Binary content goes in **Git LFS**: DCC source files, binary sidecars (`*.bulk`), source images/audio, golden image references and test content. The patterns are in [/.gitattributes](../.gitattributes).
- **Locking:** binary types that cannot be merged are marked `lockable` (Git LFS file locking). The editor shows lock state and acquires locks on edit (see [editor.md](features/editor.md)).
- **Never committed:** cooked output, the DDC, build output. The DDC is shared through its own server/bucket, not Git.
- Tools still access source control through an interface, so Perforce could be added later if content size or team size demands it.

## D-013: Gameplay scripting — **Open**
- Programmers: Rust gameplay crates with hot reload (dylib in dev builds, static in shipping).
- Designers: options are (a) a visual scripting graph compiled to bytecode; (b) an embedded language (Luau, Rhai, or WASM-hosted); (c) data-driven only (no scripting) at first.
- Decide before M10.
- Research (2026-12): [gameplay-architecture.md](research/gameplay-architecture.md) proposes Luau, no visual graph. Background: [ue6-verse-scene-graph.md](research/ue6-verse-scene-graph.md).

## D-014: Large world coordinates — **Proposed**
- World-space transforms use `f64`. The renderer works camera-relative in `f32`, using a per-frame camera origin. The GPU never sees absolute `f64` positions.

## D-015: Console code isolation — **Proposed**
- Console platform and RHI backends live in separate private repositories, plugged in through Cargo features and path/git dependencies. No NDA material goes into this repository.

## D-016: Coordinate conventions — **Proposed**
- Right-handed, Y-up, meters, −Z forward, reverse-Z depth. Importers convert from DCC conventions at import time.
- In use since M2.7: `fe_math::Camera` is right-handed with reversed depth (near 1, far 0; depth clears to 0, tests `GreaterEqual`), and front faces are counter-clockwise.
- Importers convert since M3.2 (`fe_import::geometry::Basis`): the import settings name the source's up and forward axes and its scale. Texture coordinates start at the top left (OBJ `v` is flipped; glTF is unchanged).
- Tangent space since M3.4: tangents are MikkTSpace (`w` = bitangent sign) and normal maps are green-up (cooked green-down maps are flipped). Because V grows down the image, `w · (N × T)` points down the image, so shaders take the map's +Y as `−w · (N × T)` (`Engine/Shaders/Scene`, locked in by a GPU test).

## D-017: Profiling and diagnostics — **Accepted** (Tracy part implemented in M1.8)
- Tracy for CPU and GPU profiling, PIX markers on Win64, D3D12 DRED plus breadcrumbs for GPU crash diagnosis, and minidumps for crash reports.

## D-031: Material composition and instances — **Proposed** (2026-12-08): layered recipes split into composed VT tiles and a small live program; instances are data; shading by bins
- **Decision:** a material is a recipe: a layer stack with an optional typed expression graph ([materials.md](features/materials.md), modelled on BroStudio3D's composer). The compiler infers each node's domain and splits the recipe:
  - **texture part:** everything that depends only on UVs, mesh bakes and constant parameters, written into virtual texture tiles. They are cooked at cook time, or composed on the GPU when VT feedback first asks for a tile. Composition is shared with terrain RVT (M8);
  - **live part:** a small generated `evaluate_material`, run per pixel on top of the composed channels.
- **Instances** are rows in a GPU instance table plus a parameter blob: no compile, no pipeline, no per-instance CPU work. Overriding a composed parameter gives the instance its own virtual texture, not a new shader.
- **Visibility shading** classifies 8×8 tiles into bins (shading model × live program, deduplicated by code hash) and runs one indirect dispatch per bin. CPU cost and dispatch count do not grow with material or instance counts.
- **Why:** layer count and procedural complexity cost nothing per frame once composed. Material count never reaches the CPU (Nanite's per-material bins cost 1.5–2 ms of CPU with many instances). The uber-shader does not grow for every pixel as materials get richer.
- **Rejected:**
  - per-pixel layered evaluation (cost grows with layers, as with Unreal's Material Layers and Substrate's multi-slab pixels);
  - a bin per material instance (CPU cost per instance);
  - one ever-growing uber-shader (occupancy loss everywhere).
