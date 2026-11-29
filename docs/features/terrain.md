# Terrain

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M8 |
| **Crates** | `fe_terrain` |
| **Depends on** | [World streaming](world-streaming.md), [Virtual texturing](virtual-texturing.md) (RVT), [Renderer](renderer.md) |
| **Tests** | [TESTING.md → Terrain](../TESTING.md#terrain) |

## Goals
- Large heightfield terrain (16 × 16 km+) that streams with the world partition.
- Layer painting with any number of material layers, composited through **runtime virtual texturing**.
- Editor sculpting and painting tools with fast feedback, plus import from external tools (Gaea, World Machine, Houdini heightmaps).

## Design
- **Heightfield** stored as tiles (e.g. 513² per partition cell) with streamed mips.
- **Rendering:** GPU-driven quadtree/CDLOD-style patch selection with continuous morphing. Patches are rendered into the visibility buffer like other geometry. Optional: build virtual geometry from heightfield tiles at cook time (for cliffs and overhangs, which use regular meshes anyway).
- **Materials:** weight maps per layer → compositing in RVT (albedo, normal, roughness), plus height-based blending. Close range can sample the layers directly for crisp detail.
- **Collision:** a physics heightfield streamed per cell.
- **Holes, roads (splines), and procedural foliage scattering** (rule-based, by layer weight), which write regular instances into the partition.
- **GI:** terrain proxy tiles for the RT TLAS (coarse heightfield meshes).

## Work breakdown
1. Heightfield tile format + cook + streaming
2. CDLOD rendering into the visibility buffer
3. Layer weights + RVT compositing
4. Collision
5. Editor tools: sculpt, paint, import/export (with [editor.md](editor.md))
6. Splines and procedural foliage scattering

## Open questions
- Is heightfield-only enough, or do we need voxel/overhang terrain? Assume heightfield + meshes for caves and cliffs.
