# Automation & Agent Control (MCP)

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M1 (client: input, capture, logs, sync; `fe-mcp` launcher) · M2–M8 (each feature adds its tools) · M9 (editor: commands, UI tree, PIE) |
| **Crates / tools** | `fe_automation` (capability registry, input injection, recording), `fe_mcp` (MCP server, Rust `rmcp` SDK), `fe-mcp` launcher/broker (Python, in `fetools`) |
| **Depends on** | [Core](core.md) (reflection), [Platform](platform.md) (input event layer), [Build targets & run modes](build-targets.md) |
| **Tests** | [TESTING.md → Automation & agent control](../TESTING.md#automation--agent-control) |

## Goals
- Let AI agents (Claude Code or any MCP client) **fully control the editor, editor-standalone clients and packaged test builds, the same way a user would**: see the screen, press keys, move and click the mouse, use a gamepad, and read what happened.
- Build this **into the engine from the start**, not add it later. Every feature exposes its observable state and actions as it is built.
- Use **one protocol for agents and for automated tests.** MCP (Model Context Protocol) is *the* automation protocol (D-020). The `fe test` runner is an MCP client, so whatever an agent can do, a test can do, and the reverse.
- Make agent sessions **reproducible**: deterministic stepping, plus recording that turns any agent session into a replayable regression test.
- **Safe by construction:** localhost-only, authenticated, permission tiers, and compiled out of shipping builds.

## Non-goals
- Remote control over the network (beyond localhost), and control of shipping builds.
- Replacing the editor's Python scripting. MCP tools and Python scripts call the same command layer, so they complement each other.

## Architecture
```
 Agent (Claude Code, other MCP clients)           fe test runner (pytest + MCP client)
          │ stdio                                            │
          ▼                                                  ▼
 ┌─────────────────────────────────────────────────────────────────────┐
 │ fe-mcp  (launcher/broker MCP server, Python/fetools)                │
 │  build · cook · package · launch editor/editor-standalone/packaged  │
 │  list/attach instances · proxy tool calls · collect artifacts       │
 └──────────────┬──────────────────────┬──────────────────────┬────────┘
                │ Streamable HTTP (localhost + per-session token)
                ▼                      ▼                      ▼
     ┌───────────────────┐  ┌────────────────────┐  ┌────────────────────┐
     │ fe-editor          │  │ editor-standalone  │  │ packaged (test cfg)│
     │ fe_mcp server      │  │ fe_mcp server      │  │ fe_mcp server      │
     │ editor + game tools│  │ client tools       │  │ client tools       │
     └─────────┬─────────┘  └─────────┬──────────┘  └─────────┬──────────┘
               └──────────── fe_automation (shared) ───────────┘
                 capability registry · input injection · capture
                 · state queries (reflection) · sync · recording
```
- **In-process server (`fe_mcp`)**: each running instance (editor, editor-standalone, packaged `test`/`development`) hosts an MCP server using the official Rust SDK (`rmcp`), over **Streamable HTTP on 127.0.0.1**. It writes a discovery file (`Saved/Agent/<instance>.json`: PID, port, token, mode, project) for the broker. It also supports stdio when the process is launched directly by an MCP host.
- **Broker (`fe-mcp`)**: the single MCP server an agent registers (a project-level `.mcp.json` → `uv run fe mcp`). It provides build/launch/lifecycle tools and **proxies** tools from the instances it attaches to, so agents never deal with ports or tokens. It is in Python because it orchestrates `fetools` (build, cook, package).
- **`fe_automation`**: transport-agnostic capability layer. Tools are registered from Rust with typed parameters, and the JSON schemas are generated through `fe_reflect`. Features register their own tools (renderer, streaming, GI, …) behind the `automation` Cargo feature.
- **Main-thread safety:** tool calls are queued and run at a defined point in the frame (after input polling, before simulation), so agent actions are frame-coherent and race-free.

## Tool surface

### 1. Real input (as if from the user)
- `input.key` (down/up/press, with modifiers), `input.text`, `input.mouse_move` / `mouse_button` / `mouse_drag` / `mouse_wheel` (window pixels or normalized coordinates), `input.gamepad` (buttons, sticks, triggers, per pad), `input.sequence` (a timed script: "hold W for 30 frames while moving the mouse right").
- **Injection point:** synthetic events enter the **platform input event queue**, the same queue that Raw Input and GameInput feed (see [platform.md](platform.md)). Everything downstream is the real path: action mapping, UI focus, gizmos, the camera, gameplay. This works when the window has no focus and on headless CI runners.
- **OS-level mode** (`os_level: true`): uses `SendInput` for true end-to-end tests of the platform layer itself. It needs window focus, so it is used only in dedicated tests.
- **Editor web UI:** clicks and keys reach the UI through the browser engine's input pipeline (Chromium DevTools protocol `Input.dispatch*`, the same mechanism Playwright uses), so the UI behaves as it would for a person. Viewport input goes into the engine queue as above.
- Frame-accurate timing: actions can be scheduled on frame N or after condition X.

### 2. Observation
- `capture.screenshot` (the whole window, an editor panel, or a viewport) returned as an MCP image. `capture.render_target` (dev: any named render-graph resource, e.g. depth, GI probes, VT residency) and `capture.debug_view`.
- `ui.snapshot`: a structured tree of UI elements (role, name, stable test ID, bounds, enabled/checked/value). In the editor it comes from the web UI accessibility tree, with stable `data-fe-id` attributes on all interactive elements. In the game it comes from the game UI widget tree. `ui.click(id)` resolves the element's bounds and injects a *real* click there.
- `world.query`: entities and components through reflection (filter by type, name, tag, bounds), `world.inspect(entity)`, `world.project(entity) → screen position`, so an agent can click on an object in the viewport.
- `engine.stats` (frame time, render graph pass timings, memory budgets, streaming state), `engine.logs` (tail, filtered by level or category, plus MCP log notifications), `engine.cvars` (get/set in dev configs).

### 3. Commands
- **Editor:** every editor `Command` (D-007 architecture) is exposed as a tool automatically: open/create/rename/move assets, import, place/transform entities, set properties, undo/redo, save, validate, cook, start/stop PIE, **Play → Standalone**, and source control status/lock. Agents and users share one command/undo stack, so every agent edit can be undone in the editor.
- **Client (both standalone modes):** load map, console commands (dev configs), teleport/set camera, time scale, pause, quit.

### 4. Synchronization and determinism
- `sync.wait_frames(n)`, `sync.wait_until(condition)` (map loaded, streaming idle, PIE running, shaders compiled, GI converged), with timeouts.
- `sync.step_mode(on)` + `sync.step(n)`: fixed timestep with frame-by-frame advance, so observe → act → observe loops are deterministic.

### 5. Recording and replay
- Every session can be **recorded** (inputs and commands with frame stamps, plus checkpoints of screenshots and state hashes) to a `.fereplay` file.
- `fe test replay <file>` replays the session and checks the checkpoints. An exploratory agent session therefore becomes a regression test with one command.

### 6. Launcher/broker tools (`fe-mcp`)
- `build`, `cook`, `package`, `launch(mode: editor|editor-standalone|packaged, project, map, config, window options, --emulate-profile)`, `instances.list`, `instances.attach`, `instances.stop`, `artifacts.get` (logs, captures, perf JSON, crash dumps).

## Security and safety
- Server is compiled in only with the `automation` feature (debug, development and `test` configs). **It does not exist in shipping builds** (the dependency firewall check verifies this).
- The server binds to localhost only, and each session gets a random token, readable only through the discovery file in the user's `Saved/` directory.
- The packaged `test` config starts the server only with an explicit `--agent` flag. Editor and editor-standalone builds start it by default (configurable).
- **Permission tiers:** `observe` (captures, queries, logs) → `interact` (input, client commands) → `edit` (editor commands that modify assets) → `destructive` (delete, source control commit/push, mass operations). The higher tiers require opt-in per session, and `destructive` additionally shows a confirmation in the editor UI unless `--agent-allow-destructive` is passed.
- **Visibility:** the editor shows an "Agent connected" indicator. Agent actions are written to the editor log and the undo history with an `[agent]` tag.

## Implementation status (M1.5)
- **Crates:**
  - `fe_automation` (sync): commands, the thread-safe `AutomationHandle`, and the main-loop `AutomationHub`. The hub handles scheduled input (key releases), frame waits and step mode.
  - `fe_mcp`: an `rmcp` 3.x Streamable HTTP server on its own thread with a current-thread Tokio runtime and axum. It binds 127.0.0.1 only and checks a bearer-token middleware.
  - Both are optional dependencies of `fe_game` behind the `automation` feature, so shipping links neither (firewall-checked).
- **Starting it:** `--agent` (plus `--agent-port`, `--agent-file`, `--agent-tier observe|interact`). In M1 the server starts only when asked, in every mode. The editor (M9) will start it by default.
- **Discovery file:** default `<temp>/FatEngine/agents/<project>-<pid>.json` containing URL, token, PID, project, mode and tier. It is written atomically and removed on shutdown. The token never appears in logs.
- **Main-loop integration:**
  - Commands run at the automation point: after the pump, before the event drain.
  - Agent-attached runs are paced to real time even when headless.
  - In step mode the simulation runs only stepped ticks, one tick per loop iteration, so scheduled input lands on exact ticks.
- **Shutdown:** in-flight responses are drained (up to 2 s) before sessions close, so `app_quit` gets its reply.
- **Tools implemented** (MCP names use `_`):
  - `engine_info` (includes `gpu`: adapter, capabilities, validation counts; M2.1), `engine_stats` (frame timing + engine counters, M1.8), `engine_logs` (from the `fe_core` log ring buffer), `capture_screenshot` (PNG image content), `game_state` (`Game::debug_state`)
  - `input_key`, `input_text`, `input_mouse_move`, `input_mouse_button`, `input_mouse_wheel`, `input_gamepad` (buttons and axes, M1.11)
  - `sync_wait_frames`, `sync_step_mode`, `sync_step`, `app_quit`
- **Tested end to end** (`fe test smoke`): editor-standalone and packaged builds are driven over HTTP by the `fetools` MCP client. The test checks input → game state → screenshot pixel → release/text → token rejection (401) → quit → discovery cleanup, plus the observe-tier restrictions.
- **Later:** OS-level `SendInput` and UI trees.

## Recording and replay (M1.10)
- **Recording** (`--record file.fereplay`, dev and automation builds; also the broker's `fe_launch {record}`): the per-tick `InputCommand`s the simulation consumed (rule N2; only ticks where something changed), plus `Game::checkpoint()` simulation state every 30 ticks and at the end. Header fields: project, map GUID, tick rate, recorded mode and build.
- **Replay** (`--replay file`): feeds the recorded commands instead of live input, verifies every checkpoint, and stops at the recorded end tick. On a divergence it reports the first diverging tick with expected and actual state, exit code **8**. Incompatible recordings (other project, map or tick rate) are rejected with exit code 3.
- **Checkpoints hold simulation state only**, no run mode or presentation data. That is why a recording from editor-standalone **verifies in the packaged build**: a cross-mode determinism check, run in CI.
- **Regression replays:** recordings in `projects/<Project>/Tests/replays/*.fereplay` are replayed in both run modes by `fe test replay` (`--file x.fereplay` replays specific files). Any agent session recorded with `fe_launch {record}` can be committed there and becomes a regression test.
- **After an intentional simulation or checkpoint change**, committed replays diverge by design. `fe test replay --update` re-records the scripted ones (`COMMITTED_REPLAYS` in `fetools/suites.py`) and verifies them; review the diff like a golden-image update. This happened in M1.11, when gamepad state joined SampleGame's checkpoint.
- Exact float round-trip in JSON is required (`serde_json` `float_roundtrip`). The first replay run caught a last-digit mismatch without it.
- **Later:** screenshot checkpoints (needs deterministic rendering across GPUs and drivers; golden-image style), and recording of automation commands for richer debugging.

## Broker (M1.6): using it from Claude Code and other MCP hosts
- **Registration:** the project-level [`.mcp.json`](../../.mcp.json) registers the `fatengine` server (`uv run --quiet --project tools/py fe mcp`). Claude Code offers it when opened in the repo and asks for approval the first time. Other hosts can run the same command.
- **Broker tools:**
  - `fe_build`, `fe_cook`, `fe_package`
  - `fe_launch`: builds as needed and starts editor-standalone, or packaged from an isolated staged copy; windowed (default), borderless, hidden or headless.
  - `fe_instances`: attached instances, plus live ones found in the default discovery directory.
  - `fe_attach` (by PID), `fe_stop` (quit, or `detach_only`), `fe_game_call` (any instance tool by name).
- **Proxied tools:** every tool of the attached instances (`engine_info`, `input_key`, `capture_screenshot`, …) appears in the broker's tool list with an optional `instance` argument. It defaults to the most recently launched or attached instance. When instances come and go the broker sends `tools/list_changed`. Screenshots pass through as image content.
- **Hygiene:**
  - stdout is reserved for the protocol: child output goes to stderr, game logs go to per-instance files under the broker's temp directory.
  - When the broker exits, instances it launched are quit (or killed). Attached ones are left running.
- **Long operations:** the first `fe_launch` compiles the game, which can take minutes. If your MCP host times out tool calls, run `fe build` first or raise its tool timeout (Claude Code: `MCP_TOOL_TIMEOUT`).
- **Tested end to end** (`fe test broker`, part of CI): over stdio it checks launch → `tools/list_changed` → proxied input, step and screenshot → `fe_game_call` → discovery and attach of an externally started instance → stop → clean exit.

## Work breakdown
1. M1: `fe_automation` core (registry, frame-queued execution, schema generation), `fe_mcp` server (rmcp, Streamable HTTP, discovery, token)
2. M1: input injection at the platform event queue (keyboard, mouse, gamepad, sequences) + screenshot + logs + `wait_frames` + step mode
3. M1: `fe-mcp` broker (Python `mcp` SDK): launch, attach, proxy, artifacts. Project `.mcp.json`. `fe test` switches to the MCP client
4. M1: recording + replay
5. M2–M8: feature tools (render targets, stats, streaming state, GI convergence, world queries) added as each feature lands
6. M9: editor command tools (auto-exposed), UI snapshot + `data-fe-id` convention, web UI input via CDP, PIE / Play → Standalone tools, permission tiers + editor indicator
7. M10: gameplay state tools, game UI widget tree

## Open questions
- Should agents get a **video/frame stream** (e.g. low-res frames at an interval as MCP resources with subscriptions) in addition to on-demand screenshots? Useful for gameplay agents. Measure cost first.
- When MCP spec revisions arrive, the protocol version is pinned per release and upgrades are tested against both SDKs (Rust server, Python client).
