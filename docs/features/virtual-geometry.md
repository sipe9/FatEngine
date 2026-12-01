# Virtual Geometry (Cluster LOD + Streaming)

| | |
|---|---|
| **Status** | In progress (M4): offline builder (item 1, ahead of M4); cooked virtual geometry: materials, encoding, pages, BVH and proxy mesh (M4.1); the visibility buffer the runtime draws into (M4.2, [renderer.md](renderer.md#implemented-m42-visibility-buffer)); the non-streaming runtime: GPU LOD selection, mesh-shader raster, debug views (M4.3); BVH traversal and two-pass HZB occlusion (M4.4); software raster with hardware/software binning (M4.5); page streaming with residency-aware selection (M4.6); the `VGeoField` exit demo meets the v1 targets (M4.7). v1 done; masked materials, VSM integration and the optimization pass are later work |
| **Milestone** | M4 (v1) · later: masked, deformation, foliage, RT clusters |
| **Crates** | `fe_vgeo` (runtime), `fe_vgeo_build` (offline build, used by the mesh processor), `fe_vgeo_tool` (`fe-vgeo`), `fe_asset::vgeo` (cooked format) |
| **Depends on** | [Renderer](renderer.md) (GPU scene, visibility buffer, HZB), [Runtime I/O](runtime-io-and-packaging.md), [Asset pipeline](asset-pipeline.md) |
| **Tests** | [TESTING.md → Virtual geometry](../TESTING.md#virtual-geometry) |

## Goals
- Render film-quality meshes (millions of triangles each, billions in the scene) with roughly **pixel-sized triangles** at a cost bounded by screen resolution, not by scene complexity.
- Use **continuous LOD with no popping or cracks**, by selecting clusters from a precomputed DAG with a monotonic error metric.
- **Stream** geometry on demand. Only pages needed for the current view are resident, and the memory budget is fixed.
- Make it the default path for static opaque and masked geometry. Content authors should not need to make LODs manually.

## Non-goals (v1)
- Skinned or deforming meshes. They use the traditional path until "v-next".
- Translucent geometry, which always uses the forward path with traditional LODs.
- Vertex animation / world position offset (planned later, with conservative bounds).

## Design

### Offline build (cooker processor)
1. **Clusterize** the source mesh into clusters of ≤128 triangles / ≤128 (or 256) vertices (`meshopt` meshlet builder, tuned for spatial compactness).
2. **Group** neighbouring clusters (4–32 per group) with graph partitioning (METIS-style, minimizing shared boundary edges).
3. **Simplify** each group to about 50% of its triangles (`meshopt` simplify with **locked group boundaries**), then re-split into clusters. Repeat until only one root cluster group is left. The result is a **DAG** of cluster groups.
4. **Error metric:** each cluster stores its own simplification error and its parent group's error, both as world-space bounding sphere + error. The errors are forced to be **monotonic** up the DAG, so LOD selection is a purely local decision: draw a cluster if `error(cluster) ≤ τ < error(parent)`.
5. Build a **BVH over cluster groups** for hierarchical culling.
6. **Encode:** quantized positions (per-cluster offset + bit width), octahedral normals, tangents, UVs (quantized per cluster), per-triangle material index, and compact index encoding (strips or local 7–8-bit indices).
7. **Paginate:** pack groups into **streaming pages** (~128 KiB) in DAG order. A small **root page set** (coarsest LODs) is always resident.
8. Build a **fallback/proxy mesh** (e.g. 1–5% of the triangles) for ray tracing, physics/collision helpers, and the non-virtual path.

### Implemented (work item 1: the offline builder, `fe_vgeo_build`)
- **`fe_vgeo_build::build(positions, indices, settings)`** builds the cluster DAG using meshoptimizer 1.3 through the `meshopt` 0.7 crate (MIT):
  - **Clusters:** 128 triangles / 128 vertices (settings).
  - **Groups** of ~8 clusters from `partition_clusters`, which favours clusters sharing vertices.
  - **Simplification** to 50% with `simplify_with_locks` (sparse, absolute error), with every vertex shared with another group locked; the result is re-split into clusters.
  - **Stuck groups:** a group that cannot shed 15% passes its clusters on to the next level.
- **Seams:** grouping and locks work on **position-welded** vertices. Texture seams neither stop simplification nor open cracks, and clusters keep source vertex indices, so attributes come along unchanged.
- **Coarsest levels:** once the rest fits in one group, everything is grouped together. Nothing is then locked, so `Prune` can remove whole disconnected parts (it ignores locks, so it is only enabled when nothing is shared).
- **Error metric:** each cluster has its own LOD bounds (sphere + error; zero at level 0) and its parent group's.
  - A group's error is the simplifier's error **plus** its members' largest error, a bound on deviation from the source.
  - Its sphere encloses the members' spheres, so projected errors never decrease towards the root.
- **`select::select(dag, view, τ)`** is the runtime's per-cluster test on the CPU: draw if `projected(lod) ≤ τ < projected(parent)`. A root's parent is infinitely coarse.
- **`validate`** checks the invariants:
  - level 0 is exactly the source mesh;
  - cluster limits hold;
  - errors are monotonic and spheres nest;
  - group members and children point back to their group;
  - every group reduces;
  - roots exist;
  - `closed_surface` tells whether a cut is closed (every welded edge used once in each direction).
- **Tests (`cargo test -p fe_vgeo_build`):**
  - **Every cut of a closed mesh is closed:** a UV sphere and a torus, both with texture seams, from far, near-one-side and inside views at τ from 0 to ∞, including cuts that mix levels.
  - **Halving and errors:** each level roughly halves the triangles, errors grow, and the root is ≤ 2 clusters despite the seams.
  - **Monotonic projected errors**, and open heightfields cut without duplicated edges.
  - **Bad input** is rejected.
  - **The SampleGame helmet and suit** build and validate.
- **Results:**
  - **Helmet:** 23,358 triangles become 7 levels and 387 clusters in 30 ms. The root is 328 triangles; open borders such as the neck and visor rims hold the last of it.
  - **Suit:** 3,890 triangles reduce to a single 57-triangle root cluster.
- **Tools:**
  - **`fe-vgeo build <mesh.fmesh>`** prints the levels and checks the invariants.
  - **`fe-vgeo view <mesh.fmesh> --out <dir>`** renders LOD cuts with the reference path tracer (GPU), each image at a 1-pixel threshold:
    - one colour per cluster, as if seen from 1, 4, 16 and 64 times the distance;
    - a close view coloured by level.
- Not yet: attribute-aware simplification (UV and normal error). The BVH, encoding, pages, proxy mesh and the cooker integration followed in M4.1 (below).

### Implemented (M4.1: cooked virtual geometry)
- **Opt-in:** `virtual_geometry` in a `.fmesh`, written by `fe import --virtual-geometry on` (an import setting, kept on reimport). The mesh processor (`fe.mesh` v2) then cooks the DAG into the cooked mesh (`MeshAsset::virtual_geometry`, cooked format v2) through `fe_vgeo_build::cook`.
- **Materials:** every triangle has its submesh as material, and every cluster holds one material.
  - A group simplifies as a whole, so materials never constrain the geometry and cuts stay crack-free. Each simplified triangle then takes the material of the nearest source triangle (by centroid) of the group that shares a vertex with it.
  - Level 0 keeps every material exactly; coarser levels move borders by at most their error.
  - Locking material borders was tried first: each material then collapses to its own flat cap at the coarsest levels, and the coincident caps break closedness.
- **Encoding** (`fe_asset::vgeo`, one definition for the encoder and the CPU decoder):
  - **Positions:** on one grid per mesh (the largest extent in 2¹⁶ steps by default), bit-packed per cluster relative to its smallest grid position. Shared vertices decode to identical positions, so quantization cannot open cracks.
  - **Normals:** octahedral, 2 × 16 bits. **Tangents:** octahedral 2 × 15 bits plus the bitangent sign. **UVs:** 16 bits across the cluster's range. **Triangles:** 8-bit local indices.
  - About 26 bytes per source triangle on real meshes, every LOD level included (the helmet: 23k triangles in 583 KiB).
- **Pages:** clusters fill pages of up to 128 KiB, roots first, then coarse to fine with each group's children together. The leading pages hold every root cluster and form the always-resident root set.
- **BVH:** 4-wide, over the sets of clusters that share a parent (a group's members, or the roots).
  - Each node has a culling sphere around its clusters' spheres and a LOD sphere around their parents' with the largest parent error.
  - If that error projects within τ, nothing below can be selected, so traversal stops. `select_bvh` gives exactly the flat `select_flat` result (the CPU reference for the GPU in M4.3–M4.4).
- **Proxy mesh:** the coarsest DAG cut within ~1/32 of the source triangles (at least the roots), per material and compacted. It becomes the cooked mesh's regular streams, which the renderer draws until M4.3 and ray tracing and physics use later.
  - Every submesh is kept, even one the proxy leaves empty, because clusters refer to materials by submesh index.
- **`fe-vgeo build`** also reports the cooked form: pages, root pages, bytes per source triangle, BVH nodes and the proxy.
- **Crates:** `fe_vgeo_build` is now a library on `meshopt` and `fe_asset` only, so the cooker can use it. The tool (`fe-vgeo`, the reference-tracer views, `.fmesh` loading) moved to `fe_vgeo_tool`.

### Implemented (M4.3: non-streaming runtime)
- **Upload:** a scene mesh with virtual geometry (`MeshData::virtual_geometry`, from the cooked mesh) has every page appended to one byte buffer and a 128-byte `GpuVCluster` per cluster. That record holds the data offset, quantization ranges, the mesh's grid origin and step, the culling and LOD spheres with their errors, its level, and its submesh material resolved to a scene material. All pages stay resident until streaming (M4.6). The instance bounds come from the level-0 clusters, because the proxy can be smaller than the surface.
- **Selection (visibility path):**
  - `cull-clusters` sends a virtual mesh's visible instances to a selection list instead of appending chunks.
  - `select-clusters` (indirect compute, one group per instance) tests every cluster of the mesh. It is drawn if its own error projects within τ and its parent's does not (`error · s / (distance − radius · s) · pixels per unit`, uniform scale `s`), and if its culling sphere passes the frustum.
  - Selected clusters join the visible cluster list, marked by bit 31 of `VisCluster::chunk`.
  - The threshold is 1 pixel by default (`SceneRenderer::set_lod_threshold`, `--lod-threshold <px>` since M4.5). The flat test becomes BVH traversal in M4.4.
- **Raster and shading:** the mesh shader (128 threads) decodes a virtual cluster from its page: a vertex and a triangle per thread, with bit-packed grid positions, octahedral normals and tangents, 16-bit UVs and 8-bit local indices. The material pass decodes a pixel's triangle the same way. Chunks keep their path.
- **Debug views** (`--vgeo-debug clusters|levels|triangles`): a colour per cluster, per DAG level (chunks are level 0) or per triangle, keyed by instance and cluster so it is stable across frames.
- **Grid snapping in the cook:** positions are snapped to the encoding grid **before** the DAG is built. Vertices that decode to the same point therefore weld for simplification too, and nearly coincident seams no longer leave LOD pinholes. Found by the GPU pinhole test on a naive sphere, whose seam column at φ = 2π is not bit-identical to φ = 0 in f32.
- **Verified:** the GPU-selected cluster sets equal the CPU reference (`select_flat` in each instance's mesh space plus the same frustum test) for scaled and rotated instances at τ from 0.5 to ∞. The cut renders like the full-resolution mesh, has no pinholes at any τ, and the levels view refines up close. A virtual SampleGame helmet renders with its four materials.

### Implemented (M4.4: BVH traversal, two-pass HZB occlusion)
- **BVH traversal:** `select-clusters` walks each virtual instance's BVH breadth first, one group per instance, with two 1,024-entry frontiers in group memory.
  - A node is skipped when its culling sphere is outside the frustum, or when its parents' largest error already projects within τ (nothing below could be selected). Leaves test their clusters as before.
  - Each mesh records its widest BVH level. One wider than the queue walks every cluster instead, with the same result.
  - The GPU selection still equals the CPU reference exactly, now through the BVH.
- **HZB** (in [renderer.md](renderer.md) terms, the two-pass occlusion of the frame pipeline): a min-depth pyramid (the farthest depth under each texel, reversed depth) in one persistent buffer holding every level.
  - Level 0 is half the render size, rounded up; odd edges fold in a third row or column so every pixel is covered.
  - `hzb_build` makes every level in one pass, with a dispatch per level and UAV barriers between.
  - **Occlusion test:** the eight corners of a sphere's box give a conservative screen rectangle and its nearest depth. The level where the rectangle spans at most 2 × 2 texels gives the farthest depth there, and the sphere is hidden if its nearest depth is farther. Anything crossing the camera plane counts as visible.
- **Two passes** (visibility path, `--occlusion on|off`, on by default):
  - **Pass 1:** instances and virtual clusters are tested against the previous frame's HZB, projected with the previous view-projection. What is visible is rasterized; what is hidden goes to an occluded-instance list and an occluded-cluster list.
  - **Pass 2:** the HZB is rebuilt from pass 1's depth. The occluded instances are re-culled against it (a virtual one runs selection, dropping clusters still hidden), the occluded clusters are re-tested, and what became visible is rasterized into the same visibility buffer.
  - **Shared list:** both passes append to one visible cluster list. Each raster draws its own range (end and start in a small buffer the mesh shader reads), so shading is unchanged.
  - **Final HZB:** rebuilt after pass 2, for the next frame.
  - The first frame, and any frame after a resize, skips the pass-1 test.
- **Verified:** a wall hides a field of virtual spheres and built-in meshes while the camera slides past its edge. Every frame with occlusion culling is pixel-identical to the frame without it (disocclusions appear in the same frame through pass 2), and occluded frames draw less than half the clusters. The golden references pass with occlusion on.
- **Root constants:** the universal root signature grew from 16 to 32 dwords for the extra descriptor indices, and the GPU profiler from 16 to 64 scopes for the extra passes.

### Implemented (M4.5: software raster)
- **Binning** (in `cull-clusters`, `select-clusters` and `retest-clusters`, so in both occlusion passes): a virtual cluster goes to the software rasterizer when the screen rectangle of its culling sphere's bounding box is at most τ_sw pixels wide and high (`SceneRenderer::set_software_raster`, 32 by default, at most 64; 0 or `--software-raster off` turns it off).
  - The rectangle comes from projecting the box's eight corners, so it holds every vertex of the cluster: that bound keeps the rasterizer's integer edge functions within 32 bits. A cluster with a corner behind the camera stays on the hardware path.
  - A regular mesh's chunks are binned by their instance's sphere.
  - Alpha-tested materials stay on the hardware path (its pixel shader samples them).
- **One list, two regions:** the visible cluster list holds the hardware region, then the software region from element `capacity`; each has its own count, range per occlusion pass and dispatch arguments. Payloads index the whole list, so the material pass and the debug views read both alike. Each region's capacity is capped at 2^24 clusters (the 25-bit payload addresses both).
- **Software rasterizer** (`vis_sw`, `vis-raster-sw` after `vis-raster` in each pass): a 128-thread group per cluster.
  - Every vertex is projected, put through the viewport transform and snapped to 8-bit subpixels into group memory, as the hardware does.
  - Each triangle thread walks the pixels of its box (clamped to the screen) with integer edge functions relative to the box corner. It applies the top-left fill rule, culls back faces (front faces are counter-clockwise on screen) and interpolates depth across the screen from the edge weights, dropping pixels outside the depth range (what clipping would).
  - Writes are the same 64-bit `InterlockedMax` of depth and payload as the mesh shader's.
- **Debug view:** `--vgeo-debug raster` colours pixels blue (mesh shader) or orange (compute).
- **Verified:** a field of virtual spheres and built-in meshes drawn in the per-triangle debug view with every eligible cluster in software (τ_sw 64) and with software raster off gives the same image on WARP (no pixel differs). On an RTX 5060 Ti, 6 of 921,600 pixels of the 100k-instance map differ. Pinhole, occlusion and path-parity tests pass with software raster on (the default).
- **Measured** (RTX 5060 Ti, 1080p, `Maps/Instances100k`, mostly small instances): raster 0.73 ms with software raster against 2.27 ms with mesh shaders only; culling costs about 0.03 ms more for the binning.

### Implemented (M4.6: streaming)
- **Cooked format** (`.cmesh` v3, `fe_asset::vgeo`): the first `root_pages` pages stay inline; every other page is compressed on its own with GDeflate (so DirectStorage can decompress it) into a **page section** at the end of the cooked file. `VirtualGeometry::streamed` gives each page's offset, stored and page sizes, and a 64-bit FNV-1a hash. `fe_cook::pak` stores such meshes uncompressed in the container, since their pages are already compressed and are read at an offset into the chunk.
- **Page sources** (`fe_asset::vgeo::PageSource`, set per mesh in `MeshData::page_source`):
  - `fe_io::vgeo_pages::FilePages` reads a page in place (a loose file or a stored container chunk, `AssetSource::in_place`) through the game's I/O scheduler at high priority. DirectStorage returns it decompressed, the thread backend decompresses on the I/O thread.
  - `SectionPages` decompresses from the page section the decoder keeps (meshes cooked on the fly in editor builds).
  - `InlinePages` serves meshes built in memory with every page inline (tests).
  - Every page is checked against its size and hash; a damaged page is never installed (it is counted as a failure and stays absent).
- **GPU:** one page buffer holds the root pages, then a **pool** of 128 KiB slots (256 MiB by default, `SceneRenderer::set_page_pool`). A **page table** (`uint` per global page) gives each resident page's byte offset; `GpuVCluster` (now 144 bytes) holds its page, its group and the group that produced it, and its data offset within the page.
- **Residency-aware selection** (`test_cluster` in `Visibility.hlsl`):
  - A group is **resident** when its members' pages are resident and, recursively, so are the groups its outputs are members of (`fe_render::vgeo_stream`, recomputed on the CPU after every change and uploaded as one flag per group).
  - The GPU refines a group (draws its members instead of its outputs) only if its error is too coarse *and* it is resident. Every drawn cluster's page is therefore resident, the nearest resident ancestors stand in for what is streaming, and the cut stays crack free (errors and residency both grow monotonically up the DAG).
  - **Requests:** selection touches the page of every cluster it would draw with every page resident, and of every cluster it draws (frustum culled, occlusion not), at most once per page and frame (a frame stamp per page). Touched pages go to a request list (16,384 entries) that is read back when its frame slot comes around.
- **CPU streamer** (`fe_render::vgeo_stream::Streamer`):
  - A requested page brings its **dependencies**: every page its groups need to become resident, queued coarse first, so a page is useful as soon as it lands.
  - At most 32 reads in flight and 16 installs per frame (2 MiB of uploads through their own ring); completed pages are copied into pool slots before the visibility passes.
  - **LRU eviction:** a page the latest requests did not touch is evicted, least recently used first. If every slot holds a touched page, the read is dropped (counted) and requested again later. Root pages are never evicted.
  - Counters (`SceneRenderer::streaming`, `render.vgeo_*` stats): resident pages, queued, in flight, missing in the latest requests, loads, evictions, failures, drops.
- **Verified** (`tools/gpu_tests/tests/vgeo.rs`, WARP and RTX 5060 Ti): from a cold start the first frame has no streamed page yet but covers what the settled frame does, and no frame has a pinhole; streaming settles within a few frames; a pool that holds only one sphere's pages evicts and streams them again when the view moves, never above the budget; GPU selection equals the CPU reference once settled; occlusion stays exact (with the pages streamed first). `fe_io` and `fe_cook` tests read pages in place from a loose file and from a container chunk, and catch a damaged page.
- **Known limits:** the loader still reads a virtual mesh's whole cooked file once at load; requests have no priority yet (M4.7 met the catch-up target without them); occluded objects request nothing, so they show coarser stand-ins for a few frames when revealed.
- **WARP:** WARP hangs on the selection shader when a buffer load sits inside a short-circuited `||`/`&&` in this loop; the residency loads are unconditional and combine with `and()`/`or()`.

### Implemented (M4.7: the `VGeoField` exit demo)
- **Content:** `projects/SampleGame/SourceArt/VGeoField/make_field.py` generates a rock (an icosphere subdivided 7 times and displaced by fractal value noise, 327,680 triangles) and a fluted column (263,168 triangles), instanced by 4,096 glTF nodes on a jittered 64 × 64 grid 7 m apart: about 1.26 billion source triangles through two meshes, imported with `--virtual-geometry on`. A ground plane is a regular mesh, so both paths draw. `Maps/VGeoField` places them.
- **Camera:** SampleGame's `vgeo_camera`, a function of the tick: four 2-second shots (low along an aisle, close to one instance, high above the field, a low diagonal), each ending in a hard cut.
- **Budget:** `--page-pool <MiB>` sets the pool (`SceneRenderer::set_page_pool`). The two meshes stream 79 pages (about 10 MB); `fe perf` uses 6 MiB (48 slots), so the cuts evict and stream.
- **Catch-up measure:** `StreamStats::stand_ins` counts the pages a read-back frame touched that were not resident *when it rendered* (each page remembers the frames between its install and its eviction; `Streamer::begin_frame` numbers frames). A catch-up is a run of frames with stand-ins; perf reports give their length in frames and milliseconds. Two frames is the floor: requests are read back two frames after they are made.
- **Settled captures:** exit captures keep presenting until streaming has settled for 4 frames (at most 120 s), so golden images show the complete cut whatever the I/O timing.
- **Measured** (packaged, RTX 5080, 2560×1440, 6 MiB pool, `fe perf run`): culling + raster 0.446 ms (selection 0.16, raster 0.14 across both passes and both rasterizers, HZB 0.07, clear 0.03), shading 0.11 ms; the longest catch-up after a cut 3 frames (50 ms at 60 Hz). Both targets are met on this GPU. The reference GPU is slower, which leaves a wide margin on time and one frame on catch-up. With a 4 MiB pool (smaller than some views' working set) reads are dropped and catch-up takes up to 5 frames; from 5 MiB up it stays at the floor in editor builds.

### Runtime
- **Culling** (compute, each frame):
  - Instances: frustum + two-pass HZB (shared with [renderer.md](renderer.md)).
  - BVH traversal: a persistent-thread work queue in compute (or multi-pass dispatch for portability). Nodes are culled by frustum, HZB and LOD error.
  - Clusters: LOD test (screen-space projected error vs. τ ≈ 1 px), frustum, backface cone (optional), and HZB.
- **Rasterization into the visibility buffer** (64-bit: depth 32 + cluster/instance ID 25 + triangle ID 7):
  - **Software raster** (compute) for clusters with small triangles. Writes use 64-bit `InterlockedMax` on an R64_UINT UAV (SM 6.6 int64 atomics).
  - **Hardware raster** (mesh shaders) for clusters with large triangles.
  - The choice is made per cluster, based on its screen-space edge-length estimate.
  - **Two-pass occlusion:** pass 1 draws clusters visible last frame, the HZB is rebuilt, and pass 2 re-tests the rest.
- **Masked materials:** the SW/HW raster evaluates alpha with a reduced material shader, which costs extra. Masked clusters are flagged and binned separately.
- **Streaming:**
  - Culling writes **page requests** to a GPU buffer: pages needed but not resident, plus a priority from screen-space error.
  - The CPU reads the requests back (with 1–2 frames latency), deduplicates and prioritizes them, and issues I/O requests (GDeflate, decompressed on the GPU).
  - A **GPU page table** maps page → resident slot. It is updated through compute after uploads complete, including fix-ups to parent/child links.
  - LRU eviction under a fixed pool budget (e.g. 512 MiB on high, configurable). Root pages are never evicted.
  - When a page is missing, LOD selection falls back to the nearest resident ancestor. This is always valid because of the DAG structure.
- **Integration:** virtual shadow maps (see [lighting-and-shadows.md](lighting-and-shadows.md)) reuse the same culling and raster with per-page views.

### Ray tracing relationship
- v1: the BLAS is built from the **proxy mesh**. GI and reflections trace against the proxies. Shadows use VSM, so they do not depend on the proxies.
- Later: evaluate cluster-level acceleration structures (vendor/API extensions, if they become standard) to trace streamed clusters directly.

## Performance targets (v1, RTX 3070-class GPU at 1440p)
- Culling + raster ≤ 3.0 ms for a 1-billion-triangle (instanced) test scene.
- Streaming catches up within ≤ 4 frames after a camera cut in the test scene, with no visible holes (the fallback ancestor is always drawn).

## Work breakdown
1. ✅ Offline builder: clusterize, group, simplify, DAG, error metric (CPU only, unit tested; ahead of M4)
2. ✅ Non-streaming runtime: all pages resident, HW raster only, LOD selection debug views (M4.3)
3. ✅ BVH traversal culling + two-pass HZB (M4.4)
4. ✅ Software raster path + HW/SW binning (M4.5)
5. ✅ Encoding/compression + paging + streaming + eviction (encoding and pages: M4.1; GDeflate, streaming and eviction: M4.6)
6. Masked material support
7. VSM integration
8. 🟨 Proxy mesh generation + BLAS (proxy mesh: M4.1; BLAS with GI)
9. Optimization pass (wave intrinsics, persistent-thread tuning, vendor-specific paths)

## Open questions
- Should the cluster size be 128 or 64 triangles? Mesh shader sweet spots differ by vendor. Make it a cooker setting and measure.
- Do we need a voxel or imposter representation for extreme distances and foliage? Revisit with HLOD in [world-streaming.md](world-streaming.md).
