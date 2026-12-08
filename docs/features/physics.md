# Physics

| | |
|---|---|
| **Status** | Not started; D-011 settled on Jolt after the spike (`tools/physics_spike`) |
| **Milestone** | M10 |
| **Crates** | `fe_physics` (API) + `fe_physics_jolt` (backend, D-011) |
| **Depends on** | [Gameplay framework](gameplay-framework.md), [World streaming](world-streaming.md) |
| **Tests** | [TESTING.md → Physics](../TESTING.md#physics) |

## Goals
- Rigid bodies, collision queries (raycasts, sweeps, overlaps), a character controller, triggers, constraints and ragdolls.
- Collision that streams with world cells. Large world support (double precision or origin shifting).
- Deterministic simulation for replays and tests (within the same platform and build).
- **Networking readiness (D-021, rule N9):** save and restore the state of a selected set of bodies, for client prediction rollback and re-simulation. Runs headless in a server build.

## Design
- Use a backend-agnostic `fe_physics` API. The backend is Jolt (D-011), built from pinned sources with `cc` and reached through our own `extern "C"` layer; its jobs run on `fe_core::jobs`.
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

## D-011 spike: Box3D against Jolt (2026-12-08)
[`tools/physics_spike`](../../tools/physics_spike) runs the same scenes on [Box3D](https://github.com/erincatto/box3d) v0.1.0 and [Jolt](https://github.com/jrouwe/JoltPhysics) v5.7.0. Each sits behind the same small C interface ([csrc/spike.h](../../tools/physics_spike/csrc/spike.h)) and is compiled with the `cc` crate. Jolt is vendored in [third_party/jolt](../../third_party/jolt); Box3D is fetched into `vendor/` by `fetch.cmd`.

- **Builds:** Box3D: C17, `BOX3D_DOUBLE_PRECISION`, SSE2 (its only x64 path). Jolt: C++17, `JPH_DOUBLE_PRECISION`, `JPH_CROSS_PLATFORM_DETERMINISTIC`, AVX2. Both with precise floating point.
- **Settings:** each library's defaults at 60 Hz. Box3D: 4 sub-steps. Jolt: 1 collision step, 10 velocity and 2 position iterations. Friction 0.6, 1,000 kg/m³ cubes.
- **Threads:** Box3D runs its tasks on `fe_core::jobs` through its task callbacks (about 30 lines). Jolt uses its own `JobSystemThreadPool`; a backend would implement `JPH::JobSystemWithBarrier` over `fe_core::jobs`.
- **Machine:** release build, 24 hardware threads. Timings move by up to about 20 % from run to run.

| | Box3D | Jolt |
|---|---|---|
| Pyramid of 1,015 cubes, mean step over the first 2 s, 1 / 24 workers | 1.34 / 0.67 ms | 1.15 / 0.52 ms |
| Pyramid: the top cube's drift over 10 s (both asleep by then) | 4.8 mm | 5.9 mm |
| Pile of 1,000 falling cubes, mean step over the first 5 s, 1 / 24 workers | 0.87 / 0.44 ms | 1.16 / 0.41 ms |
| Pile asleep | by 40 s (609 awake at 20 s: six cubes still sliding at up to 4.4 cm/s) | by 20 s |
| The same state every run and with 1, 2, 4 and 24 workers | yes | yes |
| Save, run on, restore, run again: bit-exact (N9) | yes, through our patch (below) | yes, public API |
| Snapshot of the pile | 1,446 KiB; save 1.05 ms, restore 0.20 ms | 349 KiB; 0.81 / 0.72 ms |
| Snapshot with 20,000 static boxes elsewhere in the world | 16,286 KiB; save 13.6 ms, restore 3.1 ms | 1,228 KiB; 3.0 / 3.0 ms (no filter) |
| The pyramid 10 / 100 km out, against the pyramid at the origin | within 2.06 / 2.07 mm | within 0.000 / 0.001 mm |
| 10,000 rays down onto the pile | 0.35 µs each | 0.29 µs each |
| A ray onto the ground 10 km out | exact hit point and normal | exact hit point and normal |

Findings:
- **Both meet the hard requirements:** the same result every run and with any worker count, f64 positions, and an exact re-run after a restore.
- **Box3D has no public save/restore yet.** [box3d_spike.c](../../tools/physics_spike/csrc/box3d_spike.c) reaches into its internal snapshot (`b3SerializeWorld`, `b3DeserializeIntoShell`, the ones its replay player uses for keyframes) in about 40 lines. It works, but it is whole-world: its size and time grow with everything in the world, statics and broadphase trees included (16 MB and 13.6 ms with 20,000 statics). Keeping a few frames of rollback history in a streamed level would need a per-body state API upstream, or the statics in a world of their own. A restore also zeroes the bodies' user data.
- **Jolt's `SaveState` takes a filter**, so prediction can save just the bodies it re-simulates. Without one it is already 13 times smaller than Box3D's snapshot here.
- **Far from the origin:** Box3D's pyramid ends up to 2 mm different from the one at the origin, and the difference does not grow from 10 to 100 km, so it is a different but stable result rather than lost precision. Jolt's matches to a micrometre.
- **Settling:** Box3D's pile spreads further (cubes up to 25.8 m out, against 18.7 m) and sleeps later. Not looked into: it may be a matter of friction or sleep thresholds.
- **Cost of each:** Box3D is about 80 C files with a C API we can call almost directly, but it is alpha (v0.1, June 2026), supports only 64-bit desktop platforms, and has no soft bodies or 6-DOF joint. Jolt is 153 C++ files and needs a C layer for every call we use, plus the job system bridge; in return it has everything in the goals, ragdolls, soft bodies and vehicles included, and it is used in shipped games.

## Work breakdown
1. D-011 spike (Box3D vs Jolt): done 2026-12-08, Jolt chosen
2. Shape cooking + body creation from ECS
3. Queries + character controller
4. Streaming integration (per-cell bodies, batched add/remove)
5. Constraints + ragdolls
6. Determinism test harness
