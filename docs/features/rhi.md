# RHI (Render Hardware Interface)

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M2 (D3D12) · M12 (Vulkan, Metal) |
| **Crates** | `fe_rhi`, `fe_rhi_d3d12`, later `fe_rhi_vulkan`, `fe_rhi_metal` |
| **Depends on** | [Core](core.md), [Platform](platform.md) |
| **Tests** | [TESTING.md → RHI](../TESTING.md#rhi) |

## Goals
- Provide a thin, explicit, **bindless-first** abstraction over modern GPU APIs, with minimal overhead (D-004).
- Expose mesh shaders, ray tracing (inline ray queries, plus RT pipelines later), 64-bit atomics, async compute and copy queues, indirect execution and timestamp queries.
- Let callers record command lists from many job threads at the same time.

## Non-goals
- Legacy APIs (D3D11, OpenGL) and hardware below the D-003 baseline.
- Hiding synchronization completely. The render graph handles barriers, and the RHI exposes them explicitly.

## Design
- **Objects:** `Device`, `Queue` (Graphics / Compute / Copy), `CommandList`, `Buffer`, `Texture`, `TextureView`, `Sampler`, `Pipeline` (graphics/mesh/compute/RT), `AccelerationStructure`, `QueryPool`, `Fence` (timeline), `Swapchain`.
- **Bindless model:**
  - One global resource descriptor heap and one sampler heap. Shaders index them directly (SM 6.6 `ResourceDescriptorHeap[]`).
  - Resources are referenced by a 32-bit **descriptor index** passed in root constants or in buffers.
  - One universal root signature (D3D12) / pipeline layout (Vulkan) for nearly all pipelines, which keeps PSO creation simple.
- **Memory:** `gpu-allocator` for suballocation. Placed resources make transient aliasing possible (used by the render graph). Upload uses ring buffers and staging pools.
- **Barriers:** D3D12 **Enhanced Barriers** (layouts + sync + access), which map closely to Vulkan sync2. They are exposed as explicit calls that the render graph generates.
- **Ray tracing:** BLAS/TLAS build and update, compaction, and inline `RayQuery` in compute and pixel shaders. RT pipelines with shader tables are deferred until a feature needs them.
- **Debugging:** D3D12 debug layer + GPU-based validation (dev opt-in), DRED auto-breadcrumbs and page fault reports, PIX markers, and object naming everywhere. NVIDIA Aftermath and AMD RGD as optional integrations.
- **Agility SDK:** ship the D3D12 Agility SDK so the newest features are available without depending on the OS version.
- **Lifetime:** deferred destruction queue keyed on frame fences, so nothing is freed while the GPU may still use it.
- **Pipeline cache:** PSO library on disk, pre-warmed from cook-time PSO lists (see [shader-pipeline.md](shader-pipeline.md)).

## Platform notes
- **Vulkan 1.3:** dynamic rendering, sync2, buffer device address, descriptor indexing (or `VK_EXT_descriptor_buffer`), `VK_EXT_mesh_shader`, `VK_KHR_ray_query`, and 64-bit image atomics (`VK_EXT_shader_image_atomic_int64`).
- **Metal 3/4:** argument buffers for bindless, mesh shaders (object/mesh), ray tracing and 64-bit atomics (Apple GPU-family dependent; verify for the SW raster path).
- **Consoles:** private backends implementing the same traits (D-015).

## Work breakdown
1. Device/adapter selection, feature checks against D-003, swapchain (flip model, HDR10 / scRGB)
2. Command lists, queues, fences, deferred destruction
3. Buffers, textures, views, bindless heaps, upload rings
4. Compute + graphics + mesh pipelines, PSO cache
5. Enhanced barriers API
6. Queries/timestamps, PIX markers, DRED
7. Ray tracing: AS build/update/compaction, ray queries
8. Headless/offscreen device mode for tests (WARP and real GPU)

## Open questions
- Should RHI functions be generic over the backend (static dispatch, monomorphized) or use `dyn` traits? Leaning towards static dispatch with one backend per build, plus a `dyn` wrapper used only by tests.
