# Editor & Content/Designer Pipeline

| | |
|---|---|
| **Status** | Groundwork: the editor model (`fe_editor_model`, [below](#implemented-groundwork-the-editor-model)) |
| **Milestone** | M9 (v1). Small viewers/tools come earlier, as needed |
| **Crates** | `fe_editor` (app + UI host), `fe_editor_model` (documents, commands, undo), `fe_editor_ipc` (messages + TS codegen), `fe_editor_viewport` |
| **Frontend** | `editor/ui`: TypeScript + React + Vite (D-007) |
| **Depends on** | [Asset pipeline](asset-pipeline.md), [Core](core.md) (reflection), [Renderer](renderer.md), [World streaming](world-streaming.md), [Python tooling](python-tooling.md) |
| **Tests** | [TESTING.md → Editor](../TESTING.md#editor) |

## Goals
- Provide a **separate editor application** (`fe-editor`) that works on **intermediate data**. The editor never edits cooked data. The game runtime has no dependency on editor code.
- Use the **same renderer** as the game in the editor viewports (WYSIWYG), including virtual geometry, VT and GI.
- Give designers and artists a complete workflow: import, organize, build worlds, configure gameplay data, play-test, and cook.
- Make the editor scriptable and automatable from Python (batch operations, validation, tests).
- Scale to large teams and worlds: one file per entity, partial world loading, source control integration.

## Non-goals (v1)
- Real-time multi-user editing sessions (design for it, implement later).
- Built-in DCC-grade modeling. Use external tools, with live link later.

## Architecture
```
┌──────────────────────────────────────────────────────────────────────────┐
│ editor/ui  (TypeScript + React, embedded browser engine, D-007/D-018)    │
│   docking layout · panels · inspector · node graphs · asset browser      │
│   holds NO authoritative state: renders state, sends commands            │
├───────────────▲──────────────────────────────────────────┬───────────────┤
│   state diffs │ typed IPC (generated TS types) · fe:// bulk data         │ commands
├───────────────┴──────────────────────────────────────────▼───────────────┤
│ fe_editor (Rust)   UI host · viewport compositing · window management    │
│ fe_editor_model    documents · selection · transactions/undo · commands  │
│                    property schemas via fe_reflect · Python scripting    │
├───────────────┬──────────────────────────┬───────────────────────────────┤
│ asset DB /    │ editor world (ECS, f64,  │ cook-on-the-fly / DDC /       │
│ registry      │ partial cell loading)    │ validation / source control   │
├───────────────┴──────────────────────────┴───────────────────────────────┤
│ runtime engine crates (renderer → native viewport swapchains, world, ...)│
└──────────────────────────────────────────────────────────────────────────┘
```
- **Rust core is authoritative.** Every change goes through a `Command` in a `Transaction`, whether it comes from the UI, a Python script, a gizmo drag in the viewport or (later) a remote collaborator. This gives undo/redo, dirty tracking, autosave, scripting and future multi-user sync from a single mechanism.
- **Web UI frontend (D-007):**
  - React + TypeScript, built with Vite. Hot module reload works during editor development.
  - Component foundations: a docking layout manager, a node graph library (materials, animation graphs, scripting), virtualized trees and tables (outliner, asset browser), and a curve editor. Licenses are checked during the D-018 spike.
  - A design system with themes (dark/light, high contrast) and keyboard-first command palette, plus user-configurable shortcuts and layouts.
- **IPC:**
  - The core publishes **state snapshots and diffs** (selection, document trees, property values) to the UI. The UI sends **commands**.
  - The message types and the property schemas (from `fe_reflect` attributes: widget type, range, tooltip, category) are **generated as TypeScript**. Adding a reflected field to a Rust component makes it appear in the inspector with no hand-written UI code.
  - Bulk data (thumbnails, texture previews, large lists) goes through a custom `fe://` scheme, not JSON messages.
  - Custom panels can be registered by plugins (Rust) or scripts (Python + a small TS/React panel) for project-specific tools.
- **Viewports** are native engine swapchains (D3D12) composited with the UI (D-018). The engine renders 3D; the web UI renders only 2D chrome and overlays such as toolbars and stats. Gizmos, selection outlines, grids and icons are drawn by the engine in the viewport.
- **Input:** viewport input goes straight to the engine (no round trip through the browser engine), so camera navigation and gizmo drags have no added latency.
- **Play modes** (see [build-targets.md](build-targets.md)):
  - **PIE:** the editor world is cloned into a separate game world in the same process. Fastest iteration, and includes unsaved changes.
  - **Play → Standalone (editor-standalone):** spawns a separate process of the editor build in game mode (`fe-editor <project> --game`). It has its own window, the real client startup flow and no editor UI, and loads intermediate data cooked on demand. No cook is needed. Assets saved in the editor are hot reloaded into the running client through live link.
  - **Launch packaged:** cook + package + run the staged build (`fe package`), to check final behaviour.
- **Agent control (MCP):** the editor hosts an MCP server from day one. Every editor command is exposed as a tool, the web UI exposes an element tree with stable `data-fe-id` test IDs, and agents can drive the UI and viewports with real input. See [agent-control-mcp.md](agent-control-mcp.md).

## Feature list (v1)
| Area | Features |
|---|---|
| Asset browser | Folders, search/filter by type and tags, thumbnails, import (drag and drop), reimport, references viewer, validation status |
| World editing | Outliner (hierarchy, layers), place/transform with snapping, gizmos, multi-select, prefabs/level instances, data layers, world partition minimap (load/unload regions) |
| Inspector | Reflection-based component and property editing, multi-object editing, asset reference pickers |
| Material editor | Node graph → generated shader, live preview, material instances |
| Terrain tools | Sculpt, paint layers, import heightmaps (see [terrain.md](terrain.md)) |
| Data authoring | Data tables / gameplay definitions (typed by Rust structs through reflection), curve editor |
| Play-testing | PIE, **Play → Standalone** (editor-standalone client with window options and `--emulate-profile`), simulate mode, possess/eject camera, live tweaking of cvars |
| Agent control | MCP server, "Agent connected" indicator, per-session permission tiers, agent actions tagged in log and undo history, session recording → replay test |
| Build | Cook for the target platform, cook status, launch on device (later) |
| Scripting | Python console + script library (via `fe_py`), editor utility scripts, startup scripts |
| Source control | Git + LFS (D-012): file status overlays, **LFS lock acquire on edit** of lockable assets, "locked by X" warnings, commit/push dialogs, conflict helpers for text assets |
| Diagnostics | Log panel, validation results, profiler hooks, render debug views |

## Content and designer pipeline
1. **Artists** author in their DCC tools and import through the editor (or batch import with Python). Import settings are saved in the intermediate asset, so reimport can be repeated with the same result.
2. **Technical artists** build materials, VT stacks, foliage rules and validation rules.
3. **Level designers** block out with simple shapes, then place prefabs and level instances in the partitioned world, set up data layers, and play-test with PIE.
4. **Game designers** author gameplay data (tables and definitions) and scripting (D-013), and tune values live during PIE.
5. **Saving** writes text intermediate files (one per entity), so they merge in source control. Validation runs on save.
6. **CI** cooks per platform with the shared DDC, runs the content validation and automated tests, and produces builds.
7. **Hot reload** sends cooked changes from the editor to a running game (PC first, consoles later) for fast iteration.

## Work breakdown
0. ✅ **UI host spike (D-018), M2.9:** WebView2 composition prototyped and measured, CEF assessed; recommendation (a) with host-routed viewport input ([spikes/d018-ui-host.md](../spikes/d018-ui-host.md))
1. App shell: UI host, docking layout, panels, settings, theming, command palette
2. Editor model: documents, commands, transactions, undo/redo (heavily tested) + IPC + TS codegen. 🟨 The model is done (`fe_editor_model`); selection, autosave, IPC and TypeScript codegen are open
3. Viewport with the runtime renderer + compositing + camera + selection + gizmos
4. Asset browser + import/reimport + thumbnails
5. Inspector (reflection-driven)
6. World editing + outliner + partition minimap + partial loading
7. PIE + Play → Standalone + live link to editor-standalone clients
8. Python scripting console + MCP editor tools (commands auto-exposed, UI snapshot, CDP input to the UI)
9. Material editor
10. Terrain tools, data tables, source control integration

## Implemented (groundwork): the editor model
`fe_editor_model` (`editor/model`) is the editor core's authoritative state, written before the app shell so that the shell, scripts and agents all build on one tested mechanism. It's pure Rust with no UI and no GPU.

- **Documents** are intermediate assets held as ordered JSON trees (`Node`). Objects keep their field order, so a document that's opened and saved unchanged is byte-identical (D-008). `serde_json::Value` would sort keys unless a workspace-wide feature were turned on.
- **Paths** are JSON Pointers (`/settings/lighting/sun_lux`, `/settings/scenes/0`). They read the same in Rust, IPC, Python and MCP tools.
- **Ops:** every change is one of three ops: `replace`, `insert` (an object field, optionally at a position, or an array element, with `-` to append) and `remove`. Applying an op returns its inverse, so undo needs no per-command code. Ops serialize close to JSON Patch (`{"op": "replace", "path": "/size", "value": 2}`) and double as the change diffs sent to the UI.
- **Transactions:** `EditorModel::transact(label, |tx| ...)` applies ops to any number of documents. If the closure fails, or a touched document fails its kind's check, every op is rolled back, so a transaction is all or nothing. One transaction is one undo step.
- **Merging:** continuous edits (gizmo drags, sliders) pass a merge key and fold into one entry until `seal()`. An undo, redo, save or other transaction also ends the merge.
- **Dirty tracking:** each document keeps the stack of history entries behind its current state. It's dirty when the top isn't the state it was saved at, so undoing back to the saved state makes it clean again. New documents are dirty until saved. Saving writes the kind's canonical text through a temporary file and a rename.
- **Kinds:** `JsonKind` checks the D-008 header (`format`, `schema_version`, a non-nil `guid`). `TypedKind<T>` parses into the cooker's source type (`MapSource`, `MaterialSource`, ...), runs the cooker's validation and saves through the type (schema field order, short `f32` text). The editor never holds or saves an asset the cooker would reject.
- **Commands:** commands are registered by name, with an undo label, a description and their arguments (JSON in, JSON out), and each runs as one transaction. This is the surface the UI, Python and MCP tools will call. The built-in commands are `doc.set`, `doc.insert`, `doc.remove` and `doc.apply` (a list of ops).
- **Events:** `opened`, `closed`, `changed` (the applied ops, per document), `saved`, `dirty_changed` and `history_changed`, in order, from `drain_events()`. They serialize for IPC.
- **Closing** a document drops its history: entries that touched it, and every entry older than one it shared with other documents, since those could no longer be undone in order.
- **Not done yet:** selection (and whether it's undoable), autosave and crash recovery, reloading files changed on disk, `fe_reflect` schemas for typed property edits, the IPC layer with its TypeScript codegen, and commands exposed as MCP tools.

## Open questions
- D-018: WebView2 composition mode or CEF off-screen rendering? Decided (M2.9 spike, accepted by the project owner): (a) on Win64 with host-routed viewport input, CEF the fallback for macOS/Linux.
- Should each editor document (material editor, etc.) run in-process, or should some tools be separate processes for crash isolation? Leaning towards in-process for v1, with very strict autosave. Note that the browser engine already runs the UI in its own process, so a UI crash can be recovered by reloading it without losing editor state.
