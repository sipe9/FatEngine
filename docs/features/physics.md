# Physics

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M10 |
| **Crates** | `fe_physics` (+ `fe_physics_jolt` backend if D-011 → Jolt) |
| **Depends on** | [Gameplay framework](gameplay-framework.md), [World streaming](world-streaming.md) |
| **Tests** | [TESTING.md → Physics](../TESTING.md#physics) |

## Goals
- Rigid bodies, collision queries (raycasts, sweeps, overlaps), a character controller, triggers, constraints and ragdolls.
- Collision that streams with world cells. Large world support (double precision or origin shifting).
- Deterministic simulation for replays and tests (within the same platform and build).
- **Networking readiness (D-021, rule N9):** save and restore the state of a selected set of bodies, for client prediction rollback and re-simulation. Runs headless in a server build.

## Design
- Use a backend-agnostic `fe_physics` API. The backend is decided in D-011 (leaning towards Jolt via C bindings).
- Collision shapes are cooked (convex hulls, triangle meshes from virtual geometry proxy meshes, heightfields from terrain) into backend-native formats in the cooker.
- ECS integration: `RigidBody` and `Collider` components. The physics step runs inside the fixed-step loop, and results are written back to transforms.
- Query API usable from gameplay jobs in parallel, through a read-only physics snapshot.
- Debug draw of shapes, contacts and broadphase.

## Work breakdown
1. D-011 spike (Jolt bindings vs Rapier)
2. Shape cooking + body creation from ECS
3. Queries + character controller
4. Streaming integration (per-cell bodies, batched add/remove)
5. Constraints + ragdolls
6. Determinism test harness
