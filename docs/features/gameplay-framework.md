# Gameplay Framework (ECS, Scripting, Game Loop)

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M8 (ECS core, needed by world streaming) · M10 (gameplay framework) |
| **Crates** | `fe_world` (ECS facade), `fe_game` (app framework) |
| **Depends on** | [Core](core.md), [Platform](platform.md) |
| **Tests** | [TESTING.md → Gameplay framework](../TESTING.md#gameplay-framework) |
| **Research** | [Gameplay architecture proposal](../research/gameplay-architecture.md) · [UE6, Verse & Scene Graph notes](../research/ue6-verse-scene-graph.md) |

## Goals
- Use an **ECS** world (D-006) as the single runtime representation of entities. The same world type is used by the game, by PIE in the editor, and by streaming.
- Run a **fixed-step simulation** with interpolated rendering and a deterministic update order.
- Let systems run in parallel on the job system, with read/write access declared up front.
- Gameplay code fast to iterate: hot reload of Rust gameplay crates in dev builds, plus a designer-facing scripting path (D-013).

## Design
- **World facade (`fe_world`):** entity, component, query, resource and event APIs, backed by a pinned version of `bevy_ecs` (D-006, accepted). Engine and gameplay code depend only on the facade.
- **Scheduling:** v1 uses the `bevy_ecs` executor. If it competes with `fe_core::jobs` for threads, we replace it with a custom executor that runs systems as jobs, using `bevy_ecs` access metadata for conflict detection.
- **Entity identity:** a runtime `Entity` (generational) plus a persistent `EntityGuid` for serialization, streaming and cross-cell references.
- **Transform hierarchy:** local `f64` transforms, propagated in parallel. Static entities are marked so they can be skipped.
- **Frame loop:**
  ```
  poll platform/input → fixed-step loop { pre-physics → physics → post-physics → gameplay }
  → variable update (animation, camera, UI) → streaming → render extraction → audio update
  ```
- **Render extraction:** after simulation, the renderer receives a read-only snapshot of changed renderable components. The render thread never reads the live ECS world.
- **Gameplay primitives:** player/controller, camera system, input actions, timers, tags, gameplay events/messages, save game (reflection-serialized).
- **Hot reload (dev):** gameplay crates built as `cdylib` with a stable ABI layer. Component data lives in the engine-owned world, and the component layout is checked on reload.
- **Scripting (D-013):** to be decided. The framework exposes a command/event API that a visual scripting VM or an embedded language can bind to.

## Work breakdown
1. `fe_world` facade over `bevy_ecs` + executor/job system integration benchmark
2. Transforms, hierarchy, `f64` positions
3. Fixed-step loop + interpolation
4. Render extraction
5. Input actions, camera, player controller
6. Save/load
7. Hot reload
8. Scripting (after D-013)

## Networking & replication
This framework is where most of the networking ground rules ([networking.md](networking.md), D-021) are enforced:
- **Input commands (N2):** the action layer produces a serializable `InputCommand` per controlled entity per tick. Simulation reads only these. MCP recordings and replays store the same commands.
- **Tick time and seeded RNG (N3):** the `Tick` resource and per-system RNG streams. A lint (custom clippy-style check) flags wall-clock time and unseeded RNG use in gameplay crates.
- **Spawn API (N4):** all runtime spawns go through `world.spawn_networked(...)` / `spawn_local(...)`, so authority can be added later.
- **Events for shared mutations (N6):** gameplay effects such as damage, interaction and inventory changes are events/commands handled by the owning system.
- **Run-location tags (N10):** systems are registered with `RunOn::Both | Server | Client | Owner`. Until M13, everything runs locally with "local authority".
- **Component classification (N5):** every gameplay component carries `#[replicate]`, `#[server_only]` or `#[client_only]`.

## Open questions
- The networking implementation is planned for M13 (see [networking.md](networking.md)). The rules above apply from M1.
