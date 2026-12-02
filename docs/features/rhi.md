# RHI (Render Hardware Interface)

| | |
|---|---|
| **Status** | In progress: M2.1 device, M2.2 presentation, M2.4 resources/bindless/pipelines done |
| **Milestone** | M2 (D3D12) · M12 (Vulkan, Metal) |
| **Crates** | `fe_rhi` (backend-neutral types), `fe_rhi_d3d12`, later `fe_rhi_vulkan`, `fe_rhi_metal`; tool `fe-gpu` (`tools/gpu`) |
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

## Implemented (M2.1: device bring-up)
- **`Instance`:** the DXGI factory plus the process-wide setup that D3D12 requires before the first device: the debug layer, GPU-based validation (`DebugLevel::{Off, Layer, GpuValidation}`) and DRED (auto-breadcrumbs, breadcrumb contexts, page faults). The first instance in a process fixes the setup; later ones reuse it and warn if they asked for something else. If the debug layer is not installed (Windows "Graphics Tools" optional feature), validation falls back to off with a warning.
- **Adapters:** enumerated high-performance first, and each is probed for its `Capabilities`:
  - feature level, shader model (probed downwards from 6.15 so newer runtimes are not capped), binding tier;
  - mesh shader tier, DXR tier, 64-bit atomics (typed / descriptor heap / groupshared), Enhanced Barriers;
  - sampler feedback, VRS, wave lanes, GPU upload heaps (ReBAR), UMA, root signature version.
- **Selection:**
  - `Auto` takes the first *hardware* adapter that meets `Baseline::D003`.
  - `Index(n)` must meet it.
  - `Warp` is allowed below it (with a warning).
  - Errors list every rejected adapter with each unmet requirement.
- **`Device`:** wraps the probe device of the chosen adapter. It owns one graphics, one compute and one copy `Queue`, and every queue has a timeline fence: `signal()` returns the next value, and `wait(kind, value, timeout)` has a timeout and detects removal. `wait_idle()`, object names (`fe.device`, `fe.graphics`, …), and `report()` as JSON.
- **Validation messages:** routed through `ID3D12InfoQueue1::RegisterMessageCallback` into the log (target `fe_rhi::validation`). Corruption and errors are logged at ERROR, which fails smoke tests, and counted (`Device::validation()`, stat `rhi.validation.errors`).
- **Device removal:**
  - `removed_report()` turns `GetDeviceRemovedReason` + DRED into a `RemovedReport`: reason name, the unfinished command lists with the ops around the failure point (the first unfinished op is marked `*`), and page fault allocations.
  - Waits and `check()` return `RhiError::DeviceRemoved`.
  - `simulate_removal()` (`ID3D12Device5::RemoveDevice`) tests this path.
- **Game integration (`fe_game::gpu`):**
  - `--gpu auto|<index>|warp|none` (default from `FE_GPU`; headless runs default to none) and `--gpu-debug off|layer|gbv` (dev/automation builds; default from `FE_GPU_DEBUG`).
  - A missing or unqualified GPU fails the run with exit code 5 (environment) and the full explanation.
  - The adapter summary goes into the crash context, and `engine_info` carries the device report.
  - At shutdown the run waits for the GPU and logs `gpu shutdown validation_errors=N`.
- **`fe-gpu` / `fe gpu`:** the adapter report (text or `--json`). `fe doctor` shows the selected device and the baseline verdict.
- **Not yet:** the Agility SDK (the OS runtime currently gives SM 6.8 on Windows 11 26200; the Agility SDK brings 6.9+). Swapchain, command lists and resources arrive in M2.2–M2.4.

## Implemented (M2.2: presentation)
- **Command lists:** `Device::command_list(kind)` hands out an `ID3D12GraphicsCommandList7` with an allocator from a per-queue pool. `Device::submit` closes it, executes it, signals the queue's timeline fence (execute and signal happen under one lock, so values stay ordered), and returns the allocator/list pair to the pool. The pair is reused once that fence value has passed.
- **Resources:** `create_buffer(size, MemoryKind::{Gpu, Upload, Readback})` (upload and readback buffers stay mapped for their whole life) and `create_texture_2d` (copy usage for now). Both are committed resources via `ID3D12Device10::CreateCommittedResource3` with Enhanced Barrier initial layouts. `footprint(texture)` gives the 256-byte-aligned copy layout.
- **Barriers:** `CommandList::texture_barrier(texture, from, to)` uses `fe_rhi::TextureLayout` (`Undefined`, `Present`, `CopySource`, `CopyDest`; grows with the render graph). Each layout maps to sync + access + layout, so a barrier carries exact Enhanced Barrier semantics. Copies: buffer↔texture by footprint, and whole texture to texture.
- **Swapchain:** flip model (`FLIP_DISCARD`), 3 BGRA8 back buffers, tearing when the display supports it (`present(vsync: false)`), Alt+Enter disabled (the engine owns borderless fullscreen). `resize` waits for the GPU, drops every back buffer reference, then calls `ResizeBuffers`. `Present` reports occlusion; device loss becomes `DeviceRemoved`.
- **Deferred destruction:** `retire(object)` records each queue's last signaled value; `collect_retired()` frees an object once all three queues have passed those values. `Device` waits for idle and frees everything on drop.
- **ID3D12Device10 and Enhanced Barriers are required** at device creation (part of D-003; WARP has both).

