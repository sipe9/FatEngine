# Shader Pipeline

| | |
|---|---|
| **Status** | In progress: M2.3 done (compiler, cooking, DDC, GpuStruct, hot reload); PSO pre-warm in M2.4/M6 |
| **Milestone** | M2 |
| **Crates** | `fe_shader` + `fe-shader` tool (compiler wrapper; tools/editor only), `fe_ddc` (derived data cache; tools/editor only), `fe_gpu_types` + derive (shared structs; runtime), `fe_asset::shader` (cooked format; runtime) |
| **Depends on** | [RHI](rhi.md), [Asset pipeline](asset-pipeline.md) (DDC) |
| **Tests** | [TESTING.md → Shader pipeline](../TESTING.md#shader-pipeline) |

## Goals
- Use one shader source language for all backends (D-005: HLSL 2021 + DXC through M11; the cross-platform choice, Slang or HLSL → SPIR-V/Metal, is made at the start of M12).
- Share struct definitions between Rust and shaders so their layouts cannot drift apart.
- Make compilation fast and cached, with **hot reload** in development builds.
- Precompile everything at cook time and pre-warm PSOs, so shipping builds never compile shaders at runtime.

## Design
- **Compiler:** Slang API (DXIL for D3D12, SPIR-V for Vulkan, Metal library for Metal). Fallback is DXC (+ metal-shaderconverter).
- **Shared types:**
  - Rust structs with `#[derive(GpuStruct)]` generate shader-side struct definitions with matching layouts. Tests assert size and alignment on both sides.
  - Bindless descriptor indices are typed in Rust (`BufferIndex<T>`, `TextureIndex`).
- **Permutations:** declared explicitly per shader (feature flags, material domains). They are limited and counted, and CI fails if a shader exceeds its permutation budget.
- **Materials:** editor material graphs generate shader code (see [renderer.md](renderer.md)). Each material compiles once per material pipeline (visibility buffer shading, forward translucency, RT hit shading).
- **Caching:** compiled bytecode is stored in the DDC, keyed on the hash of the source + includes + defines + compiler version + target.
- **Hot reload:** a file watcher triggers recompilation of affected shaders and atomically swaps the pipelines.
- **PSO pre-warming:** the cook collects a PSO list (from automated playthroughs and the material/pass combinations) and pre-creates those PSOs at load.
- **Debug info:** separate PDBs (DXIL) for PIX/RenderDoc, stored in a symbol store keyed by hash.

## Implemented (M2.3)
- **Language and compiler (D-005):** HLSL 2021, SM 6.6, DXC from the newest Windows SDK (or `FE_DXC`). Flags: `-HV 2021 -WX -Zpr -Qstrip_debug -Qstrip_reflect`. The output must be a **signed** DXIL container; unsigned DXIL would fail at pipeline creation and is rejected at compile time.
- **Tracked includes (D-022):** `fe_shader::resolve` follows `#include "relative"` and `#include <Engine/...>` through the cooker's `CookContext`, also inside inactive `#if` blocks, so every source file is a recorded dependency. Macro-built includes are rejected: an include the resolver cannot follow would be an untracked input.
- **Sandboxed compiles (D-023):** DXC runs in a temporary directory that holds exactly the resolved files. A shader cannot read anything that was not tracked, and the sandbox is the unit a remote cook worker would receive.
- **Diagnostics:** `path:line:col: severity: message`, mapped back to logical paths (`Engine/Shaders/Fill.hlsl:12:5`). Warnings are errors.
- **Assets:** a `.fshader` (canonical JSON, D-008) names the HLSL file, its entry points (name, function, stage), permutation `features` (each compiled as `0`/`1`) and a `max_permutations` **budget** (hard cap 64). The cook fails if the features exceed it. It cooks into a `.cshader` **shader library** (`fe_asset::shader::ShaderLibrary`): every entry × permutation as DXIL, plus the compiler identity and a BLAKE3 digest.
- **Cook keys:** the compiler identity (`dxcompiler.dll` + `dxil.dll` versions) is a `Tool` dependency of every shader asset, so installing another DXC recooks shaders. Changing any include recooks exactly the shaders that use it.
- **DDC:** each entry × permutation is cached in `fe_ddc` (local tier under `%LOCALAPPDATA%/FatEngine/DDC` or `FE_DDC_DIR`). The key hashes the compiler identity, every source file, entry, stage and defines. Writes are atomic, entries are integrity-checked, and corrupt entries are dropped. Editor startups and hot reloads therefore compile only what changed.
- **Engine content mount:** engine shaders live in `engine/content/Shaders` and are cooked into every project as `Engine/Shaders/...`. `Content/Engine` is reserved in projects. Cook-on-the-fly and packaged cooks produce byte-identical libraries (checked in tests and by the smoke parity check on digests).
- **Runtime:** both run modes load every shader library at startup (`shader library loaded name=… entries=… digest=…`), and MCP `engine_info.shaders` lists them with digest and generation. Pipelines are created from them in M2.4.
- **Hot reload (editor builds):** sources under the project's `Content/` and the engine content are polled every 250 ms. On a change, libraries are recooked (unchanged entries come from the DDC) and those with a new digest are swapped in with `generation + 1`. A broken edit logs the compiler diagnostics and keeps the previous version. Pipeline rebuilds will key on the generation (M2.4).
- **`GpuStruct`:** `#[derive(GpuStruct)]` on `#[repr(C)]` structs checks at **compile time** that every field sits where HLSL's structured-buffer layout puts it (4-byte aligned 32-bit scalars, vectors, `float3x4`, `float4x4`, nested structs, no padding). It also provides `bytes_of`/`from_bytes` and the HLSL declaration. `fe-shader gen-types` writes all registered types (`fe_render::types::gpu_types()`) into `engine/content/Shaders/Generated/GpuTypes.hlsl`, and `fe lint` fails when it is stale. A GPU test fills a `RWStructuredBuffer<LayoutProbe>` in HLSL and reads it back as the Rust struct.
- **Engine shaders so far:**
  - `Engine/Shaders/Fill` (compute, `FILL_SQUARES` permutation; the startup GPU self-test);
  - test shaders `Engine/Shaders/Test/LayoutProbe`, `Triangle` (vertex + mesh + pixel), `RayQueryProbe` and `Atomics64`.

  Since M2.4 all of them are **bindless**: root constants (`ConstantBuffer<T> : register(b0)`, a `GpuStruct`) carry descriptor indices, and resources come from `ResourceDescriptorHeap[i]`.
- **Tools:** `fe shader gen-types [--check]`, `fe shader compile <path> --entry --stage [--define]`, a DXC line in `fe doctor`.

## Work breakdown
1. ✅ Compiler wrapper + include resolution + error reporting with source mapping (M2.3)
2. ✅ GpuStruct derive + layout tests (M2.3)
3. ✅ DDC-backed shader cache (M2.3)
4. ✅ Runtime shader library format (part of cooked packages) (M2.3)
5. ✅ Hot reload (M2.3; pipeline swaps in M2.4)
6. ✅ Permutation system + budgets (M2.3)
7. PSO list collection and pre-warm

## Open questions
- Confirm Slang vs HLSL/DXC during M2. Criteria: DXIL quality vs DXC, mesh shader and ray query support, compile speed, and the quality of the Metal output.
