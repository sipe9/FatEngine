# Shader Pipeline

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M2 |
| **Crates** | `fe_shader` (compiler wrapper, used by the cooker and editor), runtime loading in `fe_render` |
| **Depends on** | [RHI](rhi.md), [Asset pipeline](asset-pipeline.md) (DDC) |
| **Tests** | [TESTING.md → Shader pipeline](../TESTING.md#shader-pipeline) |

## Goals
- Use one shader source language for all backends (D-005: Slang proposed).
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

## Work breakdown
1. Compiler wrapper + include resolution + error reporting with source mapping
2. GpuStruct derive + layout tests
3. DDC-backed shader cache
4. Runtime shader library format (part of cooked packages)
5. Hot reload
6. Permutation system + budgets
7. PSO list collection and pre-warm

## Open questions
- Confirm Slang vs HLSL/DXC during M2. Criteria: DXIL quality vs DXC, mesh shader and ray query support, compile speed, and the quality of the Metal output.
