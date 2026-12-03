# M7.4: bounces, emissive light, adaptive hysteresis (findings)

How M7.4's change detection was arrived at. The first part is the work-in-progress state on
branch `gi-m7.4` (2026-12-03, commit `3dba5a5`), when the Cornell switch-off test still failed;
**[Resolution](#resolution)** at the end is what was done about it. The implementation is
described in [global-illumination.md](../features/global-illumination.md#implemented-m74-bounces-emissive-light-adaptive-hysteresis).

## What was in place (the WIP)

- **Bounces.** The `GI_HISTORY` flag (4) is set from the second update after a reset (Rust:
  `gi_state.updates > 0`). In `gi_trace`, hits call `rt_shade_surface(..., sky = true)`. That
  calls `ambient_light(..., history)`, which uses the previous frame's probes. Without history,
  hits get `sky · (1 − gi_coverage)`: no light inside the grid, the sky outside it. Each frame
  adds a bounce.
- **Emissive light:** emissive surfaces were already counted in hit shading. The furnace
  test covers them; there is no small-emitter test yet.
- **Inside-geometry fraction:** moved from the irradiance alpha to visibility `.b`.
  `gi_light` reads `moments.z`, and the tests read the visibility tile.
- **Adaptive hysteresis** in `gi_irradiance` (Scene.hlsl, comment block "Adaptive hysteresis
  (M7.4)"). There is a new per-texel history texture, `fe.scene.gi_history`: R32Uint, laid out
  like the irradiance atlas, holding two halves, the running noise and the drift. Its UAV is in
  the new `SceneFrame::gi_history.x`.
  - **Noise:** split-sample. The rays are split into halves four ways, by the bits of the ray
    index. var = mean(d²)/4, where d is the difference between the halves' estimates.
  - **Level:** `max(running noise from earlier frames, this frame's noise, 0.001·light)`.
  - **Change:** `max(|Δ|, |drift| / GI_DRIFT_NOISE) / level`, where Δ is the current estimate
    minus the stored one, and the drift is an EMA of Δ.
  - **Hysteresis:** `h · (1 − smoothstep(2, 4, change))`.

## Findings (the reasons for the design)

1. **The noise floor sets the tail in noise-free scenes.** The remaining gap is about
   z0 · floor / (1 − ρ). A floor of 0.003 left the furnace probes 1.2 % low; 0.001 gives
   0.8 %. Half-float rounding is about 0.05 %.
2. **This frame's own noise must not be the level alone: it biases dark.** A frame that misses
   the bright rays also reports low noise, so its low estimate passes as a change and replaces
   the history. With the iid noise (σ_e) as the level, the Cornell box settled at 0.88 of the
   reference. With the running noise in the max, it settles at about 1.0.
3. **The iid noise estimate (spread over count) overstates the noise of the stratified
   (Fibonacci) rays.** That is why the noise is now split-sample. In the "level" pass the z
   values were distributed as |N(0,1)| (median 0.6–0.8), so the split estimate is
   calibrated.
4. **Per-texel noise in the Cornell box (64 rays), probes inside the box:** median 26 % of the
   texel's light, 90th percentile 55 %. Over every probe it is 85 %, because probes outside the
   box and inside the blocks see almost no light. Moving the lights away from the walls barely
   changes this. 128 rays barely change the response.
5. **The switch-off tail is detection-limited.** A gap is seen only above about
   z0 · GI_DRIFT_NOISE · σ. Below that, the excess decays at about 0.985 per frame, the base
   0.97 plus the bounce feedback. The ratio of ours to the reference after the low light goes
   off (frame: ratio):

   | variant | 1 | 4 | 8 | 16 | 32 | 48 |
   |---|---|---|---|---|---|---|
   | σ_e level, running max 0.9 (v1) | | | 1.66 | | | |
   | split noise, drift a = 0.8 | 1.84 | 1.62 | 1.38 | 1.24 | 1.17 | 1.14 |
   | split noise, drift a = 0.9 (current) | 1.84 | 1.72 | 1.44 | 1.23 | 1.13 | 1.10 |

   Steady state from scratch (split noise, a = 0.8, one light): 0.88 at frame 8, 0.95 at 16,
   0.98 at 24, 0.99 at 32, 1.02 at 64. The M7.3 one-bounce overestimate was 1.05. Startup is
   fast because of the running mean after a reset, n/(n+1).
6. **With both lights on, the converged multi-bounce result matches the reference well.** That
   is the `GI_DIAG` run: the second light is negligible, so nothing is switched off. Mean ratio
   0.987, median block error 5.7 %, p90 16.7 %.

## Test state (`tools/gpu_tests/tests/gi_probes.rs`)

- `a_uniform_sky_...`: passes. Its visibility `.b` is 0.
- `an_emissive_white_furnace_converges_to_its_prediction_and_goes_dark`: passes.
  - After 24 frames, the probes are within 0.78 % of π·Le/(1−ρ) and the walls within 0.29 % of
    Le/(1−ρ) = 1.
  - 12 frames after the emission is switched off, the walls are at 0.006 % of their light.
- `the_cornell_box_bounces_match_the_reference_after_a_light_goes_off`: **fails.**
  - Setup: lights at the ceiling and low by the red wall, 24 frames, then the low light goes
    off, then `FRAME_BUDGET` (8) frames.
  - It is compared with the reference with `BOUNCES` = 7 minus direct light.
  - At budget 8 the mean ratio is about 1.4.
- **Temporary diagnostics (removed in the resolution):**
  - Env vars in the Cornell test:
    - `GI_CURVE` prints the switch-off curve and the quantiles of the irradiance alpha.
    - `GI_DIAG` makes the second light negligible.
    - `GI_RAYS`, `GI_CEIL_Y` and `GI_LOW` set the ray count and the two light positions.
  - The shader writes debug values into the irradiance alpha (`gi_debug_a` / `gi_debug_b`):
    level/now, or the change when `gi_rotation0.w` > 0.5.
  - `scene_gpu.rs` sets that lane from the env var `GI_DEBUG_Z` (the `row` closure in the GI
    constants block).

## Options listed at the time

- **Accept a physical budget and test against it.** Example: after 32 frames, the excess of the
  switched-off light is under X % of its initial excess. Write in the docs that the tail follows
  the probes' noise and the base hysteresis (DDGI behaves the same way).
- **A longer drift memory:** a = 0.95, with noise factor 0.16, sees gaps from about 0.3σ. Check
  first that it doesn't bias the steady state; run the curve with `GI_DIAG`.
- **Detect changes per probe or across neighbouring probes.** Light changes are coherent in
  space, while the noise isn't. That could detect gaps far below the per-texel noise.
- **A per-texel effective sample count:** on a detected change, restart the running mean
  (n/(n+1)) instead of lowering h for one frame. It helps only for changes that are detected.
- **Rejected:** a global "lights changed" event that restarts the running mean. Moving lights
  would trigger it every frame.
- **Still to do for M7.4:**
  - A small-emitter test, the Cornell box's own ceiling light against the full reference.
  - Docs (global-illumination.md, TESTING.md, STATUS.md), perf numbers, `fe ci --quick`.

## Resolution

1. **Probe-level detection.** A light switched off moves most of a probe's texels the same way;
   noise does not. The probe's mean light over its 64 texels, with its noise from the same
   splits (the texels' half differences averaged first, so their shared rays are accounted for),
   gives a change the texels share. Response: 1.32 at frame 8 (was 1.44), 1.07 at 48 (was
   1.10).
2. **The floor.** With no history at all (hysteresis ≈ 0) the ratio goes 1.61, 1.39, 1.15 at
   frames 1, 2, 4, then sits around 1.07–1.13 in noise: the bounce feedback (probe rays read the
   previous frame's probes) takes about four frames by itself. **A budget of 8 frames with 10 %
   tolerance cannot be met by any detector**, so the budget became 16.
3. **Neighbourhood detection.** The 3 × 3 × 3 probes' drifts summed against their noise see
   coherent gaps far below one probe's noise: 1.14 at frame 8, 1.08 at 16. Neighbours are other
   groups of the same dispatch, so each probe writes its statistics into one of two corner
   texels of its history tile by frame parity and reads its neighbours' from the other: last
   frame's, deterministically. The 27 reads are spread over 27 threads (0.156 → 0.126 ms).
4. **An apparent bias that was convergence.** With neighbourhood detection the steady state
   (both lights on) read 1.074 against 1.002 with per-texel detection. Making the detector use
   only lagged statistics (so it cannot select on the current sample) did not change it. Fixed
   hysteresis with longer warm-up showed why: per-texel detection reads 1.002 at 24 frames, 1.047
   at 100, 1.062 at 300. **The probes' converged answer is about 6 % above the reference** (the
   M7.3 one-bounce overestimate, carried through the bounces); faster detection merely gets there
   sooner. The lagged form was kept anyway (it cannot select on the sample).
5. **A longer drift memory (0.95) was worse** in the middle of the curve (1.43 at frame 8) and
   was dropped.
6. **The small-emitter test** (the Cornell box's own emissive ceiling light, no other light, 64
   frames) compares the probes' frame with the full reference on non-emitter pixels: without
   probes the engine has no area light shading, so the probes give all of the emitter's light.
   (The scene reference clamps `max_depth` to at least 1, so it has no emission-only depth to
   subtract.) Mean ratio 1.08, median block error 13 %.

Final response (ratio to the reference after the low light goes off):

| Frames after | 1 | 2 | 4 | 8 | 12 | 16 | 24 | 32 | 48 |
|---|---|---|---|---|---|---|---|---|---|
| Per-texel (WIP) | 1.84 | 1.81 | 1.72 | 1.44 | 1.30 | 1.23 | 1.16 | 1.13 | 1.10 |
| Plus probe | 1.79 | 1.73 | 1.61 | 1.32 | 1.20 | 1.15 | 1.10 | 1.08 | 1.07 |
| Plus neighbourhood (final) | 1.89 | 1.67 | 1.35 | 1.14 | 1.12 | 1.08 | 1.10 | 1.09 | 1.07 |
| No history (floor) | 1.61 | 1.39 | 1.15 | 1.11 | 1.12 | 1.10 | 1.14 | 1.07 | 1.10 |

Later: detection could steer M7.5's per-frame ray budget towards probes whose light is changing,
and next event estimation of emitters would make small emitters far less noisy.
