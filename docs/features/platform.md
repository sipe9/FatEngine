# Platform Abstraction

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M1 (Win64) · M12 (Linux, macOS, consoles) |
| **Crates** | `fe_platform` (+ backends behind cfg/features; console backends in private repos) |
| **Depends on** | [Core](core.md) |
| **Tests** | [TESTING.md → Platform](../TESTING.md#platform) |

## Goals
- Provide one interface for windowing, input, file system, threads, timers, memory paging, dynamic libraries, process control and system info.
- Make Win64 complete and robust first. Design the traits so that Linux, macOS, Xbox, PlayStation and Switch-class consoles fit later without changing callers.

## Non-goals (for now)
- Mobile (iOS/Android) and web.

## Design
- `fe_platform` defines traits and types. Backends are chosen at compile time with `cfg(target_os)` or Cargo features, so platform calls have no runtime dispatch cost.
- **Win64 backend:** the `windows` crate (windows-rs) used directly, with no winit.
  - Window: Win32, DPI-aware (per-monitor v2), borderless fullscreen, HDR output detection.
  - Input: Raw Input for keyboard and mouse, **GameInput** for gamepads (the same API is used on Xbox). XInput is the fallback.
  - File I/O: overlapped I/O and **DirectStorage** (see [runtime-io-and-packaging.md](runtime-io-and-packaging.md)).
  - Timers: QPC. Thread naming and affinity, large pages (optional), virtual memory reserve/commit.
- **Input abstraction:** devices → raw events → **platform input event queue** → action mapping layer (contexts, rebinding). The action layer is shared by game and editor.
  - The event queue has a second producer, the **synthetic input source**, used by automation and agents ([agent-control-mcp.md](agent-control-mcp.md)). Injected events are indistinguishable from device events downstream, except for a debug-only origin tag. This must work headless and without window focus.
- **App lifecycle:** suspend/resume and focus loss events. Consoles require these, so the API supports them from the start.
- **Console readiness:**
  - No assumptions about a desktop-style file system. All paths go through mount points (`/game`, `/save`, `/cache`).
  - Save data, user accounts and platform services sit behind interfaces (stubbed on PC at first).
  - Rust on consoles needs custom target specs and SDK bindings. A spike is needed as soon as devkit access exists (risk listed in STATUS.md).

## Platform roadmap

| Platform | Graphics | Window/Input | Milestone |
|---|---|---|---|
| Win64 | D3D12 | Win32 + Raw Input + XInput (GameInput planned) | M1 |
| Linux | Vulkan | Wayland (X11 fallback), evdev/SDL gamepad | M12 |
| macOS (Apple silicon) | Metal | AppKit via `objc2`, GameController | M12 |
| Xbox Series | D3D12 (GDK) | GDK | Post-M12 (private repo) |
| PlayStation 5 | Proprietary | SDK | Post-M12 (private repo) |
| Next-gen Nintendo | Proprietary | SDK | TBD |

## Work breakdown
1. Window + message pump + DPI + fullscreen modes
2. Input: raw devices, GameInput, action mapping
3. File system mounts, async file API (overlapped I/O)
4. Threads, timers, system info, virtual memory
5. Crash handler hook-up (minidump), DRED integration hooks
6. Dynamic library loading (gameplay hot reload in dev builds)

## Implementation status (Win64)
- Done in M1.2:
  - Window: per-monitor-v2 DPI, windowed, borderless and hidden modes.
  - Raw Input keyboard and mouse. Keys are physical (scancode-based), so WASD stays in place on every keyboard layout. Text comes separately, through WM_CHAR with surrogate-pair handling.
  - On focus loss, held keys and buttons are released. Alt does not open the system menu.
  - Close is a request event, not a destroy.
  - The platform event queue with its synthetic input source. Automation uses it from M1.5.
- Done in M1.4: a **temporary presenter**. `DrawList` (clear, rect, text) is rasterized into a GDI memory DIB: fills are written directly, text uses `TextOutW` with Consolas. The result is blitted to the window and repainted on `WM_PAINT`. Headless surfaces rasterize offscreen. Every surface supports `capture()` → `Image` (sRGB RGBA, PNG encoding). The M2 swapchain replaces the GDI path; the draw list stays as the debug overlay API, and capture moves to GPU readback.
- **Known limitation:** while the user drags or resizes the window, Win32 runs a modal loop inside `DefWindowProc`, so the main loop stalls until the drag ends. The fix comes with the M2 swapchain: either keep ticking and presenting from `WM_TIMER` / `WM_PAINT` during the modal loop, or move window ownership to a dedicated platform thread.
- Done in M1.11: **gamepads**.
  - Platform events: connect, disconnect, button down/up, axis moved. Sticks run -1..1 with radial deadzones and +Y up; triggers 0..1 with a threshold. A disconnect releases everything that was held.
  - Per-tick `GamepadState` in `InputCommand` (rule N2), so recordings and replays include gamepads.
  - MCP `input_gamepad` tool (buttons and axes). SampleGame echoes pad 0 and checkpoints it.
  - **Backend: XInput** (4 slots, Xbox-compatible controllers; empty slots probed once per second). GameInput was planned, but it has no bindings in the `windows` crate and its COM interfaces changed between SDK versions. The engine-side model doesn't depend on the backend, so a GameInput backend can replace XInput later (GDK and Xbox work, wider device support) without changing games.
- Not done yet: GameInput backend, non-Xbox pads (DualSense etc. through GameInput or Steam Input), rumble and haptics, cursor capture/confinement, IME composition events, high-precision pointer/pen.

## Open questions
- Should SDL3 serve as a stopgap backend for Linux/macOS before the native backends exist? It would speed up early porting.
- Should window and event handling run on a dedicated platform thread (no modal-loop stalls, and input timestamps unaffected by frame time), or stay on the main thread? Decide in M2.
