//! FatEngine renderer ([renderer.md](../../../docs/features/renderer.md)).
//!
//! M2.2: [`GpuPresenter`] gets frames to the screen through D3D12: a flip-model swapchain for
//! windows, or an offscreen target for headless GPU runs. Frames are read back from the GPU for
//! screenshots. The 2D draw list is still rasterized on the CPU (GDI text) and uploaded; it
//! moves to GPU drawing in M2.5, and the render graph / GPU scene arrive in M2.6–M2.7.

pub mod types;

#[cfg(windows)]
mod present;

#[cfg(windows)]
pub use present::{GpuPresenter, PresentTarget, PresenterDesc};

/// The RHI backend this build renders with (static dispatch, D-004).
#[cfg(windows)]
pub use fe_rhi_d3d12 as backend;
