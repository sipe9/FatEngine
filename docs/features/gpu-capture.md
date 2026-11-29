# Automated GPU Frame Capture & Inspection

| | |
|---|---|
| **Status** | Design (D-025) |
| **Milestone** | M2.6 (native capture manifest with the render graph) · before M6 (PIX automation, RenderDoc on D3D12 where supported) · M12 (RenderDoc for Vulkan) |
| **Crates / tools** | `fe_render::capture` (native layer), `fe_rhi_d3d12` (PIX capturer loading, `ID3D12` event markers), `fetools.gpucapture` (`fe gpu-capture`), MCP `gpu_capture` |
| **Depends on** | [RHI](rhi.md) (named objects, PIX events, readback), [Renderer](renderer.md) (render graph), [Agent control](agent-control-mcp.md) |
| **Tests** | [TESTING.md → GPU capture](../TESTING.md#gpu-capture) |

Goal: an agent or a test asks for a frame capture and gets, **automatically and without a human in a GPU debugger**, a directory describing the whole frame:
- every render pass, draw and dispatch, in order, with its pipeline state, bound resources and GPU time;
- every buffer and texture the frame touched, exported in an open format (PNG/EXR for images, raw + JSON layout for buffers), with names;
- the barriers and layout transitions between passes.

The same capture also opens in PIX or RenderDoc for interactive work.

## Tooling (D-025)

| Layer | Tool | What it gives | Where it works |
|---|---|---|---|
| 1. Native capture manifest | Engine (render graph) | Pass list (name, queue, inputs/outputs, barriers, GPU timestamps); resources (name, format, size, lifetime); optional direct dumps of chosen resources through engine readback. No external tool | Everywhere, including CI on WARP and packaged dev builds |
| 2. Full D3D12 capture | **PIX for Windows** | Complete D3D12 capture: DXR, mesh shaders, Enhanced Barriers, Agility SDK, work graphs. Programmatic capture through `WinPixGpuCapturer.dll` (begin/end capture API, "capture next N frames"); headless analysis and export through **`pixtool`** (event list, resource export, re-capture of regions, timing captures) | Win64 with a hardware GPU (dev machines, GPU runners) |
| 3. Scriptable replay | **RenderDoc** | In-app API (`StartFrameCapture` / `EndFrameCapture`) and the Python replay API: iterate actions, read pipeline state, fetch any buffer or texture. Primary tool for **Vulkan** (M12); on D3D12, a second tool for the features its version supports | Win64 now (D3D12 subset), Linux/Vulkan from M12 |

**Why this split:**
- PIX is the only tool that keeps up with every D3D12 feature D-003 requires, DXR and mesh shaders included. Its `pixtool` CLI covers the automation we need on Windows.
- RenderDoc has the best automation surface (a full Python replay API) and is the standard for Vulkan, so it covers M12 without new tooling.
- The native layer makes the common questions cheap and tool-independent ("what did pass X write?", "show me the visibility buffer", "which barriers ran?"). It also gives PIX and RenderDoc exports human names, because every resource and pass is named by the engine.

## Design
- **Naming is a prerequisite and already in place:** every D3D12 object gets a name (`set_name`), and passes emit PIX events (M2.4). The render graph (M2.6) names every transient resource and pass.
- **Capture request:**
  - MCP `gpu_capture { frames: 1, tool: "native" | "pix" | "renderdoc", resources: "all" | [names] }` (dev/automation builds);
  - `fe gpu-capture <instance> [--tool ...] [--out DIR]` from the CLI;
  - `--gpu-capture-frame N` on the command line for scripted runs and replays.
- **Native capture:** the render graph records the frame's pass/resource manifest and, if requested, copies the selected resources (or all of them) to readback memory after their last write in that frame. Export: `manifest.json` + `resources/<name>.png|.exr|.bin` + `passes/<n>-<name>.json`.
- **PIX capture:** at startup in dev builds with `--gpu-capture-tool pix`, load `WinPixGpuCapturer.dll` from the PIX install (before device creation, as PIX requires). A capture request then brackets the next N frames. `fetools` runs `pixtool` on the `.wpix` to export the event list, per-event GPU timings and the resources of the requested events into the same directory layout as the native capture.
- **RenderDoc capture:** load `renderdoc.dll` (dev builds, opt-in) and use the in-app API to capture. A `fetools` RenderDoc Python script walks every action and exports pipeline state and resources in the same layout.
- **Deterministic captures:** combined with replays (`.fereplay`), a capture of frame N of a recorded session is reproducible. Agents can capture "frame 120 of `boot_input.fereplay`" on any machine.

## Platform notes
- PIX requires a hardware GPU; layer 1 covers WARP and CI.
- Consoles: each vendor's GPU capture tools behind the same `gpu_capture` request (private backends, D-015).

## Networking & replication
Not applicable: debugging tool, presentation only; never in shipping builds (firewall: capture tooling is dev/automation only).

## Agent control & testability
- MCP `gpu_capture` returns the capture directory, the manifest summary and image content for the requested resources, so an agent can look at intermediate render targets directly.
- Tests: a native capture of the SampleGame boot frame lists the expected passes and resources. Exported images match the presented frame for the final target. A PIX capture smoke test runs on GPU runners where PIX is installed.

## Work breakdown
1. M2.6: native manifest from the render graph (passes, resources, barriers, timings) + `gpu_capture` (native) over MCP + export layout.
2. Before M6: PIX programmatic capture + `pixtool` export into the common layout; RenderDoc in-app capture + Python export on D3D12 where supported.
3. M12: RenderDoc for Vulkan through the same request and layout.

## Open questions
- Which RenderDoc version first covers our D3D12 feature set (DXR inline ray queries, mesh shaders, Enhanced Barriers)? Check when step 2 starts. PIX remains the D3D12 reference either way.
