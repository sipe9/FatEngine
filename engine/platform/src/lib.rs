//! FatEngine platform layer (docs/features/platform.md).
//!
//! - [`event`]: platform-agnostic window and input events.
//! - [`queue`]: the **platform event queue**. OS devices and the **synthetic input source**
//!   (automation/agents, D-020) feed the same queue, so injected input takes exactly the path real
//!   input takes.
//! - [`surface`]: what the engine pumps events from and presents to: a native window or a
//!   headless surface (tests, CI, servers).
//! - [`draw`] / [`canvas`]: the frame's 2D draw list and the temporary CPU/GDI presenter that
//!   rasterizes it (and makes frames capturable) until the M2 swapchain.
//! - Win64 backend (`win32`): Win32 window, per-monitor-v2 DPI, Raw Input keyboard/mouse.

pub mod canvas;
pub mod cpu;
pub mod crash;
pub mod draw;
pub mod event;
pub mod exr;
pub mod gamepad;
pub mod keymap;
pub mod queue;
pub mod surface;

#[cfg(windows)]
mod win32;

pub use draw::{DrawCmd, DrawList, Image, LinearRgb};
pub use event::{
    GamepadAxis, GamepadButton, InputEvent, InputOrigin, Key, MouseButton, PlatformEvent,
    WindowEvent,
};
pub use queue::{EventQueue, SyntheticInput};
pub use surface::{
    HeadlessSurface, PlatformError, RawSurfaceHandle, Surface, WindowConfig, WindowMode,
};

/// The FatEngine icon for a window fe_platform does not create itself (the editor's): an
/// `HICON` at the size of `metric` (`SM_CXICON` or `SM_CXSMICON`), or a null icon if it
/// cannot be made.
#[cfg(windows)]
pub fn app_icon(
    metric: windows::Win32::UI::WindowsAndMessaging::SYSTEM_METRICS_INDEX,
) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    win32::app_icon(metric)
}

/// Creates a native window on the current thread (which then owns it and must pump it).
pub fn create_window(
    config: &WindowConfig,
    queue: EventQueue,
) -> Result<Box<dyn Surface>, PlatformError> {
    #[cfg(windows)]
    {
        Ok(Box::new(win32::Win32Window::create(config, queue)?))
    }
    #[cfg(not(windows))]
    {
        let _ = (config, queue);
        Err(PlatformError::Unsupported(
            "native windows are only implemented on Win64 so far",
        ))
    }
}
