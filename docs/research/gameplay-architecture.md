# Research: Gameplay architecture for FatEngine

| | |
|---|---|
| **Date** | 2026-12-01 |
| **Status** | Proposal. Nothing here is decided until it lands in [DECISIONS.md](../DECISIONS.md) and [gameplay-framework.md](../features/gameplay-framework.md). |
| **Related** | D-006 (ECS is `bevy_ecs`, accepted) · D-013 (gameplay scripting, open, decide before M10) · D-021 (networking-ready from M1) · [networking.md](../features/networking.md) N1–N11 |
| **Background** | [ue6-verse-scene-graph.md](ue6-verse-scene-graph.md) |

## Question
What should FatEngine's high-level gameplay layer look like if it has to be as flexible as Blueprints or Verse and also run in parallel? Epic's move from Blueprints to Verse and Scene Graph is the main reference point.

## What to take from Epic, and what to leave

| Take | Leave |
|---|---|
| **Text over graphs.** AI can write, diff and merge text. Epic dropped Blueprints from UE6 mainly for this reason. FatEngine is already built for agents to drive (MCP). | **STM as the way to get parallel execution.** Verse is single-threaded today, and Epic's STM is aimed at one simulation spread across many servers. FatEngine doesn't have that problem. |
| **Behaviour over time made easy to write.** Verse's `race`, `sync` and `branch`, with cancellation, replace hand-written state machines and timer callbacks. | **Tree-walking queries as the main way to find data.** Scene Graph's own docs warn they are expensive. |
| **A simple authoring model:** entity hierarchy, typed components (at most one of each type per entity), prefabs with per-instance overrides, lifecycle hooks. | **A custom language.** Building something like Verse costs far more than we can spend. |
| **Failure and rollback as a normal part of gameplay code.** | |

**Main point:** in Rust, `bevy_ecs` access declarations plus the borrow checker already make parallel systems data-race-free at compile time. That is the guarantee Epic wants STM to give Verse at runtime. We get the transaction-like behaviour from command buffers, not STM.

## Where FatEngine is today (2026-12)
- **Have:**
  - work-stealing job system in [jobs.rs](../../engine/core/src/jobs.rs): `spawn`, `scope`, `parallel_for`, `JobGraph`, no fibers
  - fixed-tick `Game` trait in [lib.rs](../../engine/game/src/lib.rs) (`simulate` / `present`)
  - per-tick `InputCommand`
  - `.fereplay` with checkpoints and divergence detection
  - asset and shader hot reload
- **Don't have:** ECS (`fe_world`), reflection (`fe_reflect`), scripting, gameplay hot reload, render thread, game-registered MCP tools.
- **Already planned:** `fe_world` over `bevy_ecs` (M8), the gameplay framework (M10), networking (M13).

## Proposal: three layers over one ECS world

### Layer 1: engine and bulk gameplay as Rust ECS systems (keep D-006)
- **Covers:** physics, movement, transform propagation, perception, animation, projectiles, and any logic that runs over many entities.
- **Parallelism:** systems declare read/write access, and the scheduler runs systems that don't conflict in parallel on `fe_core::jobs`.
- **Structural changes** (spawn, despawn, adding or removing components) go through command buffers and are applied at sync points.
- **Command buffers act as transactions.** A system writes into a local buffer; if it returns `Err`, the buffer is thrown away, so changes never apply halfway. This is Verse's fail-and-roll-back behaviour at command granularity, with no STM.
- **Logic that clients predict and roll back over the network must live here.** Plain systems over components can be snapshotted and re-run. Layer 2 tasks can't (see below).

### Layer 2: Verse-style behaviour as Rust async tasks on a tick-driven executor
Rust futures already have Verse's cancellation semantics: dropping a future cancels it.

| Verse | Rust |
|---|---|
| `race` | `futures::select!` (losers are dropped, which cancels them) |
| `sync` | `futures::join!` |
| `branch` | child task owned by the parent task, dropped with it |
| `spawn` | task owned by an entity or the world |
| `defer` | `Drop` guard |
| `Sleep` / `NextTick` | `ctx.wait_secs(s).await` / `ctx.next_tick().await`, driven by sim ticks, not wall-clock time |

Sketch:
```rust
async fn door(ctx: TaskCtx, e: Entity) {
    loop {
        ctx.until(|w| w.get::<Trigger>(e).occupied).await;
        select! {
            _ = ctx.play_anim(e, "open").fuse() => {}
            _ = ctx.wait_secs(5.0).fuse() => {}
        }
        ctx.until(|w| !w.get::<Trigger>(e).occupied).await;
        ctx.play_anim(e, "close").await;
    }
}
```

