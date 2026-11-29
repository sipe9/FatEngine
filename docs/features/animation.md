# Animation

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M10 |
| **Crates** | `fe_anim` |
| **Depends on** | [Gameplay framework](gameplay-framework.md), [Asset pipeline](asset-pipeline.md), [Renderer](renderer.md) |
| **Tests** | [TESTING.md → Animation](../TESTING.md#animation) |

## Goals
- Skeletal animation with compressed clips, blending, state machines, additive layers and IK (two-bone, look-at, foot placement).
- GPU skinning, with motion vectors for TAA/upscaling. Skinned meshes are also added to the RT scene (BLAS refit) for GI.
- Root motion and animation events (notifies).

## Design
- Clips are cooked with curve compression (quantized, keyframe reduction with error bounds).
- An animation graph (state machine + blend nodes) is authored in the editor and evaluated as data-driven jobs, in parallel per character.
- Pose evaluation runs in the variable update. Skinning runs in a compute pass that writes skinned vertex buffers (used by raster, VSM and BLAS refit).
- LOD: update rate and bone count reduced by distance.
- Later: virtual geometry for skinned meshes, and morph targets.

## Work breakdown
1. Skeleton/clip import (glTF, FBX) + compression
2. Sampling + blending + GPU skinning
3. Animation graph runtime + editor
4. IK + root motion + notifies
5. RT BLAS refit for skinned meshes
