# Automated Testing Strategy

Every feature ships with automated tests. A milestone is done only when its feature tests are green in CI (see [STATUS.md](STATUS.md)). This document defines the test types, the infrastructure and the required tests for each feature.

## Principles
1. **Tests run headless.** No test requires a visible window or user interaction.
2. **Test what ships.** Runtime behaviour is tested in the packaged standalone build as well as the editor builds, from M1 (see [Build targets under test](#build-targets-under-test)).
3. **CPU first.** Logic that can be tested without a GPU (DAG building, page tables, cell assignment, LOD selection math) must be. GPU tests cover integration and correctness of the shaders themselves.
4. **Deterministic inputs.** Fixed seeds, fixed camera paths, fixed timesteps and procedurally generated test content. Tests never depend on wall-clock time.
5. **CI, local runs and agents use the same path.** Everything runs through `fe test <suite>` (see [python-tooling.md](features/python-tooling.md)), and drives the engine over the same MCP tools that agents use.
6. **Fast feedback.** Pre-merge suites must finish in ≤ 15 minutes. Longer suites (soak, full perf, full cook) run nightly.
7. **Flakiness policy.** A flaky test is quarantined within 24 h, gets an owner and a ticket, and must be fixed or deleted within 2 weeks. Quarantined tests still run and report, but do not block merges.

## Test types

| Type | Tool | Where it runs | Gate |
|---|---|---|---|
| **Unit** | `cargo test` (+ `proptest` for property tests) | Every CI runner | Pre-merge |
| **Python unit** | `pytest` | Every CI runner | Pre-merge |
| **Static checks** | `rustfmt`, `clippy -D warnings`, `cargo-deny`, `ruff`, `pyright`, `tsc --noEmit`, ESLint, Prettier; generated TS types up to date | Every CI runner | Pre-merge |
| **Editor UI unit** | Vitest + React Testing Library (component tests against mocked core state) | Every CI runner | Pre-merge |
| **LFS hygiene** | Check that no LFS-pattern file is committed as a plain blob and that no file over 1 MiB is committed outside LFS | Every CI runner | Pre-merge |
| **Benchmarks (CPU micro)** | `criterion` | Perf runner | Nightly (tracked) |
| **GPU functional** | Custom harness (`fe_test_gpu`): headless device, compute/readback asserts | GPU runner (+ WARP where supported) | Pre-merge (smoke) / nightly (full) |
| **Golden image** | Render scene → compare with reference using **FLIP** (perceptual) + max-pixel-error thresholds | GPU runners, per vendor | Pre-merge (smoke set) / nightly (full) |
| **Performance regression** | Scripted camera paths → render graph pass timings + frame stats JSON → `fe perf compare` | Dedicated, fixed-hardware perf runners | Nightly; >5% regression flags, >10% fails |
| **Memory budget** | Tracked allocation categories + GPU memory stats against budgets | GPU runner | Nightly |
| **Streaming soak** | Long flythroughs of procedural large worlds (1–8 h) | GPU runner | Nightly / weekly |
| **Cook** | Cook determinism, incremental correctness, DDC behavior | CPU runner | Pre-merge (small project) / nightly (full) |
| **Fuzzing** | `cargo-fuzz` (libFuzzer) on importers, package reader, deserializers | CPU runner | Nightly (time-boxed), crashes become regression tests |
| **Editor automation** | Headless editor driven over MCP (+ Python scripting API) | GPU runner | Pre-merge (smoke, from M9) / nightly |
| **Run-mode tests** | SampleGame in editor-standalone + packaged (+ PIE from M9), driven over MCP | GPU runner | Pre-merge (boot + smoke maps) / nightly (all maps) |
| **Replay tests** | Recorded agent/test sessions (`.fereplay`) replayed with checkpoint verification | GPU runner | Nightly |
| **Validation layers** | D3D12 debug layer + GPU-based validation on all GPU tests; any validation error = test failure | GPU runner | Every GPU test |

## Infrastructure
- **Test content:**
  - A procedural generator in `fetools` (instanced fields, high-poly meshes, texture-heavy scenes, large terrain worlds, light-heavy scenes).
  - A small set of public scenes whose licenses we have checked, stored in Git LFS or the content store.
  - Scenes are versioned and their hashes are checked before tests run.
- **GPU test harness (`fe_test_gpu`):**
  - Creates a headless device (real adapter or WARP).
  - Runs a render graph, reads back buffers and textures, and compares results to CPU reference implementations where they exist.
  - Debug layer + GBV are on by default. DRED is captured on device removal.
- **Golden images:**
  - References are stored per `(test, vendor-class, quality tier)`: `<project>/Tests/golden/<test>/<vendor>/`, thresholds in `Tests/golden/golden.toml` (M2.8; quality tiers arrive with settings).
  - `fe golden run` compares and always writes an HTML report with FLIP and relMSE maps (`test-results/golden/`). `fe golden update` records references, which require approval in review. The golden suite is part of `fe test` / `fe ci` (WARP references). A test with `warp_single_core = true` runs WARP on one CPU core (the GI demos: with all cores WARP's GI renders differ from run to run). Editor-standalone and packaged runs of every test with HDR outputs must agree within FLIP 0.001; `parity_flip_mean` loosens that for one test (`materiallab`: 0.002, an open item in STATUS.md).
  - TAA/temporal tests render N warm-up frames with fixed jitter sequences before capture.
- **Ground truth (D-024):** analytic scenes → CPU reference path tracer (`fe_ref`) → GPU reference path tracer on the same GPU scene, materials and units → brute-force mode per feature. Comparisons are in linear HDR (noise-corrected relMSE + FLIP), and references are cached by content key. See [reference-validation.md](features/reference-validation.md) and [Ground-truth validation](#ground-truth-validation) below.
- **Perf runners:** fixed GPU/driver/OS image, locked clocks where possible (e.g. `nvidia-smi --lock-gpu-clocks`). Results go into a time series store, with dashboards later.
- **Reports:** JUnit XML for CI, plus JSON and an HTML summary from `fe test`.

## Build targets under test

All runtime-facing tests run against **[SampleGame](../projects/SampleGame/README.md)** in several run modes (D-019, [build-targets.md](features/build-targets.md)). Every mode is driven through the **same MCP tools** (D-020, [agent-control-mcp.md](features/agent-control-mcp.md)), so one test script covers all modes.

| Mode | Build | Data | From | Gate |
|---|---|---|---|---|
| **Editor-standalone** | editor build (`editor` feature), `development` config; own window, client flow | Intermediate, cooked on demand | M1 | Pre-merge |
| **Packaged standalone** | game build, `test` config, staged and run from a temp dir outside the repo | Staged cooked (loose ≤ M3, `.fpak` after) | M1 | Pre-merge |
| **Packaged shipping** | game build, `shipping` config | Staged cooked | M1 | Pre-merge (boot smoke only, no automation: exit code + log) |
| **PIE** | `fe-editor` | Editor world in memory | M9 | Pre-merge (smoke) / nightly |

**Rules**
- **Unit tests** are mode-agnostic and run once.
- **Integration, GPU functional, golden, perf, soak and replay tests** run in **editor-standalone and packaged**, and also in PIE from M9. Tests that only make sense in one mode are tagged `[editor-only]` or `[packaged-only]`.
- **Perf numbers of record** come from packaged standalone (`test` config). Editor-standalone perf is tracked separately, to catch editor-build-only regressions.
- **Parity:** the same map, camera path and seed must produce matching golden captures in every mode (strict FLIP threshold). A mismatch means the modes behave differently, which is a bug.
- A feature counts as done only when its tests pass in every applicable mode.

## CI pipeline

**Current trigger policy (temporary):** GitHub Actions runs on `milestone-*` tags (pushed at each major milestone) and on manual dispatch, not on every push. Per-push and per-PR triggers come back once runner capacity allows.

**Local tiers:**
- **`fe ci --quick`** (between commits, about 3 minutes): lint (the generated editor TypeScript included, when `tsc` is installed), Rust and Python unit tests (the WARP GPU tests only when the branch's changes since its upstream touch the renderer, the RHI, the math, shaders, virtual geometry builds, the reference, the GPU tests, the workspace manifest, or an external package in `Cargo.lock`: `suites.RENDER_PATHS`), the dependency firewall, the cook suite and the editor-standalone smoke tests (window, MCP agent, shader and asset hot reload, crash reports).
- **`fe ci`** (the full sweep, about 4 minutes; before milestone tags, and the same steps GitHub CI runs): all of the above, plus packaged builds and their smoke tests, golden images, editor-standalone/packaged parity, the MCP broker and replays. It also writes `test-results/fe-ci.json` for the status dashboard.
- **Feature-gated tests:** the whole Rust workspace runs once with default features (packaged code paths). Only crates whose sources test a Cargo feature (`cfg(feature = ...)`, found automatically; now `fe_core` and `fe_game`) run again with every feature (editor code paths). Before 2026-12-01 the whole workspace ran twice, and the WARP GPU tests made that second pass cost about 2 minutes.
- **Timing:** every check reports its duration, and each run ends with its slowest checks. The GPU tests dominate: their 23 binaries took about 13 minutes run one after another on WARP (2026-12-04, the probe GI convergence tests and the scene tests the slowest). They run on their own, as parallel processes (`suites.gpu_tests`: 8 at a time, the slowest started first), in about 6 minutes; the rest of the workspace takes about a minute.

```
pre-merge:  static checks → unit (Rust + Python + UI) → build all configs (dev/release/test/shipping)
            → dependency firewall (packaged has no editor/tool/MCP-in-shipping crates)
            → fe package SampleGame (test + shipping) → run-mode smoke: Boot + smoke maps in
              editor-standalone + packaged (+ PIE from M9), driven over MCP
            → GPU smoke (functional + golden smoke set) → small-project cook (determinism)
nightly:    full GPU functional + full golden (per vendor, all modes + parity) → perf regression
            (packaged test config) → memory budgets → full cook + DDC warm → fuzzing (time-boxed)
            → editor automation → replay suite → streaming soak (short)
weekly:     long streaming soak (8 h) → full fuzz corpus → cross-vendor golden refresh review
            → clean-VM packaged smoke (from M3)
```

---

# Per-feature tests

Each section lists the **required** tests. The `[M#]` tag shows the milestone in which each test must exist. Unless a test is tagged otherwise, integration, GPU, golden and perf tests run in all applicable run modes (see [Build targets under test](#build-targets-under-test)).

## Build targets
- **Dependency firewall:** the packaged standalone dependency graph contains none of `fe_cook`, `fe_import`, `fe_ddc`, `fe_py`, `fe_editor*` or the shader compiler. Shipping builds also contain neither `fe_mcp` nor `fe_automation`. [M0]
- **Separate builds:** a packaged build after a workspace-wide editor build gives the same binary as a clean packaged build (detects feature unification leaks). [M1]
- **Boot smoke:** SampleGame `Boot` map in editor-standalone, packaged `test` and packaged `shipping`: starts, renders N frames and exits with code 0 and no errors in the log. [M1]
- **Packaged isolation:** run from a temp copy outside the repo. The file access log shows no opens outside the mounts, and the build fails cleanly (with a clear error) if content is missing. [M1]
- **Editor-standalone client behaviour:** window options (`--resolution`, `--fullscreen`, `--window-mode`) apply; startup flow matches packaged (same sequence of startup events logged); saves go to `Saved/EditorStandalone/`. [M1]
- **Editor-standalone does not cook up front:** launching on a map with modified intermediate assets triggers only the on-demand cooks needed, and no package step happens. [M3]
- **Editor-only data guard:** a fixture where game code reads cooker-stripped data → warning in development, test failure under automation. [M3]
- **Parity:** golden captures of each SampleGame map match across editor-standalone and packaged (and PIE from M9) within a strict threshold. ✅ M2.8: the linear scene color of every HDR golden test (FLIP ≤ 0.001); the overlay text differs by mode name. [M3+ for all maps]
- **`--emulate-profile`:** running editor-standalone with `win64-low` applies that profile's texture formats and LOD bias, and enforces its memory budgets (a test asset that exceeds the budget triggers the budget warning). [M3+]
- **Editor entry points:** **Play → Standalone** and `fe-editor --game` produce identical startup logs and captures to `SampleGame --features editor`. Live link hot reload: an asset saved in the editor shows up in the running client within N frames. [M9]

## Automation & agent control
- Unit: tool registry schemas generated from Rust types are valid JSON Schema and match the parameters (round trip of every tool's parameters). [M1]
- Unit: frame-queued execution (tool calls run at the defined frame point, in order; no call runs during simulation). [M1]
- **Input injection end-to-end:** on `Boot` (which echoes input on screen), inject key/mouse/gamepad/text over MCP, then screenshot. The echo matches, and the action mapping fired the expected actions. Must work without window focus and headless, in both standalone modes. [M1]
- **OS-level input:** a `SendInput` path test on a focused window (dedicated runner session). [M1]
- **Sync/determinism:** in step mode, the same sequence of `input` + `step` calls gives an identical state hash and capture across runs. [M1]
- **Record → replay:** record a scripted session, replay it, and verify all checkpoints. Corrupting one input makes the replay fail at the expected checkpoint. [M1]
- **Broker (`fe-mcp`):** pytest with a fake instance (discovery file, token auth, proxying, instance crash → clean error + artifacts collected). Launch → attach → stop, for every run mode. [M1]
- **Security:** connections without the token or from a non-loopback address are rejected; `test`-config packaged builds don't open the server without `--agent`; shipping binaries contain no MCP symbols (firewall check); permission tiers reject out-of-tier tools. [M1]
- **Editor (M9):**
  - Every editor command is exposed as a tool (registry vs command list diff).
  - An agent edit appears in the undo history tagged `[agent]` and undoes correctly.
  - `ui.snapshot` contains a `data-fe-id` for every interactive element (lint over the UI tree of all panels).
  - `ui.click(id)` on every toolbar and menu item triggers the same command as a real click.
  - A destructive tool requires confirmation unless explicitly allowed. [M9]
- **Agent scenario suite (nightly):** scripted MCP scenarios that act like a user. Examples: "import a glTF via the UI, place it, save, Play → Standalone, walk forward with W for 2 s, screenshot". Each is checked with captures and state queries. [M9]

## Networking readiness
These tests enforce the ground rules in [networking.md](features/networking.md) (D-021) long before networking is implemented.
- **Simulation-only build (N1/N10):** the SampleGame gameplay crate plus its simulation dependencies build and run N ticks of `PlayableSlice` (and earlier maps) headless, with **no renderer, audio, window or UI crates linked** (dependency firewall + a headless tick test). [M1, extended each milestone]
- **Component classification lint (N5):** every component in engine gameplay crates and in SampleGame has a replication classification. Unclassified components fail CI in engine crates and warn in game crates. [M8]
- **Time/RNG lint (N3):** no wall-clock time or unseeded RNG in simulation systems (static check over gameplay crates). [M1]
- **Input command path (N2):** simulation driven only by recorded `InputCommand` streams produces an identical state hash to the live run (shares the replay machinery). [M1/M10]
- **Stable identity (N4):** loading the same map twice gives identical `EntityGuid`s for map-placed entities. Runtime spawns all go through the spawn API (lint). [M8]
- **Physics rollback (N9):** snapshot → simulate N steps → restore → re-simulate gives identical state. [M10]
- **Replication attribute round trip:** `#[replicate]` components serialize and deserialize through the bit-packed binary path with the declared quantization error bounds. [M1]

## Core
- Unit: job system dependencies, `parallel_for` correctness, stress tests (millions of tiny jobs), no deadlocks under random dependency graphs (proptest). [M1]
- Unit: frame allocator reset/alignment, pool allocator reuse, memory tracking category totals. [M1]
- Unit: math (`f64`↔camera-relative `f32` conversions, bounds/frustum intersection vs brute force, packing round trips: octahedral normals, quantization error bounds). [M1]
- Unit: cvars (set/get/flags, layered config precedence). [M1]
- Property: reflection serialization round trip (text and binary) for random values of all derived types. Schema migration from every stored old version (fixture files kept in the repo). [M1] Changed by D-029: reflection describes types, and serde serializes them.
  - ✅ The derive against serde (`engine/reflect/tests/derive.rs`): for types that cover every serde form it models (field attributes, the eight `rename_all` rules, newtypes, transparent, all four enum taggings, recursion), serde accepts the minimal and maximal values. What serde writes passes the strict check, and the description names exactly serde's field and variant names. Checks report wrong kinds, integer widths, missing and unknown fields, out-of-range numbers and unknown variants, with their paths.
  - ✅ The intermediate formats (`tools/cook/tests/reflect.rs`): the same agreement for all seven formats (map, mesh, material, texture, scene, font, shader). Every SampleGame and engine content asset passes the strict check. Every hint range is the cooker's own: each ranged number in the content, pushed just past its range, is rejected by the cooker (831 probes over 30 of the 38 ranged fields). The generated `editor/schema/assets.d.ts` and `assets.schema.json` are tested for staleness.
  - ✅ The generated TypeScript under `tsc --strict` (`fe lint`, `fetools/tscheck.py`): the declarations compile, and every SampleGame and engine asset type-checks against its format's type (`AssetFormats["fe.map"]`, ...). Six wrong values must each fail to compile, so the check isn't vacuous: an unknown map field, a string in a color, a color with too few channels, an unknown alpha mode, a scene without nodes, and an unknown texture slot. It's skipped with a note when `tsc` isn't installed, and required on GitHub CI (`npm install -g typescript@7`).
  - Schema migration: still open.
- Benchmarks: job scheduling overhead, allocator throughput. [M1]
- Sanitizers: Miri on `unsafe`-heavy core modules (containers, allocators) where feasible. [M1]

## Platform
- Unit: path/mount resolution, async file read/write, cancellation. [M1]
- Integration: create a hidden window, resize, DPI change simulation, fullscreen mode switch (on a GPU runner session). [M1]
- Integration: input action mapping driven by synthetic input events (injected at the platform event layer). [M1]
- Crash handling: intentionally crash a child process and verify a minidump with the expected stack frames is produced. [M1]

## Python tooling
- pytest: every `fe` subcommand has tests using a temp workspace (argument parsing, command construction, error paths). [M0]
- ✅ pytest: golden comparison (FLIP wrapper) with synthetic images of known differences; thresholds, report, spec parsing, vendor classes. [M2.8]
- ✅ pytest: `fe launcher` logic (`tests/test_launcher.py`): options to game arguments, scenarios to toggles and back exactly, every scenario's flags known to the game's parser and its map present, test discovery, settings round trip, perf summaries. The window itself is checked by hand. [M6]
- pytest: perf compare with synthetic time series (regression detection, noise tolerance). [M1]
- Integration: `fe_py` bindings smoke test (open asset DB, query, edit, save, cook one asset). [M3]
- Blender add-on: headless Blender export of a test scene, imported and validated. [M3+]

## RHI
- ✅ Unit: D-003 baseline checks report each missing requirement; version/tier decoding; selector parsing; removal report formatting. [M2.1]
- ✅ GPU functional (WARP + hardware): device bring-up with validation on, graphics/compute/copy queues with timeline fences (signal → wait → completed), wait timeout, adapter enumeration with capabilities, `auto` agrees with enumeration (or explains why no adapter qualifies), bad adapter index error, JSON device report. Zero validation errors. [M2.1]
- ✅ GPU functional: invalid API use is routed to the log and counted as a validation error (own test binary). [M2.1]
- ✅ GPU functional: texture upload → copy → texture-to-texture copy → readback round trip with an odd width (row pitch padding), exact pixels; command lists pooled and reused after their fence; retired objects survive while the GPU is held behind a fence and are freed once it passes; upload/readback buffers persistently mapped. [M2.2]
- ✅ GPU functional (presenter): offscreen frames read back **pixel-identical** to the CPU rasterization of the same draw list across resizes (odd sizes included) and minimized (0×0) frames; 30 frames with 2 in flight keep the command list pool bounded; a real hidden-window **swapchain** presents, resizes and captures identically. Zero validation errors. [M2.2]
- ✅ Smoke: windowed runs present through `d3d12-swapchain`; MCP agent sessions (headless + WARP) take their screenshots as GPU readbacks (`d3d12-offscreen`) and check the indicator pixels; headless runs without a GPU use the software presenter. [M2.2]
- ✅ Device removal: `RemoveDevice` → removal report with the reason, `check()`/waits return `DeviceRemoved`, fences report `u64::MAX` (own test binary). [M2.1]
- ✅ Smoke: windowed runs bring up the GPU (`gpu ready`) and shut down with zero validation errors; headless runs create no GPU unless asked; an invalid adapter fails with exit code 5; MCP `engine_info` reports the device. CI runs all of this on WARP (`FE_GPU=warp`), and `fe test` turns on the debug layer (`FE_GPU_DEBUG=layer`). [M2.1]
- GPU functional: buffer/texture create, upload and readback round trip for all supported formats. [M2]
- ✅ GPU functional (`tools/gpu_tests`, WARP, validation on, zero errors):
  - bindless compute through the universal root signature: `Fill` in both permutations, with a sentinel check for writes past the end;
  - `GpuStruct` layout parity via a structured UAV;
  - root constants rejected when a struct has constant-buffer hazards;
  - dependent dispatches with UAV barriers. [M2.4]
- GPU functional: compute dispatch correctness (prefix sum, reduction) and random descriptor indices. [M2.6]
- GPU functional: barrier correctness tests (write → read hazards across queues: graphics/compute/copy). Validation layer must report zero errors. [M2]
- ✅ GPU functional: the reference triangle through vertex shading and through mesh shading covers exactly the pixels a CPU edge-function rasterizer predicts, and the two images are identical. [M2.4]
- ✅ GPU functional: 64-bit `InterlockedMax64` and `InterlockedAdd` are exact under contention (4,096 threads, one address). [M2.4]
- ✅ GPU functional: BLAS/TLAS built on the GPU; a 16×16 ray query grid hits exactly the triangle's half (InstanceID checked) and misses the rest. [M2.4] AS compaction and update. [M7]
- ✅ Lifetime:
  - 1,000 buffers created and dropped across 20 frames, while in use, return GPU memory exactly to baseline;
  - descriptors return to their heap after the GPU is done, and freed indices are reused;
  - a pipeline dropped before its list is submitted stays alive until the GPU finishes;
  - the upload ring wraps, waits for fences and never reuses unread memory;
  - timestamps bracket GPU work. [M2.4]
- ✅ Stress at scale: 100,000+ instances in one persistent buffer across frames (scene GPU tests; `Instances100k` and `Instances1M` on the reference GPU). [M2.7]
- Device removal: injected TDR/removal produces DRED breadcrumbs and a clean error report. [M2]

## Shader pipeline
- ✅ Unit: include resolution (relative, rooted, nested, cycles, inactive `#if` blocks, escaping/absolute/macro includes rejected with file:line); diagnostics parsing and sandbox path mapping; signed-container validation; cache key covers compiler, every include, defines, entry, stage. [M2.3]
- ✅ Integration (real DXC): deterministic signed DXIL; include and define changes change the output; compile errors point at the logical file and line; warnings are errors; every D-003 feature compiles (bindless SM 6.6, 64-bit atomics, mesh shader, ray query). [M2.3]
- ✅ GPU functional (WARP, validation on): the cooked engine `Fill` shader runs in both permutations with exact results; **GpuStruct layout parity**: `LayoutProbe` written by HLSL reads back field-for-field as the Rust struct. [M2.3]
- ✅ Cook: shader libraries contain every entry × permutation; the cook DB tracks the `.fshader`, the HLSL and every include plus the compiler version; editing an include recooks only that shader; serial and parallel shader cooks are byte-identical; permutation budgets and compile errors fail the cook with clear messages; the engine mount cooks `Engine/Shaders/*`, cook-on-the-fly equals packaged bytes, and `Content/Engine` is reserved. [M2.3]
- ✅ DDC: store/get by bucket and key, corrupt entries are removed and missed, concurrent writers of one key agree and leave no temp files. [M2.3]
- ✅ Smoke: both run modes load every engine shader library, and the parity check includes the library digests (cook-on-the-fly vs packaged bytecode). Editor **hot reload** end to end: an edited engine shader reloads (new digest, generation 1); a broken edit is reported and keeps generation 1; the fix reloads to the original digest (generation 2). `fe lint` fails on a stale generated GPU types header. [M2.3]
- Unit: `GpuStruct` layout parity. Generated shader struct sizes and offsets match Rust (`static_assert` in shader + Rust test) for every shared struct. [M2]
- Unit: cache key stability (the same inputs give the same key; changing any include, define or compiler version changes the key). [M2]
- Integration: compile all shaders for all targets in CI. Warnings are errors. The permutation count stays within budget. [M2]
- Integration: hot reload swaps a pipeline while the device is running, without validation errors. [M2]
- Integration: the PSO pre-warm list covers 100% of the PSOs created during the automated playthrough (no runtime PSO creation hitches). [M6]

## Renderer
- ✅ GPU functional: the startup self-test passes and rejects a wrong shader; the pipeline cache reuses pipelines for an unchanged library and rebuilds them for a changed one; the presenter reports per-pass GPU timings (`upload`). Smoke: windowed and agent (WARP) runs log `gpu self-test passed`; `engine_stats.gpu_pass_ms` is reported; editor hot reload with a WARP GPU logs `pipelines rebuilt` for the edited library. [M2.4]
- ✅ Fonts (cook): every requested character is baked, the monospace advances are equal, strokes are inside the distance field, the atlas is deterministic, the EDT matches brute force, and invalid descriptors or fonts are rejected. [M2.5]
- ✅ GPU functional (overlay, WARP):
  - solid shapes rendered by the GPU overlay match the CPU canvas within one sRGB step, across resizes, offscreen and through a hidden-window swapchain;
  - text is inked only inside its layout box (font metrics), spaces stay empty, and rendering is deterministic;
  - frames in flight reuse command lists;
  - `overlay` and `blit` are timed. [M2.5]
- ✅ Unit (no GPU): render graph compilation. [M2.6]
  - Exact barriers for chains, final states of imported resources, UAV→UAV barriers, culling, and errors for invalid graphs (read before write, conflicting uses, wrong kinds, usage flags).
  - Disjoint lifetimes share memory; heap categories never mix.
  - The manifest has the expected content.
  - **Randomized invariants on 2,000 seeded random graphs** (a dependency-free generator in place of proptest):
    - replaying the barriers puts every resource in the state each pass declared;
    - each used transient gets exactly one aliasing barrier;
    - imported resources end in their final state;
    - lifetimes within a memory slot never overlap, and slots fit and match their occupants;
    - culled passes write nothing a surviving pass uses;
    - compilation is deterministic.
  - The generator is asserted to produce shared slots, culling and UAV barriers.
- ✅ GPU functional (render graph, WARP, validation on). [M2.6]
  - Two compute→copy chains whose transients alias one memory slot both produce exact results over 3 frames, with heaps and placed resources reused.
  - A culled pass's callback never runs.
  - A transient render target clears and copies out.
  - Capture gives each aliased transient its own contents (read back after its last use) and an exact manifest.
  - The presenter's capture of a swapchain frame lists `overlay` and `blit`, and its `frame.png` equals the presented frame.
- ✅ GPU functional: GPU scene delta upload is consistent with a CPU mirror after random add/remove/update sequences, including growing past the first buffer and past one frame's upload budget; unused slots are cleared. [M2.7]
- ✅ Unit: scene change tracking (dedup, identical sets, batches, freed slot reuse), bounds under transforms, deterministic instance fields, built-in meshes closed and outward-facing. [M2.7]
- ✅ GPU functional: instance culling matches a CPU reference (frustum). Per-mesh visible counts lie between the CPU counts with radii ∓1 mm, and the GPU's visible lists (from a native capture) equal the CPU-visible set up to float noise (≤ 2 slots). [M2.7]
- ✅ GPU functional: instances render with depth (the nearer of two objects wins, either order), over the background and under the overlay; the scene passes are timed. [M2.7]
- ✅ GPU functional (M3.4, WARP, validation on):
  - **RHI:** a BC7 texture with a full mip chain (partial blocks below 4×4) uploads from one buffer at aligned offsets and reads back byte for byte; a view covers every mip.
  - **Materials:** an sRGB base color texture is sampled in linear light (code 188 → linear 0.5 → 188 again); BC4 occlusion darkens the ambient term only; a BC5 normal map tilted towards the top of the image is lit by a light from world up and not from below, and a flat one equally.
  - **Tables:** the draw and material tables upload on the first frame and again only when they change (an instance that moves a draw's list does; one that does not, or a new light, does not).
  - **Material instance assets (D-031):** an `.fmi` cooks to its parent's values with its overrides (a removed texture slot included), recooks when the parent's file changes, and fails on a bad texture override, a parent that is an instance and a dangling parent; editing a parent in editor builds reports its instances to hot reload.
  - **Material instances (D-031):** among 202 materials, an instance follows its parent's colour; its own override changes the picture and uploads at most one parameter block; the override survives the parent's later changes and its hot reload.
  - **Instance material remaps (D-031, per-placement overrides):** on both scene paths a small quad (the software raster's) renders its remapped material, a remap to an alpha-tested material cuts it out (the visibility culls keep it off the software raster), and an empty remap restores it; a ray query passes through a quad remapped to a cut-out material (`FORCE_NON_OPAQUE`) and hits it again once the remap is cleared. Unit: remaps are shared, kept across sets and cleared; maps cook overrides to GUID pairs and refuse incomplete, repeated or missing ones; validation refuses a non-material; placements remap every instance, follow edits in place and scene reloads. `fe-editor --auto` adds an override to a placement and picks both materials.
  - **Shading bins (D-031, `tests/scene.rs`):** forced on, bins render the depth scene and the mixed field bit for bit as the one-dispatch shading does, and only then classify; at 4096 × 1040 (66,560 tiles, a two-dimensional bin dispatch) every pixel away from the cube is the background. The first fails with a bin's pixels skipped, the second with the tile index taken from one dimension only.
  - **The unlit program (D-031, `tests/materials.rs`):** on both scene paths an unlit quad shows its base colour plus emissive whatever the sun does while a lit quad beside it follows the sun, and the visibility path classifies; ray hits shade it as emission only. Fail with the unlit bin shading as standard, or hits ignoring the program. Cook and import: `shading` is omitted for standard, cooks to the unlit model, is inherited by instances, and glTF's `KHR_materials_unlit` imports as unlit.
  - **The coat lobe (D-031, `tests/materials.rs`):** a coated sphere under a uniform sky on the visibility path's coat bin matches the scene reference (mean within 2 %, 90th-percentile pixel error under 5 %; a coat-free control too), the coat brightens it, and the forward path is within 3 %. Fails with the base not attenuated by the coat or a wrong sampling density for the coat lobe. Cook: coat fields are omitted when unset and instances override them.
  - **Derived cooked assets (D-031 slice 3a, `tools/cook/src/tests.rs`):** derived assets are listed under their pinned GUIDs, names and kinds; a deleted one recooks its source, a dropped one is pruned and the incremental output matches a clean cook; bad suffixes and `~` in names are refused; on-the-fly cooks return them; worker responses carry them.
  - **Baked layer stacks (D-031 slice 3b):** `fe_material` unit tests for sampling, blends, RNM, masks, texture sets and thread-count independence; cook tests that a stack bakes the expected texels into its derived textures, binds them with identity factors, rebakes when a texture it reads changes and refuses what it cannot bake; an editor content test that a baked texture follows an edit of its material.
  - **The compose kernel (D-031 slice 3c, `tests/compose.rs`):** a stack using every source, blend, normal mode, mask input and combine composes on the GPU within 1e-4 of the CPU bake, the same bit for bit in uneven tiles; a fill-only stack composes too. Since slice 3d the stack also has every noise kind, height blends, the height blend modes and hex tiling with and without rotation, and a 48×48 hex compose uses every rotation of the table.
  - **Noise and height blends (D-031 slice 3d):** `fe_material` unit tests that noise stays in range, tiles once per UV unit, is continuous across wraps and cell edges and varies by seed and octaves, and that height blends follow a height map; cook tests that a height blend bakes the layer exactly over the low side of a height map, that a noise mask bakes deterministically, that bad noise and height-blend values are refused and that the masks' defaults round-trip. Hex tiling: unit tests that the weights sum to 1, the reads repeat with the lattice, the result is continuous and a rotated normal map still faces down its height's slope; cook tests that a hexed set bakes deterministically and bad settings are refused. Virtual bakes: a cook test of the default size, the virtual flag and the sizes refused, and an editor content test that a virtual bake loaded on the fly carries its tiles.
  - **The calibrated library (D-031 slice 3e):** cook tests that a layer taking a material bakes as its texture set, rebakes when the material changes, takes an instance in its place and refuses nested stacks, itself and non-materials, and that an instance of a textured stack bakes; validation tests of `material.albedo` and that every library preset is valid and passes it.
  - **MaterialLab (D-031 slice 3e):** the `materiallab` golden (library metals and baked stacks by per-placement overrides) at tick 30 on one WARP core; a SampleGame unit test of its camera's holds and dolly.
  - **The Stack panel (D-031 slice 3e):** `fe_material` previews match the bake layer by layer; `fe_cook` previews an unsaved stack as the bake resolves it, past duplicate GUIDs elsewhere; the editor's preview worker runs one bake per document and keeps the latest ask; `fe-editor --auto` waits for RustedIron's eight thumbnails, reorders a layer and undoes.
  - **Composed tiles (D-031 slice 4a):** `fe_render` unit tests that composed stacks take their own slot pool, compose coarsest first within the per-frame budget, queue nothing before their program, recompose only requested stale tiles in their own slots, and keep valid page entries through random requests, generations and evictions. GPU (`tests/vtex.rs`): a composed stack of a 1024² texture renders like the texture on both scene paths within the M5.2 parity limits and reads no tiles; after a live edit to half the base colour it matches the texture under a half factor.
  - **Composed materials (D-031 slice 4b):** a cook test that `compose: composed` cooks the program, its textures' read kinds and its size without baking, and refuses bad sizes, virtual sources and `compose` without layers; a `fe_game` placement test that a composed material adds a stack, a same-size reload changes only its program, a source edit is read anew and a new size makes a new stack; a GPU test (`tests/compose.rs`) that BC5-style normal maps and one-channel gray textures, read with their table flags, compose as the CPU bake of the original images.
  - **Culling** (updated): per-draw visible lists at the draw table's offsets hold exactly the CPU-visible slots.
- ✅ Unit (M3.4): mesh and material assets convert (16-bit indices widen, missing tangents and UVs default, materials map by GUID, missing textures are skipped); the scene queues meshes, materials and textures, counts instances per mesh and rejects instances of unknown meshes; maps validate scene placements and the map processor rejects placements that do not resolve or are not scenes; on-the-fly cooks by GUID equal the project cook.
- ✅ Golden (M3.4): `meshes` on WARP: the helmet and suit (BC7/BC5/BC4 textures, indexed draws), linear scene color EXR + frame; editor-standalone and packaged match (parity).
- ✅ Smoke: the packaged build renders `Maps/Instances1k` on WARP (field populated, scene enabled, a screenshot with many instance colors, no validation errors). [M2.7]
- ✅ GPU functional (M4.4, `tools/gpu_tests/tests/vgeo.rs`): HZB occlusion has no false negatives. A wall hides a field of virtual spheres and built-in meshes while the camera slides past its edge for 10 frames, and every frame with two-pass occlusion culling is pixel-identical to the frame without it, disocclusions included. Occluded frames draw less than half the clusters. The GPU LOD selection through the BVH equals the CPU reference. Unit: HZB level sizes (odd sizes round up) and the BVH's widest level.
- ✅ Golden: first scenes on WARP, bit-exact: the boot frame (LDR) and `Instances1k` (linear scene color EXR + frame). [M2.8]
- ✅ GPU functional (3D debug lines, `tools/gpu_tests/tests/debug_lines.rs`, WARP): over a lit quad in the visibility path, a line in front of it is drawn in full, a line under it only faintly (no pixel of it in full), and a line off its side over the background in full; an empty list draws nothing. In the forward path every line is drawn in full. A segment running from in front of the camera to behind it is cut at the near plane and still drawn. Unit: the boxes', spheres' and capsules' segments lie where the shape is (`fe_render::debug`), and physics bodies are outlined in their motion's colour (`fe_game::physics_debug`).
- Golden: basic scenes (materials sphere grid, Cornell box direct-only, alpha-masked foliage, all debug views). [M6]
- Golden: TAA/upscaler stability (a static camera converges; a moving camera shows no ghosting beyond the threshold, compared against a reference). [M6]
- Perf: 100k instance scene CPU frame cost (must not scale with instance count) and GPU pass timings, measured by the performance gate below. [M2.4 baseline, M2.7 gate]

## GPU capture
- ✅ Native capture of a presented frame: the manifest lists the expected passes and resources with names, formats and sizes, and the exported frame texture equals the presented frame (GPU functional, swapchain). [M2.6]
- ✅ `gpu_capture` over MCP (agent smoke, both run modes, WARP) writes a `fe-gpu-capture/1` manifest and a `frame.png` that shows the SampleGame boot frame's lit input indicator. [M2.6]
- PIX programmatic capture + `pixtool` export on GPU runners with PIX installed: events, timings and requested resources are exported in the common layout. [before M6]

## Ground-truth validation
- ✅ Unit: the compare harness. relMSE (closed form) and FLIP on synthetic images with known error; the noise correction removes ≥ 90% of the bias for a reference with known variance; EXR write/read round trips (Rust: every half value, FLOAT exact; Python writer read back by FLIP's loader). [M2.8]
- ✅ Analytic, CPU (`cargo test -p fe_ref`, parallel track):
  - **White furnace:** exact; albedo scales it.
  - **Uniform sky over a Lambertian plane:** ρL exactly.
  - **Point light:** inverse-square and cosine falloff per pixel to 1e-12.
  - **Diffuse sphere in a uniformly emitting sphere:** ρ·Le.
  - **Reflective emitting enclosure:** `Le / (1 − ρ)`.
- ✅ CPU consistency:
  - **BSDFs:** reciprocity; densities integrate to ≤ 1; importance sampling agrees with an independent quadrature, and energy stays ≤ 1 (glTF dielectrics bounded at 1.10, see the open question in reference-validation.md).
  - **Lights:** each light's pdf matches its sampler.
  - **Strategies:** MIS, light-only and BSDF-only agree on the Cornell box.
  - **Masks:** the emitted, direct and indirect terms sum to the whole.
- ✅ Analytic, GPU (`tools/gpu_tests/tests/reference.rs`, WARP; `FE_TEST_GPU=hardware`): white furnace (1 ± 1e-5), point light per pixel (1e-4), reflective enclosure.
- Analytic, still to do: the white furnace for every BSDF and parameter sweep on both tracers. [M3–M5 track]
- ✅ Determinism: the CPU reference renders bit-identical images for the same seed on any thread count; the GPU path tracer is bit-identical across runs on the same GPU and driver. [parallel track]
- ✅ **CPU ↔ GPU agreement** (Cornell box, independent seeds):
  - Per-pixel χ² between the two renders is ≈ 1 (gate < 1.5; measured 0.965 for the full image, 0.961 for direct light only).
  - Image averages agree within 5σ (measured: within 1σ).
  - Still to do: material spheres and a converged relMSE gate before references are regenerated. [parallel track]
- Reference quality guard: a test refuses to compare against a reference whose estimated noise exceeds its threshold allowance. [M3–M5 track]
- Brute-force parity: virtual geometry vs full-detail mesh (≤ 1 px error), VT vs fully resident textures, occlusion culling vs no culling (identical), streaming vs full world (within HLOD budget). [M4 / M5 / M8]
- Feature suites against the path tracer: shadows (*direct only*), GI (*indirect*), reflections (*specular*), materials (full). Thresholds live in the per-feature sections of this doc. [M6 / M7]

### Performance gate (M2.7: flat CPU cost with instance count)
Reproducible by construction: every input that affects timing is fixed and recorded with the result.

| | |
|---|---|
| **Reference hardware** | NVIDIA GeForce RTX 5060 Ti (16 GB) on Windows 11 (build 26200). Driver version, CPU model and OS build are written into every result file; results from other machines are never compared with the reference |
| **Where it runs** | `fe perf run` on the reference workstation (it runs the gate maps and exits 1 if the gate fails) until a self-hosted GPU runner joins (on milestone tags). Hosted CI runs on WARP: functional checks only, never performance gates |
| **Build** | `development` configuration, standalone packaged build, `--vsync off`, `--wait spin` (the main thread polls for the next tick and a free frame slot, never idling its core), a windowed 1920×1080 client area (physical pixels; borderless would follow the monitor's resolution), `--gpu-debug off`, Tracy off. The actual rendered size and the pacing are recorded, and results that differ in either are never compared |
| **Pacing and cores** (2026-12-05) | The gate maps run paced to the 60 Hz tick (`--pace on`) and on the performance cores (`--cpu-cores performance`); every other map runs unpaced (`--pace off`, one tick per frame as fast as the machine allows), except the streaming demos (below) |
| **Why** | The gate compares CPU work, so neither map may be GPU-bound: unpaced, the 100k map was (2 ms a frame against 0.8 ms at 1k), and the driver's work on the CPU took longer while the GPU was busy (`Instances1k` made GPU-bound at 5K cost the same CPU time per frame as `Instances100k`; the gate read ×1.21 to ×1.28 over interleaved pairs). On this hybrid CPU a run also landed on a performance or an efficiency core and stayed there: two modes about 1.4× apart (0.49 and 0.70 ms at 1k), gone when pinned. Paced, spinning and pinned, the pairs read ×1.01 to ×1.04 (one ×1.13). |
| **Why the rest is unpaced** | Paced to the 60 Hz tick, the GPU worked a few milliseconds of each 16.7 ms frame and set its clock from the load (975 to 2,242 MHz across one map's GI tiers, 2,715 to 2,767 MHz unpaced), so GPU timings followed how busy each frame kept it, and the CPU, idle most of each frame, drifted the same way (the gate's ratio ranged from 0.29 to 1.21 in paced results). Unpaced, a GPU-bound frame waits for the GPU: that wait is left out of the CPU frame time, and the CPU spins through it, since a thread that blocks for most of a frame does its own work more slowly (on this hybrid CPU, a lower clock or an efficiency core). The streaming demos (`VGeoField`, `VTGallery`) stay paced: their catch-up is counted in frames, and unpaced frames of 2 ms made `VGeoField`'s 8 ms catch-up 4 to 5 frames (3 paced, in 50 ms) |
| **Scene** | `Instances*` SampleGame map family (`--map Maps/Instances1k` …): the same mesh set, seed (2027) and density (3 m spacing) at **N = 1,000 / 10,000 / 100,000** instances, plus 64 cubes updated every frame (constant delta upload). 1,000,000 (`Instances1M`, `fe perf run --stretch`) is recorded as a data point, not gated |
| **Camera** | a fixed scripted orbit that is a pure function of the simulation tick (`sample_game::flight_camera`), over 720 ticks at 60 Hz. It needs no recorded input, so it is reproducible without a `.fereplay`. The first 120 presented frames are warm-up and discarded |
| **Statistics** | CPU frame time (`frame.cpu_us`, main thread, without pacing and the waits for the GPU: the frame slot's fence and a blocking `Present`): median and p95 over the path. GPU: the median and p95 of every render graph pass from timestamp queries. Three runs per N, **interleaved** across the maps (so drift in the machine's state hits every N alike; see the M2.6 A/B in STATUS.md). The median of the three medians is reported, with metrics prefixed by map (`Instances100k.cpu_frame_ms.median`) |
| **Gate** | median CPU frame time at N = 100,000 ≤ **1.10 ×** the median at N = 1,000 (flat CPU cost), and ≤ 2.0 ms absolute. GPU timings are recorded and compared, but not gated. **First result (M2.7):** 0.403 ms vs 0.386 ms (×1.044), PASS. **Paced and pinned (2026-12-05):** 0.496 ms vs 0.511 ms (×0.970), PASS |
| **Results** | JSON per run (`perf/results/<date>-<commit>-<machine>.json`). `fe perf compare` flags a >5% regression and fails at >10%, against the last accepted result on the same machine |

## Asset pipeline
- ✅ Unit: GUID stability, reference resolution, registry incremental update after file add/move/delete/rename (only changed files are re-read), duplicate/nil GUID and invalid-header problems, content hashes never taken for references, bulk sidecar verification (hash mismatch, Git LFS pointer, missing). Cooker: GUID references resolve and survive renames (referrers recook under the new name, then nothing), unknown references and duplicate GUIDs fail the cook, sidecars are tracked and verified. [M3.1]
- ✅ Unit (M3.2): importers produce the expected vertex counts, submeshes, materials, hierarchy and unit/axis conversion.
  - **OBJ + MTL:** fan triangulation, relative indices, MTL options and file names with spaces, roughness from `Ns`.
  - **glTF:** data-URI buffers and images; a `.glb` with images in buffer views; percent-encoded URIs.
  - **Images.**
  - **Texture binding:** discovery ranks and scopes, and MTL maps win over discovery.
  - **Reimport:** GUIDs, settings, edited materials and texture settings are kept; renamed slots are remapped and stale assets removed; up-to-date detection, `--reset-materials` and dry runs work.
  - **Safety:** imports never overwrite files they do not own.
  - **Determinism:** identical bytes on reimport.
  - **Valid output:** the registry reports no problems for imported content, and the files are in canonical form.
- ✅ Unit (M3.3): processors cook imported content into runtime assets that decode with the runtime decoders.
  - **Texture:** format per usage (BC7 sRGB / BC5 / BC4 for gray linear data, alpha ignored / BC7) and RGBA8 for sizes that are not a multiple of 4; full mip chains and `mips: false`; linear-light downsampling (checkerboard → sRGB 188); renormalized normal mips; odd sizes; a replaced image without a reimport fails on its hash.
  - **DDC:** a second cook into a new output directory takes every texture from the DDC (hits counted, no misses) and gives identical bytes.
  - **Mesh:** MikkTSpace tangents (+X for U along +X, sign −1 for the top-left UV origin); mirrored UVs split seam vertices; 16-bit indices; zero normals and non-finite positions rejected; unresolved materials fail.
  - **Material and scene:** slots sorted; a normal map as base color, a dangling texture and a mesh bound as a texture fail with clear errors; world transforms, node and scene bounds; dangling mesh references fail.
  - **Incremental:** a scene edit recooks the scene only; new pixels recook the texture and its material only.
  - **Determinism helpers:** sRGB tables match the reference curve within 1e-14 and round-trip every 8-bit code; `acos` matches `std` within 1e-14.
- 🟨 Importers (M3.9): an ASCII FBX in centimetres with Z up (`tools/import/testdata/quad.fbx`) imports as a 1 cm quad 1 m up, facing up in world space, with flipped UVs and its texture found by file name; damaged and garbage FBX files are errors. USD (openusd): a Y-up stage covers blend and mask materials, a missing texture, a `GeomSubset` binding, fan triangulation and a degenerate face, double-sided and left-handed meshes, an invisible mesh, the default material and the hierarchy; damaged text and binary files are errors; a `.usdz` built in the test imports its layer and its packaged texture; a Z-up, centimetre `.usda` whose materials live in a sublayer imports as a 1 m quad 1 m up, and the record hashes the sublayer and the texture. glTF conformance sample models and ufbx's sample files: not yet. [M3.9]
- ✅ Asset hot reload (M3.9):
  - **Unit:** a placement over an in-memory source swaps an edited material in place, re-uploads an edited texture and repoints its material, moves instances to an edited mesh, re-places an edited scene, ignores unrelated GUIDs and keeps the previous version of a broken asset. The loader re-reads an evicted asset while old handles keep theirs; the loose watch reports a rewritten file once.
  - **Smoke (editor-standalone, WARP):** on a scratch copy of SampleGame's `Meshes` map, a material edit reloads and turns the helmet red on screen; a broken edit is reported in `engine_info` and the log and keeps the working material; the fix reloads.
- **Cook determinism:** cook the test project twice (also on different machines in nightly runs). Outputs must be byte-identical. [M3] ✅ M3.3: imported content (textures with a cold DDC each time, meshes, materials, scenes) is byte-identical between 1 and 8 workers; `fe ci` cooks SampleGame serially and in parallel. Cross-machine runs come with the nightly runners.
- **Incremental correctness (D-022):** [M1]
  - A no-change re-cook cooks nothing.
  - Touching a file without changing its content cooks nothing.
  - Modifying one asset recooks exactly that asset and its transitive dependents.
  - Adding an asset cooks only that asset. Removing one deletes its output.
  - A processor version bump recooks every asset of that processor.
  - A missing or tampered output recooks that asset.
  - A corrupt or incompatible cook DB falls back to a full cook.
  - Incremental output is byte-identical to a clean cook.
- **Dependency tracking:** dependency cycles are reported with their path; dependencies on unknown assets and undeclared dependency use fail with clear errors; reads outside the project are rejected. [M1]
- **Parallel cooking (D-023):** cooking with 1 and with 8 workers gives byte-identical output and cook DB, on a wide graph; `execute_job` run alone gives the same record as the in-process cook; `CookJob` serializes. [M1] ✅ Process executor (M3.8, `tools/cook/tests/process_executor.rs`): SampleGame cooked by threads and by worker processes gives identical output and cook DB; a worker crashing once is replaced and the job retried (identical output); crashing twice fails the cook with the asset's name. Remote executor: the same suite. [after M3]
- ✅ DDC (M3.3, M3.8): same key ⇒ hit; corrupt entries are misses and removed; concurrent writers agree.
  - **Shared tier:** a shared directory serves another machine and fills its local tier; a read-only tier keeps local entries local.
  - **HTTP:** round trips with a token; a wrong token is an error, never a hit; a corrupt server entry is a miss and is not copied.
  - **Server:** rejects paths outside the entry layout and damaged uploads.
  - **Dead server:** degrades to misses and is switched off after 3 failures.
- ✅ Validation rules (M3.8): each rule has passing and failing fixture assets (texture size, power of two, slot usage, mesh budgets, naming and prefixes, disabled rules, broken references, map material overrides); the config is optional and rejects typos; Python project rules report findings, and broken rules are errors.
- ✅ Fuzzing (M3.8, `fe_fuzz`): containers, GDeflate, image headers, the OBJ/MTL and glTF/GLB importers, intermediate files, manifests and cooked decoders; 400 deterministic mutations per target in `cargo test` plus saved regressions; `fe fuzz` for longer runs (30 s per target found two `gltf` crate panics, now contained). M3.9 adds the FBX importer (60 s: 15,097 inputs, no crashes) and the USD importer on mutated `.usda` files (60 s: 14,419 inputs, no panics in openusd even without the importer's panic guard); sanitizer runs (`cargo-fuzz`, nightly Linux) are the follow-up.
- Intermediate text files: round trip load → save is byte-identical (stable ordering, no spurious diffs). [M3]

## Runtime I/O & Packaging
- ✅ Unit (M3.5, `fe_io`, in-memory source with per-GUID held reads):
  - handles return at once and become ready only after their whole dependency chain (a held texture keeps its material, mesh and scene loading);
  - 16 threads requesting one asset share one read and one decoded value;
  - shared dependencies are read once, live as long as a dependent does, are freed with the last one, and are read again after that;
  - a missing texture fails its material, mesh and scene with the GUID chain while siblings stay usable;
  - wrong kinds (from the source, or against a live handle of another type) and undecodable bytes are errors, and a panicking source fails the handle and its dependents instead of hanging;
  - 64 meshes over 16 materials over 8 textures load concurrently, each asset read exactly once;
  - the loose source finds files by GUID and by name and reports missing ones.
- ✅ Integration (M3.5): the `meshes` golden and the editor-standalone/packaged parity check load through the async loader (packaged: loose cooked files; editor: cook-on-the-fly).
- ✅ M3 exit demo (M3.10): `Maps/ImportedScene` (a glTF stage with a hierarchy, a shared two-material mesh, a rotated node and a repeating texture, plus the imported helmet and suit). The `importedscene` golden (WARP; HDR relMSE and FLIP, LDR FLIP) passes packaged from `.fpak`, and the golden suite checks editor-standalone (cook on the fly) against it. `fe perf run` records its frame times and `scenes_load_ms` (not gated).
- ✅ Unit (M3.6): container writer/reader round trip: 40 assets of varied sizes, compressible ones zstd and incompressible ones stored, every chunk aligned and byte-identical after reading, by GUID and by name; the manifest round-trips; writing is deterministic.
- ✅ Unit (M3.7, `fe_io::sched`, a gated backend whose reads complete when the test says):
  - **Order:** priority, then deadline, then arrival.
  - **Queue depth** is never exceeded.
  - **Cancellation:** a queued read is never issued, an in-flight read's result is dropped, and a done read is "too late", with exactly one callback each.
  - **Late reads:** `drop_if_late` reads are never issued, and late completions count as misses.
  - **Shutdown:** dropping the scheduler cancels queued reads and waits for in-flight ones.
  - **Real files:** exact byte ranges buffered and unbuffered, including the unaligned tail of a file; reading past the end is an error.
  - **GDeflate:** round trips across tile boundaries and through the parallel decoder; damaged streams are errors.
  - **Containers:** scheduled async container reads equal synchronous ones (zstd and GDeflate containers, both thread modes).
- ✅ Integration (M3.7; needs the DirectStorage runtime, which `fe test` fetches):
  - **Reads:** the DirectStorage backend reads 300 ranges across four priority queues exactly, decompresses `fe_io` GDeflate streams, and handles reads beyond its staging buffer.
  - **Framing:** matches Microsoft's codec in both directions.
  - **GPU:** DirectStorage decompresses a GDeflate stream straight into a D3D12 buffer, byte-identical to the source, on WARP and on hardware (`tools/gpu_tests/tests/dstorage.rs`).
- ✅ Integration (M3.6): a patch written against its base holds only the manifest, the changed asset and the new one; mounted together the patch wins for those, the base supplies the rest, and the startup map comes from the patch; equal priorities are refused.
- ✅ Smoke (M3.6): packaged builds stage one `.fpak` and log `content="fpak"`; with the content directory emptied they fail cleanly.
- ✅ Fuzzing: package reader / TOC parser. M3.6: a corruption sweep flips a byte at every 13th offset and truncates at many lengths; every damaged header, TOC or chunk byte is an error (never a panic or a silent wrong read). M3.8: the `pak` fuzz target (mutated real containers, zstd and GDeflate) in every `fe ci`.
- ✅ Perf (M3.7): `fe-io-bench` measures throughput and p50/p99 latency per backend for 64 KiB random reads, 4 MiB reads, critical reads during a background flood and GDeflate decoding.
  - Results are in `perf/io/` (reference workstation: DirectStorage 5.7 GiB/s for 64 KiB pages; critical p50 0.27 ms during a flood).
  - Run on the reference workstation, like the frame-time gate.

## Virtual geometry
- ✅ Unit (CPU builder, `cargo test -p fe_vgeo_build`, ahead of M4):
  - **DAG invariants:**
    - level 0 equals the source;
    - cluster limits hold;
    - errors are monotonic and LOD spheres nest;
    - group links are consistent, every group reduces, and roots exist.
  - **Projected errors** are monotonic from every view.
  - **Crack-free test:** a UV sphere and a torus, both with texture seams, give closed cuts from four views at τ from 0 to ∞, including cuts mixing levels.
  - **Open heightfields** cut without duplicated edges.
  - **Real meshes:** the SampleGame helmet and suit build and validate.
- ✅ Unit (M4.1, cooked virtual geometry):
  - **Materials:** a sphere with two materials keeps every level-0 triangle's material, gives single-material clusters, closed cuts from every view, and coarse cuts with ≥ 90% of triangles on their material's side.
  - **Encoding:** a cluster round-trips (positions exactly on the grid, normals within 1e-3 rad, tangent signs, UVs within 1e-4, indices exact); damaged records fail validation and decoding instead of panicking.
  - **Cook:** every cluster of a sphere with all streams decodes; cuts of the **decoded** clusters are closed (quantization opens no cracks); the BVH selects exactly the flat selection from every view and τ; pages respect their size and roots sit in the root pages; the proxy is closed, keeps both materials and has ≤ 1/16 of the triangles; cooking is deterministic.
  - **Processor and importer:** a two-material grid cooks a DAG with a proxy that survives the cooked encoding; `--virtual-geometry` is written to the `.fmesh`, kept on reimport, honoured by cook-on-the-fly and switchable off.
- Unit, still to do: simplification error stays within the stored error bound (Hausdorff sampling).
- ✅ GPU functional (M4.2, `tools/gpu_tests/tests/scene.rs`): the visibility buffer path matches the forward path pixel by pixel (≤ 1% of pixels differ by more than 2 of 255) on a depth scene, a 3,000-instance field and an 80,000-instance field with more than 65,535 visible clusters (2D mesh dispatch); both cull the same instances; validation clean. Golden: the forward-recorded references pass on the visibility path. Smoke: the packaged scene run uses the visibility path.
- ✅ GPU functional (M4.3, `tools/gpu_tests/tests/vgeo.rs`): a 36k-triangle sphere cooked with `fe_vgeo_build`, instanced with rotations and scales 1–4 near, far and behind the camera.
  - **Selection:** the GPU-selected cluster sets equal the CPU reference cut (`select_flat` in mesh space plus the frustum test) at τ 0.5, 1, 4, 32 and ∞. Only decisions within 0.1% of τ are excluded (float rounding may decide them either way).
  - **Image:** the τ = 0.5 cut renders like the full-resolution mesh drawn by the forward path (≤ 1% of pixels differ by more than 12/255) with far fewer clusters.
  - **No pinholes** (no background pixel surrounded by drawn ones) at τ from 0 to 8.
  - **Debug view:** the levels view shows a finer level near the camera than far away, and a finer one still at τ = 0.05.
  - Validation clean.
- ✅ Unit (M4.3): the cook snaps positions to its grid before building, so a sphere whose seam is not bit-identical in f32 gives closed decoded cuts from every view.
- ✅ GPU functional (M4.5, `tools/gpu_tests/tests/vgeo.rs`): the SW raster and HW raster give the same visibility buffer for the same clusters. A field of virtual spheres and built-in meshes is drawn in the per-triangle debug view with every eligible cluster in software and with software raster off; at most 0.5% of covered pixels may differ (none do on WARP), more than 100 clusters must go to software, and none when it is off. The pinhole, occlusion and path-parity tests run with software raster on, so it is watertight, keeps occlusion exact and handles 2D dispatches (the 80k-instance field).
- ✅ Golden (M4.7): `vgeofield`, the exit demo at tick 60 of its low shot (4,096 instances of two virtual meshes, about 1.26 billion source triangles; WARP, HDR relMSE and FLIP, LDR FLIP), packaged with pages read in place from `.fpak`; the parity check compares editor-standalone (pages decompressed from memory). Exit captures wait until streaming has settled (`--gpu-capture-on-exit` keeps presenting), so the image is the complete cut whatever the I/O timing. [M4]
- Golden: LOD transition sequences show no popping beyond the FLIP threshold between consecutive frames of a slow dolly. [later]
- ✅ Streaming (M4.6, `tools/gpu_tests/tests/vgeo.rs`): from a cold start, every frame is free of pinholes and covers within 4% of the settled frame's pixels (the roots stand in before any page is resident); streaming settles within 20 frames; GPU selection equals the CPU reference once settled. [M4]
- ✅ Streaming (M4.6): a pool that holds only one sphere's pages evicts them and streams the other's when the view moves, and streams them again on the way back; resident pages never exceed the budget; no view has holes. Unit (`fe_render::vgeo_stream`): dependencies load coarse first, group residency is monotonic up the DAG, the least recently used untouched page is evicted, touched pages are never evicted, failed reads leave pages absent. `fe_io`/`fe_cook`: pages read in place from a loose file and from a stored container chunk equal the originals, and a damaged page is caught. Unit (M4.7): a read-back frame counts stand-ins by what it rendered with (a page installed after the frame, or evicted before it, counts as missing for it); perf reports turn runs of such frames into catch-ups. [M4]
- ✅ Perf (M4.7): `fe perf run` records `Maps/VGeoField` at 2560×1440 with a 6 MiB page pool and checks the targets (reported, not gated): `VGeoField.vgeo_cull_raster_ms` (the culling and raster passes' medians summed: both occlusion passes, the HZB and page requests) ≤ 3.0 ms, and `VGeoField.streaming.catchup_frames.max` (the longest run of frames that drew stand-ins after the scripted camera's cuts) ≤ 4. RTX 5080, packaged: 0.446 ms and 3 frames. [M4]

## Virtual texturing
- ✅ Unit (cooker, M5.1): tile borders match their neighbours' texels and wrap at the texture's edges (filtering continuity). The mip tail equals the same levels cooked regular, tile counts and the tile section are right, and cooking is deterministic. A BC7 sRGB tile decoded with `bcdec_rs` is within RMSE 1.5 and 12 codes of its source texels. A virtual texture comes back identical from the DDC, the container stores it uncompressed, and its tiles read in place and from memory equal the originals. [M5]
- ✅ Unit (M5.4, `fe_render::vtex_stream`): every page table entry points at a resident tile of its chain or the tail, through 200 frames of random requests over three textures and two atlases; ancestors load coarse first; LRU eviction never takes a tile the latest requests touched, and a full atlas drops reads; failed reads leave tiles absent. [M5]
- ✅ GPU functional (M5.3, `vtex.rs`): over the 16 frames of the rotating 1-in-16 pattern, the feedback requests equal a CPU reference (a ray per pixel centre, the material pass's gradients and level rule) for a wall seen head on and tilted; per-tile stamps put each tile in a frame's list once. Unit: request lists are deduplicated and bounded, out-of-range ids are ignored, ids locate their texture, level and tile. [M5]
- GPU functional: page table GPU update matches the CPU model after random request/evict sequences. [M5] (v1: the page table is built on the CPU and copied whole when it changes, so the CPU model above is the test; the GPU side is checked by the streaming render test below.)
- ✅ GPU functional (M5.2, `tools/gpu_tests/tests/vtex.rs`): with every tile resident, a 1024² virtual texture renders like the same image cooked regular on the visibility and forward paths: up close (fine levels across tile edges and a texture edge) within a mean of 0.2 and 8 codes, at grazing angles within 1.5 and 64 (the 8:1 anisotropy cap). Control: the mip tail alone differs by more than 4. Unit: page table entries point at the tile or its nearest resident ancestor, else the tail; atlas sizes follow the budget and the 16,320-texel limit. [M5]
- ✅ Golden (M5.7): `vtgallery`, the exit demo's first still shot (four 8192² virtual textures and a stacked occlusion map; WARP, HDR relMSE and FLIP, LDR FLIP), packaged with tiles read in place from `.fpak`; the parity check compares editor-standalone (tiles from memory). The comparison with fully resident regular textures is the GPU test above (`vtex.rs`, M5.2). [M5]
- ✅ Streaming (M5.4, `vtex.rs`): a 16-slot cache against 84 tiles, four close views with hard cuts: no frame is further from the regular-texture reference than the tail-only stand-in (no holes or wrong tiles), every view converges to the reference within 3 frames of its cut, resident tiles stay within the slots and the views evict each other. [M5]
- ✅ GPU functional (M5.6, `vtex.rs`): the residency debug view shows the tail's stand-in on the first frame after a cut and resident tiles everywhere once streaming settles. [M5]
- ✅ Perf (M5.7): `fe perf run` records `Maps/VTGallery` at 2560×1440 with a 32 MiB cache per format: `VTGallery.vt_feedback_update_ms` (the `vt-*` passes) against 0.3 ms, the catch-up after its cuts and the loads, evictions and drops over the run (the upload budget is 64 tiles a frame by construction). RTX 5080, packaged: 0.0045 ms; catch-up up to 36 frames. [M5]
- RVT: tile invalidation after a terrain edit regenerates exactly the overlapping tiles. [M8]

## Lighting & shadows
- ✅ Unit and GPU (M6.1, `fe_render::lighting`, `tools/gpu_tests/tests/lighting.rs`): light units (a point light's `lm / 4π` cd over distance, its range, spot cones), the BRDF lookup table against quadrature of the reference formulas, the defaults that keep the M3 look, and energy conservation (a white rough metal sphere vanishes in a white furnace with multiple-scattering compensation). [M6]
- ✅ Unit and GPU (M6.2): normal maps' roughness companion (flat → 0, a known spread → its exact value, only normal maps with mips get one); a glossy plane with minified bumps matches a 12 × 12 supersampled reference much better with the companion (mean error 0.52 against 2.34 without). [M6]
- ✅ GPU (M6.1): direct lighting (sun, point light, uniform sky) of four standard materials matches the GPU reference path tracer: per-pixel χ² ≈ 1 against its variance, image means within 1%. Note for such tests: EXR keeps channels in name order (A, B, G, R), so look channels up by name; and use one renderer per `Scene` (a renderer follows one scene's material table). [M6]
- ✅ GPU functional (M6.3, `tools/gpu_tests/tests/lighting.rs`): clustered light lists match a brute-force CPU assignment for random light sets (400 ranged lights and 2 unlimited ones; every froxel exact up to a 0.1% radius margin, nothing dropped). The `lights1k` golden image covers 1,000 lights end to end. [M6]
- ✅ GPU functional (M6.4, `tools/gpu_tests/tests/shadows.rs`): page marking allocates exactly the pages a CPU computation of each plane pixel's level and page (with its filter margin) needs; a cube and a virtual geometry sphere over a plane shadow exactly the pixels whose ray to the sun they block (CPU ray casts, edge pixels skipped; 13 of 62,451 and 2 of 62,701 checked pixels differ, the limit is 0.5%), with no acne on lit pixels; the sphere casts through its clusters, not its proxy chunks. [M6]
- ✅ GPU functional (M6.12, `hdr.rs`, `taa.rs`): with AgX or ACES the scRGB frame is the tone curve shaped to the display's peak (`hdr_tonemap`) within 0.1%, its highlights reaching the peak; unit tests keep middle grey at the SDR curve's nits and the curve monotonic and bounded by the peak. TAA's tests (motion vectors, edges and upscaling, no ghosting) run on the forward path too, with the visibility path's results. [M6]
- ✅ GPU functional (M6.11, `shadows.rs`): a point light's hard shadow across a cube face edge matches the ray cast (0 of 500 edge pixels wrong). A soft one whose penumbra crosses the edge matches a spot light at the same place (mean 0.06; 0.12 with 90° faces, which cut the penumbra off). Unit tests (`shadow_views.rs`) cover the shadow view priorities: the nearest and brightest lights in view get the 64 views, and held lights keep their indices. Hysteresis keeps close priorities from trading views, and a light leaving the view keeps its views for 30 frames. In a walk down a corridor with a swaying camera, each light gains and loses its views at most once. [M6]
- ✅ GPU functional (M6.10, `shadows.rs`): on TAA (halved taps, noise moving every frame) the penumbrae keep their widths, the cube's shadow stays exact and contact shadows keep finding contact; page marking follows the light-size rule for coarse levels. The `instances1k` golden is back to about 34 s on WARP. [M6]
- ✅ GPU functional (M6.6, `shadows.rs`): under a 6° sun the penumbrae of plates 1.5 and 4.5 m up match a disc light's widths within 15% (contact hardening); a local light's radius widens its penumbra and shrinks the umbra; contact shadows alone darken the plane where short rays to the sun are blocked (97 of 105) and nowhere else (0 of 71,765); page marking matches for soft lights. A pool too small for the view keeps whole levels from the coarsest down and the shadow survives; with `--shadows off` contact shadows are off too. Golden timing: the soft filter makes the `instances1k` golden take about 90 s on WARP. [M6]
- ✅ GPU functional (M6.5, `shadows.rs`): a shadowed spot light and a point light (its shadow across five cube faces) darken exactly the plane pixels whose segment to the light the cube blocks, against the same frame without shadows (1 and 12 checked pixels differ); the point light's pages are cached, a moved cube renders some again, a moved light all of its own. Unit tests: point light faces cover every direction once, a spot view's edge is its cone. The `localshadows` golden image covers both kinds end to end. [M6]
- ✅ GPU functional (M6.5, `shadows.rs`): with caching, a static view renders no shadow pages, a moved cube renders only pages its old or new bounds cover, a camera move only pages new to the clipmap, a sun change every page; the shadow stays exact (ray casts) at every step. [M6]
- Golden: shadow test scenes (thin geometry, contact shadows, large view distance), compared to the reference path tracer's direct lighting (looser FLIP threshold). [M6]
- ✅ GPU functional (M6.7, `tools/gpu_tests/tests/sky.rs`), against `fe_render::atmosphere::ReferenceSky` (the same model on the CPU in f64):
  - The transmittance table is within 0.005 of the CPU integral, and the multiple scattering table within 4% up to 50 km.
  - The sky behind the scene is within 5% per sample at three sun angles and heights, ground included (means 0.14 to 0.4%), and is the same in both scene paths.
  - A white floor shows the reference sky's irradiance plus the sun through the atmosphere (within 0.4%).
  - A black wall in height fog shows exactly the fog's `1 − T` of the sky.
  - The `sky` golden image (the stage on an evening at 60° north, with fog) covers it end to end. [M6]
- ✅ GPU functional (M6.8, `tools/gpu_tests/tests/image.rs`): the frame is exactly the CPU tone curve (AgX, ACES, clamp) of the captured linear scene color, sRGB-encoded; auto exposure exposes a uniform view to middle grey within 1%, adapts monotonically after a change and settles within 2%, and holds its EV range. [M6]
- ✅ GPU functional (M6.8, `tools/gpu_tests/tests/taa.rs`): motion vectors of a floor under a moving camera and of a moving tile match a CPU reprojection (within 6e-5 uv); TAA's image of a slanted quad is closer to a 4 × 4 supersampled reference than the aliased frame (0.0047 against 0.0086), also when upscaling a half-size render (0.0084); a moving tile leaves no trail. [M6]
- ✅ GPU functional (M6.8, `tools/gpu_tests/tests/hdr.rs`): scRGB frames are the CPU display mapping of the scene color (within 0.09%), the overlay's white is paper white; HDR10 output equals the CPU's Rec. 2020 PQ encoding to the 10-bit value; HDR screenshots come back as SDR. [M6]
- ✅ Golden (M6.9): `lightinglab`, the M6 exit demo's still shot (material rows, a normal-mapped wall, virtual geometry and textures, sun shadows, the atmosphere, 1,000 lights, auto exposure, AgX, TAA), with editor-standalone/packaged parity. [M6]
- ✅ Perf (M6.9): `fe perf run` records `Maps/LightingLab` at 2560×1440 over its four labelled shots (`gpu_pass_ms_by_label`): the sun's shadow passes per frame still (target 0.5 ms) and spinning (2.5 ms), and light culling plus shading of the 1,000-light dusk shot (1.5 ms). Reported, not gated. [M6]
- ✅ GPU functional (M7.8, `volumetric_fog.rs`; `fe_render::fog` and `fe_render::lighting` unit tests), every surface black so a pixel shows only the fog: unshadowed, the volume matches the analytic height fog (mean 0.997, 0.999 with falloff); a sun shaft under a holed roof against the CPU's integral (0.96 through it, 1.007 past it); a point light's fog by the inverse square law (0.998); a closed room with probe GI stays dark (0.26 % of the height fog); a converged view changes 0.6 % frame to frame (limit 1 %); the frame after the sun goes out equals the settled fog (the history starts over), and with probe GI it is dark (the probes start over). [M7]
- Golden: volumetric fog with shadowed lights. [M7.9]

## Global illumination
- ✅ Unit (M7.5, `fe_render::gi`): probe clipmap addressing (every cascade centred and snapped; slots unique within a grid and kept for a cell while it moves), octahedral encoding round trip. [M7]
- ✅ GPU functional (M7.5, `gi_clipmap.rs`): scrolling keeps the probes that stay (only the entering slab starts over); the schedule updates cascade k's probes one frame in 2^k (exactly, in a steady scene); an outdoor scale (a far wall's shade through four cascades within 9 % of the reference, one cascade leaves it open). [M7]
- GPU functional: probe update for an analytic scene (uniform sky, no geometry → the expected irradiance within tolerance; white furnace inside a closed box → energy converges as expected). [M7]
- **Ground truth comparison:** Cornell box, interior with a small window (leak test), and an outdoor scene. The converged GI result is compared to the reference path tracer, with FLIP thresholds per tier. [M7]
  - ✅ **`fe gi-reference run`** (M7.9, `gi_reference.py`, on the GPU, not in `fe ci`): each demo of `Tests/reference/reference.toml` rendered packaged with probe GI and under `--rt-debug reference`, compared by 16 × 16 pixel block means (the reference's noise averages away; FLIP would score it): the images' mean ratio and the median and 90th percentile block error, each with a limit per demo. pytest covers the comparison on synthetic images.
  - ✅ **`GICornell`** (M7.9): mean ratio 0.978, median block error 5.4 %, 90th percentile 20 % (limits 5 %, 8 %, 25 %) after 600 frames, against 16,384 reference samples.
  - ✅ **`GIInterior`** (M7.9), held at three moments (`--hold-at`): the window alone (mean ratio 0.992, median 4.1 %, 90th percentile 16.7 %), the door open (0.974, 4.7 %, 14.9 %) and the lamp on (1.000, 4.1 %, 13.5 %); the closed room shows no leaks. **Convergence after a change:** 40 frames after the door and the lamp shut, against the window moment's reference: 1.024, 6.9 %, 17 % (limits 5 %, 10 %, 25 %).
  - ✅ **`GIOutdoor`** (M7.9), held at 9:00, 13:00 and 17:30 (mean ratios 1.003, 0.997, 0.999; medians at most 0.8 %, 90th percentiles at most 5.7 %), and at 13:00 with the sun moving against the held reference (1.012, 1.8 %, 2.6 %). The sky and sunlit surfaces dominate these figures; in shade GI is within 2.4 % of the reference overall (medians 3 to 4.3 %), measured apart from the tool.
  - The outdoor demo next. [M7.9]
- ✅ **The world radiance cache** (GI v2 step 1): `gi_cache.rs` on WARP: the emissive furnace (within 1 %), walls at 30 m and 450 m lit by the ground in front (R1: within 20 % of the infinite plane's light and within 15 % of each other), and the Cornell box's ceiling light against the reference.
- ✅ **Screen probes** (GI v2 step 2): `gi_screen_probes.rs` on WARP: the emissive furnace (within 1 %), the Cornell box's ceiling light against the reference (mean ratio within 15 %, median block error under 0.2, 90th percentile under 0.4), a still view (frame-to-frame change under 3 % of its light, R2), and a revealed surface on its first frame within 10 % of its converged light (R9).
- ✅ **Motion stability** (GI v2 step 0, R3): `fe gi-stability run` (`gi_stability.py`, on the GPU, not in `fe ci`) runs each camera path of `Tests/stability/stability.toml` packaged with GI on and off and compares the temporal instability metric (`--stability-report`, each frame against the previous one reprojected) over the moving ticks, limit 1.25x GI off. v1 fails every path (numbers in the GI doc). `--gi-mode` picks the GI: `screen` (the default, as the game's: screen probes on the world radiance cache, every still view within R2's 0.05), `cache` (the cache alone) or `probes` (v1's); `fe gi-stability video DEMO/PATH --modes ...` renders one path in two or three modes side by side as an MP4 to look at. `GIInterior`'s `mouse-look` (150°/s with the pitch wandering) and `seams` (a slow turn across the door's jamb into the ceiling's corner) are the editor's case: a fly-through there showed dots on a turning view and blotches at the seams that the tests had not stopped. `--gi-debug screen-probes` shows the screen probes (each one's age, and where the gather fell back to farther probes or the cache). pytest covers the path keys, windows and specs; `fe_game` unit tests the camera path and the recorder.
- ✅ **Leaks** (GI v2 step 0, R5; `gi_leaks.rs`, v1's runs ignored, the screen probes' run since step 2): a sealed box with 0.05 m walls in the sun keeps GI's light inside below 0.5 % of the ground outside; a room whose floor runs on under its 0.2 m walls gets GI's light on its floor within 10 % of the reference (a 32-bounce reference, after 480 frames: the light converges slowly at albedo 0.8). **In shade:** `fe gi-reference` reports every demo's surface blocks under a quarter of the brightest, with R5's limits (median 5 %, 90th percentile 12 %) on `gioutdoor-sunset`, which v1 fails (13.7 %).
- ✅ Golden (M7.9): `gicornell`, the Cornell box through probe GI, GTAO and RT reflections at tick 16, `giinterior`, the room lit through its window, and `gioutdoor`, the courtyard at 6:00, with editor-standalone/packaged parity. On WARP the GI demos are not deterministic run to run (about 1 run in 3 diverges; bit-identical on the RTX 5060 Ti), so these goldens and their parity can fail on their own: see the open item in [STATUS.md](STATUS.md). [M7]
- ✅ GPU functional (M7.4, `gi_probes.rs`): bounces converge in the emissive furnace to π·Le / (1 − ρ) within 0.8 % and it goes dark when the emission stops; the Cornell box's own ceiling light lights it through the probes (mean ratio 1.08 against the full reference). [M7]
- ✅ **Dynamic response** (M7.4): a Cornell box light switched off, 16 frames later, against the reference with the light that stayed on (mean ratio 1.08, median block error 9.9 %). The budget follows the bounce feedback (about four frames to within 15 % even without history) and the probes' noise. [M7]
- ✅ **Leak test** (M7.5): a closed room with walls a tenth of the probe spacing thick under a bright sky: inside at 0.70 % of the open ground's light on an RTX 5080 (limit 2 %), 4.7 % on WARP, whose acceleration structures let rays through thin slabs' edges (limit 6 %). [M7]
- ✅ GPU functional (M7.6, `gtao.rs`; `fe_render::gtao` unit tests): GTAO leaves an open plane open (0.9995); the floor in front of a 0.25 m step matches the analytic form factor within 0.013 with 8 slices and 32 steps, and is brighter by at most 0.044 at the default settings (never darker); it darkens the sky's light as the multiple-bounce fit says and leaves the sun's alone. [M7]
- ✅ GPU functional (M7.7, `rt_reflections.rs`; `fe_render::reflections` unit tests), against the reference path tracer on the scene (one bounce): a mirror-like metal floor reflects sunlit boxes at 1.02 of the reference (block L1 error 6.5 %, limit 8 %); a glossy floor converges to 1.015 (7.3 %, limit 12 %); an open mirror floor under a uniform sky within 0.1 % and identical to the split-sum specular it replaces; rough surfaces are untouched; a converged glossy view changes 0.53 % frame to frame (limit 2 %). [M7]
- ✅ **Temporal stability** (M7.5): a converged static view, which the probes darken by 24 %, changes by 0.18 % of its light from frame to frame (0.38 % on WARP; limit 1 %). [M7]
- ✅ TLAS management (M7.1, `rt_scene.rs` and `fe_render::rt_scene` unit tests): the RT debug view hits the instance a CPU ray cast through the same triangles hits at every pixel away from silhouettes, and covers what the raster covers, on both scene paths (boxes, a ground quad, a virtual geometry proxy; compacted BLASes). The instance budget keeps the nearest instances (gathered over frames past the budget), the BLAS memory budget evicts the BLASes unused for longest, and the TLAS is kept, refitted and built as instances stay, move and come. Meshes get a BLAS the frame an instance of theirs is selected (within 2M triangles a frame). [M7]
- ✅ Hit shading and the reference on the scene (M7.2, `rt_hit.rs` and `fe_render::rt_lights` unit tests):
  - Hit shading of primary rays matches the forward raster's shading of the same frame within 1 % + 0.001 away from edges: textures with mips, glossy metal, emissive, an alpha-tested hole, a uniform sky, point and spot lights.
  - With a sun and shadowed point lights, hit shading equals the reference's direct light when the budget covers every light, and converges to it over frames with a budget of one.
  - The reference on the scene matches the GPU reference path tracer per pixel: direct light on spheres, and every bounce in a Cornell box (χ² ≈ 1).
  - Every point the light grid covers lists every light that reaches it. [M7]
- ✅ One probe cascade (M7.3, `gi_probes.rs` and `fe_render::gi` unit tests):
  - Under a uniform sky with no geometry, every probe's irradiance is π times the sky in every direction, within 0.2 %, and its visibility saturates.
  - In an emissive white furnace (a closed box of glowing walls), every probe holds π·Le from its first update. Probes just outside the walls are marked inside geometry. The walls shade to emission plus one bounce within 0.5 %.
  - In a Cornell box lit by a point light, the probes' indirect light is within 10 % of the reference's one bounce on average, with the median 8 × 8 pixel block within 15 % and the 90th percentile within 30 %.
  - The ray set, the octahedral mapping and its borders, the grid's placement and the settings' limits. [M7]
- Perf: each quality tier against the GPU cost targets in the feature doc. [M7/M11]
  - ✅ (M7.9) `fe perf run` runs each GI demo at Low, at Medium and with GI off at 2560×1440 and reports each tier's cost (how much longer the GPU frame is than without GI) against 1.5 and 3 ms (`gi_targets`; reported, not gated). On the RTX 5060 Ti, with the gather pass: `GICornell` 0.93 and 1.76 ms; `GIInterior` 1.86 and 2.56 ms (Low over, and unsettled between runs: see STATUS); `GIOutdoor` 1.10 and 2.46 ms (the same measure over its whole day, outside `fe perf run`). [M7]
- v2: ReSTIR and screen probes have the same ground truth and stability tests, with tighter thresholds. [M11]

## World streaming
- Unit: cell assignment from bounds (edge cases at cell borders, huge entities → correct grid), data layer filtering. [M8]
- Unit: cell state machine (proptest of random source movements: never activates unloaded cells, never leaks cells, unloads fully). [M8]
- Unit: render origin rebasing keeps camera-relative positions exact (`f64` → `f32` error bounds at 100 km from the origin). [M8]
- Integration: cross-cell GUID references resolve when the target loads and are cleared when it unloads. [M8]
- **Soak:** a scripted 300 m/s flythrough of the procedural 16 × 16 km world. Assert no frame exceeds budget + 2 ms because of streaming, memory stays within budget, there are no missing cells within the radius, and there are no leaks after returning to the start position (memory matches the baseline). [M8]
- HLOD: golden comparison of the HLOD distant view vs the full-detail render (looser threshold). HLOD build is deterministic. [M8]
- Perf: activation time per frame (≤ 1.0 ms) and I/O throughput during the flythrough. [M8]

## Terrain
- Unit: heightfield tile seams (shared edge heights identical across tiles and mips), CDLOD morph continuity. [M8]
- GPU functional: terrain patch selection matches the CPU reference for fixed views. [M8]
- Golden: terrain at various distances with layer blending (through RVT). [M8]
- Integration: physics heightfield matches the rendered height within tolerance at random sample points. [M8]

## Editor
- Unit (editor model): **undo/redo property test**. Random command sequences, undone fully, give a state identical to the initial one. Redone fully, they give the final state. [M9] ✅ First version (`fe_editor_model`, editor groundwork): a deterministic random walk of 3,000 steps over two documents. The steps are edits (some failing part way), selections, undos and redos. After every step the documents must match the snapshot of their history position. A selected element must still be the same element after an edit, or be deselected if it was removed. Undo and redo must restore the selection the entry had before or after it.
- Unit: transaction grouping, dirty tracking, autosave/recovery after a simulated crash. [M9] ✅ Grouping, rollback, merging and dirty tracking (`fe_editor_model`). Autosave writes only what changed, merged drags included. Copies of documents that are clean again are removed. After a simulated crash, a fresh model recovers changed and never-saved documents as undoable edits, and a file changed since the autosave is flagged.
- Unit (editor model): every op's inverse restores the document exactly, field order included. Ops that don't fit change nothing. Edits a document's kind rejects are rolled back. Closing a document drops the history that depended on it. The built-in commands, events and canonical saving are covered too. ✅ editor groundwork
- Unit (editor model): selected paths follow array inserts and removals and are dropped with what they named. Selecting is not an undo step, but undo and redo restore the selection, and a failed transaction restores it. A file changed on disk is detected (our own saves aren't changes) and reloads as one undoable edit of just the difference. Undoing a reload brings unsaved edits back, and a file the document's kind rejects is not loaded. Random structural diffs (3,000 tree pairs) always rebuild their target, field order included. ✅ editor groundwork
- Integration (headless editor driven over MCP + Python API): open SampleGame → import asset → place in world → edit properties → save → reload → verify. [M9]
- Integration: save produces byte-identical files when nothing changed (no spurious source control diffs). [M9] ✅ First version (`fe_editor_model/tests/sample_game.rs`): every SampleGame intermediate asset (maps, meshes, materials, textures, scenes) opens with the cooker's source types as its kind and would save byte-identical. A map edit saves in schema order and the cooker reads it back. Edits the cooker would reject (out of range, wrong type, unknown field, a name that doesn't match the file name) are rolled back. A map edit survives a crash through autosave and recovery and then loads in the cooker. A source control revert of the file reloads, and undoing the reload restores the edit.
- Integration: PIE start/stop leaves the editor world unchanged (deep compare before and after). [M9]
- Integration: cook from the editor gives the same output as a CLI cook. [M9]
- IPC contract: the generated TypeScript types match the Rust message types (codegen diff check in CI). Round trip of every message type through serialization in both directions. [M9] ✅ editor groundwork (`fe_editor_ipc`):
  - `editor/schema/ipc.d.ts` is tested for staleness, and `fe lint` compiles the UI's client against it with `tsc --strict`.
  - A deterministic random session of 2,000 steps (`editor/ipc/tests/session.rs`) covers edits that fail and succeed, merged drags, undo and redo, selections, saves, closing and reopening, files changed on disk and reloaded (some into JSON the kind rejects), scripts editing the model outside requests, malformed messages, and UI reloads, some first with the wrong protocol version. Every message the core sends is parsed back. After every step, the Rust mirror rebuilt from the messages equals the model, field order included.
  - The same session's transcript is replayed through the TypeScript client and mirror under Node (`editor/ui/src/ipc/replay.ts`), checked against the core's snapshot after every step. Without Node this is skipped, except in CI.
  - The protocol's rules: `hello` comes first and checks the version, malformed messages get errors (with their id when they have one), events come before the reply, errors name the document and path, and `pump` forwards changes made outside requests.
  - TypeScript unit tests (`node --test`, run by `fe lint`): ops apply as the core applies them, and so do their refusals. Updates share untouched subtrees, a `__proto__` field stays a field, replies resolve after their events are applied, errors reject their request, and a mirror that parts from the core asks for a new snapshot.
- App shell end-to-end (`fe-editor --auto`, in the `fe ci` smoke suite; skipped without the WebView2 runtime, except in CI): the real editor drives its real UI on a copy of SampleGame's content and checks the model after each step. It opens `Boot.fmap` from the file list, expands a value and types a new one, reloads the UI (the edit is still there), undoes, redoes and saves (the cooker reads the saved file back), then types a value the cooker refuses (the status bar says why and nothing changes). Clicks go through the window procedure's mouse forwarding (each waits until the page has seen its release, since scripts and input reach the page by separate paths), typing is trusted DevTools input, and real mouse input is ignored during the run. A failure reports the status bar and the mouse events the page received, with a screenshot. [M9] ✅ app shell, first slice (20 of 20 local runs passed)
  - TypeScript unit tests for the UI's text helpers (file names, JSON Pointers, shortened paths in messages), run by `fe lint` with the IPC client's.
  - Rust tests (`fe_editor`): every format the cooker reads has a document kind, the engine's fonts and shaders open byte-identical, and SampleGame's content lists and opens through a session. `fe_editor_ipc`: `files` lists what `open` can open, sorted, by the path its document will have.
- UI components (Vitest): inspector renders correct widgets from generated property schemas, outliner/asset browser virtualization with 100k items, and command dispatch from user actions. [M9]
- UI end-to-end: **Playwright** drives the real editor UI (attached over the Chromium DevTools protocol, which both WebView2 and CEF support) against a running headless editor core. Every panel opens and closes without console errors. Golden screenshots of key panels (loose threshold). [M9]
- Viewport compositing: a popup overlapping a viewport renders correctly (golden). Viewport input latency ≤ 1 frame (measured with synthetic input). [M9] ✅ First version in the D-018 spike (`fe-ui-spike --auto`, manual on a desktop session): the overlap is checked in a capture of the composited window, latency is measured from injected mouse messages to the presented frame, plus a resize stress test and native-resolution pacing. [M2.9]
- UI process recovery: kill the browser engine process → the UI reloads and restores layout and state from the core with no data loss. [M9]
- Source control: an LFS lock is acquired when a lockable asset is edited, and editing a file locked by someone else shows a warning (tested against a local test LFS server). [M9]
- Perf: open a large world (100k entities, partial load) within the time budget. Inspector with 1,000 selected entities stays responsive. [M9]

## Gameplay framework
- Unit: ECS facade (spawn/despawn, queries, change detection, events), transform propagation vs a CPU reference. [M8]
- Facade boundary: a CI check that no crate outside `fe_world` depends on `bevy_ecs` directly. [M8]
- Benchmark: system scheduling with the `bevy_ecs` executor vs `fe_core::jobs` (thread oversubscription and frame-time variance), as input to the D-006 executor decision. [M8]
- Unit: fixed-step loop determinism (same inputs → same state hash after N steps). [M10]
- Unit: save/load round trip for a world snapshot (state hash equal). [M10]
- Integration: hot reload of a gameplay crate keeps the world state and runs new code. [M10]
- Replay test: recorded input sequence → identical end-state hash (same platform/build). [M10]

## Physics
- ✅ Unit: query correctness against analytic shapes (raycast/sweep/overlap), also 100 km from the origin (`engine/physics/tests/physics.rs`). [M10]
- Determinism: N-step simulation of a stack/ragdoll scene → identical state hash across runs. [M10] ✅ For a pile of boxes: bit-identical with no job system and with 1, 3 and 7 workers, and after a full or scoped rollback (N9). Ragdolls and a state hash in game tests are still to come.
- Integration: streaming add/remove of cell bodies during the flythrough soak gives no stalls above budget and no orphaned bodies. [M10]
- Character controller scenarios (stairs, slopes, moving platforms) with scripted inputs and asserted end positions. [M10]

## Animation
- Unit: compression error within bounds per bone. Blending/additive math vs reference. [M10]
- GPU functional: GPU skinning matches CPU skinning within tolerance. [M10]
- Golden: skinned character with motion vectors under TAA (no ghosting beyond the threshold). [M10]
- Integration: animation graph state transitions driven by scripted parameters, asserting the expected states and events. [M10]

## Audio
- Unit: mixer output for known inputs (bit-exact, or within tolerance, against reference buffers), attenuation curves, voice virtualization priority. [M10]
- Integration: streaming playback with no underruns under I/O load (simulated latency). [M10]
- Offline render test: a 3D scene rendered to a WAV with a fixed listener path, compared to a reference (spectral tolerance). [M10]
