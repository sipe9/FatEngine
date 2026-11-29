//! Surfaces: a native window or a headless stand-in.

use std::fmt;

use crate::canvas::Canvas;
use crate::draw::{DrawList, Image};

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

/// Something the engine pumps events from and presents frames to.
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
    /// Rasterizes and shows one frame. Temporary GDI presenter until the M2 swapchain.
    fn present(&mut self, list: &DrawList);
    /// The last presented frame (screenshots), if anything was presented yet.
    fn capture(&mut self) -> Option<Image>;
}

/// No OS window: events come only from the synthetic source. Frames are still rasterized
/// offscreen, so headless runs (CI, agents) can capture screenshots.
#[derive(Debug)]
pub struct HeadlessSurface {
    width: u32,
    height: u32,
    canvas: Option<Canvas>,
}

impl HeadlessSurface {
    pub fn new(width: u32, height: u32) -> HeadlessSurface {
        HeadlessSurface {
            width: width.max(1),
            height: height.max(1),
            canvas: None,
        }
    }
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

    fn present(&mut self, list: &DrawList) {
        if self.canvas.is_none() {
            match Canvas::new(self.width, self.height) {
                Ok(canvas) => self.canvas = Some(canvas),
                Err(_) => return, // no presenter available: frames are simply not kept
            }
        }
        if let Some(canvas) = &mut self.canvas {
            canvas.render(list);
        }
    }

    fn capture(&mut self) -> Option<Image> {
        self.canvas.as_mut().map(Canvas::capture)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_presents_offscreen_and_captures() {
        let mut surface = HeadlessSurface::new(32, 16);
        assert!(surface.capture().is_none(), "nothing presented yet");
        let mut list = DrawList::default();
        list.clear([1.0, 0.0, 0.0]);
        surface.present(&list);
        let image = surface.capture().expect("frame");
        assert_eq!((image.width, image.height), (32, 16));
        assert_eq!(image.pixel(31, 15), [255, 0, 0, 255]);
    }
}
