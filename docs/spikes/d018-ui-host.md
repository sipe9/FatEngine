# D-018 spike: editor UI host and viewport compositing (M2.9)

**Question:** host the editor's web UI (D-007) with **(a) WebView2 in composition mode** or **(b) CEF off-screen rendering**?
**Decision (accepted 2026-11-29):** (a) on Win64, with viewport input routed by the host. Details and evidence below; D-018 records the decision.

## What was built

`tools/ui_spike` (`fe-ui-spike`) is a working prototype of option (a) on the engine's real stack. It is a dev tool and not part of any game build.

- **One Win32 window with no redirection bitmap**, so only DirectComposition content shows. Its visual tree:
  - two **engine viewports**: composition swapchains rendered by `fe_render::GpuPresenter` (`PresentTarget::Composition`), each drawing a 10,000-instance scene with its own camera;
  - above them, the **WebView2 composition controller's visual** with a transparent background.
- **The web UI** (`tools/ui_spike/ui/`):
  - draggable splitters and dock tabs that move between the left, right and bottom docks;
  - two viewport panels;
  - a custom **View menu** that opens over the first viewport, and a native `<select>`;
  - a status bar fed by the host.
- **Viewport rectangles:** the UI reports them (ResizeObserver → `postMessage`), and the host moves the visuals and resizes the swapchains to match.
- **Input:**
  - every mouse message goes to WebView2 (`SendMouseInput`, as composition hosting requires);
  - viewport drags take one of two routes: back from the UI (`pointerrawupdate` → `postMessage`), or **host-side**, where the host hit-tests the viewport rectangles minus any open popup rectangle the UI reports.
- **Pacing:** frame latency 1. Composition swapchains have a frame-latency waitable, and the loop waits on a viewport that presented last frame.
- **`fe-ui-spike --auto`** runs the measurements and writes a JSON report:
  - input latency for both routes;
  - the popup overlap, checked in a capture of the composited window;
  - a resize stress test;
  - pacing at the monitor's native size.

```
cargo run -p fe_ui_spike --release -- --auto [--gpu-debug layer] [--report FILE] [--capture PNG]
```

## Results

RTX 5060 Ti, Windows 11, WebView2 runtime 158, a 3840×2160 monitor at 120 Hz, D3D12 validation on. The full report is [d018-report.json](d018-report.json).

| Spike criterion | Result |
|---|---|
| Docking UI with two 3D viewports | Works: splitters, dock tabs moving between docks, two composited engine viewports. |
| A dropdown overlapping a viewport | **Pass.** In the composited capture, the menu's pixels show the menu color and the viewport beside it shows the 3D scene: [d018-overlap.png](d018-overlap.png). |
| Resize stress | 925 window resizes in 6 s (a new random size every frame), with the viewports resizing along. Frame time median 6.7 ms, p99 13.4 ms; one 224 ms outlier. 0 validation errors. |
| Input latency ≤ 1 frame | **Host-routed: 8.4 ms median = 1 frame** at 120 Hz (injected mouse message → presented frame). Routed through the web UI: 16.7 ms = 2 frames, even with `pointerrawupdate`. |
| 4K at 144 Hz | The monitor's maximum is 120 Hz, so 144 Hz could not be shown on screen. At full-screen 3840×2160 the spike holds **120 Hz** (interval p99 9.0 ms). GPU time per frame is 0.32 + 0.26 ms for the two 1382×1696 viewports, far inside 144 Hz's 6.94 ms. |

**What the numbers decide:**
- **Viewport input must not round-trip through the web UI.** That round trip costs a frame.
  - The UI keeps owning the chrome, and tells the host its viewport and popup rectangles.
  - The host routes mouse input inside a viewport, outside any popup, to the engine directly. Everything else goes to WebView2.
  - Keyboard focus follows the same rule.
- **Compositing works as designed:** web popups overlap engine viewports with no extra work, because the web visual sits above the viewport visuals.
- **The spike found two pacing bugs, now fixed in the RHI and the host loop.** A frame-latency waitable is not signaled for the frame after `ResizeBuffers`, nor while its viewport presents nothing (a layout that collapses it). Waiting on it then timed out, which first showed as 110 ms frames in the resize test.

## Option (b), CEF off-screen rendering: assessed, not prototyped

A second prototype would have meant integrating CEF's multi-process runtime and Rust bindings for a comparison that the measurable facts already settle for Win64. The facts:

- **Size:** the current stable CEF (150.0.25, Chromium 150) Windows minimal distribution is 164 MB compressed and **412 MB unpacked runtime**, of which `libcef.dll` is 276 MB. About 330 MB remains after dropping what we would not ship (DXC, SwiftShader, extra locales). D-018's estimate was ~150 MB.
  - WebView2 adds nothing to the editor's size: the Evergreen runtime ships with Windows 11, and the loader is linked statically.
- **Compositing:** OSR with accelerated paint hands over a D3D11 shared texture per frame. The engine would open it in D3D12, synchronize, and composite it in its own pass. Popups (`<select>`, menus) arrive as separate OSR popup rectangles that the host draws.
- **Input:** OSR needs the host to translate every mouse, keyboard, IME and touch event into CEF events. WebView2 composition needs mouse forwarding only; keyboard and IME work natively.
- **Where CEF wins:**
  - the same Chromium on every desktop OS;
  - one browser engine to test against;
  - CDP everywhere. CDP drives Playwright end-to-end tests (TESTING.md), and WebView2 supports it too.
- **Where WebView2 has a cost:** the macOS and Linux editors (M12) would need WKWebView / WebKitGTK hosts, meaning different engines and no CDP on macOS. CEF stays the fallback for those platforms, and this spike's host design carries over: the UI reports rectangles, the host routes viewport input.

## Follow-ups

- **The editor shell (M9) reuses this structure:** a DirectComposition tree, composition-swapchain viewports, host-side viewport input, and a UI ↔ host protocol for layout, popups, focus and commands over `postMessage`.
- **Component libraries for the real UI:**
  - docking: dockview (MIT) or FlexLayout (MIT);
  - node graph: React Flow (MIT);
  - virtualized trees and tables: TanStack Virtual (MIT).

  Licenses were checked for compatibility with `deny.toml`'s list; the choice is made when the UI build starts.
- **Measure on a 144 Hz monitor** when one is available, and repeat the test on AMD and Intel GPUs.
- **Resize smoothness:** resize swapchains after a short debounce, and stretch the old content meanwhile.
