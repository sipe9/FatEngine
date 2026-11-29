//! D-018 editor UI host spike, option (a): engine viewports composited under a WebView2 UI.
//!
//! One Win32 window (no redirection bitmap) holds a DirectComposition tree:
//! `root` → viewport visuals (composition swapchains rendered by `fe_render::GpuPresenter`) →
//! the WebView2 composition controller's visual on top, with a transparent background. The web
//! UI (`ui/`) lays out panels, splitters, dock tabs and the viewport rectangles; anything it
//! draws, such as a menu, overlaps the viewports. Mouse input goes to WebView2
//! (`SendMouseInput`); the UI routes viewport drags back to the host (`postMessage`).
//!
//! `--auto` runs the spike's measurements and writes a JSON report: input latency (injected mouse
//! → UI → host → presented frame), a popup overlapping a viewport (screen capture), a window
//! resize stress test, and frame pacing at the monitor's native size and refresh rate.

#[cfg(not(windows))]
fn main() {
    eprintln!("fe-ui-spike needs Windows (WebView2 + DirectComposition)");
    std::process::exit(2);
}

#[cfg(windows)]
mod spike;

#[cfg(windows)]
fn main() {
    std::process::exit(match spike::run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("fe-ui-spike: {e}");
            1
        }
    });
}
