# Jolt Physics (vendored)

The physics backend chosen in [D-011](../../docs/DECISIONS.md#d-011-physics-engine--accepted-2026-12-08-jolt-physics-through-our-own-c-layer).

| | |
|---|---|
| **Upstream** | https://github.com/jrouwe/JoltPhysics |
| **Version** | v5.7.0 (commit `cf16769bb0ede9c45d57d06068ff0689e9702f5c`) |
| **License** | MIT, see [LICENSE](LICENSE) |
| **Contents** | `Jolt/` as in the release, its code unmodified (git stores some files with LF line endings where the release has CRLF); nothing else from the repository (samples, tests, viewer, assets) |

## How it is built
There is no CMake step. The crates that use Jolt compile `Jolt/**/*.cpp` with the `cc` crate in their `build.rs`, skipping `Jolt/Compute/{DX12,VK,MTL,CPU}`. Every translation unit, our C layer included, must see the same defines, or the layouts of Jolt's types disagree:

- `JPH_DOUBLE_PRECISION` (D-014: f64 world positions)
- `JPH_CROSS_PLATFORM_DETERMINISTIC`, with `/fp:precise` on MSVC and `-ffp-contract=off` elsewhere
- x64 SIMD: `JPH_USE_SSE4_1`, `JPH_USE_SSE4_2`, `JPH_USE_AVX`, `JPH_USE_AVX2`, `JPH_USE_LZCNT`, `JPH_USE_TZCNT`, `JPH_USE_F16C`, with `/arch:AVX2`
- `JPH_ENABLE_ASSERTS` in debug builds, `NDEBUG` otherwise

See [engine/physics_jolt/build.rs](../../engine/physics_jolt/build.rs), the engine's build, and [tools/physics_spike/build.rs](../../tools/physics_spike/build.rs), the D-011 spike's.

## Updating
1. Clone the new release tag: `git clone --depth 1 --branch vX.Y.Z https://github.com/jrouwe/JoltPhysics`.
2. Replace `Jolt/` and `LICENSE` here with the release's, and update the version and commit above.
3. Read the release notes for changed defines or build options, then run `fe ci` (the full tier), since physics results may change.
