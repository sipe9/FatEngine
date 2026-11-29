# SampleGame (dummy game project)

A small game project that **uses FatEngine the same way a real game team would**. It is the main vehicle for testing in editor mode and in standalone (packaged-like) mode from the start of development. See [build-targets.md](../../docs/features/build-targets.md) and [TESTING.md](../../docs/TESTING.md#build-targets-under-test).

## Why a separate project
- It proves the engine/project boundary early: game code can use only the engine's public API, and content lives in the project, not in the engine.
- It is a **separate Cargo workspace** that depends on engine crates by path. This matches how a licensee's game would consume the engine. It also means the standalone build of the game never unifies features with editor or tool crates.
- Every milestone demo is a SampleGame map, and every map runs in CI in **editor-standalone** mode (editor build, own window, uncooked data) and **packaged standalone** mode (staged cooked build). From M9 it also runs in **PIE**.
- Agents can build, launch and play it through MCP (`fe-mcp`), with real input and screenshots. Test scripts use the same tools ([agent-control-mcp.md](../../docs/features/agent-control-mcp.md)).

## Status
M0: the project skeleton exists (project file, own workspace, launcher, `Config/Game.toml`). It runs headless for `--frames N` ticks in editor-standalone and packaged modes, and CI smoke-tests both (`fe test smoke`). The `Boot` map and the window arrive in M1.

## Layout
```
projects/SampleGame/
├─ SampleGame.fproject   # project file: name, GUID, engine version, startup map, target profiles
├─ Cargo.toml            # own workspace: game crate depends on engine crates (path deps)
├─ src/
│  ├─ lib.rs             # gameplay: components, systems, game mode (hot-reloadable in dev)
│  └─ main.rs            # thin launcher: fe_game::run::<SampleGame>()
├─ Config/               # project config layers (default, win64, ...)
├─ Content/              # intermediate assets: text in Git, *.bulk in LFS
│  └─ Maps/
├─ Tests/                # project automation scripts (Python MCP clients, run by `fe test`)
│  ├─ replays/           # recorded sessions (*.fereplay), replayed in every run mode by
│  │                     # `fe test replay` (boot_input.fereplay: keys, text, mouse, wheel)
│  ├─ boot.py
│  └─ maps/              # per-map camera paths + golden/perf test definitions
└─ (generated, ignored) Cooked/  Saved/  ../../Staged/Win64-<config>/SampleGame/
```

## Cargo features of the game crate
- `editor`: forwards `fe_*/editor`. Turns on editor-mode loading of intermediate data and cook-on-the-fly.
- `dev_tools`, `automation`, `profiling`: forwarded to the engine.
- Standalone: `--no-default-features --features automation --profile test-pkg` (the `test` config).

## Maps by milestone
Each map is the exit demo of its milestone, so it grows with the engine. Content is generated procedurally by `fetools` wherever possible, to avoid licensing issues and to keep the repo small.

| Map | Milestone | Content | Tests (editor-standalone + packaged; + PIE from M9) |
|---|---|---|---|
| `Boot` | M1 | Empty world, window, clear color, on-screen input echo, quit | Boot, run N frames, clean exit, file access audit (packaged), **agent input loop over MCP**: inject keys/mouse/gamepad → screenshot shows echoed input |
| `Instances100k` | M2 | 100k GPU-culled instanced meshes | Golden, perf, CPU cost scaling |
| `ImportedScene` | M3 | glTF scenes imported + cooked | Golden, load time, package-only loading |
| `VGeoField` | M4 | Billion-triangle instanced virtual geometry | Golden, LOD stability, streaming camera cuts, perf |
| `VTGallery` | M5 | Texture-heavy scene with streamed VT | Golden vs non-VT, no-holes streaming, perf |
| `LightingLab` | M6 | Lights, VSM, sky, fog, materials | Golden (+ reference path tracer), perf |
| `GICornell`, `GIInterior`, `GIOutdoor` | M7 | GI test scenes | Ground truth, leak test, dynamic response, stability, perf |
| `OpenWorld16k` | M8 | Procedural 16 × 16 km world with terrain and HLOD | Streaming soak, budgets, origin rebasing |
| `PlayableSlice` | M10 | Character controller, physics props, animation, audio, save/load | Scripted playthrough, replay determinism, perf, simulation-only headless run |
| `PlayableSlice` (multiplayer) | M13 | Same, with 4 clients + dedicated/listen server | Prediction/reconciliation under emulated latency/loss, bandwidth budgets, agents controlling several clients at once |

SampleGame gameplay code follows the networking ground rules (N1–N11 in [networking.md](../../docs/features/networking.md)) from the first line, so it serves as the reference example for game teams.

## Rules
- The engine repo **never depends on SampleGame**, and SampleGame uses no engine internals. Rust visibility enforces this, and a CI check confirms it.
- Engine-internal feature samples and micro-tests stay in `samples/` and `tests/`. SampleGame is the **full-project integration test**.
- If something can only be done by editing engine code instead of project code or content, that is an engine API gap: file it.
