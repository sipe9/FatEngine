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

### Profiling
- Tracy (`tracy-client`) CPU zones through a `profile_scope!` macro, which compiles to nothing when profiling is off.
- GPU timestamps exposed through the render graph (see [renderer.md](renderer.md)).
- Stats counters (named, per frame), shown in an overlay and written to perf test JSON (see TESTING.md).

### Configuration
- Layered config files (TOML): engine default → platform → project → user → command line.
- Console variables (`cvar!`) with type, default, help text and flags (cheat, read-only, saved). They can be changed at runtime from the console, the editor or tests.

### Reflection and serialization (`fe_reflect`)
- `#[derive(Reflect)]` proc macro that produces type info: fields, attributes (ranges, tooltips, editor hints) and enum variants.
- Uses: editor inspector, intermediate asset serialization (text), Python bindings, diff/merge, network replication later.
- Serialization backends: text (canonical JSON, see D-008) for intermediate data, and binary (versioned, little-endian, zero-copy where possible) for cooked data.
- Each type has a schema version and migration functions.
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
7. Reflection derive macro + text/binary serializers + versioning
8. Crash handler + minidumps

## Open questions
- Should we use `bevy_reflect` or write our own reflection? Leaning towards our own, because it needs to fit tightly with the editor and the cooker, and it gives us control over versioning.
- ~~RON or JSON for intermediate text?~~ Resolved: JSON in canonical form (D-008).
