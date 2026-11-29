//! Surfaces: a native window or a headless stand-in.

use std::fmt;

/// How a native window is presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// Decorated, resizable window.
    Windowed,
    /// Undecorated window covering the monitor (fullscreen without a mode switch).
    Borderless,
    /// Created but never shown (automated tests on desktops and CI).
    Hidden,
}

impl WindowMode {
    pub fn parse(text: &str) -> Option<WindowMode> {
        match text {
            "windowed" => Some(WindowMode::Windowed),
            "borderless" => Some(WindowMode::Borderless),
            "hidden" => Some(WindowMode::Hidden),
            _ => None,
        }
    }
}

/// Native window parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowConfig {
    pub title: String,
    /// Client-area size in physical pixels (ignored for borderless).
    pub width: u32,
    pub height: u32,
    pub mode: WindowMode,
}

impl Default for WindowConfig {
    fn default() -> Self {
        WindowConfig {
            title: "FatEngine".to_owned(),
            width: 1280,
            height: 720,
            mode: WindowMode::Windowed,
        }
    }
}

/// OS handle for graphics APIs (swapchain creation in M2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawSurfaceHandle {
    None,
    Win32 { hwnd: isize, hinstance: isize },
}

/// Something the engine pumps events from and (from M2) renders into.
pub trait Surface {
    /// Processes pending OS messages, pushing resulting events into the event queue.
    fn pump(&mut self);
    /// Client-area size in physical pixels.
    fn client_size(&self) -> (u32, u32);
    /// DPI scale (1.0 = 96 DPI).
    fn scale_factor(&self) -> f32;
    fn raw_handle(&self) -> RawSurfaceHandle;
    /// `"window"` or `"headless"` (diagnostics).
    fn kind(&self) -> &'static str;
}

/// No OS window: events come only from the synthetic source. Used by `--headless` runs, CI
/// without a desktop and (later) dedicated servers.
#[derive(Debug, Clone)]
pub struct HeadlessSurface {
    pub width: u32,
    pub height: u32,
}

impl Surface for HeadlessSurface {
    fn pump(&mut self) {}

    fn client_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn scale_factor(&self) -> f32 {
        1.0
    }

    fn raw_handle(&self) -> RawSurfaceHandle {
        RawSurfaceHandle::None
    }

    fn kind(&self) -> &'static str {
        "headless"
    }
}

/// A platform operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformError {
    Os(String),
    Unsupported(&'static str),
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlatformError::Os(e) => write!(f, "platform error: {e}"),
            PlatformError::Unsupported(what) => write!(f, "unsupported: {what}"),
        }
    }
}

impl std::error::Error for PlatformError {}