Rules:
- **No world borrows held across `.await`.** `TaskCtx` re-borrows each time the task is polled. Tasks read the world directly and write only through commands.
- **Deterministic polling.** All tasks are polled in one phase of the fixed tick, ordered by `EntityGuid` then task sequence. Their commands are applied in the same order. The executor runs on sim ticks, not wall-clock time (networking rule N3).
- **Lifetime follows the owner.** Despawning an entity drops its tasks, which matches Scene Graph's `OnSimulate`.
- **Suspended tasks can't be serialized or rewound.** Any state that must survive save/load, streaming or replication lives in components. A task restarts from that component state, the way `OnSimulate` restarts.
- **Use tasks for** server-authoritative logic, encounters and scripted sequences, UI flow and presentation. **Not for** client-predicted logic.
- **Parallel option:** tasks that only read the world and write commands can be polled across workers. Start serial and parallelize once profiling shows it matters.

### Layer 3: designer and mod scripting (D-013). Recommendation: Luau, no visual graph
- **Drop option (a), the visual scripting graph.** Epic has just shown why: graphs are hard for AI to write and for anyone to diff or merge, and they lock you into a custom editor.
- **Luau** (via `mlua`):
  - proven at large scale (Roblox), sandboxed, gradually typed, with memory and instruction limits
  - widely known to AI models
  - Luau coroutines run on the same tick executor as Layer 2, so `wait`, `race` and `sync` work the same way in scripts
- **Parallel scripts, Parallel Luau style:**
  - one VM per worker thread
  - scripts run against a read-only view of the world and emit commands
  - commands are applied serially in deterministic order
  - this works like optimistic transactions without STM
- **Scripts reach the engine through the reflected command/event API** that `gameplay-framework.md` already plans. Scripts get no raw access to ECS storage.
- **Alternatives considered:**
  - **WASM:** keep as a later option for sandboxed mods in any language.
  - **Rhai:** too slow for per-entity logic.
  - **Data-driven only (option c):** acceptable as the M10 starting point, as long as the command/event API is designed so that Luau can bind to it later.

## Frame model (fixed tick)
```
platform/input → InputCommand
fixed tick:
  ├─ parallel ECS systems: pre-physics → physics → post-physics → gameplay
  ├─ task/script phase: poll Rust tasks + Luau coroutines (world read-only, emit commands)
  ├─ apply commands, sorted by (EntityGuid, seq): deterministic
  └─ change detection → replication deltas / save / MCP world tools
variable update: animation, camera, UI
render extraction → render thread (planned in ARCHITECTURE.md)
```

**Determinism check:** the existing `.fereplay` checkpoint harness becomes the test for parallel execution. One replay run with 1 worker and with N workers must produce the same end-state hash. Add this to [TESTING.md](../TESTING.md) next to "fixed-step determinism [M10]".

## Gameplay primitives above the ECS
Keep this small. Don't copy Unreal's GameMode/Pawn/PlayerController class hierarchy.
- **Entity hierarchy and prefabs:** `Parent`/`Children` components, prefabs as entity files with per-instance overrides. This fits `world-streaming.md`, which already plans one file per entity.
- **Gameplay tags:** hierarchical, interned, usable from queries.
- **Abilities and effects:** a data-driven module like Unreal's GAS, designed for networking from the start (predicted activation, server confirmation).
- **Typed events** delivered at defined points in the tick.
- **Reflection (`fe_reflect`)** underneath all of it. It gives save/load, replication, editor property panels, data tables and the MCP `world.query` / `world.inspect` tools from one source.

## Open questions
1. **Executor:** does the `bevy_ecs` executor compete with `fe_core::jobs` for threads (D-006 benchmark, M8)? The task phase should run on our job system either way.
2. **Task ergonomics:** is the "no borrows across await" rule comfortable in real gameplay code, or does it need helpers such as `ctx.with(|w| ...)`? Prototype before committing.
3. **Prediction:** do tasks need a restricted "predictable" form, or does the rule "predicted logic stays in Layer 1 systems" hold up in the M13 PlayableSlice?
4. **Hot reload with tasks:** when a gameplay `cdylib` reloads, running futures point at old code. The likely answer is to drop all tasks on reload and restart them from component state, which the save/load rule already requires.
5. **Luau and determinism:** Luau floating-point math across platforms, and making sure scripts can't read wall-clock time or unseeded RNG.

## Suggested next steps
1. **M8 start:** run the D-006 executor-vs-jobs benchmark as planned.
2. **Early, cheap spike:** prototype the Layer 2 tick executor on SampleGame with a scripted camera or door sequence, standing in for real gameplay. It shows whether futures plus commands stay ergonomic before `fe_world` exists. A spike note would go in `docs/spikes/`.
3. **Before M10:** close D-013 as "Luau for designers and mods, no visual graph, data-driven first if time is short" and fold Layers 2 and 3 plus the frame model into `gameplay-framework.md`.
4. **Testing:** add the 1-vs-N-worker replay hash test to `TESTING.md`.
