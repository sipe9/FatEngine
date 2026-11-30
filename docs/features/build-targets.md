# Build Targets, Run Modes & Standalone Packaging

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M0 (skeleton) · M1 (editor-standalone + packaged builds in CI) · M3 (`.fpak` packages) · M9 (PIE + editor launch) |
| **Crates / tools** | Cargo features + profiles, `fe build` / `fe package` / `fe run` / `fe test` ([python-tooling.md](python-tooling.md)) |
| **Depends on** | [Core](core.md), [Platform](platform.md) (mounts), [Asset pipeline](asset-pipeline.md) (cook-on-the-fly), [Runtime I/O](runtime-io-and-packaging.md) |
| **Tests** | [TESTING.md → Build targets under test](../TESTING.md#build-targets-under-test) and [TESTING.md → Build targets](../TESTING.md#build-targets) |

## Goals
- From the **first line of engine code**, maintain a **packaged-like standalone build** and an **editor build**, and keep both green in CI (D-019).
- Let developers run the game **as a real client** (own window, normal startup flow, no editor UI) straight from the editor build, **without cooking or packaging first**. This is the fast way to check client behaviour while keeping editor-build conveniences.
- Catch "works in the editor, breaks in the packaged game" bugs the day they are introduced.
- Make the packaged standalone build the **source of truth for performance numbers**.

## The test vehicle: SampleGame
All modes are exercised through **[SampleGame](../../projects/SampleGame/README.md)**, a dummy game project in `projects/SampleGame/`. It uses the engine exactly as a real game would:
- It is a separate Cargo workspace with path dependencies on engine crates.
- It has its own gameplay crate, project file, config and content.
- It adds one test map per milestone.

Engine features count as done only when they work in SampleGame.

## Run modes

| Mode | What it is | Binary (code) | Data | Window / UI | Available |
|---|---|---|---|---|---|
| **PIE** (Play-In-Editor) | Game simulated inside the editor, in an editor viewport | `fe-editor` + game module | Editor world duplicated in memory (includes unsaved changes) | Editor viewport | M9 |
| **Editor-standalone** | The game running as a **separate client process** from the editor build. Simulates the shipped client: own window, resolution/fullscreen/vsync from game settings, real startup flow (boot → startup map), no editor UI | **Editor build**: runtime + game + editor/tool code (`editor` feature) | **Intermediate assets, cooked on demand** (cook-on-the-fly into the DDC). No cook or package step | Own game window, client-only | M1 |
| **Packaged standalone** | What ships | **Game build**: runtime + game code only (no `editor` feature) | **Staged cooked data**: one `.fpak` container (M3.6; `fe package --loose` stages loose files for debugging) | Own game window | M1 |

### Editor-standalone in detail
- **How to launch:**
  - Before M9: `fe run SampleGame --mode editor-standalone`, which runs the SampleGame executable built with the `editor` feature.
  - From M9: also from the editor (**Play → Standalone**), or `fe-editor SampleGame --game [--map X]`. Both spawn a separate process of the editor build in **game mode**: the UI host and editor panels are not started, only the game client runs.
  - Both entry points run the same `editor`-feature runtime code, and tests check that they behave the same.
- **Behaves like the packaged client:**
  - The same startup sequence, game settings, window modes, input, save directories (separate `Saved/EditorStandalone/` so packaged saves are not overwritten), and fixed-step loop.
  - Assets go through the **same cook processors** on demand. The runtime always consumes the *cooked representation*; it is just produced on demand instead of read from a package. This keeps behaviour very close to the packaged build.
  - Editor-only data (data the cooker strips) is **not visible** to game code. Any access to it is a warning in development and an error in tests. This catches reliance on data that will not exist in the packaged build.
- **Keeps the editor-build conveniences:**
  - No cook or package step. Changed assets are recooked lazily on load.
  - **Live link to a running editor** (M9+): assets saved in the editor are hot reloaded into the running client. Gameplay code hot reload (dylib) also works.
  - Full dev tools: console, cvars, debug views, profiler, asserts, plus editor-build-only diagnostics such as asset source lookup ("which source file produced this?") and validation on load.
- **Client simulation options:**
  - `--resolution`, `--fullscreen`, `--window-mode`, `--vsync`.
  - `--emulate-profile win64-low` cooks on demand with another target profile's settings (texture formats, LOD bias, budgets) and enforces that profile's memory budgets. Later this extends to console profiles, approximated on PC.
  - `--clients N` for multiple local clients, reserved for multiplayer later.
- **Not a replacement for packaged testing.** It still includes editor/tool code, reads intermediate data and has a different memory and loading profile. Packaged standalone stays the gate for shipping behaviour and the reference for performance.

## Configurations

| Config | Optimization | Asserts | Logging | Dev tools / cvars / console | Automation hooks | Typical use |
|---|---|---|---|---|---|---|
| `debug` | none | all | full | yes | yes | debugging |
| `development` | optimized, debug info | `fe_assert!` | full | yes | yes | daily work, editor, PIE, editor-standalone |
| `test` | shipping-level (LTO) | `fe_verify!` only | errors + test channel | no | **yes** | **packaged standalone CI, perf numbers** |
| `shipping` | full (LTO, codegen-units=1) | none | errors only (to file) | no | no | release |

- Editor builds (PIE, editor-standalone) exist in `debug` and `development` only.
- Packaged standalone exists in all configs. `test` is identical to `shipping` apart from a small, compiled-in automation interface.
- `shipping` gets its own smoke test, boot to frame N and exit cleanly, so that it also never breaks.

## Cargo setup
- Cargo features on runtime crates and the SampleGame crate: `editor` (editor-only code paths, cook-on-the-fly, live link), `dev_tools` (console, cvars, debug draw, profiler UI), `automation` (test hooks), `profiling` (Tracy).
- **Feature unification hazard:** Cargo merges the features of all crates built together. The packaged standalone target is therefore always built with a **separate Cargo invocation** (`cargo build -p sample_game --no-default-features --features automation --profile test-pkg`), never together with editor or tool crates. `fe build --target standalone` enforces this. SampleGame being its own workspace helps as well.
- **Dependency firewall:** a CI check (`cargo tree` on the packaged standalone build) fails if any tool or editor crate appears in its dependency graph: `fe_cook`, `fe_import`, `fe_ddc`, `fe_py`, `fe_editor*`, `fe_shader` (the compiler, not the runtime shader library).
- Cargo profiles: `dev`, `release` (development config), `test-pkg` (test config), `shipping`.

## Staging and packaging (packaged standalone)
- `fe package SampleGame --platform win64 --config test|shipping` runs:
  1. Build the standalone executable in a separate Cargo invocation.
  2. Cook the project for the target profile (with the shared DDC).
  3. Package: the cooked content as one `.fpak` container (`fe-cook pak`, M3.6), or loose cooked files with `--loose`.
  4. Stage into `Staged/<Platform>-<config>/<Project>/`, laid out exactly like the final shipped game:
  ```
  Staged/Win64-test/SampleGame/
  ├─ SampleGame.exe
  ├─ D3D12/                (Agility SDK redistributables)
  ├─ Content/              (SampleGame.fpak; patches as further .fpak files of higher priority)
  └─ Config/               (cooked config only)
  ```
- **Isolation:** packaged tests copy the staged directory to a temporary location **outside the repo** and run it from there. In packaged builds, the platform file system only resolves the mount points (`/game` → the staged content, `/save` and `/cache` → user directories). Any absolute path or path into the source tree is rejected. In the `test` config, every file open is logged so tests can assert that nothing outside the mounts is touched.

## Automation interface (all modes): MCP
- The automation protocol is **MCP** (D-020), described in [agent-control-mcp.md](agent-control-mcp.md). Every mode hosts the in-process MCP server in `debug`, `development` and `test` configs. AI agents and the `fe test` runner use the same tools: real input injection, screenshots, state queries, sync and step mode, and commands.
- PIE is driven through the editor's MCP tools: start PIE on a map, then use the same client tools.
- The **same test script** drives all three modes. Only the launch differs (`fe test --mode pie|editor-standalone|packaged|all`).
- Collected results: frame stats JSON, render graph timings, captures for golden tests, logs, a file access log (packaged), an editor-only data access log (editor-standalone), and session recordings (`.fereplay`).

## Work breakdown
1. M0: Cargo features and profiles, `fe build --target editor|standalone --config ...`, dependency firewall check, SampleGame skeleton (project file, own workspace, launcher)
2. M1: editor-standalone run mode (`editor` feature build, window/client options, separate save dir). In M1 it loads placeholder data; cook-on-the-fly comes in M3
3. M1: `fe package SampleGame` producing a staged packaged build (exe + loose cooked `Boot` map) and the isolated run
4. M1: MCP automation server in all modes + `fe test` as an MCP client (see [agent-control-mcp.md](agent-control-mcp.md))
5. M1: CI runs boot smoke tests in editor-standalone and packaged modes on every merge
6. M3: cook-on-the-fly in editor-standalone; switch packaged staging to `.fpak`; editor-only data access checks
7. M3+: editor-standalone/packaged parity golden tests (see TESTING.md)
8. M3+: `--emulate-profile` target profile emulation
9. M9: PIE, **Play → Standalone** and `fe-editor --game` entry points, live link hot reload into running editor-standalone clients

## Networking (D-021)
- An M13 addition: a **dedicated server** target (Cargo feature `server`: headless, no renderer, audio or window crates, enforced by an extended dependency firewall), plus `--clients N --server listen|dedicated` and network emulation for PIE and editor-standalone. See [networking.md](networking.md).
- Until then, keeping simulation free of renderer/audio dependencies (rule N1) is checked from M1 by a **simulation-only build** of SampleGame's gameplay crate that links no presentation crates (see TESTING.md).

## Open questions
- Should the packaged build also be smoke-tested on a clean VM image (no dev tools or SDKs installed) nightly, to catch missing redistributables? Recommended from M3.
- Should editor-standalone be allowed to run on *unsaved* editor state (snapshot sent over live link), or only on saved assets? Leaning towards saved only, for predictability. PIE covers unsaved state.
