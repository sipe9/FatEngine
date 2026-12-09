# Editor & Content/Designer Pipeline

| | |
|---|---|
| **Status** | Groundwork: the editor model (`fe_editor_model`, [below](#implemented-groundwork-the-editor-model)), the IPC layer (`fe_editor_ipc`, [below](#implemented-groundwork-the-ipc-layer)) and the app shell's first slice (`fe-editor`, [below](#implemented-first-slice-the-app-shell)) |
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
1. App shell: UI host, docking layout, panels, settings, theming, command palette. Docking done ([third slice](#implemented-third-slice-docking)). ✅ First slice ([below](#implemented-first-slice-the-app-shell)): `fe-editor` hosts the React UI in WebView2 composition mode and carries the IPC; a file list, document tabs, an inspector that edits values, undo, redo and save; an automated run that drives the real UI in `fe ci`. Second slice ([below](#implemented-second-slice-the-ui-kit-and-the-schema-driven-inspector)): the shared UI kit and the tokens. Docking, settings, theming and the command palette are next
2. Editor model: documents, commands, transactions, undo/redo (heavily tested) + IPC + TS codegen. ✅ The model (`fe_editor_model`): documents, transactions, undo, selection, autosave and recovery, and reload of files changed on disk. The IPC layer (`fe_editor_ipc`): the messages, a session serving them from the model, their generated TypeScript, and the UI's client and state mirror (`editor/ui/src/ipc`). The app shell (1) carries it over WebView2 messages
3. Viewport with the runtime renderer + compositing + camera + selection + gizmos. 🟨 The renderer under the UI ([tenth slice](#implemented-tenth-slice-the-viewport)), camera controls ([twelfth](#implemented-twelfth-slice-camera-controls)), selection of placements ([thirteenth](#implemented-thirteenth-slice-selection)), hover ([fourteenth](#implemented-fourteenth-slice-hover)) and the transform gizmo ([twentieth](#implemented-twentieth-slice-the-transform-gizmo)); lights in the viewport are next
4. Asset browser + import/reimport + thumbnails
5. Inspector (reflection-driven). 🟨 Laid out from the reflected schemas with the kit's controls ([second slice](#implemented-second-slice-the-ui-kit-and-the-schema-driven-inspector)), with asset pickers, rotation and direction fields, and multi-object editing (slices four to eight); multi-object editing across documents waits for the viewport's selection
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
- **Commands:** commands are registered by name, with an undo label, a description and their arguments (JSON in, JSON out), and each runs as one transaction. This is the surface the UI, Python and MCP tools will call. The built-in commands are `doc.set`, `doc.set_many` (several `doc.set`s, in any documents, as one step), `doc.insert`, `doc.remove` and `doc.apply` (a list of ops on one document).
- **Events:** `opened` (with the file and its tree), `closed`, `changed` (the applied ops, per document), `saved`, `dirty_changed`, `history_changed` (with the undo and redo labels) and `selection_changed`, in order, from `drain_events()`. They are a complete log: a snapshot plus the events after it gives the model's state. They serialize for IPC.
- **Closing** a document drops its history: entries that touched it, and every entry older than one it shared with other documents, since those could no longer be undone in order.
- **Selection** is a list of nodes in documents (`{doc, path}`); the last item is the primary one, the inspector's focus and the gizmo pivot.
  - Changing only the selection leaves no undo step. Each history entry remembers the selection before and after it, so undoing a delete selects the restored thing again.
  - Transactions change documents and the selection together (duplicate, then select the copies), and a failed one restores both.
  - Ops keep selected paths valid: an array insert before a selected element shifts its index, and a removal deselects what it removed. Closing a document deselects what was in it.
  - The commands are `selection.set`, `selection.add`, `selection.remove` and `selection.clear`. Changes produce a `selection_changed` event.
- **Files changed on disk:** the model remembers a hash of each file as it last read or wrote it.
  - `disk_changes()` reports files that were modified or deleted. The editor calls it when its file watcher fires; the model's own saves don't count as changes.
  - `reload(doc)` applies a structural diff of the file as one undoable transaction (`Reload Boot.fmap`), so only what changed reaches the UI and the selection survives in untouched parts. The document is clean afterwards.
  - Reloading discards unsaved edits, but undo brings them back. A file the document's kind rejects is not loaded.
- **Autosave and crash recovery** never touch the user's files, which are under source control.
  - `autosave(dir)` (the editor calls it on a timer) writes the canonical text of each dirty document into an autosave folder, with a manifest naming its file and the disk version the changes were made on.
  - Only documents changed since the last autosave are written, merged drags included. Copies of documents that are clean again are removed.
  - Each copy and the manifest is written through a temporary file and a rename, the manifest last, so a crash during an autosave leaves the previous one whole.
  - After a crash, `recoverable(dir)` lists what can be recovered, with a flag for files changed since. `recover()` applies the copy as one undoable transaction, so undo shows the file's own version. `discard_autosave(dir)` clears the folder on a clean exit.
- **Property schemas (`fe_reflect`, D-029):** the cooker's intermediate formats derive `Reflect`.
  - `fe_cook::schema::formats()` maps each extension and `format` to its root type.
  - `editor/schema/assets.d.ts` holds the generated TypeScript types: an interface per struct, a union per enum, docs and hints as JSDoc, and `AssetFormats` keyed by format.
  - `editor/schema/assets.schema.json` holds the inspector's schemas: field order, docs, optional fields and their serde defaults, ranges, units, widgets (`color`, `direction`, `quaternion`), categories, enum variants and asset reference kinds.
  - Both are checked in and tested for staleness. `fe lint` type-checks the TypeScript with `tsc --strict` against every asset. Ranges are the cooker's own, so the inspector can clamp a slider to exactly what the cooker accepts.
- **Not done yet:** the inspector's use of the schemas (and checking edits with `fe_reflect::check` before the cooker's validation), commands exposed as MCP tools, and file-level commands (save, reload, open) for the command surface. (The app's autosave timer, folders and file watcher came in the [ninth slice](#implemented-ninth-slice-autosave-recovery-and-the-file-watcher).)

## Implemented (groundwork): the IPC layer
`fe_editor_ipc` (`editor/ipc`) is what the UI and the core say to each other. Each message is one JSON object sent as text. It knows no transport: the app shell will carry it over WebView2's `postMessage` (D-018), and tests carry it directly.

- **Requests** (UI to core) carry an id the UI picks: `hello`, `snapshot`, `execute` (a command, optionally merging with a `merge_key`), `seal`, `undo`, `redo`, `open`, `close`, `save`, `save_all`, `reload` and `files` (the files under the project's content folder that `open` can open, each with the path its document will have and its header's `format` and `guid`, which the asset pickers offer).
- **The core replies** to each request, or sends an error with a code, a message and the document and path it concerns. A failed request changes nothing.
- **The core forwards the model's events**, and the events a request caused come before its reply. When the UI sees a reply, its copy of the state already includes what the request did.
- **The events are a complete log.** `opened` carries the file and its tree, and `history_changed` carries the undo and redo labels. A snapshot plus the events after it rebuilds the core's state with nothing else to ask for.
- **`hello` comes first.** It checks the protocol version and answers with the snapshot. A UI that reloads says hello again and starts over, so a crashed UI loses nothing (the core holds the state).
- **Changes outside requests** (a script, the file watcher's reload) reach the UI when the host calls `Session::pump`.
- **Generated TypeScript:** the message types derive `Reflect`, and `editor/schema/ipc.d.ts` is generated from them (checked in, tested for staleness). `fe_reflect` gained `Type::Json` (`JsonValue` in TypeScript) for document trees and command arguments.
- **The UI's end** (`editor/ui/src/ipc`, plain TypeScript with no npm dependencies yet):
  - `client.ts` sends requests, resolves each with its reply (or rejects with the error), and keeps the mirror. When an event doesn't fit the mirror, it reports the error and asks for a new snapshot.
  - `mirror.ts` applies events to an immutable state. Untouched documents and subtrees stay the same objects, so React can compare them by identity.
  - One difference from the core: JavaScript objects list integer-like keys (`"0"`, `"10"`) first, so field order can differ there. The values are the same.
- **Not done yet:** creating documents from the UI, and more than one UI per model (the session is the model's only event consumer). (Recovery and files changed on disk came in the [ninth slice](#implemented-ninth-slice-autosave-recovery-and-the-file-watcher).)

## Implemented (first slice): the app shell
`fe_editor` (`editor/app`) builds `fe-editor`, the editor's executable (Win64; elsewhere it exits with an error). `fe editor` builds the UI and the app and runs it on the project.

- **The window** is the D-018 spike's host: one Win32 window with no redirection bitmap, holding a DirectComposition tree whose top visual is a WebView2 composition controller. Viewports will be visuals under it. The window forwards mouse input to WebView2 (cursor shape included); keyboard and IME work natively. It has the FatEngine icon (`fe_platform::app_icon`).
- **The UI** (`editor/ui`) is React 19 + TypeScript, built by Vite into `editor/ui/dist`, which WebView2 serves from a virtual host (`https://fe-editor.example/`). `fe editor -- --ui-url http://localhost:5173` loads it from `npm run dev` instead, with hot reload. The npm packages are pinned by `package-lock.json`; `fe lint` installs them with `npm ci` when they are missing or stale.
- **The IPC transport:** the UI posts each request as a string (`chrome.webview.postMessage`); the host hands it to the `fe_editor_ipc` session and posts back the events and the reply. Each loop the host also forwards events from work outside requests (`Session::pump`). Reloading the page (F5) says hello again and loses nothing, since the core holds the state.
- **Document kinds:** every format the cooker reads (`fe_cook::schema::formats()`) is a `TypedKind` over the cooker's own source type and validation, so the editor never holds a file the cooker would reject.
- **What the UI does so far:**
  - A file list of the content folder, grouped by folder, with a filter. Open documents are marked, and unsaved ones show a yellow square.
  - Document tabs. Closing a tab with unsaved changes asks first.
  - An inspector laid out from the asset schema ([below](#implemented-second-slice-the-ui-kit-and-the-schema-driven-inspector)). A value the cooker refuses changes nothing, and the status bar says why. Clicking a row selects it in the core.
  - A toolbar with undo and redo (labels in the tooltips), save and save all; Ctrl+Z, Ctrl+Y, Ctrl+Shift+Z, Ctrl+S and Ctrl+Shift+S. In a text field, Ctrl+Z and Ctrl+Y stay with the field.
  - Closing the window with unsaved changes asks whether to save them.
- **Look:** a plain engineering tool. Solid surfaces and high contrast; Atkinson Hyperlegible Next with its Mono for values and paths (the brand typeface, chosen for telling 0/O and 1/l/I apart, as in the dashboard); a 4 px spacing scale; no decorative motion. Brand yellow marks focus, the shown tab and unsaved changes only.
- **Automated run** (`fe-editor --auto REPORT`, in the `fe ci` smoke suite): the editor copies the project's intermediate assets into a temporary folder and drives the real UI through a scenario, checking the model after each step. The scenario opens `Boot.fmap` from the file list, types a new tint into the colour's red channel, reloads the UI, undoes, redoes, saves (the cooker reads the saved file back), and types a schema version the cooker refuses.
  - Clicks are window mouse messages, so they take the window procedure's forwarding path. Real mouse input is ignored during the run, so a hand on the mouse cannot interfere. Typing is trusted DevTools input (`Input.insertText`, `Input.dispatchKeyEvent`). Scripts only read the page.
  - The run waits for the page's first contentful paint before the first click, since Chromium drops input that comes before it.
  - A click presses once the element has held still for a poll, and is done only when the page has seen its release (the page counts `pointerup` events). Scripts and window input reach the page by separate paths, and the next step's first look scrolls its element into view, so without the wait that scroll could reach the page before the release and move another element under it. This was the multi-select step's flake: the release on the first spot's header landed on a row inside it.
  - The report (`test-results/fe-editor/fe-editor-auto.json`) lists each step with its time. A failure adds the status bar's text and the mouse events the page received. A screenshot is saved next to it. Without the WebView2 runtime the check is skipped, except in CI.
- **Not done yet:** the docking layout (dockview), settings and saved layouts, theming (light, high contrast), the command palette, autosave and crash recovery in the app (the model has them), the file watcher and viewports. (Docking came in the third slice, autosave, recovery and the watcher in the ninth.)

## Implemented (second slice): the UI kit and the schema-driven inspector
Every panel builds from one shared kit (`editor/ui/src/kit`), so fonts, colours, sizes and editing behaviour are polished once. The property controls follow WebModeler's (same author, MIT): arithmetic in number fields, drag to scrub, colour-capped axes.

- **Tokens** (`kit/tokens.css`): every colour, size and font the UI uses. Neutral greys, fields darker than the panel they sit in, brand yellow for focus, the active choice and unsaved state only, axis colours X red, Y green, Z blue, W grey. A theme is a change to this file.
- **One control per kind of data**, all with the same edit contract: `onEdit(value, phase)` with `preview` while dragging, `commit` when done and `cancel` on Escape.
  - `NumberField`: type arithmetic (`2*3`, `(1+2)/4`; a leading `*2` or `/2` applies to the current value, `+1` and `-1` are just numbers), commit on Enter or blur. Drag to scrub (Shift slower, Ctrl faster), arrow keys step, Escape restores. Clamped to the range; integers stay whole.
  - `VectorField`: 2 to 4 number fields with X Y Z W caps; an optional lock makes one axis set them all (scale).
  - `SliderField`: a fill bar for a range. Drag to set, click to type (arithmetic too), arrow keys step.
  - `ColorField`: a swatch that opens the system picker (previews while open, commits on close) and R G B (A) channels.
  - `Checkbox`, `TextField` (draft, Enter or blur commits, Escape drops; a mono variant for ids and paths), `EnumField`.
  - Structure: `PropertyRow` (label, control, a trailing action slot; the doc is the label's tooltip), `Section` (collapsible; open state kept per key across tab switches), `Panel`, `Button` (default, primary, quiet), `IconButton`.
  - Every control shows a "mixed" state for multi-selection (vectors and colours per axis); the inspector's Selection block feeds it ([eighth slice](#implemented-eighth-slice-multi-object-editing)).
- **Gallery:** `#gallery` (for example `http://localhost:5173/#gallery` from `npm run dev`) shows every control in rows, wired to local state, with a log of the edit phases. It needs no host.
- **The inspector** (`src/inspector`) reads `editor/schema/assets.schema.json` (bundled at build time) and picks the root type from the document's `format` field. `controls.ts` is the one table from schema type to control:

  | Schema | Control |
  |---|---|
  | `bool` | checkbox |
  | `int` | integer number field, clamped (unsigned: from 0) |
  | `float` with a range up to 100 wide | slider |
  | other `float` | number field, clamped to the range, with the unit |
  | array of 3 or 4 numbers with widget `color` | colour field |
  | array of 2 to 4 numbers | vector field (`direction` and `quaternion` show more decimals; gizmos later) |
  | `string` | text field; a `guid` is read-only, in mono |
  | `asset_ref` | the asset's GUID as mono text (a picker later) |
  | enum of unit variants | dropdown |
  | internally tagged enum of unit and struct variants (`{"type": "fill", ...}`) | a section titled by the variant: a dropdown for the tag (choosing another variant starts it from its required fields), then the variant's fields |
  | struct | a section of its fields; fields with a `category` hint go under a sub-section per category |
  | list | a section with add and remove per item; an item with a `name` is titled by it |
  | map with enum keys | a section with an "Add…" menu of the free keys, and remove per entry |
  | optional, unset | "Not set" with an add button (a default from `defaultFor`: the range's point nearest 0, white for colours, the first variant, the required fields of a struct) |
  | optional, set | a remove button |

  Field names become labels ("sun_angle_degrees" reads "Sun angle degrees", `uv` reads "UV"); `format` is read-only. A value of an unexpected shape, or a field the schema doesn't know, shows as read-only JSON. A document whose format has no schema falls back to the JSON tree.
- **Edits** (`inspector/edits.ts`): a typed value or a toggle is one `doc.set`. A drag sends its previews as `execute` with a merge key, so the core merges them into one undo step. While a preview is in flight, newer ones replace the queued one, so a fast drag sends only what the core keeps up with. Commit sends the last value and `seal`s. Escape undoes the step, if a preview made one. Adding uses `doc.set` (a missing field) or `doc.insert` (`-` appends to a list); removing uses `doc.remove`.
- **The shell** (toolbar, content panel, tabs, status bar) is restyled on the tokens and uses the kit's `Panel` and `Button`.
- **Verified:** Node tests for the arithmetic, the control table over every field of every format (none falls back to JSON), defaults, labels, and the edit binding against a fake core (merging, collapsing previews, cancel). The `fe-editor --auto` scenario passes on the new inspector, typing into the colour's red channel.
- **Not done yet:** multi-object editing, asset pickers, direction and rotation gizmos (each came in a later slice, as did the search filter and defaults in the [fourth](#implemented-fourth-slice-inspector-defaults-search-and-cancel-checked-end-to-end)).

## Implemented (third slice): docking
The window's body is one dockview workspace (`dockview-react`, MIT; `editor/ui/src/dock`), as in WebModeler.

- **Panels:** Content (the file list), Output Log, and one panel per open document holding its inspector. Panels drag, tab, split and float. The fixed panels have no close button; a document panel's close asks the core (with the unsaved-changes question), and the panel goes when the core has closed the document.
- **The core decides which document panels exist** (`dock/layout.ts`, `reconcile`): opening a document in the core adds its panel (next to the other documents, the first above the log), closing removes it, and a restored layout loses documents of an earlier session and regains a missing fixed panel. Activating a document's panel makes it the one Save acts on.
- **Layout:** saved in the WebView2 profile (`localStorage`, key `fe:dock-layout:v1`) as the layout changes, restored on the next run; the toolbar's Reset layout rebuilds the default (Content 260 px on the left, documents, the log under them).
- **Output Log:** every notice of the session with its time; errors in the error colour. The status bar still shows the latest.
- **Look:** dockview's dark theme with its variables mapped to the tokens: flat tabs, 1 px separators, a yellow line on the active tab of the focused group, sashes that turn yellow while dragged. Thin scrollbars everywhere.
- **The automated run** records page errors (uncaught errors, rejected promises, `console.error`, where React reports a render that threw) on every page and puts them, the URL and the page's body in the report of a failure. It now also checks that the log shows the refusal and that Reset layout keeps the document and the fixed panels (25 steps).
- **Found on the way:** in current Chromium `scrollIntoView` returns a promise, so an effect written as `() => el.scrollIntoView()` hands React a promise as its cleanup, and React throws when it calls it. Effects take block bodies.

## Implemented (fourth slice): inspector defaults, search, and cancel checked end to end
- **Defaults in the schema:** `fe_reflect::Field` carries `default_value`, the JSON serde fills in for a missing field: from the field's `#[serde(default)]` (the type's `Default`), its `default = "path"`, or the struct's `#[serde(default)]` (that field of the struct's default). The schema writes it as `default` (an `Option`'s `None` is implied and left out) and the TypeScript as `@default`. A derive test checks each against what serde actually fills in. The 17 such fields in the formats now say what they default to (a placement's scale 1, its rotation the identity, a light's colour white).
- **The inspector uses them:** a missing field with a default shows the default (what the cooker reads) and editing it sets the field; a set field that differs from its default has a reset button, which removes the field (missing reads as the default); "Add" puts in the default. Lists and maps with a default (`[]`, `{}`) show as empty sections whose add button creates them.
- **Search:** a "Search properties" box over the inspector keeps the rows whose label, field name or doc contains the text, with the sections on the way to them opened. A property whose own label matches shows all of itself; a category whose name matches shows all its fields; a list item or map entry shows when something in it matches; an unset value shows when what it would hold matches, so it can be added. Escape clears it.
- **Checked through the real UI:** `fe-editor --auto` drags the red channel with the button held, checks the previews reached the model, presses Escape, releases, and checks the tint and the clean state are back; it also searches for "clear" (32 steps, stable over repeated runs).

## Implemented (fifth slice): rotations in degrees (D-030)
- **Authored placements are degrees:** a map placement's `rotation` is Euler degrees `[x, y, z]`, kept as typed (1200 stays 1200), and the inspector edits it as three unbounded numbers with a ° unit. The cooker converts with `fe_math::rotation_from_euler_degrees`, the only conversion.
- **Imported nodes show degrees:** a `SceneNode` quaternion gets a `RotationField` (kit): X Y Z degrees, written back as the quaternion. Degrees typed into it are kept while the stored quaternion is still theirs, so 1200 shows as 1200 until something else changes the rotation.
- **Older files open:** document kinds gained an upgrade step that runs on open and reload (`DocumentKind::upgrade`; `TypedKind::with_upgrade` takes the cooker's function). A version 1 map opens upgraded and unsaved; saving writes version 2.
- **Unit symbols:** a `degrees` unit hint now reads as ° next to every number.

## Implemented (sixth slice): the asset reference picker
- **References read as names:** an asset reference field (`AssetField` in the kit) shows the asset's file name with its folder dimmed, "No mesh" when unset, and "Missing mesh 1a2b3c4d" in the error colour for a GUID no asset has. Its arrow button opens the referenced asset in its own panel.
- **Choosing:** a click opens a searchable list of the assets of the field's kind (every word typed must appear in the name); arrow keys and Enter pick, Escape closes, and a pasted GUID can be used as is. The current asset is marked.
- **Where the choices come from:** the `files` reply now carries each file's `format` and `guid` from its header, and the workbench holds one listing for the Content panel and every picker (refreshed when a picker opens). A reference of kind `k` offers the files of format `fe.k`; a test checks every kind the schema references has that format.
- **Map placements pick scenes:** `ScenePlacementSource.scene` is now an `AssetRef<Scene>` (the same GUID in the file), so it gets the picker; the formats now reference meshes, materials, textures and scenes.
- **Checked through the real UI:** `fe-editor --auto` opens `ImportedScene.fmap`, checks the helmet placement reads "Helmet", opens the picker (scenes only), chooses the suit, checks the model, undoes, and opens the placed scene from the field (43 steps).

## Implemented (seventh slice): direction gizmos
- **Directions read as headings:** a `widget = "direction"` field (a spot's direction, the sun's) gets a `DirectionField` (kit): its X Y Z, a gizmo that shows the direction from above, and its azimuth and elevation in degrees. Azimuth runs from −Z towards +X (the engine's convention: with north at −Z, 90 is east), elevation from −90 (straight down) to 90.
- **The gizmo:** the rim is the horizon and the rings 30° and 60° up; a filled dot points above the horizon, a hollow one below. Dragging aims the direction and keeps its side of the horizon; it previews while dragging, commits on release (one undo step) and Escape puts it back.
- **What is written:** the file still holds a vector (the cooker is unchanged). Angle edits keep its length; gizmo drags write a unit vector. Both round to 1e-4.
- **Checked through the real UI:** `fe-editor --auto` opens `LocalShadows.fmap`, reads the spot's angles, types an elevation, drags the gizmo (the preview reaches the model), releases, and undoes the drag as one step (53 steps). It caught the angle fields collapsing to no height in the first version.

## Implemented (eighth slice): multi-object editing
- **Selecting entries:** list and map entries (lights, placements, nodes) are selected from their headers: a click selects one, Ctrl+click adds or removes one, Shift+click selects the run of siblings from the primary (last) one. The caret alone opens and closes an entry, and so does a double click on its title. Property rows take the same modifiers.
- **The Selection block:** with two or more entries of one struct type selected, a block above the properties (it stays in view while they scroll) shows their shared fields. A field whose values differ shows as mixed; vectors and colours are mixed per axis, and rotations per axis of the degrees shown. Nested values (a light's spot settings) are named as edited per entry. Entries of different types are listed by type, with nothing to edit.
- **Edits:** an edit applies to every selected entry as one `doc.set_many` (one undo step "Set Values"; a drag merges as usual). Editing one axis of a vector or rotation sets that axis alone, so each entry keeps its other axes; the controls report which axis changed (`OnVectorEdit`). A field an entry leaves at its default is written in full. The colour picker, a direction's angles and its gizmo set the whole value on all.
- **Why a new command:** `doc.apply` edits one document with replace ops, which need the path to exist. `doc.set_many` takes `{doc, path, value}` edits with `doc.set`'s meaning (a missing field is added), and may span documents, which a viewport selection will need.
- **The logic is pure** (`inspector/multi.ts`, Node-tested): the type at a path, grouping, merging, the edits, and the next selection for a click.
- **Checked through the real UI:** `fe-editor --auto` selects LocalShadows' first spot, Ctrl+clicks the second, checks the block (shared lumens, red mixed, green not), types lumens and a red for both, checks each blue was kept, undoes each as one step, and Shift+clicks the point light for a run (67 steps). (The Output Log now scrolls only its own list rather than calling `scrollIntoView`, which can scroll every clipping ancestor. A flaky header click in these steps had another cause, found in the ninth slice.)

## Implemented (ninth slice): autosave, recovery and the file watcher
- **Autosave:** every 10 seconds the app autosaves the dirty documents into the project's `Saved/Editor/Autosave` (the model writes only what changed since; see the model's autosave above). A clean exit, whether unsaved changes were saved or discarded on purpose, deletes it. A failing autosave is reported once in the log, and again when it works.
- **One editor per project:** `Saved/Editor/editor.lock` is held open, unshared, for the editor's lifetime (the operating system lets go of it on a crash). A second editor on the same project says that autosave is off in it and leaves the folders alone.
- **Recovery:** at startup an autosave left behind moves to `Saved/Editor/Recovery` (replacing an older one) and a strip under the toolbar offers it: the files, and which changed on disk since. Recover opens each with its changes as one undoable edit (`Recover Meshes.fmap`: unsaved, and undo shows the file's version); Discard asks, then deletes them. Autosave never writes to `Recovery`, so the offer stands across sessions until decided.
- **The file watcher:** two Win32 change notifications on the content folder, which the main loop waits on with its messages (nothing polls while nothing happens). Each acts once the folder has been quiet for 250 ms, so a burst of writes is one check.
  - **Names** (files added, removed, renamed): when the set of files the editor can open changed, the UI lists them again.
  - **Writes:** the open documents whose files' time stamp or size moved go to the session (`Session::check_disk`), which compares their content with what the model last read or wrote, so the editor's own saves are not changes. A clean document reloads at once as one undoable edit, and the log says so. One with unsaved changes, one whose new version does not load, and one whose file was deleted get a strip at the top of their panel: reload from disk (undo brings the editor's version back) or keep the changes (saving writes over the file); close or keep for a deleted file.
- **IPC (protocol 2):** the snapshot carries `recovery` and `disk` beside the model's state, and the `recovery` and `disk` messages replace those lists, so both mirrors stay a complete copy (the random session walk now includes the watcher's path and `keep_changes`, through the Rust and TypeScript mirrors). New requests: `recover`, `discard_recovery`, `keep_changes`. New messages: `notice` (outside any request; ones from before `hello` follow the welcome) and `files_changed`.
- **Checked through the real UI:** before the editor starts, `fe-editor --auto` edits `Meshes.fmap` and autosaves it as a crashed session would. The scenario recovers it from the banner and undoes the recovery, checks that autosave keeps Boot.fmap's unsaved tint, rewrites a clean open map on disk (it reloads by itself) and a dirty one (its panel asks; reload), and adds a map (the file list shows it) (85 steps).
- **A click that moved the list:** under CI load, pressing a list entry's header at the inspector's top edge sometimes scrolled the list by the press, so the release landed on another row. The recorder (the page's log of mouse events, now with focus moves, inspector scrolls, pointer captures and the inspector's scroll position) showed the browser's scroll-on-focus of the pressed button. Section header buttons now focus without scrolling (`focus({preventScroll: true})` on press); a user clicking a header at the edge would have seen the same jump. The automated click also waits for its target to hold still for a poll before pressing.

## Implemented (tenth slice): the viewport
The runtime renderer draws the open map into a Viewport dock panel, under the web UI (D-018). This is the first slice of the viewport work (work breakdown 3); camera controls, selection, the menu bar and more views follow.
- **A hole in the page:** the page is transparent (WebView2's default background has alpha 0). Every area paints its own background, and the Viewport panel paints none once it has a picture. The panel registers its element (`viewports.ts`). Each animation frame the UI measures every registered viewport, and when anything moved it sends a `viewports` request: the device pixel ratio and, per viewport, an id the UI chooses, its rectangle in CSS pixels and the map document it shows. A hidden viewport (a tab behind another) sends a size of 0; the panel stays mounted (`renderer: "always"`), so it keeps its camera.
- **The host** keeps a DirectComposition visual per viewport, in the root visual below the web UI's. It sets each visual's offset in physical pixels, and moves a hidden one off-screen. The visual's content is the view's swapchain (`PresentTarget::Composition`), which follows the panel's size.
- **The game's own path** (`fe_game::view`): a `ViewEngine` opens the project's content as editor-standalone does (cooked on the fly), a GPU and the shader libraries. Opening it takes seconds the first time, so it runs on a thread while the UI says "Starting the renderer...". A `MapWorld` is the map's scene built as the game builds it, from the document's current text (`MapSource::to_asset`), so an unsaved edit shows at once: a change to background or lighting updates the scene in place, any other change rebuilds it (since the content browser slice, placements update in place too; see Fix rounds). A `MapView` renders with the game's settings for that map (GI, reflections, GTAO and fog when the map has GI settings), from a camera that frames the map's bounds. The game now builds its scene and settings through the same functions (`map_scene`, `scene_options`).
- **Which map:** the viewport shows the map document made active last, or the last open map once that one closes.
- **Rendering on demand:** a viewport renders after a change (a new or edited map, a new size, being shown again) for 3 seconds, so temporal effects and GI settle, and then stops; a still scene costs nothing. A frame slower than 8 ms puts the next one off by as long, so input and IPC keep at least half of the UI thread.
- **The GPU:** `--gpu auto|warp|N|none`, or `FE_GPU` (CI sets `warp`). With `none` the viewport says it is turned off.
- **IPC:** the `viewports` request, and a `renderer` message (idle, starting, ready with the adapter's name, or unavailable with the reason) that is also in the snapshot.
- **Layout:** the default puts Content on the left, the Viewport in the centre, documents on its right and the Output Log underneath. The saved layout's key is now `fe:dock-layout:v2`, so an older saved layout is replaced by the new default.
- **Checked:** a session test (the host takes the latest layout once, a malformed one is refused, the renderer's state reaches the mirror once and is in a reloaded UI's snapshot). `fe-editor --auto` checks the viewport shows ImportedScene.fmap, reads back the frame it rendered (saved next to the report as `*-viewport.png`) and checks it is a picture, then checks the panel became a hole (88 steps; it passes on a GPU and on WARP). A capture of the window from the screen showed the picture sitting in the hole.
- **Known limits:**
  - Each viewport has a world of its own: the renderer's GPU scene takes each change from one CPU scene, so two views of one map would hold two copies until views can share one.
  - Rendering and world builds run on the UI thread. A change to what a map places loads the placed scenes there; choosing a scene in the picker holds the UI for one to three seconds. A render thread, with world builds off the UI thread, is planned.

## Implemented (eleventh slice): the Outliner and Details
The window is laid out around the level: the Viewport on the left, the Outliner over Details on the right (half and half), Content and the Output Log tabbed along the bottom. The left edge is kept for a Tools panel later.
- **Maps are the level, not tabs:** opening a map makes it the level that the Viewport, Outliner and Details work on. The level is the map opened or chosen last (from Content, a recovery, or a click in the Outliner) while it stays open. Other documents (meshes, materials, scenes) open as tabs beside the Viewport, with their inspector as before.
- **The Outliner** (`outliner/outline.ts`, pure and Node-tested; `Outliner.tsx` draws it) shows every open map as a tree. The level is in bold and other maps start collapsed. Each map's row carries its unsaved mark, a "changed on disk" note and a close button.
  - **Environment:** Sun, Sky, Exposure and Global illumination ("off" when the map has none) stand for those categories of the map's lighting; the instance field shows when there is one.
  - **Scenes:** each placement, named by its scene asset.
  - **Lights:** each light, numbered by kind (Spot light 1, Point light 1), and the light field.
- **Selection:** clicking a placement or a light selects it in the document (Ctrl adds, Shift selects a run). This is the model's selection, so the inspector, multi-edit and, later, the viewports share it. Clicking the map, an environment row or a field only chooses what Details shows, and clears the selection.
- **Details** shows the level's properties for the Outliner's choice. The inspector takes a `scope`:
  - the whole map (the map's row, or nothing chosen: everything as before, including multi-edit from list headers);
  - one category of the lighting, with a button that adds lighting when the map has none;
  - one entry's fields;
  - for several selected entries, the block that edits them together.
  A choice that no longer applies (the selection emptied, the entry was removed) falls back to the whole map. The question about a map changed on disk shows at the top of Details.
- **Layout:** saved under `fe:dock-layout:v3` (older layouts are replaced by the new default). The right column takes at most 40 % of the dock (420 px), the bottom row at most 35 % (260 px).
- **Checked:** Node tests for the tree. `fe-editor --auto` (97 steps, on a GPU and on WARP) now finds maps' unsaved marks in the Outliner, opens the Output Log's tab before reading it, checks the reset layout has all five panels, clicks a spot light in the Outliner (it alone is selected; Details shows its fields only), clicks Sun (the selection clears; Details shows the Sun fields), and clicks the map (everything again). A screen capture of the window showed the layout and a selected light.
- **Known limits:** placed scenes do not expand into their nodes yet; the Outliner has no keyboard navigation, search or filter yet; a resized window scales the default columns proportionally instead of keeping the right column's width.

## Implemented (twelfth slice): camera controls
Each viewport's camera follows the mouse and keys, routed by the host (D-018: through the web UI costs a frame).
- **Controls** (`editor/app/src/camera.rs`, unit-tested):
  - Right button: look around where the camera stands. While it is held, W A S D fly, Q goes down and E up, Shift is four times as fast, and the wheel changes the flying speed.
  - Middle button: pan; the point at the target's depth follows the mouse.
  - Alt with the left button: orbit around the target. Alt with the right button: dolly by dragging.
  - Wheel: dolly towards the target. Close in, it keeps going and pushes the target ahead.
  - F: frame the whole map again.
  - Speeds follow the map's size (its bounds' radius). The left button is kept for selection.
- **Routing** (`viewport_input.rs`), in the window procedure, before anything reaches WebView2:
  - A press or wheel turn inside a visible viewport belongs to that viewport until every button is up. Popups and floating panels over it are excluded: the UI reports them with the viewports, as `occluders` (elements marked `data-fe-overlay`, dockview's floating groups).
  - A gesture that starts in the page stays the page's, even across a viewport. Moves with no button down go to the page, so its hover states stay right.
  - Drags hide the cursor and put it back where the press was after each move, so they never run out of screen.
  - The viewport that takes a press takes the keyboard focus, so W A S D and F act there rather than typing into a field. The next press in the page gives the focus back. Ctrl shortcuts pressed while the viewport has the focus (undo, redo, save) go on to the page's handler as a `keydown`.
  - A viewport renders while its camera moves and while a fly key is held, then settles as before.
- **IPC:** the `viewports` request carries `occluders`.
- **Checked:** unit tests for the camera:
  - looking keeps the position and orbiting keeps the target;
  - right and up match the view matrix;
  - a pan of a full view height moves the target by the view's height at its distance;
  - the dolly pushes the target at the closest distance;
  - flying follows the view and the speed.

  `fe-editor --auto` (117 steps, on a GPU, on WARP and with `--gpu none`) right-drags in the viewport (the camera turns in place), presses F (framed again), turns the wheel (closer, same target), middle-drags (camera and target move together), and holds W while looking (it flies forward, still looking the same way). Its mouse messages go through the same routing as real input, but the real cursor's hiding and return to the press point are not covered by it.

  Tried by hand afterwards (looking, flying, orbit, pan, dolly): the controls feel right.
- **Known limits:** the page does not show which viewport has the keyboard focus; F frames the whole map, not the selection (that comes with selection); orthographic views come with quad view.

## Implemented (thirteenth slice): selection
A left click in a viewport selects the placement under the cursor. The selection is the document's, shared with the Outliner and Details, and every view of the map outlines it.
- **Clicks** (`viewport_input.rs`, `pick.rs`): a left press and release that moves at most 4 pixels is a click (Alt + left still orbits). The click follows the Outliner's rules (`nextSelection`, here on JSON pointers, unit-tested):
  - A plain click selects what is under the cursor alone; a click on nothing clears the selection.
  - Ctrl adds it or takes it out.
  - Shift selects the run from the last selected placement.
- **Picking on the GPU** (`Engine/Shaders/Select`, a new library, loaded only by views; the scene library's root constants were full):
  - `SceneRenderer::request_pick(pixel)` adds a one-thread compute pass to the next frame. It reads the visibility buffer at that pixel, follows the payload to the visible cluster and its instance slot, and writes the slot and depth.
  - A per-frame-slot readback brings them back when that slot comes round again, two frames later. `Scene::key_at(slot)` turns the slot into the instance's key; `take_pick` returns it.
  - `MapWorld` keeps the instance keys each placement made, so the key becomes a placement index, `/settings/scenes/i`. Nothing placed under the cursor (the background, the instance field) counts as nothing.
- **Applying it:** the viewport hands the new selection to the host. The host sets it in the model, forwards the selection events, then sends a new `picked` message. The UI switches Details to the selection on `picked` only: clicking a field in Details selects that field too, and following every selection change would rebuild Details under the field being typed into.
- **The outline** (`selection-outline`, after the scene resolve, alpha blended over the frame):
  - `Scene::set_selected(key, bool)` sets a new instance flag, `INSTANCE_SELECTED`. It survives `Scene::set` and goes when the instance is removed.
  - Each frame the viewport gives its world the placements the document has selected, however they were selected (a click, the Outliner, Details, undo). A new world after an edit gets them again.
  - The pass reads the visibility buffer and the instance flags. Pixels within 2 pixels of a selected instance's draw in the editor's accent (`#ffc400`). The instance itself is not tinted (changed after a hand test: the outline alone reads better). It runs only while something is selected.
- **F** frames the selection (the bounding sphere of its instances) from the current direction, or the whole map when nothing is selected.
- **Checked:**
  - Unit tests: the click rules, `Scene`'s selection flag and slot keys, framing a sphere.
  - A GPU test (`tools/gpu_tests/tests/select.rs`, WARP): a pick at a quad finds its key and a pick on the background finds nothing; once the quad is selected the frame has an outline and no tint, and no outline once it is not; the forward path answers a pick with nothing at once.
  - `fe-editor --auto` (133 steps, on a GPU and on WARP): presses F, clicks the helmet where the camera projects it (the helmet's placement alone is selected, its Outliner row is highlighted and Details shows it), Ctrl+clicks the suit (both selected) and the helmet (the suit alone), presses F (the camera moves close to the suit, looking the same way), and saves the frame with the suit outlined.
- **Known limits:**
  - Picking and the outline need the visibility buffer path (the editor's default). In the forward path a click finds nothing.
  - The outline follows what is seen: the parts of a selected placement hidden behind something else are not outlined.
  - A placed scene is selected as a whole; its nodes are not selectable on their own.
  - Lights are not drawn in the viewport, so they cannot be clicked yet.

  Tried by hand afterwards: works as it should.

## Implemented (fourteenth slice): hover
The placement under the cursor is outlined more faintly than the selection, so you can see what a click would select.
- **Where the cursor is** (`viewport_input.rs`): a move with no button down still goes to the page (its hover states), and the router also notes the viewport under it and the position. The hover ends:
  - on a press;
  - when the cursor leaves the viewport or goes over a popup (also checked when the layout changes under a still cursor);
  - when it leaves the window. The host now asks Windows for `WM_MOUSELEAVE` (`TrackMouseEvent`); the page hears it too, which clears its own hover states.
- **Picks** carry a tag, and a frame answers up to four (`MAX_PICKS`, each its own dispatch writing its own slot), so a hover pick and a click never stand in for each other. The viewport asks for a hover pick when the cursor has moved and the last one has been answered. One is waiting at most.
- **Rendering:** a viewport renders while any pick waits. After the hovered placement changes it renders for 250 ms, not the 3 s a scene change takes: only the outline changed. A view built again after an edit forgets the picks asked of the old one.
- **The look:** `INSTANCE_HOVERED`, a third instance flag, kept by `Scene::set` like the selected one. The outline pass draws a hovered instance's outline at half the selection's alpha, and a 12% tint of the accent on the instance itself (the only tint: a selection is outlined only). A selected instance keeps the selection's look when hovered.
- **Checked:**
  - Unit test: the hovered flag's count and its survival across sets and removal.
  - GPU test: three picks in one frame come back in order with their tags. A hovered quad gets the faint outline and the tint, not the selection's outline; selected as well, the selection's look wins (no tint).
  - `fe-editor --auto` (138 steps, on a GPU and on WARP): moves the mouse over the helmet (its placement is hovered, nothing selected), then leaves the window (nothing hovered).
- **Known limits:** a hover pick takes two frames to answer, so the outline lags a fast-moving cursor slightly.

## Implemented (fifteenth slice): Details for the level's root and for Content
Fixes from hand tests of the level layout.
- **The selection look:** a selection gets only its outline; the light tint marks the hovered placement alone (see the fourteenth slice).
- **The map's row** in the Outliner reads "Map", the map's name dim beside it.
- **Details for the map's row** (`MAP_FOCUS`, also what shows when nothing is chosen) has the map's own settings: its placements and lights are not listed there.
  - The inspector's `all` scope takes `summarized` lists: each shows as a row with a count ("3 items, chosen in the Outliner") and an add button. Their entries have rows in the Outliner.
  - A field clicked inside an entry's Details selects the field, as before. Details keeps showing the entry that holds it, not "nothing to show".
- **Content: choosing is not opening.**
  - **A click chooses a file**, and Details shows it until the Outliner or a viewport chooses something.
    - An asset opens in the core without a tab, and Details shows its properties. It closes again when the choice moves on, unless it has changes.
    - A map does not open: Details shows its name and "Open as the level", so a stray click no longer swaps the level.
  - **A double-click opens a file**, as does the button in Details: an asset in a tab of its own, a map as the level.
  - **Double-clicks:** the host's window class now asks Windows for them (`CS_DBLCLKS`). The second press goes to the page as WebView2's double-click and counts as a press for the viewports.
- **Checked:**
  - Node tests for the root row and `MAP_FOCUS`.
  - The GPU test: a selected quad has no tint; a hovered one does.
  - `fe-editor --auto` (150 steps, on a GPU), which now:
    - chooses LocalShadows.fmap (not opened; Details offers to open it);
    - double-clicks Boot.fmap and later maps to open them;
    - checks the map's Details counts placements and lights and lists none of their fields;
    - chooses Helmet.fscene (open in the model, shown in Details, no tab), clicks the map (Details shows the level; the scene closed again), and opens the scene from a placement's field (now with a tab);
    - picks scenes and edits lights through the Outliner.
  - Viewport steps (hover, a look drag) each timed out once on a busy machine and passed on the next run.

## Implemented (sixteenth slice): the menu bar, menus and dialogs
- **Kit: menus** (`kit/menu.tsx`): one `Menu` behind a `MenuButton`, the menu bar and context menus (`useContextMenu`).
  - Entries: items (a shortcut shown; disabled; dangerous ones in red), checkboxes that keep the menu open (for filters), submenus, headings and separators.
  - Menus render in a portal marked `data-fe-overlay`, so over a viewport the host gives the mouse to the page.
  - Keys: Up and Down move, Right opens a submenu, Left goes back, Enter or Space chooses, Escape closes. A press outside closes the menu.
- **Kit: dialogs** (`kit/dialog.tsx`): `ask` puts a question in the page, not the system's box; `DialogHost` shows one at a time.
  - The backdrop dims the window and takes its input, viewports included.
  - Escape answers cancel and Enter the primary button. A red button loses something, so the dialog focuses the safe button first.
- **The menu bar:**
  - File: open a map (a submenu of the project's maps), save, save all, close the document shown, exit.
  - Edit: undo and redo, named after the step.
  - Select: select all the level's placements and lights, deselect all.
  - Window: bring a panel forward, reset the layout (it left the toolbar).
  - Help: keyboard shortcuts, about.
  - The toolbar keeps undo, redo, save and save all as buttons.
- **No more system dialogs:**
  - Closing a map or asset with unsaved changes asks: Cancel, Close without saving, Save and close.
  - Discarding a crashed session's changes asks, with a red Discard.
- **Closing the window:**
  - With unsaved changes and a UI connected, the host sends `confirm_close`. The page asks, then sends `quit { save }`, or nothing to stay open. A failed save keeps the editor open.
  - File, Exit sends `close_window`, the same as the close button.
  - The system box asks only when no UI has connected.
- **The Outliner:** maps other than the level are dimmed, and their tooltip says a click makes them the level.
- **Checked:**
  - `fe-editor --auto` (161 steps, on a GPU) now:
    - closes the unsaved Boot.fmap from the Outliner (the dialog offers to save; cancel keeps it);
    - posts `WM_CLOSE` (the page asks about Boot.fmap; cancel stays open);
    - resets the layout from the Window menu;
    - undoes from the Edit menu, which names the step and shows Ctrl+Z.
  - Screen captures of the dialog and an open menu.

## Implemented (seventeenth slice): the Outliner, polished
- **The map's editor section** (`map_source.rs`):
  - Each placement and light may have `editor: { name, folder, hidden, locked }`, and the map `editor: { folders }`.
  - All of it is optional and left out when empty, so maps without it are unchanged. The cooker reads it and ignores it: the game has every placement and light, hidden or not.
  - Details leaves these fields out; the Outliner edits them.
- **The tree** (`outline.ts`):
  - A System folder holds the environment (Sun, Sky, Exposure, GI, the instance and light fields).
  - The map's own folders follow, nested by path ("Props/Lamps"), then the placements and lights at the top, in document order.
  - An entity's label is its editor name, or else the scene's name or "Spot light 2".
  - A folder's eye and lock show whether everything inside is hidden or locked, nothing is, or some is (mixed).
- **The panel:**
  - A toolbar: Add (a placed scene from a submenu of the project's scenes, a point or spot light, a folder), a search box (Escape clears it) and Filter (placed scenes, lights, System; kept between sessions).
  - Columns: the eye (hidden entities are not drawn in the viewports) and the lock (locked ones are not hovered or picked there). On a folder they apply to everything inside.
  - Rows are dragged onto a folder, or onto the map's row for the top level. Pointer events, not HTML drag and drop, which composition hosting does not deliver without the host.
  - Rename in place: double-click, F2 or the context menu. An empty name goes back to the default one.
  - Context menus:
    - an entity: rename, duplicate, delete, move to a folder (or a new one), hide, lock;
    - a folder: add here, rename, hide, lock, delete (what was inside moves to the parent);
    - the map: add, make it the level, close.
  - Right-click on an unselected entity selects it first. An action on a selected row applies to the whole selection.
- **Edits** (`edits.ts`): plain functions from the document's JSON to `doc.apply` ops, so each action is one undo step. Adding creates the lighting or the list when the map has none.
- **Delete and duplicate:** in the Edit menu, and on Delete and Ctrl+D outside text fields. The host passes Delete (and Ctrl letters, as before) from a focused viewport to the page.
- **The viewport** keeps a map from document index to world index: hidden placements are left out of the world, and picks and the selection are translated both ways.
- **Checked:**
  - Node tests for the tree, the filter and search, and the edits (60 in all).
  - `fe-editor --auto` (222 steps, on a GPU) now:
    - locks the helmet (not hovered, a click changes nothing) and unlocks it;
    - adds a folder from Add and names it, drags the suit and the stage into it, and hides it (the helmet is still hovered, where the suit stood nothing is);
    - filters out placed scenes, and searches;
    - renames the helmet by a double-click, duplicates it from the Edit menu, deletes the copy with Delete, and deletes the helmet with Delete in the viewport;
    - undoes all of it, back to the file as opened.
  - Screen captures of the Add menu, the Filter menu, a hidden folder and a row's context menu.

## Implemented (eighteenth slice): the content browser
- **The panel** (`content/ContentBrowser.tsx`, its model in `content/content.ts`):
  - A toolbar: Add (a new folder; a new map, material or scene), a search box, Filter (a checklist of kinds), the grid and list views, a size slider for the tiles, and Refresh.
  - The folder tree on the left, the open folder's path as crumbs, then its folders and files: tiles (the kind's icon over a bar of its colour) or rows. A search looks in every folder and notes where each match is.
  - Open files are in bold, unsaved ones have the dirty mark, and files an import made have a small corner mark.
  - A click chooses a file for Details (Ctrl adds, Shift runs). A double-click opens a file or enters a folder.
  - Keys while the panel has the focus: Delete, F2, Ctrl+D, Ctrl+A, Enter and Backspace (up a folder). They do not reach the level's Delete and Ctrl+D. After a rename ended by Enter or Escape the panel takes the keyboard back.
  - Files and folders are dragged onto a folder in the tree, a folder item or a crumb, with a label by the pointer. Pointer events, as in the Outliner.
  - Context menus: on a file, open, rename, duplicate, delete and copy path; on a folder, open, new folder, create, rename and delete; on the empty space, new folder and create.
  - The folder, view, size and filter are kept between sessions (`localStorage`, `fe:content`).
- **The file operations** (`fe_editor_ipc::content`, requests `create_folder`, `new_asset`, `rename`, `move`, `duplicate`, `references`, `delete`):
  - Names are relative to the content folder with `/`, and checked: no `..`, no root, nothing outside.
  - A new asset gets a fresh GUID and a `name` equal to its file stem, written through the model, so it is checked as when saved.
  - Rename keeps the extension and refuses a name that is taken (a change of case alone is allowed). Rename and move carry bulk sidecars named after the file (`<file>.<rest>`) with it, and update `name` where it was the file stem (maps, fonts and shaders require that).
  - Open documents follow their files (`EditorModel::relocate`, event `moved`): a clean document re-reads the file at its new path without an undo step. A document with unsaved changes is refused, and so is a file open as another document.
  - Duplicate makes `<stem> 2.ext` (the next free number) with a new GUID, and copies its sidecars.
  - References are GUIDs, so moves keep them. Before a delete the UI asks which files mention the GUID (a text scan of every file the editor can open) and lists them in the dialog.
  - Delete closes open documents and moves the files and their sidecars to the recycle bin (`SHFileOperationW` with undo allowed). The automated run deletes for good.
  - Files an import made (listed in a `.fimport`'s `assets`) cannot be renamed, moved or deleted: reimporting would bring them back. The listing names the `.fimport`, and the menu shows it on the disabled items. They can be duplicated.
- **Checked:**
  - Node tests for kinds, a folder's items, search and the filter, fresh names, renames, moves and paths that follow moves (65 UI tests in all).
  - A session test: a new folder and asset, rename with a sidecar and the open document following, move, duplicate, references, delete, and refusals (an import's file, a taken name, a name outside the content folder, unsaved changes, a folder moved into itself).
  - `fe-editor --auto` (265 steps, on a GPU) now:
    - adds a folder and renames it, creates a material and renames it, and checks the file and Details;
    - drags the material into the folder and enters it;
    - duplicates it from the context menu, renames the copy with F2, and deletes it with Delete through the dialog;
    - writes a material that uses the first one, then checks that deleting the first lists that user in the dialog, and cancels;
    - shows tiles, then searches for an import's material and checks that rename and delete are disabled and name the `.fimport`.
  - The automated run's copy of the content now includes the `.fimport` files. Its viewport selection checks wait for a click's pick to answer, so a late answer no longer moves Details back to the level (this failed about one run in three).
  - Screen captures of the list, the tiles and a tile's context menu.

## Implemented (nineteenth slice): on-screen stats and view modes
- **Over the viewport** (`dock/ViewportPanel.tsx`, `dock/viewportView.ts`): a toolbar at the top right and the stats at the bottom right, drawn by the page over the hole. The toolbar and its menu are overlays (the host gives the mouse to the page there); the stats let the mouse through to the viewport. The choices are kept between sessions (`fe:viewport`).
  - **Stats** (toggle): the selected placements' name (or the map's), their triangles and instances (else the whole map's triangles, instances, meshes and local lights), the size in pixels, the GPU's time for a frame (the median of recent frames, from the GPU profiler's frame scope) and the frames rendered in the last second ("idle" when nothing changed, as viewports render on demand).
  - **Render every frame** (toggle): keeps the viewport rendering, so the frame rate and GPU time mean something. The path tracer view does so on its own, to keep adding samples.
  - **View mode** (menu): Lit, Path trace, and the renderer's debug views (`--vgeo-debug`) in groups: triangles, clusters, LOD levels, rasterizer; light count, shadow levels, GI probes; virtual texture mips and residency; ray traced instances and hit shading.
- **Protocol:** `ViewportRect` carries `debug_view`, `realtime` and `stats`; the host sends `viewport_stats` (at most 4 times a second, only when they changed) to viewports that ask.
- **Engine:** `Scene::mesh_triangles` (full detail; a virtual mesh's source triangles), `MapWorld::stats`, `MapView::set_debug_view` and `MapView::gpu_ms`.
- **Checked:** Node tests for the view modes and the stats lines (67 UI tests); `fe-editor --auto` (276 steps) shows the stats and checks they count triangles and instances, switches to the triangles view and checks the host shows it, goes back to lit and hides the stats.
- **Not yet:** material channel views (albedo, metalness, roughness, AO, emissive, normals), lighting only and wireframe need renderer work; draw calls are not counted (the GPU culls and draws indirectly).

## Implemented (twentieth slice): the transform gizmo
- **Move, rotate and scale the selected placements in the viewport** (`editor/app/src/gizmo.rs`), as in Modo: a tool, the axes it works along and an action centre it works about. Each drag is one undo step ("Move", "Rotate", "Scale"; `transact_merging` while dragging, `seal` on release).
  - **Tools** (toolbar, or Q W E R in the viewport): Select (no gizmo, clicks only pick), Move, Rotate, Scale. Scale is uniform, as placements have one scale: its three axis handles and its centre all scale uniformly and light up together.
  - **Axes** (toolbar, or X to toggle World and Local): World; Local, the primary placement's own axes; Screen, the view's right, up and towards the viewer.
  - **Action centre** (toolbar): Selection, the selection's bounds' centre; Pivot, the primary placement's origin; Individual, each placement about its own origin (with Local axes, along its own axes too) while the gizmo stands on the primary; Origin, the world's origin.
  - **Handles:** axis arrows, plane squares and a centre square that moves in the view's plane; rings about each axis (the back halves faint) and one about the view direction; the scale tool's axes and centre. The handle under the cursor lights up; while dragging only its handle shows, with the swept angle as a pie for a turn and a readout by the cursor (the move in the gizmo's axes, the angle, the scale). The gizmo keeps its size on screen (80 CSS pixels).
  - **Snapping** (the gizmo bar: a toggle and a step for each kind, kept with the other choices; Ctrl while dragging turns it the other way): moves along World axes put the primary placement's position on a grid of the step, along Local or Screen axes they snap the distance moved; turns snap the angle turned; scale snaps the primary placement's scale (never below one step). Steps: 0.01 to 10 m, 1 to 90 degrees, 0.01 to 1. The defaults (off; 0.25 m, 15 degrees, 0.1) are the core's (`GizmoSnap`).
  - **Angles stay as typed:** a turn writes the Euler angles nearest the ones before (whole turns count, so a ring dragged round twice writes 720), not the canonical triple. Values are rounded to 1e-4.
  - **Handles win over picks:** a press on a handle drags it and its click selects nothing; a press elsewhere picks as before. Locked and hidden placements are left out.
- **The gizmo bar** sits at the viewport's top left (tools, axes, action centre, snapping); the view's toolbar stays at the top right.
- **Cut, copy and paste** placements and lights (Ctrl+X, Ctrl+C, Ctrl+V, from a viewport too; the Edit menu; the Outliner's context menu, Paste also on the map's row): an editor clipboard that lasts the session and pastes into any map. Paste appends the copies where they were (the same transforms), creating the map's lists or lighting when it has none, keeps their editor section but a folder the map lacks, and selects them; cut is a copy and a delete. With no placement or light selected, Ctrl+C and Ctrl+X are the page's (copying text).
- **Overlay lines and triangles:** `DrawCmd::Line` (anti-aliased, any width) and `DrawCmd::Triangle` in the GPU overlay (`Overlay.hlsl` kinds 2 and 3), and `MapView::render` takes an overlay draw list drawn over the scene. The CPU canvas skips them.
- **Input and protocol:** the router sends the left button's press, moves and release to the viewport (a click still follows a press that did not move), and the gizmo keys while the viewport has the keyboard and is not flying. `ViewportRect.gizmo` carries the UI's choices (kept in `fe:viewport`); a key changes them in the core at once and `viewport_gizmo` tells the UI.
- **Checked:** unit tests for projection, placement by action centre and axes, hit testing, moves along world and local axes, turns about the action centre (whole turns, typed angles), snapping (grid positions on World axes, Ctrl the other way, local moves, turns, scale), uniform scale and drawing; Node tests for the options, snap labels, and copy and paste (70 UI tests); `fe-editor --auto` switches to the select tool with Q before picking, then W, drags the suit's x arrow 60 px (it moves along x alone, one "Move" step), checks E and Q reach the toolbar, undoes the move in one step, and cuts the helmet and pastes it back from the Edit menu.
- **Not yet:** per-axis scale (placements have one scale), Escape to cancel a drag, gizmos for lights, the Element and Automatic action centres, and the system clipboard (pasting into another editor instance).

## Implemented (twenty-first slice): 3D lines in the viewport
- **A Show menu** in the view's toolbar (`dock/ViewportPanel.tsx`), with checkboxes that keep the menu open, kept with the other choices (`fe:viewport`):
  - **Grid** (on by default): a grid on the ground plane (y = 0) around the point under the camera, fading out towards its edge. Cells are 1 m with a stronger line every 10 m, and grow tenfold for every tenfold of height past 50 m. The world's X axis is red and its Z axis blue. Its centre snaps to the 10-cell lines, so the lines stay put while the camera moves.
  - **Selection bounds** (on by default): a box in the editor's accent colour around each selected placement, in the placement's own axes, so it turns and scales with the gizmo. It is the box of the placed scene's meshes in the scene's space (`Placement::placed_box`, `Scene::mesh_box`: the vertices' box; a virtual mesh's proxy's).
  - **Lights** (off by default): each point and spot light as a cross in its colour, with its range: three circles for a point light, the cone out to the range for a spot light (2 m when the range is unlimited).
- **Drawn by the renderer's 3D debug lines** ([renderer.md](renderer.md#implemented-3d-debug-lines-2026-12-08)): anti-aliased at a constant pixel width, faint behind surfaces, so the grid shows through a raised floor and a box's far edges read through its placement.
- **Protocol and engine:** `ViewportRect.show` (`ViewportShow`: `grid`, `bounds`, `lights`; the defaults are the core's); `fe_game::view_lines` (`ViewLines`, the grid, boxes and lights), `MapView::set_lines`, and `MapView::render` fills the scene's lines before each frame.
- **Checked:** unit tests for the grid (on the ground, the axes at x = 0 and z = 0, the cell by height, staying put for small camera moves), a box turned with its placement, lights' ranges, and `Scene::mesh_box`; a Node test for the options (71 UI tests); `fe-editor --auto` (312 steps) checks the grid and bounds show at first, turns lights on and the grid off from the Show menu, checking what the view draws after each, and turns them back.
- **Not yet:** clicking a light to select it, a cone only for the selected spot, and a grid on the other planes (for orthographic views).

## Implemented (twenty-second slice): game view and the fullscreen viewport
- **Game view** (G in the viewport, or the game pad button in the view's toolbar): the picture as the game shows it, without what only the editor draws: the 3D lines (grid, selection bounds, lights), the transform gizmo (its handles take no presses either) and the selection and hover outlines. The gizmo bar is hidden; the view's toolbar and the stats stay, so it can be turned off again and frame times still read. Selection still works and shows in the Outliner and Details. G again brings everything back as it was (the Show menu's choices are kept). Game view is not kept between sessions.
- **Fullscreen viewport** (F11 in the viewport or anywhere on the page, or the toolbar's fullscreen button): the viewport fills the window, everything else on the page is hidden, and the window fills its monitor without a frame. F11 again puts the window back where it was, at its size and state.
  - **Page:** the viewport panel renders into the page's body while fullscreen (dockview's containers would hold a fixed element inside them), `#root` is hidden, and hidden overlays no longer count as places that take the mouse.
  - **Host:** `set_fullscreen` keeps the window's style and placement, takes the frame away and covers the monitor (`MonitorFromWindow`); leaving puts both back.
- **Keys and protocol:** the core passes G and F11 from a viewport with the keyboard to the page (a `fe-viewport-key` event naming the viewport), which owns both choices; G is ignored while looking around and for key repeats. `ViewportRect.game_view` carries game view to the core (`MapView` lines off, `MapWorld::show_marks(false)`, no gizmo); `set_fullscreen { on }` asks the host for the window.
- **Checked:** `fe-editor --auto` (331 steps) presses G in the viewport and checks the view draws no lines and no outlines, the toolbar shows game view and the gizmo bar is gone, then G again; presses F11 in the viewport and checks the window is fullscreen and the viewport fills the page, F11 again; then F11 on the page, twice.
- **Not yet:** Escape to leave fullscreen, hiding the toolbars too in game view, and line widths that follow the display's scale (the lines are a fixed number of physical pixels, thin on a 4K monitor).

## Fix rounds
- **Placements update in place** (`Placement::update`, `MapWorld::update`): moving, rotating, scaling, hiding, adding or removing a placement used to rebuild the viewport's world, which loads every placed scene again (about 3 seconds each time, also for each step of a drag in Details). Now a placement of the same scene moves its instances, keeping their keys, and one of another scene is placed again from the scenes kept loaded (every scene placed so far stays loaded, so restoring or showing one does not cook it again). Only a change to the instance field or GI, or a first placement in a map that had none, rebuilds. In `fe-editor --auto`, hiding a folder went from about 5.8 s to 0.2 s.
- **New assets are written, not opened** (`EditorModel::write_new`): the content browser's Add used to open, save and close a document, and the open and close could reach the UI in separate batches, which once lost the name field of the new asset in `fe-editor --auto`.
- **Hovering no longer makes the GI flicker** (`SceneRenderer::hold_gi`, `MapView::hold_gi`): probe GI updates its probes every frame with newly rotated rays, and with a still camera that shows as noise on the walls, most in shadow and near openings (in GIOutdoor's hall, a mean change of 0.35 per frame with patches of about 15 levels). Hovering, picking and selecting render a still view, so the noise showed whenever the mouse moved. Now a viewport's probes update only in the 3 seconds after a change of the scene, the camera, the size or the view mode; frames after that, redrawn for outlines, hold the probes' light (in the same view, a mean change of 0.008). The renderer still updates held probes before their first update, when the camera takes their grid elsewhere, and when the distant light jumps. A GPU test (`gi_probes`) checks that held probes and the picture stay the same, that letting go updates them, and that a scrolled grid updates them while held. The noise while the camera moves is the probes' own and is the same in the game.
- **A hidden viewport no longer takes the mouse** (2026-12-09): dockview hides the viewport under another tab of its group with `visibility: hidden`, which keeps its box, and the page measured holes by their box alone. So with a document tabbed over the viewport, the host still placed the viewport there and gave it every click and wheel over the document's inspector: nothing in the tab could be edited or scrolled (Details, outside the viewport's place, worked). Holes and overlays are now placed only while drawn (`dock/place.ts`). `fe-editor --auto` clicks a field in a tab over the viewport.
- **Pickers offer the engine's content** (2026-12-09): the `files` reply lists the engine's content folder apart (`engine`, named `Engine/...` as references resolve them), and pickers, the Outliner and the viewport's labels use the project's files and the engine's together, so a reference to `Engine/Materials/Library/Gold` reads "Gold" instead of a missing material. The Content panel still lists the project alone.
- **The Stack panel** (2026-12-09): a material with layers shows its layer stack as baked thumbnails above its properties, with up and down to reorder; the host bakes them on a worker thread (`material_previews`). See [materials.md](materials.md#implemented-slice-3e-third-part-the-stack-panel-2026-12-09).

## Next steps
In order; each is a slice with its own `fe ci --quick` and commit.

1. **Lights in the viewport:** the Show menu draws every light as lines; still to do are selecting a light by a click like placements and showing only the selected spot's cone.
2. **More views** (and the menu bar's View menu): quad view with orthographic views, views of one map sharing its world (a renderer change), preview panels with worlds of their own (a mesh, a material), and a render thread.
3. **Settings, the command palette and themes:** commands listed from the model's `commands`, with their shortcuts; a light and a high-contrast token set.
4. **The content browser, later:** thumbnails rendered by the runtime renderer, import from the browser, and drag and drop from the system's file manager.

## Open questions
- D-018: WebView2 composition mode or CEF off-screen rendering? Decided (M2.9 spike, accepted by the project owner): (a) on Win64 with host-routed viewport input, CEF the fallback for macOS/Linux.
- Should each editor document (material editor, etc.) run in-process, or should some tools be separate processes for crash isolation? Leaning towards in-process for v1, with very strict autosave. Note that the browser engine already runs the UI in its own process, so a UI crash can be recovered by reloading it without losing editor state.
