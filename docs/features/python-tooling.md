# Python Tooling

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M0–M1 (skeleton), grows with each milestone |
| **Packages** | `tools/py/fetools` (Python), `tools/py_bindings/fe_py` (PyO3) |
| **Depends on** | — (wraps Cargo and the Rust tools) |
| **Tests** | [TESTING.md → Python tooling](../TESTING.md#python-tooling) |

## Goals
- Provide one developer entry point, `fe`, for building, running, cooking, testing and CI.
- Give technical artists and designers a scripting surface (batch import, validation, editor automation).
- Own the test reporting: golden image comparison, perf regression analysis and HTML reports.

## Non-goals
- Python never runs in the shipping runtime (D-001).
- Heavy data processing (mesh clustering, texture compression) is not done in Python. That work happens in Rust and is called through `fe_py`.

## Design
- **Environment:** Python 3.12+, managed by **uv** (lockfile committed). Lint and format with **ruff**, type-check with **pyright** (strict for `fetools`), test with **pytest**.
- **CLI (`fe`):**
  - `fe build [--config dev|release|shipping] [--platform win64]`: wraps `cargo` with the right features and profiles
  - `fe editor [-- fe-editor args]`: builds the editor's web UI (`npm ci` when needed, then Vite) and `fe-editor`, and runs it on the project. `-- --ui-url http://localhost:5173` loads the UI from `npm run dev` in `editor/ui`, with hot reload
  - `fe setup`: installs the toolchains, runs `git lfs install`, and checks LFS hooks and locking config
  - `fe build --target editor|standalone`: the standalone target is always a separate Cargo invocation, followed by the dependency firewall check ([build-targets.md](build-targets.md))
  - `fe run <app> [args]`: runs the game, editor or samples with standard dev flags
  - `fe cook <project> --platform win64 [--incremental]`: drives `fe-cook`
  - `fe package <project> --platform win64 --config test|shipping`: build + cook + package + stage into `Staged/` (standalone)
  - `fe test [unit|gpu|golden|perf|cook|editor|standalone|all] [--mode pie|editor-standalone|packaged|all]`: runs test suites and collects results into JSON and HTML. The runner is an **MCP client** (Python `mcp` SDK) talking to the instance under test. Runtime suites default to `editor-standalone` + `packaged`, and add `pie` once the editor exists
  - `fe mcp`: runs the **`fe-mcp` broker MCP server** (stdio), which agents register through the project `.mcp.json`. It builds, launches, attaches to and proxies editor and client instances ([agent-control-mcp.md](agent-control-mcp.md))
  - `fe test replay <file.fereplay>`: replays a recorded agent or test session and checks its checkpoints
  - `fe golden update|diff`: reviews and approves golden image changes
  - `fe perf compare <baseline> <run>`: perf regression report
  - `fe gi-reference run [--demo NAME]`: the GI exit demos against the reference path tracer on the GPU (M7.9; [global-illumination.md](global-illumination.md#implemented-m79-the-exit-demos))
  - `fe ddc stats|prune`: derived data cache maintenance
  - `fe doctor`: checks the toolchain, SDKs, GPU features and drivers (GPU via `fe-gpu`, from M2.1)
  - `fe gpu [-- --json|--gpu <adapter>|--gpu-debug <level>]`: every adapter with its capabilities and the D-003 verdict (M2.1)
  - `fe shader gen-types [--check]` / `fe shader compile <path> --entry <fn> --stage <stage>`: GPU-shared struct header and ad-hoc compiles (M2.3)
  - `fe launcher`: a window (tkinter with the sv-ttk theme, light or dark) for trying features without remembering arguments. `launcher.cmd` in the repository root opens it with a double-click, without a console window (`launcher` from a POSIX shell):
    - **Run tab:** curated scenarios (`fetools/scenarios.py`: a map plus game arguments, grouped by feature), and every map found in the project's `Content/**/*.fmap` with its notes. Picking a scenario fills the toggles: scene path, sun shadows, HZB occlusion, software raster, one debug-view list (virtual geometry, virtual textures, lights, shadows), GPU and its debug layer, window size and mode, vsync, frames, a perf report and free arguments. Launch runs `fe run` (editor target by default, cooking on the fly, or the packaged build). With a perf report, the slowest GPU passes are printed when the game exits.
    - **Tests tab:** single golden tests (`fe golden run --test`), GPU test files (`cargo test -p fe_gpu_tests --test`, with a name filter and an option for the local GPU instead of WARP), all goldens, `fe ci --quick`, and links to the golden report and the dashboard.
    - Every action shows its command line, to copy into a terminal. Output streams into the window, and Stop all ends running jobs with their child processes. Settings are kept in `%LOCALAPPDATA%/FatEngine/launcher.json`.
    - The scenario list is shared with the dashboard's showcase renders (scenarios with a frame count). Add a scenario when a feature gains a debug view or a toggle; a unit test checks that every scenario's flags exist in the game's argument parser.
- **PyO3 bindings (`fe_py`):** expose the asset database (query, import, edit intermediate assets), the cooker API and the reflection-based property access. The editor embeds the same API for its scripting console (see [editor.md](editor.md)).
- **DCC integration:** a Blender add-on (Python) for one-click export/import into the intermediate format with correct units and axes. Maya and Houdini later.
- **Test content generator:** procedural scene generation (instanced geometry fields, texture-heavy scenes, large terrains) for tests and benchmarks, so tests do not depend on licensed content.

## Work breakdown
1. Package skeleton with uv, ruff, pyright and pytest; `fe` CLI with `build` / `test` / `doctor`
2. CI scripts using the same `fe` commands (CI and local runs stay identical)
2b. ✅ `fe mcp` broker (MCP SDK, stdio) + stdlib MCP clients (HTTP for instances, stdio for the broker) used by `fe test`, M1.5–M1.6
3. Test result collection (JUnit XML + JSON) and HTML report
4. Golden image tooling (FLIP comparison, approval workflow)
5. Perf compare tooling
6. `fe_py` bindings (asset DB, cooker), M3+
7. Blender add-on, M3+

## Open questions
- Which CI system: GitHub Actions, Buildkite, Jenkins or TeamCity? Self-hosted GPU runners are needed whichever we choose.
