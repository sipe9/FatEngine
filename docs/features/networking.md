# Networking & Replication

| | |
|---|---|
| **Status** | Design constraints active now. Implementation deferred |
| **Milestone** | Constraints apply from **M1**. Implementation: M13 (Networking v1) |
| **Crates** | `fe_net` (transport, connections), `fe_replication` (state replication, RPC, prediction), later |
| **Depends on** | [Core](core.md) (reflection), [Gameplay framework](gameplay-framework.md), [World streaming](world-streaming.md), [Physics](physics.md) |
| **Tests** | [TESTING.md → Networking readiness](../TESTING.md#networking-readiness) |

## Goals
- Make adding multiplayer later an **implementation task, not a rewrite**. Data, simulation and features are shaped for replication from the first line of code (D-021).
- Target model (v1): **server-authoritative state replication** with **client-side prediction** for locally controlled entities. Both listen server and **dedicated server** are supported.
- Scale to open worlds: relevancy and interest management driven by the world partition, with a bandwidth budget per connection.

## Non-goals (for now)
- Implementing transport, replication or prediction before M13.
- Deterministic lockstep (RTS-style). It is not the chosen model, but the fixed-step deterministic simulation leaves the option open.
- MMO-scale server meshes / sharding.

## Ground rules: apply to all new code from M1

| # | Rule | Why |
|---|---|---|
| N1 | **Separate simulation from presentation.** Simulation systems (gameplay, physics, AI) never read the renderer, audio, UI or input devices directly, and presentation systems never mutate simulation state. Cosmetic logic (VFX, sounds, camera shake, animation blending) reacts to simulation state and events | A dedicated server runs simulation only. Clients predict simulation and run presentation |
| N2 | **Input arrives as per-tick input commands.** Devices → action mapping → a serializable `InputCommand` for each controlled entity and tick → simulation. Simulation never sees raw devices | Input commands are what clients send to the server, and what prediction replays. The same format is used by MCP recordings and replays |
| N3 | **Fixed tick is the time base.** Gameplay uses `Tick`/fixed `dt`, never wall-clock time. Randomness uses seeded RNG streams per entity or system, never global or unseeded | Server, prediction and replays must agree |
| N4 | **Stable identity.** Entities have an `EntityGuid`. Map-placed entities get it from the map (both sides agree without sending spawns). Runtime spawns go through a spawn API that the authority can own and that assigns a network ID later | Replication needs to address entities across machines |
| N5 | **Classify every component**, using reflection attributes even before networking exists: `#[replicate]` (with options: `owner_only`, `initial_only`, quantization hints), `#[server_only]` or `#[client_only]` (cosmetic, local). The default for gameplay crates is "unclassified", which produces a lint warning | Retrofitting replication classification across hundreds of components is the most expensive part of adding networking later |
| N6 | **Mutate shared gameplay state through commands/events, not ad-hoc cross-entity writes.** Example: `ApplyDamage { target, amount, source }` instead of reaching into another entity's health | Events map naturally to server-validated RPCs and authority checks |
| N7 | **Assets are referenced by GUID** (already D-008). Runtime asset handles can be mapped to compact network asset indices | Replicated asset references need stable IDs |
| N8 | **Large world positions are `f64`** (D-014). Network serialization quantizes them relative to a partition cell origin | Precision and bandwidth |
| N9 | **Physics state can be saved and restored** (snapshot/rollback of bodies relevant to prediction) | Client prediction and reconciliation re-simulate locally controlled entities |
| N10 | **Systems declare where they run**: `server`, `client`, `both` (and `owner` for predicted logic). Defaults: simulation runs on `both` (prediction), presentation runs on `client` | The same game code serves dedicated server, listen server and client builds |
| N11 | **Don't trust input.** Anything that comes from a player-controlled source is validated by the authority (stubbed as "local authority" in single player) | Security model from day one |

## Planned design (M13)
- **Build/run targets:** add a **dedicated server** target (Cargo feature `server`: headless, no renderer, audio or window; runtime + game simulation only) and a client role to the existing run modes. Editor PIE and editor-standalone gain `--clients N --server listen|dedicated`, plus **network emulation** (latency, jitter, loss, bandwidth cap).
- **Transport:** UDP with reliable-ordered, reliable-unordered and unreliable channels, encryption and connection handshake. Platform-specific sessions, NAT traversal and platform networking sit behind [platform](platform.md) interfaces.
- **Replication:**
  - Delta state replication from ECS change detection, per connection, with priorities and a bandwidth budget.
  - Quantization from reflection hints.
  - RPCs generated from events/commands (N6).
- **Relevancy:** world partition cells and server-side streaming sources for each player (see [world-streaming.md](world-streaming.md)), plus distance and custom relevancy rules.
- **Prediction:**
  - Owned entities predict from local input commands.
  - Server state corrections trigger rollback and re-simulation of predicted entities (physics rollback per N9).
  - Remote entities use snapshot interpolation.
- **Tooling:** network stats overlay, packet/replication profiler, per-component bandwidth accounting, and an MCP tool surface for network state and emulation settings.

## Impact on each feature (checklist kept in each feature doc)

| Feature | What it must do now |
|---|---|
| [Core](core.md) / reflection | Support `#[replicate]`, `#[server_only]`, `#[client_only]` and quantization attributes in `fe_reflect` (no-ops until M13). Binary serialization is versioned and works with bit-packing |
| [Gameplay framework](gameplay-framework.md) | Fixed tick (N3), input commands (N2), spawn API (N4), event-based gameplay mutations (N6), system run-location tags (N10) |
| [World streaming](world-streaming.md) | Streaming sources per player (multiple sources already in the design). Cell IDs are usable as relevancy keys. The server can stream without rendering |
| [Physics](physics.md) | Deterministic mode, state snapshot/restore (N9), server can run without debug draw or rendering |
| [Animation](animation.md) | Driven by replicated simulation state (montage/state IDs + start ticks). Pose evaluation is presentation unless it affects gameplay (e.g. hitboxes: server evaluates at reduced fidelity) |
| [Audio](audio.md) / VFX | Pure presentation. Triggered from simulation events, never part of simulation state |
| [Renderer](renderer.md) and render features | Must build and run as "not present" in a server build: no simulation code may depend on renderer crates |
| [Editor](editor.md) | PIE/standalone multiplayer launch options (M13). Inspector shows the replication classification of components |
| [Agent control](agent-control-mcp.md) | `--clients N`: the broker can attach to several clients and a server at once. Recordings store per-tick input commands (N2) |
| [Build targets](build-targets.md) | Dependency firewall extended in M13: the server build must not link renderer, audio or window crates |

## Open questions
- Transport: our own UDP layer vs QUIC (`quinn`) vs an existing game networking crate. Decide in M13 based on unreliable-channel support, platform availability (consoles) and overhead.
- Should the gameplay ability system (when it exists) follow a predicted-ability model with prediction keys? Decide when designing gameplay features.
