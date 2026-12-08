//! FatEngine renderer ([renderer.md](../../../docs/features/renderer.md)).
//!
//! - [`GpuPresenter`] (M2.2): frames to the screen through D3D12 (flip-model swapchain, or
//!   offscreen for headless GPU runs), with GPU readback for screenshots.
//! - [`overlay`] (M2.5): the 2D draw list (rectangles, distance-field text) on the GPU.
//! - [`PipelineCache`] (M2.4): compute pipelines from cooked shader libraries, rebuilt when a
//!   library changes (shader hot reload).
//! - [`GpuProfiler`] (M2.4): per-pass GPU timings from timestamp queries (also PIX events).
//! - [`selftest`] (M2.4): the startup GPU self-test.
//! - [`graph`] (M2.6): the render graph (culling, barriers, aliased transient memory, native
//!   GPU capture).
//! - [`types`]: structs shared with shaders (`GpuStruct`).
//!
//! The GPU scene arrives in M2.7.

pub mod atmosphere;
pub mod debug;
pub mod exposure;
pub mod fog;
pub mod gi;
pub mod graph;
pub mod gtao;
pub mod lighting;
pub mod mesh;
pub mod radiance_cache;
pub mod reflections;
pub mod scene;
pub mod screen_probes;
pub mod types;

#[cfg(windows)]
pub mod overlay;
#[cfg(windows)]
mod pipelines;
#[cfg(windows)]
mod present;
#[cfg(windows)]
pub mod profiler;
#[cfg(windows)]
pub mod reference;
pub mod rt_lights;
pub mod rt_scene;
#[cfg(windows)]
pub mod scene_gpu;
#[cfg(windows)]
pub mod selftest;
pub mod shadow_views;
pub mod vgeo_stream;
#[cfg(windows)]
pub mod vtex;
pub mod vtex_stream;

#[cfg(windows)]
pub use pipelines::{PipelineCache, PipelineError};
#[cfg(windows)]
pub use present::{GpuPresenter, PresentTarget, PresenterDesc};
#[cfg(windows)]
pub use profiler::{GpuProfiler, PassTiming};

/// The RHI backend this build renders with (static dispatch, D-004).
#[cfg(windows)]
pub use fe_rhi_d3d12 as backend;
