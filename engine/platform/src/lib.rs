//! FatEngine platform layer (docs/features/platform.md).
//!
//! - [`event`]: platform-agnostic window and input events.
//! - [`queue`]: the **platform event queue**. OS devices and the **synthetic input source**
//!   (automation/agents, D-020) feed the same queue, so injected input takes exactly the path real
//!   input takes.
//! - [`surface`]: what the engine renders into and pumps events from: a native window or a
//!   headless surface (tests, CI, servers).
//! - Win64 backend (`win32`): Win32 window, per-monitor-v2 DPI, Raw Input keyboard/mouse.

pub mod event;
pub mod keymap;
pub mod queue;
pub mod surface;

#[cfg(windows)]
mod win32;

pub use event::{InputEvent, InputOrigin, Key, MouseButton, PlatformEvent, WindowEvent};
pub use queue::{EventQueue, SyntheticInput};
pub use surface::{
    HeadlessSurface, PlatformError, RawSurfaceHandle, Surface, WindowConfig, WindowMode,
};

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
