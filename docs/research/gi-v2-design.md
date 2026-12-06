# GI v2: screen probes and a sparse world radiance cache (design)

_Proposed 2026-12-05, not started. It replaces the v1 probe clipmap (M7.3–M7.5) and revises
D-009. The summary is in [global-illumination.md](../features/global-illumination.md#v2-brought-forward-from-m11-proposed-2026-12-05-screen-probes-and-a-sparse-world-radiance-cache);
this is the design in detail: what replaces what, data layouts, passes, budgets, checks and the
steps._

## Why the clipmap goes

Measured on 2026-12-05 in the editor and with a probe tool rendering the GI demos through
`fe_game::view`:

- **It ends at a fixed distance from the camera.** `GIOutdoor` (0.5 m spacing, 4 cascades of
  16 × 8 × 16 probes) covers about 60 m across and 28 m tall around the camera. Past that,
  shading uses unoccluded sky light: interiors and shadows go flat and bright. The fade is one
  cell of the coarsest cascade (4 m) and moves with the camera, so it shows as a moving band.
  From the editor's framing camera (about 75 m up, 170 m out) nothing is covered.
- **Most probes do nothing.** A uniform lattice puts most of its probes in open air or inside
  solid ground. The budget goes to empty space, so range is short for the probe count, and
  more cascades only push the edge out with ever coarser cells.
- **Coarse cells leak.** Walls thinner than a cell need relocation, inactive states and content
  rules (0.25 m walls, overlapping boxes).
- **Its stability rests on tuned change detection.** The neighbourhood test fired on noise
  (blotches in still views, 0.34 mean change per frame in the `GIOutdoor` hall) until the fix
  of 2026-12-05 (per-probe ray rotations, a measured noise floor, a stricter neighbourhood
  test), which made switched lights settle in 48 frames instead of 16.

## Stability first, and game ready

Image stability and quality come before everything else. Many GI solutions flicker visibly:
blotches that come and go, shimmer on walls while the camera moves, noise blooming where
something is revealed, fireflies. v1 showed most of these. Each cause has a design rule here,
and every step is checked against them with measurements, not by eye alone:

| Cause of flicker | Rule in v2 |
|---|---|
| Too few rays a frame, hidden by heavy temporal accumulation that breaks on motion | Screen probes are filtered in world space (temporal by reprojected position, spatial across neighbours) before TAA; the image must be stable without TAA's help. The world cache under them is converged over many frames. |
| History dropped by a change detector that fires on noise (v1's blotches) | No per-sample change detector. History is weighted by measured variance (moments), and only a mean that moves past its noise over several frames, in spatially filtered values, shortens it. A false alarm costs one texel a frame, never a block for frames. |
| Correlated rays across probes (v1: one rotation for every probe) | Each probe and cache entry draws its own low-discrepancy sequence (a Fibonacci set turned by a per-probe rotation advanced along an R2 sequence over frames), so errors are independent between probes and fall fast over frames, not white noise. |
| Probes re-placed each frame, so interpolation weights shimmer | Placement is stable: the same pixel of a tile while the view holds still, and the probe's pick follows the surface (by its world position) when the camera moves, so probes stay on the same surface points and only the ray noise changes. |
| Level-of-detail edges that move with the camera | Cache reads blend the two levels around a point's distance deterministically (two lookups weighted by the fraction of `log2(d / d0)`); no hard edge and no dither noise. A point's light changes smoothly as the camera approaches. |
| Disocclusion: revealed areas start from black or raw samples | A probe without history starts from the world cache's converged light at its position, so a revealed wall looks right at once and refines. |
| Fast camera motion: a quick turn brings a whole screen of surfaces with no history; a fast strafe or flight leaves most probes with little | The world cache does not depend on the view: its levels follow distance only, so turning changes nothing in it. A budget of rays leaves the camera in every direction each frame (not only into the view) and keeps the cache warm around it, behind the camera too, so what a quick turn reveals is already converged. Screen probes reproject by world position, so strafing and flying keep their history wherever the surface stays in view. |
| Fireflies: rare bright paths (sun patches through openings, glossy hits) | Importance sampling from last frame's radiance puts rays where the light is; a ray's radiance is clamped to a multiple of its probe's filtered mean (with the clamped energy kept in a separate term that is added back when it persists). |
| Uneven cost causing frame-time spikes | Fixed budgets everywhere (below), so a camera cut or teleport costs the same as any frame. |

**Game ready:** fast and predictable, not only good-looking.
- **Fixed budgets:** probe count follows the resolution, not the scene; cache updates, inserts
  and sweeps have per-frame limits; nothing scales with the number of lights or instances
  beyond what hit shading already pays (M7.2).
- **No per-level setup and no content rules** (v1 needed 0.25 m walls and overlapping boxes).
- **Scalable:** the tiers change tile size, rays and budgets, not the algorithm; half-resolution
  probes at Low.
- **Async-compute friendly:** the cache's updates and resolve depend only on last frame's data
  and can overlap the visibility pass (a later optimization, not needed for the targets).

## No light leaks

Light leaking through walls is the other failure that marks most GI solutions, and v1 shows it:
in `GIOutdoor` at sunset, against the reference path tracer, the hall's back wall gets blotchy
light under the roof that the reference does not have (light from outside reaching the inside
through probe cells several metres wide). Leaks get the same treatment as flicker: a rule per
cause and a measurement.

| Cause of leaks | Rule in v2 |
|---|---|
| Interpolating between probes on both sides of a wall (v1's grids) | Screen probes sit on the surface being lit and take light only from rays that leave that surface. A pixel blends only probes on its own plane (plane distance and normal), and a short march through the depth buffer between the pixel and each probe rejects a probe with something in between. |
| Rays that stop in open air and read a cache there | Rays trace to their hit (hardware traversal is cheap; hit shading is the cost either way); the cache is read only at hit surfaces, where it stands for the light leaving that surface. Misses take the sky. |
| A cache cell spanning both sides of a wall | The normal's direction in the key separates opposite faces (a roof's top from its underside). Coplanar surfaces on either side of a wall (the hall's floor and the courtyard's ground) are separated by splitting: an entry whose samples disagree past their noise (light and dark halves) marks itself split, and lookups and writes there go one level finer, down to 1/16 of the level's cell, so a leak is at most a few centimetres wide near the camera. |
| Rays starting inside or behind geometry | Probes sit on visible surfaces, so their rays start in front of them (offset along the normal by the ray-cone footprint); a hit on a back face returns no light and counts as occluded, so single-sided and thin walls work without content rules. |

## Requirements

Measurable, so each step can be checked:

| | Requirement | Check |
|---|---|---|
| R1 | GI on every visible surface at any distance; no edge, band or fallback to unoccluded sky on geometry | GPU test: a sky-occluded surface (under a roof) 500 m from the camera is darker than an open one; probe tool: no frame-to-frame band along a strafe |
| R2 | A still view is still | frame-to-frame change below 0.05 (0..255 scale) in the `GIOutdoor` hall and `GIInterior` room; `gi_clipmap`'s stable-view test's successor |
| R3 | Stable under motion, fast motion included | the temporal instability metric (below) along fixed camera paths in the three demos at most 1.25x the same paths with GI off. Paths: a walk (1.5 m/s), a fast strafe (8 m/s), a flight (20 m/s through the `GIOutdoor` portico and hall), a slow turn (30°/s), a quick turn (360°/s) and flicks (90° in 0.1 s, then still) |
| R4 | Follows light changes | the Cornell box within 10 % of the reference 16 frames after a light goes off (v1 before the fix: 1.08 at 16) |
| R5 | No leaks, with walls of any thickness; sky occlusion; multiple bounces | a GPU test: a sealed box with 0.05 m single walls in full sun, its inside below 0.5 % of the outside's light (the reference: none), and a room whose floor continues outside under its wall, the floor's inside within 10 % of the reference; the white furnace; `gi-reference` with new limits in shade (blocks under a quarter of the brightest: median 5 %, 90th percentile 12 %), so the `GIOutdoor` hall at sunset matches the path tracer |
| R6 | Cost | Low 1.5 ms, Medium 3 ms, High 5 ms at 1440p (RTX 3070 class; measured on the RTX 5060 Ti as in M7.9) |
| R7 | Memory | 96 MB of GI buffers at 1440p Medium |
| R8 | No spikes | on a camera cut and a teleport, the GPU frame within 10 % of the median |
| R9 | Disocclusion | a revealed surface within 10 % of its converged light on the first frame it is seen (from the cache), against the same view held for 600 frames |

**The temporal instability metric** (built in step 0): each frame the player sees (TAA's
output) is compared with the one before (TAA's history) reprojected through TAA's motion
vectors, as the mean absolute difference of the luminance on a display-like scale (l / (1 + l)
of the pre-exposed luminance, reported on 0..255) over the pixels whose previous position was on
screen. Motion itself cancels out, so what is left is the image changing by itself: GI noise,
shimmer, popping. Disocclusion and TAA's resampling are left too, which is why R3 compares with
the same path with GI off rather than with zero. The renderer computes it in a pass after TAA
(`stability_measure`, `--stability-report`), and `fe gi-stability run` runs the fixed camera
paths (`--camera-path`) with GI on and off and reports both. Later it can run in CI on WARP over
short paths.

## Overview

```
visibility buffer ──► probe placement ──► probe rays ──► hit shading ─┐
                       (16×16 tiles,        (64/probe,     (direct +    │
                        adaptive 8×8)        importance     world cache │
                                             sampled)       at the hit) │
                                                 │                      ▼
                                                 └──► world cache ◄─ writes hit light
                                                      (sparse hash grid, self-updates)
                                                           ▲
probe radiance ──► temporal ──► spatial ──► irradiance ──► per-pixel gather ──► vis-shade
                   filter       filter       per probe     (4 probes, plane/normal
                                                            weights; cache where none)
```

The screen probes give the visible surfaces their light at screen density. The world cache
gives rays their light past where they stop, the further bounces at hits, and the light for
anything that is not a visible opaque surface (reflections' hits, fog, translucency). Neither
has a range limit.

## The world radiance cache

**A sparse spatial hash grid** of irradiance, allocated where rays and pixels ask:

- **Key:** a cell of world space at a level of detail, plus the normal's dominant axis and sign
  (6 directions), so the two sides of a wall are separate entries. 64 bits: 3 × 19-bit cell
  coordinates (signed, in the level's cell size), 4-bit level, 3-bit direction.
- **Levels of detail by distance from the camera:** a point at distance `d` sits between levels
  `l = floor(x)` and `l + 1`, `x = log2(max(d, d0) / d0)`, cell size `s0 · 2^l`. Reads take both
  levels and blend them by `frac(x)`, so a point's light changes smoothly as the camera moves
  and there is no edge anywhere. Writes go to the level nearer the point's `x` (rounded with a
  per-ray dither, which only spreads samples between two entries that are both read). With
  `s0` = 0.25 m and `d0` = 4 m a cell is about 1/16 of its distance (3.6° as seen from the
  camera): 0.25 m at 4 m, 32 m at 500 m.
- **Table:** open addressing with linear probing over 2^20 slots (keys in one buffer, payloads in
  another). Insert by `InterlockedCompareExchange` on the key (64-bit atomics are in the D-003
  baseline; WARP's support needs a check, see the open questions), at most 8 probes, then the
  lookup fails and the caller uses the coarser level. An entry unused for 120 frames is
  freed by a sweep pass (a tombstone key, reused by inserts).
- **Payload, 48 bytes:** irradiance RGB (3 × f32), sample count, the frame last used and last
  updated, a representative position (3 × f16) and normal (octahedral 2 × 16 bits) for its own
  update rays, and a luminance second moment for its noise.
- **Writes:** rays add their hit's outgoing light into the entry at the hit through an
  accumulation buffer in fixed point (`InterlockedAdd` on 32-bit unsigned per channel, scaled
  per level), and a resolve pass folds the frame's sum into the irradiance with a hysteresis
  set by the sample count and the measured noise (more samples, longer memory; a mean that
  moves past its noise drops it).
- **Its own updates:** a compaction pass lists live entries; a budget of them (32 K a frame at
  Medium, oldest update first) trace 8 rays each from their position over the normal's
  hemisphere, shaded with the cache at their hits (a bounce a frame). Entries nothing writes to
  still converge, and light that changes where no probe looks still arrives.
- **Warm around the camera:** a budget of rays (16 K a frame at Medium) leaves the camera
  position in every direction, a low-discrepancy sequence over the sphere, and inserts and
  writes the entries at their hits. Surfaces behind the camera and beside the view are in the
  cache before a turn shows them, at the levels their distance gives.
- **Lookups** return irradiance and a confidence (from the sample count). A miss, or too few
  samples, falls back to the next coarser level, and past the coarsest to the sky occluded by
  a single short ray (an open question whether that ray is worth it).
- **Leaks:** small cells near the camera, the direction in the key, lookups offset half a cell
  along the normal, and splitting where an entry's samples disagree (see No light leaks).

## Screen probes

- **Placement** (`gi-place`, a thread per 16 × 16 tile): a probe on one of the tile's visible
  opaque pixels whose depth is within the tile's median range, picked by a hash of the
  surface's world position (quantized to the tile's footprint), so the pick stays on the same
  surface point while the camera moves and stays the same pixel while it holds still. Tiles whose depth spans more than a plane fit, or whose normals spread
  past 30°, add probes at 8 × 8 into an appended list (budget: 25 % more than the tile count).
  A probe stores its world position, normal, view depth and the pixel it sits on.
- **Rays** (`gi-probe-trace`): 64 a probe at Medium, directions over the hemisphere by the probe's
  8 × 8 octahedral texels, importance-sampled from last frame's reprojected radiance times the
  cosine (texels with more light get more rays; the PDF goes with each ray). The sample
  sequence is the probe's own low-discrepancy one (see the stability table), and each ray's
  radiance is clamped against the probe's filtered mean to keep fireflies out. Inline ray
  queries against the TLAS, as v1's probe rays, each to its hit (no distance limit; misses take
  the sky). Hits are shaded
  with `RtHit.hlsli`'s hit shading (direct light with shadow rays, emission) with the world
  cache at the hit in place of the probe clipmap, and the hit's light is written to the cache.
- **Temporal filter:** each probe reprojects its world position into last frame's probe layout
  and blends the four nearest old probes that agree on plane distance and normal, with a
  hysteresis from the texel's measured variance (luminance moments), not a change detector:
  a light switching moves the mean past its noise and the history drops for that texel. A
  probe with no history (disocclusion, camera cut) starts from the world cache's light at its
  position instead of black.
- **Spatial filter:** each probe's texels take its 3 × 3 neighbours' rays weighted by plane
  distance, normal and the angle between the ray's hit as seen from each probe (rays from a
  neighbour are re-aimed at their hit points), so 64 rays act like several hundred.
- **Irradiance:** each probe's radiance to irradiance along its octahedron (cosine convolution
  into a 6 × 6 irradiance tile), for the gather.
- **Gather** (`gi-gather`, replacing v1's, full resolution): each pixel blends the four nearest
  probes' irradiance along its normal, weighted by the distance from the pixel to each probe's
  plane and by normal agreement, each probe checked by a short depth-buffer march from the
  pixel (rejected when something lies between). Pixels no probe fits take the world cache. GTAO keeps the
  small-scale occlusion as now. The output is v1's gather texture, so `vis-shade` does not
  change.

## What moves over

| Reader of probe GI today | v2 |
|---|---|
| `gi-gather` (Visibility.hlsl `gi_light`) for `vis-shade` | screen-probe gather, world cache where no probe fits |
| Ray hit shading (`ambient_light` in `RtHit.hlsli`): probe rays, RT reflections, the reference's preview | world cache at the hit |
| The forward path's `ambient_light` (translucency, debug paths) | world cache by position and normal |
| The fog's ambient grid (`fog_ambient_update`) | world cache by position, the six directions averaged |
| The GI debug view | screen probes, the cache's cells (by level), and probe and entry counts |
| `MapView::hold_gi` (the editor's still frames) | holds both the probes' and the cache's updates |
| `settings.lighting.gi` (`spacing`, `cascades`) | `s0` and the quality tier; `cascades` is ignored with a warning, then removed with the next map version |

The probe clipmap, its change detection and their tests go in step 4.

## Budgets (1440p, Medium)

| Pass | Work | Estimate |
|---|---|---|
| Placement | 14,400 tiles + up to 3,600 extra | 0.05 ms |
| Probe rays | 18,000 × 64 = 1.15 M rays, hit shading | 0.8 to 1.2 ms (M7.2: about 0.5 to 1 ns a hit for hit shading; tracing on top) |
| Cache updates | 32 K entries × 8 rays = 256 K rays, plus 16 K rays around the camera | 0.2 ms |
| Cache resolve, sweep, compaction | 2^20 slots, touched entries | 0.1 ms |
| Temporal + spatial filters, irradiance | 18,000 probes × 64 texels | 0.3 ms |
| Gather | full resolution | 0.3 ms |
| | **Total** | about 2 to 2.2 ms, against 3 ms |

Low: 32 × 32 tiles, 32 rays, 8 K cache updates (about 0.7 ms). High: 64 rays plus adaptive
probes at the full budget and reflections up to roughness 0.5. Epic adds ReSTIR GI.

Memory: the cache 2^20 × (8 + 48) bytes plus the accumulation buffer (12 MB) is about 70 MB;
the screen probes' radiance, history and irradiance about 15 MB.

## Steps

Each step lands with its tests, `fe ci --quick` and a commit; v1 keeps working until step 4.

0. **Measuring first** (done, 2026-12-06). The temporal instability metric and
   `fe gi-stability` with the R3 camera paths in the three demos; the R5 leak scenes as GPU
   tests (`gi_leaks.rs`, ignored while v1 fails them); the in-shade measure in `fe gi-reference`
   and a sunset demo with R5's limits in shade. v1's numbers on all of them are in
   [global-illumination.md](../features/global-illumination.md), so every later step is
   measured against them.
1. **World radiance cache.** The hash table, levels by distance, inserts and sweeps, writes and
   the resolve, the entries' own update rays, the debug view. Shading's gather and hit shading
   read the cache directly (one lookup per pixel at half resolution, filtered by TAA). Done
   when R1 holds (GI at 500 m, no band) and the furnace and Cornell tests pass against the
   cache alone. This removes the edge before anything else.
   **As built so far** (in progress, 2026-12-06; `--gi-cache on`, `RadianceCache.hlsli`,
   `fe_render::radiance_cache`). Where it departs from the plan above:
   - **Keys are 32-bit fingerprints:** a second hash of the key, with linear probing, as GI-1.0
     does. No 64-bit atomics, so WARP needs no check. Inserts scan the whole probe sequence
     before they claim a tombstone, so a key never gets a second copy.
   - **Entries hold irradiance from their own rays only.** There is no accumulation buffer yet.
     Each entry traces 8 cosine rays an update over its axis direction's hemisphere, from the
     surface point that allocated it. Hits are shaded with the cache, so there is a bounce a
     frame and the bounces have no limit.
   - **Lookups are trilinear** over the 8 cells around the point, in both levels, as an ambient
     cube over the axes. Each neighbour is weighted by how near its surface point lies to the
     shaded surface's plane. So there are no cell edges, and a parallel surface a cell away adds
     nothing.
   - **Who allocates:** the gather (the view), the warm rays, and the update rays of entries the
     view or warm rays allocated. The last kind are *secondary* entries, and their own rays
     allocate nothing. Without them, a bounce off a surface nobody looked at read the sky.
     Letting secondary rays allocate as well made a churn of young entries and changed nothing
     else.
   - **Only the normal's axes allocate.** A lookup along the reflection reads the entries it
     finds but makes none. Entries for every reflection axis multiplied the table, starved young
     entries of updates, and left the furnace 3.5 % dark through hits that were not fully trusted.
   - **Back faces:** an update's rays that hit back faces are left out of its mean, as v1's
     probes do. Most of them hitting back faces means the point is inside geometry, and it gets
     no light.
   - **Scheduling:** young entries take up to three quarters of the budget and old ones the rest,
     each kind at a rate from last frame's count, each entry at evenly spaced frames. The cost
     follows the budget, not the scene. A list filled past its capacity drops entries in about the
     same order every frame, so no kind may overfill it.
   - **History:** a running mean of up to 256 updates, every entry updated every frame while the
     budget allows. Each entry also keeps the variance of its estimates. A first change detector,
     halving the history on any estimate past 3σ, was tried and dropped: it tripled
     `GICornell`'s still-view instability, because rays that find a small emitter make the
     estimates heavy-tailed. Fast response to light changes (R4) is open; GI-1.2's split of
     direct and indirect estimators is the lead.
   - **Read directly, the cache is blotchy:** each 0.25 m cell's light comes from its own 8 rays
     an update, and where a few rays find a small bright patch (`GIInterior`'s sun patches) every
     cell's noise shows as a blotch that stays. The frame-to-frame metric does not see it (the
     blotches are still). Step 2's screen probes fix it, with the cache only at their rays'
     ends, as GI-1.0 hides its cells behind its screen cache.
     `fe gi-stability video DEMO/PATH` shows it next to v1.
   - **Not yet:** the debug view, splitting entries whose samples disagree, the sky fallback
     past the coarsest level (still the unoccluded sky), and a cost check in `fe perf`.

   **Prior work checked (AMD GI-1.0, its SIGGRAPH Asia 2023 glossy reflections, GI-1.2):** the
   same two-level structure and hash scheme. Worth taking later:
   - from GI-1.0: a bit in the key for "the ray was shorter than the cell" (a leak test at hits),
     and redistributing a frame's rays to disoccluded tiles (step 3);
   - from GI-1.2: separate direct and indirect estimators per entry, so direct light can respond
     fast while the indirect light keeps a long history (R4);
   - from SA2023: reuse last frame's pixel where a reflection hit was on screen, dual-source
     reprojection, and allocating entries at reflection hits (step 4).

   Not taken: GI-1.0's random probe spawning and relaxed interpolation. The paper itself says
   relaxed interpolation leaks, and random spawning trades away stability.

   **id Tech 8 (SIGGRAPH 2025, DOOM: The Dark Ages):**
   - Its hash cache (25 cm cells by distance, like ours) holds the *outgoing* light of a point
     shaded once, with the indirect part from smooth irradiance volumes. A new entry is nearly
     clean at once, and the hemisphere is integrated only where many rays meet: 64 per probe,
     or one ray a pixel then denoised.
   - The final gather shades nothing. Each ray takes the last frame's image if its hit is on
     screen, else the cache, else the volumes. 1.4 to 2.1 ms in all on consoles at 900p to
     1440p, with about 20 K points shaded a frame and async compute saving 0.4 to 0.5 ms.
   - Worth taking:
     - the screen-space step at ray ends, for step 2 or 3 rather than step 4 (cheap, quiet, and
       on-screen light changes arrive within a frame, R4);
     - one cell at one level per ray end (jittered, since ray ends are averaged), keeping the
       trilinear lookup for what is shown directly;
     - for step 1, more rays for an entry's first update and a start from the coarser level's
       value.
   - Its dense cascaded volumes, hand-placed local volumes and baked reflection probes are what
     v2 moves away from. The talk says nothing on leaks or on stability under motion.
2. **Screen probes, basic.** Placement on tiles, uniform rays with the cache at their ends, the
   temporal filter, irradiance and the gather. Done when R2, R5 and R9 hold in the three demos.
   **Plan, against GI-1.0 and id Tech 8** (2026-12-06, after reading GI-1.0's code in
   Capsaicin, `gi1.comp` and `screen_probes.hlsl`, MIT, and the id Tech 8 talk's notes):

   | Part | GI-1.0 (Capsaicin) | id Tech 8 | Step 2 |
   |---|---|---|---|
   | Probes | an 8 × 8 octahedral hemisphere on the geometric normal, one per 8 × 8 tile; at quarter rate a quarter of the tiles get a new probe a frame, the rest are reprojected | none: one ray a pixel at ½ or ¼ resolution, each pixel an L1 irradiance probe | GI-1.0's probe, one per 16 × 16 tile, all traced every frame (64 rays: 0.25 a pixel, GI-1.0's quarter rate) |
   | Placement | a Halton-jittered pixel in each spawn tile, or the reprojected one | n/a | the tile's pixel picked by a hash of its world position, quantized to a power-of-two footprint: the same surface point while the camera moves, the same pixel while it holds |
   | Rays and hits | one ray a cell, jittered in it (or guided); hits lit directly (ReSTIR) plus the world cache | rays shade nothing: last frame's image if the hit is on screen, else the cache, else volumes | one ray a cell with the probe's own jitter sequence; hits shaded with direct light and shadow rays plus the world cache (ours holds irradiance, not a point's outgoing light), and they allocate entries |
   | Temporal | the best old probe of the reprojected tile (plane distance under the cell size, normals over 0.95), its cells re-aimed at their hit points from the new probe (parallax), cells nobody reached take the mean of the others; blend: a luminance hysteresis only, holding history back from brighter samples (shadows kept, fireflies damped), so little history is kept and a denoiser follows | a running mean by a frame counter, C = (n·C + new) / (n + 1), n capped | GI-1.0's reprojection over the 3 × 3 old tiles around the reprojected position, done as a gather in group memory (no atomics, the same order every frame); id Tech 8's counter mean, n capped at 24, with GI-1.0's hysteresis as a bias on top; a probe with no history starts from the world cache's irradiance (n = 2) |
   | Cell size | the view distance × tan(fov × 8 / height): about 8 pixels' footprint, for every test | n/a | the same |
   | Irradiance | L2 spherical harmonics per probe | L1 per pixel, then a bilateral blur and a frame-counter mean | L2 per probe, each cell weighted by its solid angle, cosine-convolved |
   | Gather | the 4 nearest probes from a mip chain of the probe mask; weight 0 past the cell size from the pixel's plane, else (depth similarity × normal agreement)^8; all-zero falls back to equal weights (relaxed, leaks); position jittered by blue noise for the denoiser | bilateral upsample, 4 Poisson taps by normal and depth | the 4 tiles' probes around the pixel, bilinear times GI-1.0's weights, the plane cut kept; where they fit poorly, the world cache (id Tech 8's cascade); no jitter |

   **As built** (2026-12-06; `--gi-screen-probes on`, which implies the cache;
   `ScreenProbes.hlsli`, `fe_render::screen_probes`). Where it departs from the plan:
   - **Probes are kept, not picked again** (GI-1.0's reprojection). Last frame's probe whose
     surface point lands in a tile, and is still what that pixel shows, keeps its exact
     position. New picks happen only where none lands. Picked afresh every frame, about 8 % of
     a still view's probes jumped up to a tile: wherever TAA's jitter moved a cell boundary
     across a tile's edge, the lowest hash changed. Each jump re-aimed all of the probe's
     cells from elsewhere, and the result was blotches that flickered. Keeping probes halved
     the still views' change (`GIInterior` 0.097 to 0.049), more than the next three changes
     together.
   - **Rays are guided** (brought forward from step 3). Half of a probe's 64 rays are spread
     evenly over the cells, half by each cell's light in its history (weighted by solid angle),
     shared out systematically. Each cell still averages uniform samples within itself, so the
     guide changes the noise, not the mean. A cell's k rays count as k / (64 p) frames, so its
     response time is the frame counter's. This was the biggest single gain in the Cornell box,
     whose only light is a small emitter the rays must find (no light sampling for emissive
     surfaces): still view 0.355 to 0.133.
   - **A spatial filter** (brought forward from step 3: GI-1.0's probe filter, but 3 × 3, with
     Lumen's angle test). Each cell is averaged with the same direction's cell of each
     neighbouring tile's probe that shares its plane (within the cell size, normals within
     about 25°), where that probe's hit point seen from here is within 10° of its own
     direction. The history stays unfiltered. It cost some detail: the Cornell box's median
     block error went from 0.10 to 0.16.
   - **Irradiance is a 6 × 6 octahedral map, not L2 spherical harmonics.** L2's cosine lobe is
     12 % too strong at 80° and 9 % of its peak at the horizon, and walls lit at grazing angles
     by a small emitter were up to 1.6 times too bright. The cells are convolved along their
     light's mean direction (luminance-weighted, kept per cell), not their centres, and
     normalized by the same sum over the centres, so uniform light gives exact irradiance.
   - **No hysteresis.** GI-1.0's luminance hysteresis held back the samples that found the
     emitter and left the Cornell box 18 % dark. GI-1.0 lights emitters directly (ReSTIR); our
     rays find them. The counter mean runs to 48 frames (24 left `GIInterior`'s still view at
     0.10 even with the other changes).
   - **The gather** tries the ring of 12 tiles around the four bilinear ones where those fit
     poorly (silhouettes, small features), before falling back to the world cache.
   - **Re-aiming** lands each old cell by its centre's hit point, not its mean direction's.
     Unmoved, a cell lands on itself. Its mean direction is re-aimed alongside. A cell that
     nothing lands in takes the old same-direction cell at half weight.

   **Results** (RTX 5060 Ti for the paths, WARP for the tests):
   - **R2 holds:** still views from 0.004 to 0.016 in `GIOutdoor` and 0.040 to 0.050 in the
     `GIInterior` room (limit 0.05), against the cache alone's 0.044 to 0.055 there.
   - **R5 holds:** the sealed box at 0.00 % (v1: 3.4 %); the floor under the walls at 1.04 of
     the reference after 480 frames (v1: 1.39; first measured as 0.98 at 160 frames against an
     8-bounce reference, see the determinism note below).
   - **R9 holds:** a revealed half of the Cornell box gets 0.98 of its converged light on its
     first frame (median block error 0.041). In that scene the cache already has the hidden
     side's light from other probes' rays.
   - **The furnace:** 0.7 % off after 240 frames (0.59 % after 320 since the commit pass).
   - **The Cornell box vs the reference:** mean ratio 1.06, median block error 0.16.
   - **Under motion, not yet:** the R3 ratios (1.35x to 5.1x GI off, apart from
     `GICornell`'s) are mostly worse than the cache alone's. Each new probe starts from the
     cache at two frames' weight, and tiles turn over fast in turns and flicks. That is step
     3's.

   **After a fly-through in the editor.** The user turned the camera and saw dots all over the
   view: R3's 4-5x ratios on the turns had shown it, and leaving it to step 3 was wrong for a
   game. Fixed first, judged by shots like the editor's (a 120°/s yaw, a 150°/s mouse-look,
   aiming flicks; [global-illumination.md](../features/global-illumination.md) has the table):
   - **A per-pixel history of the gathered light**, as Lumen's screen-space temporal filter and
     id Tech 8 have and GI-1.0 leaves to TAA. It did nearly all of it: the mouse-look from 0.34
     to 0.14 (the cache alone 0.10). Reprojected bilinearly with depth and normal tests, the
     luminance clamped to within 1.25x of the frame's so a light change is followed, up to 16
     frames, colour in 32-bit floats (half floats stalled the furnace 0.8 % short). Along the R3
     paths `GIInterior`'s quick turn went from 4.1x GI off to 1.4x, its walk from 2.6x to 1.2x.
   - **Young probes trace more** (4 rounds of 64 rays with no history, 2 under 8 frames:
     GI-1.0's redistribution in its simplest form), and **the filter weighs probes by history**,
     widening to 5 x 5 under 12 frames (SVGF's and ReBLUR's rule): the mouse-look 0.47 to 0.35.
   - **The gather's kernel follows each probe's pixel** rather than bilinear weights on its
     tile: a probe that slides across a tile edge under rotation no longer jumps. Small (0.35 to
     0.34), kept because it is right.
   - Not helping: a stronger cache prior for new probes (12 frames' weight, not 2) made turns
     worse (0.40 against 0.35): the cache's blotches then show through.
   - **The debug view** (`--gi-debug screen-probes`) shows each probe's age and where the
     gather took the ring or the cache: the door's frame and the ceiling's seams, where the
     blotches were, which adaptive probes are for.

   **On by default** (2026-12-06, at the user's call after the fly-through): wherever GI is on,
   the screen probes on the cache light the view in the game and the editor; v1's probes stay
   behind `--gi-screen-probes off` until step 4 removes them.

   **A deterministic cache** (2026-12-06, so the GI goldens can be tight). The same frames gave
   pictures about FLIP 0.06 apart from run to run, on WARP and on the RTX 5060 Ti alike: the
   cache's state depended on the order its threads ran in. Each source, and its fix:
   - **Where an entry sits.** The first lookup to insert an entry set its surface point and
     normal. Now every lookup that inserts or reads an unplaced entry *claims* it: a 64-bit word
     per slot combined with `InterlockedMax` (the view's own lookups first, then the point
     nearest the cell's centre, then the point and normal themselves as a tie-break), and
     `cache_maintain` places the entry from the winning claim at the start of the next frame.
     Until then lookups count it as missing. An entry is secondary when no primary lookup saw
     it before it was placed.
   - **Reads during updates.** Update rays read entries that other threads of the same pass
     were writing. Updates now write their results to a buffer, and a new pass,
     `cache_commit`, writes them into the entries before the warm rays and the view read them.
     Each entry's rays are seeded from its key, not its slot.
   - **Inserts that lose their slot** to another key look again (up to four times) rather than
     give up.
   - **An overflowing update list** kept whichever entries got in first. `cache_maintain` now
     counts the candidates in 1,024 buckets by key hash (young entries in the lower half), and
     when they exceed the budget `cache_cut` finds the bucket where the budget runs out and
     `cache_relist` lists again only the buckets below it: the same set every run.

   On the RTX 5060 Ti the three demos are bit-identical from run to run. The bounces now land a
   frame later (the commit), so the furnace tests run longer (the cache's to 200 frames, the
   screen probes' to 320). The floor-under-the-walls test had read 0.98 of its reference at 160
   frames, but its light kept rising (1.10 at 320, 1.27 at 640), which looked like a leak. It
   was the reference: 8 bounces fall short in a room of albedo 0.8 (0.0512 against 0.0634 with
   32). Against a 32-bounce reference GI is at 1.04 after 480 frames and 1.03 after 640, so the
   test now measures there.

   **Cost** (2026-12-06, `fe perf`'s GI runs at 2560 x 1440 on the RTX 5060 Ti, 3 runs; GPU
   frame against GI off, with Medium's GTAO and reflections). First measured over R6's High
   budget (5 ms) in two demos. The trace was most of it, and 85 % of the trace was the cache
   lookup at its hits: the full trilinear lookup (two or three levels, eight corners, up to six
   axes, dozens of probed slots, each with insert and claim atomics) at every ray end. Ray ends
   now take one sample of it (`cache_light_sampled`: the level, the corner and the axis picked
   at random with the full lookup's weights, plane and trust as acceptance; id Tech 8 reads one
   cell a ray end), as do the cache's own update rays. The view's lookups keep the full one.

   | Demo | Screen probes | Trace | Cache update | Place + filter + gather | v1 Medium | v1 Low |
   |---|---|---|---|---|---|---|
   | `GICornell` | 4.85 → **1.95 ms** | 3.29 → 0.66 | 0.37 → 0.03 | 0.69 | 1.82 | 0.90 |
   | `GIInterior` | 7.59 → **2.90 ms** | 4.82 → 1.00 | 0.83 → 0.08 | 0.88 | 2.38 | 1.36 |
   | `GIOutdoor` | 5.31 → **2.19 ms** | 3.15 → 0.71 | 0.82 → 0.11 | 0.64 | 2.26 | 1.03 |

   Under a moving camera (`GIInterior`'s mouse-look looped, 150°/s) the trace stays at 1.1 ms
   (95th percentile 1.5 ms): young probes' extra rounds cost about 0.5 ms at most. The tests
   pass with the same or better numbers (the furnaces 0.49 % and 0.54 % off, the floor at 1.03
   of the reference), the still views are calmer (`GIInterior` 0.022 to 0.038, from 0.031 to
   0.045), and with either lookup switched back to the full one the R3 paths read the same.
   Reading all three axes of the sampled cell cost more and changed no path.

   **Placements follow the view** (2026-12-06, after the user saw `GIInterior`'s closed door lit
   from outside in the editor: its face warm, bright lines along the frame, light on the floor
   at its foot). The game starts in the room and showed none of it. The editor starts on a
   camera framing the whole map, outside the house, and flying in from there reproduces it in
   the game too. A cell across the foot of a wall holds floor on both sides on one plane (a
   door's jambs run through it on one plane too), and the first claims placed those cells on
   the outside, for good: the room's lookups read the outside's light through the wall. Now a
   placed entry has a *lease*: every 8 frames (at a phase from its key) it is open for a frame.
   Primary lookups whose point lies at its own (within a quarter of a cell, facing the same
   way, and in the screen probes' and warm rays' passes with nothing between the two points on
   a short ray) confirm it; the others claim it as before placement. At the next
   `cache_maintain` an unconfirmed entry with a claim moves to the best one, starting over
   unless that is the same surface. A cell across a closed wall moves to the side the view's
   rays reach; where they reach both (an open doorway) the placement is confirmed and stays, so
   it does not flip. After the fly-in the door is clean about 60 frames after the camera stops
   (faint lines stay on the jambs, open). It costs about 0.01 ms (`GIInterior` at 1440p: the
   warm pass 0.046 → 0.059 ms, the trace unchanged), and the still and moving views read the
   same.

   **Worse under quick motion since the morning** (partly open): `GIOutdoor`'s quick turn moved
   from 1.98x GI off to 2.5x and `GIInterior`'s mouse-look from 1.22x to 1.34x. Measured at
   each commit in a worktree, it is the deterministic cache: `GIOutdoor`'s quick turn 1.96x
   before it and 2.62x with it, the mouse-look 1.23x and 1.33x (GI off the same). One part was
   the update rays' seed, from the key and the update count: the count stops at the most
   updates (256), and from there an entry traced the same 8 directions at every update, so it
   settled on one 8-ray estimate (the cache alone showed it as bright and dark blotches a cell
   wide). The seed now takes the frame too: the blotches are gone, the mouse-look is at 1.19x
   (within R3) and the quick turn at 2.38x. Cutting an overflowing update list by a bucket
   hash turned with the frame changed nothing (the list does not overflow there). The rest of
   the quick turn is still to be found.

   **WARP is not deterministic** for any GI map, v1 or v2. Runs land in one of two modes, FLIP
   0.02 to 0.05 apart, and the difference starts on the first frame with single rays that hit in
   one mode and miss in the other: ray tracing itself, not the cache. Pinned to one CPU core,
   WARP repeats exactly, so it is WARP's own threading (the open item from 2026-12-05). The GI
   goldens now run WARP on one core and were re-recorded with the screen probes.

   Left for step 3:
   - R3 on the turns and flicks: with the per-pixel history five paths meet it (as committed,
     none), among them `GIInterior`'s new `mouse-look` (1.22x); the quick turns and flicks are at
     1.4x to 2.0x;
   - R4 with screen probes (a test like v1's light-off Cornell box);
   - adaptive probes where the gather falls back to the ring and the cache;
   - from GI-1.0: ray redistribution to disoccluded tiles, the full 7 × 7 sparse filter, and
     the LRU side cache for thin geometry;
   - from id Tech 8: the screen-space step at ray ends;
   - the depth march in the gather: the plane cut catches the leaks it was meant for.
3. **Screen probes, quality.** Adaptive placement, importance sampling, the spatial filter. Done
   when R3 and R4 hold and the `gi-reference` demos pass at their limits.
4. **Everything on the new caches.** Reflections, fog, translucency and the debug view move
   over; the probe clipmap, its change detection and their tests are removed; the map setting
   changes. Goldens re-recorded.
5. **Tiers and cost.** Low, Medium and High against R6, R7 and R8 in `fe perf`, with R3 at every
   tier (a cheaper tier may be blurrier, not less stable); the exit demos' numbers in the GI
   doc; the editor checked from its framing camera and in flight.
6. **ReSTIR GI** for Epic: per-pixel reservoirs of indirect samples, temporal and spatial reuse.

## Checks

- **Kept:** the white furnace (multiple bounces converge to π·Le / (1 − ρ)), the Cornell box
  against the reference after a light goes off, the ceiling light through the probes, the
  thin-walled room keeping the sky out, the stable view, the `gi-reference` demos.
- **New:** coverage at distance (R1), motion stability along fixed camera paths (R3,
  `fe gi-stability`, from step 0), leaks with thin walls and floors under walls (R5,
  `gi_leaks.rs`), hash table behaviour (inserts under contention,
  probe limits, sweeps), the level rule (continuous across bands on average).

## Open questions

- **R3 where GI off barely changes:** the ratio to GI off suits scenes where TAA and
  disocclusion leave a clear baseline (`GIOutdoor`'s strafe: 0.25 with GI off). Where they
  leave almost nothing (`GICornell`'s strafe: 0.006) any GI noise is a large ratio. R3 may need
  an absolute floor there, such as at most 1.25x GI off or GI off plus R2's 0.05, whichever is
  larger; to be decided against v2's first numbers.

- **64-bit atomics on WARP:** CI runs the GPU tests on WARP. If its 64-bit atomics on buffers
  are missing, keys pack into 32 bits with a separate check word (two-phase insert).
- **The sky past the coarsest level:** with the table large enough no lookup should fall off,
  but a full table under a huge view could. Either a short occlusion ray or the unoccluded sky
  scaled by a screen-space AO term.
- **Specular from the screen probes:** octahedral radiance at 8 × 8 is blurry; rough
  reflections past the RT threshold may want SG lobes or the RT reflections' threshold raised.
- **Moving objects:** cache entries near a moving object keep stale light until they update.
  The update budget favours entries touched this frame; a moved instance's bounds could also
  mark the entries they cover for update (as the shadow cache does).
- **A surface cache** (cards) instead of hit shading stays a later question (M7.2's answer: hit
  shading is cheap enough).
