# Core

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M1 |
| **Crates** | `fe_core`, `fe_math`, `fe_reflect` |
| **Depends on** | — |
| **Tests** | [TESTING.md → Core](../TESTING.md#core) |

## Goals
- Provide the base layer that every other crate uses: memory, jobs, math, containers, logging, profiling, configuration, reflection and serialization.
- Keep overhead low and behavior predictable. Nothing in core allocates or spawns threads behind the caller's back.

## Non-goals (for now)
- A custom standard library replacement. We use `std` and add to it only where we need to.

## Design

### Memory
- Global allocator: `mimalloc` (switchable with a feature flag, so allocator problems can be isolated).
- **Frame allocators**: per-thread linear (bump) arenas that are reset every frame, for transient data. They are double- or triple-buffered to match frames in flight.
- **Pool allocators** for fixed-size, high-churn objects.
- **Memory tracking**: tagged allocation categories (Render, Streaming, Physics, …) with per-category budgets. Development builds track and report against these budgets. Shipping builds can compile tracking out.

### Job system
- Work-stealing thread pool with one worker per core minus reserved threads (main, render, I/O).
- Job graph API: jobs with dependencies, `parallel_for` over slices, and counters/fences that callers wait on.
- No fibers in v1. Waiting threads execute other jobs while they wait, so no thread sits idle.
- Priorities: High (frame-critical), Normal, Background (streaming decompression, asset processing).
- Tools may use `rayon` internally, but runtime code uses only `fe_core::jobs`.
- **Implemented (M1.7):**
  - `JobSystem` (per-worker `crossbeam-deque` work stealing, 8 MB worker stacks).
  - Priorities: High first at every job boundary, then the worker's own deque, stealing, Normal, Background.
  - Waits that help, with bounded nesting: past depth 8 a waiting thread only runs its own LIFO children, so stack use is bounded.
  - Scoped jobs that borrow the caller's stack, `parallel_for`, `parallel_for_mut`, and an acyclic-by-construction `JobGraph`.
  - Panics are re-raised in the waiting thread; the pool survives. Detached jobs are drained on drop. Execution and steal counters are exposed.
  - Idle workers spin briefly before parking. That cut the single-producer case from 3.6 µs to about 0.5 µs per tiny job (1 M jobs, 23 workers).
  - First user: the cooker runs its dependency graph as a `JobGraph` (D-023).
  - Later: batched spawn for single-producer floods, per-priority waiting, Tracy zones per job (M1.8), and pinning or reserving threads for render and I/O.

### Math (`fe_math`)
- `glam` for SIMD `f32` vector, matrix and quaternion types. `DVec3`/`DMat4` for world-space positions (see D-014).
- Bounds types (AABB, sphere, frustum), conservative intersection helpers, half-float and packing helpers (octahedral normals, quantization) shared with the cooker.

### Containers and utilities
- `Handle<T>` generational indices, slot maps, small vectors (`smallvec`), fast hashing (`rustc-hash` / `ahash`).
- `Name`: interned string IDs (64-bit hash + debug string table).
- Stable 128-bit GUIDs for assets and entities.

### Logging and diagnostics
- `tracing` facade with categories and levels. Sinks: console, file, editor log panel, and an in-game overlay.
- Asserts: `fe_assert!` (enabled in debug and development), `fe_verify!` (always evaluates its expression).
- Crash handling: minidump writer plus a crash context (build ID, last log lines, GPU breadcrumbs).
- **Implemented (M1.9, `fe_platform::crash`, installed by `fe_game` in every build including shipping):**
  - Each report is a directory `<crash dir>/<app>-<unix time>-<pid>/` with `minidump.dmp` and `crash.json`. The JSON holds kind, message, the exception (code, name, address, thread) or the panic (message, location, thread, backtrace), engine version, build, context (project, mode, map) and the last 200 log lines.
  - Default directory: `%LOCALAPPDATA%/FatEngine/<project>/Crashes`; override with `--crash-dir`.
  - Native crashes: an unhandled-exception filter, plus a first vectored handler for stack overflow, wakes a pre-created writer thread. The writer calls `MiniDumpWriteDump` with the faulting thread's context on its own healthy stack, then the process exits with the exception code. Windows Error Reporting dialogs are suppressed.
  - Panics: a hook records the details. A panic escaping `fe_game::run` becomes a report and exit code 7. Panics caught inside jobs don't produce reports.
  - `--crash-test panic|access-violation|stack-overflow` (dev and automation builds) is exercised by `fe test smoke` in editor-standalone and packaged modes. Shipping rejects the flag.
  - Not captured: `abort()` / `__fastfail`, which bypass every handler by design (use Windows Error Reporting LocalDumps).
  - **Follow-ups:** GPU breadcrumbs (DRED, M2); shipping symbols (shipping builds have no debug info yet; emit PDBs into a symbol store so shipping dumps can be symbolized); out-of-process dump writing if in-process proves unreliable; crash upload service.

### Profiling
- Tracy (`tracy-client`) CPU zones through a `profile_scope!` macro, which compiles to nothing when profiling is off.
- GPU timestamps exposed through the render graph (see [renderer.md](renderer.md)).
- Stats counters (named, per frame), shown in an overlay and written to perf test JSON (see TESTING.md).
- **Implemented (M1.8):**
  - `fe_core::profile`: the `profile_scope!("name"[, text])`, `profile_plot!` macros and `frame_mark()` / `set_thread_name()`. They compile to nothing unless the `profiling` feature is on (`fe build|run|package --profiling`, separate target dir).
  - Built on `tracy-client` 0.19, which bundles the Tracy **0.15** client, so use a Tracy 0.15 viewer.
  - Client options: zones are recorded only while a viewer is connected (`ondemand`), the client listens on **localhost only**, and the crash handler and admin-only system tracing and sampling are off (crash handling is M1.9).
  - Zones so far: main loop (pump, automation, simulate per tick, present), every job (`job`), worker and MCP thread names, cooker (`cook plan`, `cook asset` with the asset name). A "ticks per frame" plot and frame marks at each present.
  - `fe_core::stats`: always-on, cheap (relaxed atomics) **counters** that reset per frame and **gauges** that hold their last value, via `stat_add!` / `stat_set!`. Current stats: `frame.ticks`, `frame.events`, `frame.cpu_us`, `present.draw_cmds`.
  - Exposed with frame timing (fps; frame interval and CPU time as last/avg/min/max/p95 over 240 frames) by the `engine_stats` MCP tool, which the smoke tests check in both run modes.

### Configuration
- Layered config files (TOML): engine default → platform → project → user → command line.
- Console variables (`cvar!`) with type, default, help text and flags (cheat, read-only, saved). They can be changed at runtime from the console, the editor or tests.

### Reflection (`fe_reflect`, D-029)
- **Describes, doesn't serialize:** `#[derive(Reflect)]` produces a static description of a type's JSON form: fields in serialization order, enum variants and their tagging, which fields JSON may leave out, doc comments, and editor hints. Values are read and written by serde, as they already are for intermediate assets (canonical JSON, D-008) and the editor model. There are no reflection-driven serializers.
- **It matches serde:** the derive reads serde's attributes (`rename`, `rename_all`, `default`, `skip`, `skip_serializing_if`, `deny_unknown_fields`, `tag`, `content`, `untagged`, `transparent`, newtypes) and refuses any it doesn't model. Types with a hand-written serde impl (`Guid`, `ContentHash`, `AssetRef<T>`) describe themselves by hand. A field serde fills in when missing records that value as JSON (`Field::default_value`: the type's `Default`, a `default = "path"` function, or that field of the struct's default), so the schema and the TypeScript say what a missing field means.
- **Any JSON:** `Type::Json` (for `serde_json::Value` and the editor model's `Node`) is a value with no shape to describe: a document tree or a command's arguments in the editor's messages. It is `JsonValue` in TypeScript.
- **Hints:** `#[reflect(min = 0.0, max = 200000.0, unit = "lux", widget = "color", category = "Sun", step = 0.1)]` on fields. `min`/`max` are the valid range, inclusive, the same as the cooker's validation (numbers in arrays and options get their field's hints). An `f32` is compared as an `f32`.
- **From a description:** `check()` reports where JSON doesn't fit (with JSON Pointer paths); `minimal()` and `maximal()` build values with the fewest and the most fields; a `Registry` collects every named type reachable from root types; `schema` writes the inspector's property schemas as JSON; `typescript` writes the UI's TypeScript declarations.
- **Uses:** the editor inspector and the generated TypeScript (`editor/schema/`), validation of edits, and later Python bindings and network replication.
- **Not yet:** generic types (implement `Reflect` by hand), tuple structs and tuple variants of several fields, serde's `flatten`, `with` and `alias`. Binary serialization for cooked data stays per-format code in `fe_asset` (postcard); replication's bit-packed format will be decided with networking.
- **Versioning** stays a `schema_version` per format with migrations in the cooker.
- **Networking attributes (D-021):** `#[replicate(...)]` (with `owner_only`, `initial_only`, quantization hints such as `#[net(quantize(bits = 12, range = -1..1))]`), `#[server_only]`, `#[client_only]`. They are no-ops until M13, but are parsed and validated from M1, and exposed in type info for the editor and lints. The binary serializer supports bit-packed output, so replication can reuse it.

## Platform notes
- Core is platform-agnostic. Thread affinity, timers and similar OS details go through [platform.md](platform.md).

## Work breakdown
1. Workspace and crate skeletons, lint config, CI
2. Logging, asserts, config, cvars
3. Job system + tests + benchmarks
4. Memory: frame allocators, tracking, budgets
5. Math crate + packing helpers
6. Tracy integration, stats counters
7. Reflection derive macro (✅ `fe_reflect`, D-029: descriptions, not serializers) + versioning
8. Crash handler + minidumps

## Open questions
- ~~Should we use `bevy_reflect` or write our own reflection?~~ Resolved: our own, describing serde's JSON form (D-029).
- ~~RON or JSON for intermediate text?~~ Resolved: JSON in canonical form (D-008).
