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

## Later: GPU effects physics (AVBD)
A possible later addition, next to the backend, not a replacement for it. This note was written 2026-12-04, before any physics work started.

- **What:** Augmented Vertex Block Descent (Giles, Diaz, Yuksel, SIGGRAPH 2025, [project page](https://graphics.cs.utah.edu/research/projects/avbd/)) is one GPU-parallel solver for rigid bodies (stacking, friction, joints), soft bodies and the coupling between them. It reported 3.5 ms solve and 9.8 ms with collision detection on an RTX 4090 for large piles. It extends Vertex Block Descent (SIGGRAPH 2024).
- **Role:** visual-only physics for debris, piles of props, destruction chunks and jelly-like soft bodies. These bodies are not authoritative, are not replicated and do not take part in queries.
- **Why not the main backend:** a GPU solver cannot run on a headless server or roll back (D-021, rule N9), and it is not deterministic across GPUs and drivers. It would also mean writing the queries, character controller, triggers and ragdolls ourselves. Jolt (D-011) already has all of these, soft bodies included.
- **Effort:** the solver is small: a 6×6 solve per rigid body, with contacts as augmented-Lagrangian constraints and graph colouring for parallelism. Expect about 1–2 weeks for a CPU prototype with boxes and convex hulls, and 3–6 weeks for a compute-shader port. Contact between arbitrary concave triangle meshes is the hard part, and AVBD does not solve it. [Offset Geometric Contact](https://graphics.cs.utah.edu/research/projects/ogc/) (SIGGRAPH 2025) is designed to plug into VBD. Soft bodies need tet meshes (tetrahedralize in the cooker) or shape matching.
- **The RT scene cannot double as the physics world:** [rt_scene.rs](../../engine/render/src/rt_scene.rs) holds only a budgeted set of instances near the camera, builds BLASes lazily and evicts them, and uses proxy meshes for virtual geometry. A physics world needs every body, regardless of camera. Collision on RT cores is still worth reading about: Mochi (Eurographics 2024, [arXiv 2402.14801](https://arxiv.org/abs/2402.14801)).
- **First step if pursued:** a time-boxed CPU spike, a sandbox crate with stacking boxes and a Jenga test, to judge the solver before any GPU work.

## Work breakdown
1. D-011 spike (Jolt bindings vs Rapier)
2. Shape cooking + body creation from ECS
3. Queries + character controller
4. Streaming integration (per-cell bodies, batched add/remove)
5. Constraints + ragdolls
6. Determinism test harness