## Implemented (M2.4: resources, bindless, pipelines)
- **Memory:** buffers and textures are placed resources suballocated by `gpu-allocator` (D-004), created with Enhanced Barrier initial layouts. `Device::memory_report()` reports allocated and reserved bytes (stats `rhi.gpu_memory_*`).
- **Deferred destruction everywhere:** buffers, textures, descriptors and pipelines retire themselves on drop. They are released once every queue has passed the work submitted so far, including the work of command lists still being recorded (a queue with open lists waits for its next fence value). Dropping a resource mid-frame is therefore always safe; a GPU test drops a pipeline before its list is even submitted.
- **Bindless:**
  - one shader-visible resource heap (262,144 descriptors) and one sampler heap (2,048), indexed directly by shaders (SM 6.6 `ResourceDescriptorHeap[i]`);
  - render target views in a CPU-only heap;
  - views: raw/structured buffer SRV/UAV, texture SRV/UAV, TLAS, samplers, RTVs (`Descriptor::index()` is the shader index);
  - freed indices return to the free list only after the GPU is done.
- **Universal root signature:** 32 dwords of root constants at `b0` (16 until M4.4, when the visibility path's two-pass occlusion needed more descriptor indices) plus a root CBV at `b1`, with direct heap indexing. Every pipeline uses it. Graphics/compute command lists come with the heaps and root signature bound. `set_constants::<T: GpuStruct>` checks that `T` is also valid constant-buffer layout (no field crossing a 16-byte register, size ≤ 128).
- **Pipelines:** compute pipelines, and graphics pipelines through one pipeline-state-stream path with either vertex + pixel shaders (vertex pulling, no input layouts) or amplification/mesh + pixel shaders. Configurable color targets, cull mode and opaque/alpha blending; depth arrives with the render graph.
- **Barriers:** buffer barriers (`BufferAccess`: copy, shader read, UAV, indirect, acceleration structure read/write) and texture layouts `RenderTarget`, `ShaderResource` and `UnorderedAccess`. A barrier from `Undefined` discards, which initializes placed render targets.
- **Commands:** dispatch, draw, mesh dispatch, `begin_render` (targets + clear + viewport/scissor), buffer region copies.
- **Diagnostics:** PIX events (`begin_event`/`end_event`, also visible in DRED breadcrumbs). Timestamp query pools with resolve and readback, plus the queue timestamp frequency.
- **Upload ring:** a persistently mapped ring with fence-tracked batches, aligned allocations that never straddle the end, and waits when full.
- **Ray tracing:** triangle BLAS and TLAS sizing, builds and instance encoding. TLAS views for inline `RayQuery`.

## Implemented (M2.6: transient memory and aliasing)
- **Placement queries:** `Device::buffer_requirements` / `texture_requirements` give size, alignment and `fe_rhi::HeapCategory` (buffer, render-target texture, other texture: the heap tier 1 categories).
- **Transient heaps:** `create_transient_heap(size, category)` takes a raw 64 KiB-aligned range from `gpu-allocator`. Dropping the heap retires the range, so it is freed after the GPU and after the resources placed in it.
- **Aliased resources:** `create_aliased_buffer` / `create_aliased_texture` place resources at an offset in a transient heap (`CreatePlacedResource2`, starting `UNDEFINED`). Several resources may share memory; each keeps its heap alive.
- **Aliasing barriers:** `texture_barrier_aliased` / `buffer_barrier_aliased` mark the first use of a resource in shared memory: `SYNC_ALL` → the new use, `NO_ACCESS`, `UNDEFINED` layout with discard.
- **Render-target and storage textures** start `Undefined` (their first barrier discards). `RhiError::InvalidUsage` reports API misuse such as an invalid render graph.

## Implemented (M2.7: depth and indirect draws)
- **Depth buffers:**
  - Format `D32Float` with usage `depth_stencil`. Sampled depth is created typeless and read as `R32_FLOAT`.
  - Depth buffers are created with an optimized clear value of `fe_rhi::DEPTH_CLEAR` (0.0, reversed depth), placed or aliased alike.
  - A CPU-only DSV heap backs `create_depth_stencil_view`, and there is a `DepthWrite` layout.
  - `CommandList::begin_render_depth(colors, clear, depth, clear_depth)` binds and clears them.
  - Graphics pipelines take `depth: Option<DepthState>` (format, write, compare). `DepthState::REVERSED` is the default for 3D.
- **Indirect draws:**
  - `Device::create_draw_signature(draw_constant)` creates an `ExecuteIndirect` layout of one root constant (written to the universal root signature's constants at a fixed dword) plus `D3D12_DRAW_ARGUMENTS`, 20 bytes per command.
  - `CommandList::draw_indirect(signature, max, args, offset, count)` executes it.
- **Composition swapchains (M2.9, D-018 spike):** `Device::create_composition_swapchain` creates a swapchain for a DirectComposition visual's content (editor viewports under a web UI).
  - It is created with a frame-latency waitable (latency 1), and `Swapchain::wait_for_frame` starts a frame when a buffer is free.
  - The frame after a resize does not wait, because `ResizeBuffers` leaves the waitable unsignaled.
  - `fe_render::PresentTarget::Composition` presents through it.
- **Front faces are counter-clockwise** (right-handed, D-016). A GPU test caught the D3D default (clockwise) drawing inside faces.

## Implemented (M7.1: BLAS compaction and TLAS refit)
- **BLAS compaction:**
  - Every BLAS is built with `ALLOW_COMPACTION`.
  - `CommandList::write_compacted_sizes(blases, dest, offset)` writes each one's compacted size (a `u64`) to a buffer in `BufferAccess::AccelerationStructurePostbuild`.
  - `CommandList::compact_acceleration_structure(dest, source)` copies a BLAS into a buffer of that size.
- **TLAS refit:**
  - Every TLAS is built with `ALLOW_UPDATE`, and `tlas_sizes` gives scratch for builds and refits.
  - `CommandList::update_tlas` refits a TLAS in place from new descriptions of the same instances.
- **Geometry and scratch offsets:**
  - `BlasTriangles` takes byte offsets of its vertices and indices, so BLASes come from one shared vertex and index buffer.
  - `CommandList::build_blas_at` builds at an offset in a shared scratch buffer.
- **Barriers:**
  - The acceleration structure states also cover compaction copies and postbuild info.
  - `BufferAccess::AccelerationStructureScratch` is a build's scratch: an ordinary buffer, which the acceleration structure access bits may not name.

## Networking & replication
Not applicable: the RHI is presentation-only. A dedicated server runs with `--gpu none` (and later a server build that does not link a backend at all, M13).

## Agent control & testability
- `engine_info.gpu`: adapter, capabilities, baseline verdict, validation level and counts (agents and smoke tests assert zero validation errors).
- `fe gpu --json` for machine-readable adapter reports. The GPU functional tests run on WARP everywhere and on the hardware adapter where one qualifies.

## Platform notes
- **Vulkan 1.3:** dynamic rendering, sync2, buffer device address, descriptor indexing (or `VK_EXT_descriptor_buffer`), `VK_EXT_mesh_shader`, `VK_KHR_ray_query`, and 64-bit image atomics (`VK_EXT_shader_image_atomic_int64`).
- **Metal 3/4:** argument buffers for bindless, mesh shaders (object/mesh), ray tracing and 64-bit atomics (Apple GPU-family dependent; verify for the SW raster path).
- **Consoles:** private backends implementing the same traits (D-015).

## Work breakdown
1. ✅ Device/adapter selection, feature checks against D-003 (M2.1); ✅ swapchain, flip model, SDR (M2.2); ✅ HDR10 / scRGB swapchains and colour spaces (M6.8)
2. ✅ Command lists, queues, fences, deferred destruction (M2.1–M2.2)
3. ✅ Buffers, textures, upload/readback (M2.2); views, bindless heaps, upload rings (M2.4)
4. ✅ Compute + graphics + mesh pipelines (M2.4); on-disk PSO cache with pre-warming (M6)
5. ✅ Enhanced barriers API, copy layouts (M2.2); render-target, shader-resource and UAV layouts (M2.4); aliasing barriers and transient heaps (M2.6)
6. ✅ Queries/timestamps, PIX markers (M2.4); ✅ DRED (M2.1)
7. ✅ Ray tracing: AS build and ray queries (M2.4); update/compaction (M7)
8. ✅ Headless device for tests: WARP (CI) and the real GPU (M2.1)

## Open questions
- ~~Static or dynamic dispatch?~~ Resolved in D-004: static, one backend per build.
- When to ship the Agility SDK (SM 6.9, newest Enhanced Barriers features): before the first feature that needs it, probably the work graphs / SM 6.9 work after M4.
