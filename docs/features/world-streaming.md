# World Streaming & Large Worlds

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M8 |
| **Crates** | `fe_world` (runtime), world cook processor in `fe_cook` |
| **Depends on** | [Gameplay framework](gameplay-framework.md) (ECS, D-006), [Runtime I/O](runtime-io-and-packaging.md), [Asset pipeline](asset-pipeline.md), [Virtual geometry](virtual-geometry.md) |
| **Tests** | [TESTING.md → World streaming](../TESTING.md#world-streaming) |

## Goals
- Support seamless open worlds of at least **16 × 16 km** (with a design path to 100+ km) with no loading screens.
- **Large world coordinates (D-014):** `f64` world positions, so precision stays stable everywhere in the world.
- **Automatic spatial partitioning** at cook time. Designers place content freely, and the cooker splits it into streaming cells.
- **HLOD** for distant cells, so the far view stays rich while instance and draw counts stay bounded.
- Collaborative editing: many designers working in the same world at once with minimal conflicts.

## Design

### Coordinates and precision
- Entity transforms are `DVec3` position + `Quat` + `Vec3` scale.
- The renderer uses camera-relative `f32`: the GPU scene stores positions relative to a **render origin** that is re-based when the camera moves more than N km. Instance transforms are re-uploaded incrementally in that case.
- Physics uses its own origin shifting (Jolt supports double precision as a build option; evaluate it under D-011).
- Audio and gameplay queries work in `f64` or relative to the listener/player.

### World partition (editor → cook)
- **One file per entity** in the intermediate world (D-008). The world file itself only holds settings and layers.
- **Streaming grids:** each entity is assigned to a grid by type or setting (e.g. "Main" with 128 m cells, "Far" with 512 m cells, "AlwaysLoaded"). Its cell is computed from its bounds at cook time.
- **Data layers:** runtime-toggleable groups (quests, seasons, destruction states) and editor-only layers.
- **Level instances / prefabs:** reusable entity groups. They are flattened into the partition at cook time (or kept as packed instances for HISM-style rendering).

### Runtime streaming
- **Streaming sources:** the player(s), the camera, and cinematic or script-defined sources. Each has a radius per grid and a priority.
- Each frame, the target cell set = cells inside source radii (+ prediction from velocity) − already loaded. The loaded set changes through an async load/activate/deactivate/unload state machine.
- **Budgets:** max cells activated per frame (time-sliced entity activation), memory budget per grid, and I/O priority by distance.
- Activation is split across frames (spawn ECS entities in batches, register physics, add to the GPU scene), so frame time stays within budget.
- The ECS world handles cross-cell references through GUIDs, which resolve lazily when the target is loaded.

### HLOD
- Generated at cook time, in a hierarchy: HLOD level 1 merges a cell's static meshes into one virtual-geometry mesh (simplified, with merged materials baked into a VT), level 2 covers groups of level-1 cells, and so on.
- The runtime shows a cell's HLOD when that cell is not loaded (or beyond its distance) and switches when the cell becomes active. Dithered cross-fade.
- Virtual geometry reduces the triangle cost of HLOD, but HLOD still removes instance, entity and memory cost for unloaded regions.
- Far foliage/forests use imposters or voxel/billboard HLOD (decide with the [virtual geometry](virtual-geometry.md) open question).

## Performance targets
- Flying at 300 m/s across the test world: no frame over budget by more than 2 ms because of streaming, and no visible missing cells inside the streaming radius.
- Cell activation ≤ 1.0 ms main-thread time per frame (time-sliced).

## Work breakdown
1. `f64` transforms + render origin rebasing
2. Partition cooker: grid assignment, cell packages, dependency tables
3. Streaming sources + cell state machine + budgets
4. Time-sliced activation/deactivation
5. Data layers
6. Level instances / prefabs
7. HLOD generation (merge + simplify + bake) + runtime HLOD switching
8. Procedural large test world (Python generator) + soak tests

## Open questions
- Are cells loaded as packages (one package per cell) or as chunk ranges inside a large container? This affects patching granularity.
- Multiplayer: server-side streaming sources for each player. Design for it, but implement later.
