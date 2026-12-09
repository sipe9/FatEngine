//! GPU presentation: draw list → frame texture (GPU overlay) → swapchain (or offscreen).
//!
//! Per frame (one graphics command list, recorded through the render graph since M2.6):
//! 1. Wait until this frame-in-flight slot's previous use has finished on the GPU.
//! 2. Pass `overlay`: render the draw list into the persistent **frame texture** with the GPU
//!    overlay (M2.5).
//! 3. Pass `blit` (window only): copy the frame texture into the current back buffer; then
//!    present.
//!
//! [`GpuPresenter::capture_gpu_frame`] re-records a frame with the graph's native capture
//! (D-025): every resource read back, plus the frame manifest.
//!
//! The frame texture outlives the present, so [`GpuPresenter::capture`] reads back exactly
//! what the GPU produced (with `FLIP_DISCARD`, a presented back buffer may not be read).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fe_asset::font::FontAsset;
use fe_asset::shader::ShaderLibrary;
use fe_asset::shader::ShaderStage;
use fe_platform::{DrawList, Image};
use fe_rhi::{
    ColorSpace, Format, MemoryKind, QueueKind, Result, RhiError, TextureLayout, TextureUsage,
};
use fe_rhi_d3d12::{
    Buffer, CommandList, Device, Footprint, GraphicsPipeline, GraphicsPipelineDesc,
    GraphicsShaders, PresentStatus, RenderTargetView, Swapchain, SwapchainDesc, Texture,
};

use crate::exposure::{DisplayOutput, HdrOutput, SCRGB_NITS};
use crate::graph::{CaptureReport, Executed, RenderGraph, TextureUse, TransientPool};
use crate::overlay::OverlayRenderer;
use crate::profiler::{GpuProfiler, PassTiming};
use crate::scene::Scene;
use crate::scene_gpu::SceneRenderer;

/// Longest wait for a frame slot or a readback before a hardware GPU counts as hung.
const GPU_TIMEOUT_MS: u32 = 10_000;
/// The same for WARP, which renders on the CPU: one frame of a large test scene (the 80,000
/// instance path-parity field) can take longer than 10 s on a slower or busy CPU, and the first
/// frame that runs the ray-traced GI passes compiles their shaders (about 100 KB of DXIL each,
/// hit shading inlined): 14 s alone, and over 120 s when `fe ci` runs eight test binaries at
/// once, each test on its own device compiling them again.
const WARP_TIMEOUT_MS: u32 = 300_000;

/// The hang timeout for `device`'s adapter.
fn gpu_timeout(device: &Device) -> u32 {
    if device.info().kind == fe_rhi::AdapterKind::Software {
        WARP_TIMEOUT_MS
    } else {
        GPU_TIMEOUT_MS
    }
}
/// Format of the frame texture and swapchain (values are sRGB-encoded).
const FRAME_FORMAT: Format = Format::Bgra8Unorm;

/// Where frames go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentTarget {
    /// A Win32 window (`HWND` as an integer).
    Window { hwnd: isize },
    /// No window: render offscreen only (headless runs with a GPU).
    Offscreen,
    /// A swapchain for composition: the caller puts [`GpuPresenter::swapchain`] into a
    /// DirectComposition visual (editor viewports under a web UI, D-018).
    Composition,
}

/// Presenter settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresenterDesc {
    pub target: PresentTarget,
    pub width: u32,
    pub height: u32,
    /// Wait for vertical blank when presenting (no tearing).
    pub vsync: bool,
    /// Frames the CPU may record ahead of the GPU (2–3).
    pub frames_in_flight: u32,
}

/// An entry of the overlay library (`Engine/Shaders/Overlay`) of `stage`.
fn overlay_entry<'a>(
    library: &'a ShaderLibrary,
    name: &str,
    stage: ShaderStage,
) -> Result<&'a [u8]> {
    library
        .entry(name, 0)
        .filter(|e| e.stage == stage)
        .map(|e| e.bytecode.as_slice())
        .ok_or_else(|| RhiError::Api {
            call: "overlay library",
            code: 0,
            message: format!("{} has no {stage:?} entry '{name}'", library.name),
        })
}

/// The frame texture's format for an output: sRGB-encoded 8 bits, or scRGB half floats for HDR
/// (the overlay blends in linear light there).
fn frame_format(mode: HdrOutput) -> Format {
    match mode {
        HdrOutput::Off => FRAME_FORMAT,
        HdrOutput::ScRgb | HdrOutput::Hdr10 => Format::Rgba16Float,
    }
}

/// The HDR10 output (M6.8): the frame PQ-encoded into the swapchain's format.
#[derive(Debug)]
struct Hdr10Target {
    texture: Texture,
    rtv: RenderTargetView,
    layout: TextureLayout,
}

/// Size-dependent GPU resources, recreated on resize.
#[derive(Debug)]
struct Targets {
    frame: Texture,
    frame_rtv: RenderTargetView,
    frame_layout: TextureLayout,
    footprint: Footprint,
    readback: Option<Buffer>,
    hdr10: Option<Hdr10Target>,
}

impl Targets {
    fn create(device: &Device, width: u32, height: u32, mode: HdrOutput) -> Result<Targets> {
        let usage = TextureUsage {
            render_target: true,
            ..TextureUsage::default()
        };
        // HDR10 encodes the frame in a pass that samples it.
        let frame_usage = TextureUsage {
            sampled: mode == HdrOutput::Hdr10,
            ..usage
        };
        let frame =
            device.create_texture(width, height, frame_format(mode), frame_usage, "fe.frame")?;
        let frame_rtv = device.create_render_target_view(&frame)?;
        let footprint = device.footprint(&frame);
        let hdr10 = match mode {
            HdrOutput::Hdr10 => {
                let texture = device.create_texture(
                    width,
                    height,
                    Format::Rgb10A2Unorm,
                    usage,
                    "fe.frame.hdr10",
                )?;
                Some(Hdr10Target {
                    rtv: device.create_render_target_view(&texture)?,
                    layout: texture.initial_layout(),
                    texture,
                })
            }
            _ => None,
        };
        Ok(Targets {
            frame_layout: frame.initial_layout(),
            frame,
            frame_rtv,
            footprint,
            readback: None,
            hdr10,
        })
    }
}

/// Presents draw lists through the GPU.
#[derive(Debug)]
pub struct GpuPresenter {
    device: Arc<Device>,
    swapchain: Option<Swapchain>,
    targets: Targets,
    overlay: OverlayRenderer,
    /// Graphics fence of the last frame that used each frame-in-flight slot.
    slots: Vec<u64>,
    size: (u32, u32),
    vsync: bool,
    frames: u64,
    occluded: u64,
    /// CPU time spent blocked on the GPU since the last [`GpuPresenter::take_gpu_wait`]: the
    /// wait for a free frame slot and a `Present` that blocks on a full queue.
    gpu_wait: Duration,
    /// Poll the frame slot's fence instead of blocking (see [`GpuPresenter::set_spin_wait`]).
    spin_wait: bool,
    profiler: GpuProfiler,
    transients: TransientPool,
    /// The 3D scene renderer (needs `Engine/Shaders/Scene`; see [`GpuPresenter::enable_scene`]).
    scene: Option<SceneRenderer>,
    /// The swapchain is for composition (no window of its own).
    composition: bool,
    /// Where frames go, and the display output (M6.8; SDR by default) with its HDR10 encode.
    target: PresentTarget,
    output: DisplayOutput,
    hdr10: Option<GraphicsPipeline>,
}

impl GpuPresenter {
    /// `overlay_library` is `Engine/Shaders/Overlay`, `font` the overlay text font.
    pub fn new(
        device: Arc<Device>,
        desc: PresenterDesc,
        overlay_library: &ShaderLibrary,
        font: FontAsset,
    ) -> Result<GpuPresenter> {
        let (width, height) = (desc.width.max(1), desc.height.max(1));
        let swapchain = match desc.target {
            PresentTarget::Window { hwnd } => Some(device.create_swapchain(
                hwnd,
                SwapchainDesc {
                    width,
                    height,
                    format: FRAME_FORMAT,
                    buffers: 3,
                },
            )?),
            PresentTarget::Composition => {
                Some(device.create_composition_swapchain(SwapchainDesc {
                    width,
                    height,
                    format: FRAME_FORMAT,
                    buffers: 3,
                })?)
            }
            PresentTarget::Offscreen => None,
        };
        let targets = Targets::create(&device, width, height, HdrOutput::Off)?;
        let slots = vec![0; desc.frames_in_flight.clamp(1, 3) as usize];
        // The visibility path with two-pass occlusion records ~25 passes.
        let profiler = GpuProfiler::new(&device, slots.len(), 64)?;
        let overlay = OverlayRenderer::new(&device, overlay_library, font, FRAME_FORMAT)?;
        let presenter = GpuPresenter {
            device,
            swapchain,
            targets,
            overlay,
            slots,
            size: (width, height),
            vsync: desc.vsync,
            frames: 0,
            occluded: 0,
            gpu_wait: Duration::ZERO,
            spin_wait: false,
            profiler,
            transients: TransientPool::new(),
            scene: None,
            composition: desc.target == PresentTarget::Composition,
            target: desc.target,
            output: DisplayOutput::default(),
            hdr10: None,
        };
        tracing::info!(
            presenter = presenter.name(),
            width,
            height,
            vsync = desc.vsync,
            frames_in_flight = presenter.slots.len(),
            tearing = presenter
                .swapchain
                .as_ref()
                .is_some_and(Swapchain::tearing_supported),
            "presenter ready"
        );
        Ok(presenter)
    }

    /// `d3d12-swapchain` or `d3d12-offscreen`.
    pub fn name(&self) -> &'static str {
        match (&self.swapchain, self.composition) {
            (Some(_), true) => "d3d12-composition",
            (Some(_), false) => "d3d12-swapchain",
            (None, _) => "d3d12-offscreen",
        }
    }

    /// The swapchain (window or composition target), if any.
    pub fn swapchain(&self) -> Option<&Swapchain> {
        self.swapchain.as_ref()
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Frames presented so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Per-pass GPU timings of recent frames (`overlay`, `blit`).
    pub fn gpu_timings(&self) -> Vec<PassTiming> {
        self.profiler.timings()
    }

    /// The GPU pass profiler (e.g. to record every sample for a perf report).
    pub fn profiler_mut(&mut self) -> &mut GpuProfiler {
        &mut self.profiler
    }

    /// Frames the window did not show (hidden, minimized, covered).
    pub fn occluded_frames(&self) -> u64 {
        self.occluded
    }

    /// Waits for a free frame slot by polling its fence (`fe perf`): a thread that blocks for
    /// most of a GPU-bound frame runs its own work more slowly (the OS lowers its core's clock
    /// or moves it to an efficiency core), so blocking would make CPU time per frame grow with
    /// GPU load.
    pub fn set_spin_wait(&mut self, spin: bool) {
        self.spin_wait = spin;
    }

    /// CPU time spent blocked on the GPU since the last call (a frame's CPU time without it is
    /// the CPU's own work, whether or not the GPU is the bottleneck).
    pub fn take_gpu_wait(&mut self) -> Duration {
        std::mem::take(&mut self.gpu_wait)
    }

    /// Rebuilds the overlay pipeline from a reloaded `Engine/Shaders/Overlay`; `Ok(false)` if
    /// unchanged. On error the previous pipeline stays.
    pub fn reload_overlay(&mut self, library: &ShaderLibrary) -> Result<bool> {
        self.overlay.reload(&self.device, library)
    }

    /// Enables 3D scene rendering with `Engine/Shaders/Scene` (uploads the built-in meshes).
    pub fn enable_scene(&mut self, library: &ShaderLibrary) -> Result<()> {
        let mut scene = SceneRenderer::new(
            &self.device,
            library,
            frame_format(self.output.mode),
            self.slots.len(),
        )?;
        scene.set_display(self.output);
        self.scene = Some(scene);
        Ok(())
    }

    /// The display output (M6.8): SDR, or HDR as scRGB (half-float swapchain) or HDR10 (PQ,
    /// Rec. 2020, 10 bits), with paper white and peak luminance. Call before
    /// [`GpuPresenter::enable_scene`]; `overlay_library` rebuilds the overlay (and the HDR10
    /// encode). A composition swapchain stays SDR. Fails if the display cannot present the mode.
    pub fn set_output(
        &mut self,
        output: DisplayOutput,
        overlay_library: &ShaderLibrary,
    ) -> Result<()> {
        if self.scene.is_some() {
            return Err(RhiError::Api {
                call: "set_output",
                code: 0,
                message: "set the display output before enabling the scene".into(),
            });
        }
        let output = DisplayOutput {
            mode: if self.composition {
                HdrOutput::Off
            } else {
                output.mode
            },
            ..output
        };
        self.device.wait_idle(gpu_timeout(&self.device))?;
        if let PresentTarget::Window { hwnd } = self.target {
            let (format, space) = match output.mode {
                HdrOutput::Off => (FRAME_FORMAT, ColorSpace::Srgb),
                HdrOutput::ScRgb => (Format::Rgba16Float, ColorSpace::ScRgb),
                HdrOutput::Hdr10 => (Format::Rgb10A2Unorm, ColorSpace::Hdr10),
            };
            // The old swapchain goes first: a window holds one.
            self.swapchain = None;
            let swapchain = self.device.create_swapchain(
                hwnd,
                SwapchainDesc {
                    width: self.size.0,
                    height: self.size.1,
                    format,
                    buffers: 3,
                },
            )?;
            if let Some(nits) = swapchain.hdr_display() {
                tracing::info!(peak_nits = nits, "display has HDR on");
            }
            swapchain.set_color_space(space)?;
            self.swapchain = Some(swapchain);
        }
        let frame = frame_format(output.mode);
        self.targets = Targets::create(&self.device, self.size.0, self.size.1, output.mode)?;
        self.transients.clear();
        let scale = match output.mode {
            HdrOutput::Off => 0.0,
            _ => output.paper_white / SCRGB_NITS,
        };
        self.overlay
            .set_target(&self.device, overlay_library, frame, scale)?;
        self.hdr10 = match output.mode {
            HdrOutput::Hdr10 => Some(self.device.create_graphics_pipeline(
                &GraphicsPipelineDesc {
                    name: "Engine/Shaders/Overlay:hdr10",
                    shaders: GraphicsShaders::Vertex {
                        vertex: overlay_entry(
                            overlay_library,
                            "fullscreen_vs",
                            ShaderStage::Vertex,
                        )?,
                        pixel: overlay_entry(overlay_library, "hdr10_ps", ShaderStage::Pixel)?,
                    },
                    color_formats: &[Format::Rgb10A2Unorm],
                    blend: fe_rhi::BlendMode::Opaque,
                    cull: fe_rhi::CullMode::None,
                    depth: None,
                },
            )?),
            _ => None,
        };
        self.output = output;
        tracing::info!(
            mode = output.mode.as_str(),
            paper_white = output.paper_white,
            peak = output.peak,
            "display output"
        );
        Ok(())
    }

    /// The display output.
    pub fn output(&self) -> DisplayOutput {
        self.output
    }

    /// Adds the visibility buffer path (`Engine/Shaders/Visibility`) to the enabled scene, or
    /// rebuilds its pipelines from a reloaded library; `Ok(false)` if unchanged or the scene is
    /// not enabled.
    pub fn enable_visibility(&mut self, library: &ShaderLibrary) -> Result<bool> {
        match &mut self.scene {
            Some(scene) => scene.enable_visibility(&self.device, library),
            None => Ok(false),
        }
    }

    /// Chooses how the enabled scene is drawn (see [`crate::scene_gpu::ScenePath`]).
    pub fn set_scene_path(&mut self, path: crate::scene_gpu::ScenePath) -> Result<()> {
        match &mut self.scene {
            Some(scene) => scene.set_path(path),
            None => Ok(()),
        }
    }

    /// The visibility path's debug view (`--vgeo-debug`).
    pub fn set_debug_view(&mut self, view: crate::scene_gpu::DebugView) {
        if let Some(scene) = &mut self.scene {
            scene.set_debug_view(view);
        }
    }

    /// Two-pass HZB occlusion culling in the visibility path (on by default).
    pub fn set_occlusion(&mut self, enabled: bool) {
        if let Some(scene) = &mut self.scene {
            scene.set_occlusion(enabled);
        }
    }

    /// Tests: shade the visibility path in bins even with one material program (see
    /// [`crate::scene_gpu::SceneRenderer::set_force_shading_bins`]).
    pub fn set_force_shading_bins(&mut self, on: bool) {
        if let Some(scene) = &mut self.scene {
            scene.set_force_shading_bins(on);
        }
    }

    /// The virtual geometry LOD threshold in pixels.
    pub fn set_lod_threshold(&mut self, pixels: f32) {
        if let Some(scene) = &mut self.scene {
            scene.set_lod_threshold(pixels);
        }
    }

    /// Physical shadow pages (see [`crate::scene_gpu::SceneRenderer::set_shadow_pool`]).
    pub fn set_shadow_pool(&mut self, pages: u32) {
        if let Some(scene) = &mut self.scene {
            scene.set_shadow_pool(pages);
        }
    }

    /// The GPU page pool budget for streamed virtual geometry pages, in bytes (see
    /// [`crate::scene_gpu::SceneRenderer::set_page_pool`]).
    pub fn set_page_pool(&mut self, bytes: u64) {
        if let Some(scene) = &mut self.scene {
            scene.set_page_pool(bytes);
        }
    }

    /// The physical cache budget of each virtual texture format, in bytes (see
    /// [`crate::scene_gpu::SceneRenderer::set_vt_cache`]).
    pub fn set_vt_cache(&mut self, bytes: u64) {
        if let Some(scene) = &mut self.scene {
            scene.set_vt_cache(bytes);
        }
    }

    /// Adds virtual shadow maps for the sun (see
    /// [`crate::scene_gpu::SceneRenderer::enable_shadows`]); `Ok(false)` if unchanged.
    pub fn enable_shadows(&mut self, library: &ShaderLibrary) -> Result<bool> {
        match &mut self.scene {
            Some(scene) => scene.enable_shadows(&self.device, library),
            None => Ok(false),
        }
    }

    /// Adds the compose kernel for composed stacks (see
    /// [`crate::scene_gpu::SceneRenderer::enable_compose`]); `Ok(false)` if unchanged or there
    /// is no scene renderer.
    pub fn enable_compose(&mut self, library: &ShaderLibrary) -> Result<bool> {
        match &mut self.scene {
            Some(scene) => scene.enable_compose(&self.device, library),
            None => Ok(false),
        }
    }

    /// Adds debug lines (see [`crate::scene_gpu::SceneRenderer::enable_debug_lines`]);
    /// `Ok(false)` if unchanged or there is no scene renderer.
    pub fn enable_debug_lines(&mut self, library: &ShaderLibrary) -> Result<bool> {
        match &mut self.scene {
            Some(scene) => scene.enable_debug_lines(&self.device, library),
            None => Ok(false),
        }
    }

    /// Adds tools' selection: picking and outlines (see
    /// [`crate::scene_gpu::SceneRenderer::enable_selection`]); `Ok(false)` if unchanged.
    pub fn enable_selection(&mut self, library: &ShaderLibrary) -> Result<bool> {
        match &mut self.scene {
            Some(scene) => scene.enable_selection(&self.device, library),
            None => Ok(false),
        }
    }

    /// Asks what is at `pixel` in the next frame, answered with `tag` (see
    /// [`crate::scene_gpu::SceneRenderer::request_pick`]).
    pub fn request_pick(&mut self, pixel: (u32, u32), tag: u32) {
        if let Some(scene) = &mut self.scene {
            scene.request_pick(pixel, tag);
        }
    }

    /// The picks answered since the last call.
    pub fn take_picks(&mut self) -> Vec<crate::scene_gpu::Picked> {
        self.scene
            .as_mut()
            .map_or_else(Vec::new, |s| s.take_picks())
    }

    /// Whether a pick waits for its answer (frames must keep coming).
    pub fn pick_pending(&self) -> bool {
        self.scene.as_ref().is_some_and(|s| s.pick_pending())
    }

    /// Sun shadows on or off (on by default once enabled).
    pub fn set_shadows(&mut self, enabled: bool) {
        if let Some(scene) = &mut self.scene {
            scene.set_shadows(enabled);
        }
    }

    /// Soft shadows on or off (see [`crate::scene_gpu::SceneRenderer::set_soft_shadows`]).
    pub fn set_soft_shadows(&mut self, enabled: bool) {
        if let Some(scene) = &mut self.scene {
            scene.set_soft_shadows(enabled);
        }
    }

    /// Contact shadows on or off (see
    /// [`crate::scene_gpu::SceneRenderer::set_contact_shadows`]).
    pub fn set_contact_shadows(&mut self, enabled: bool) {
        if let Some(scene) = &mut self.scene {
            scene.set_contact_shadows(enabled);
        }
    }

    /// Shadow page caching on or off (see
    /// [`crate::scene_gpu::SceneRenderer::set_shadow_cache`]).
    pub fn set_shadow_cache(&mut self, enabled: bool) {
        if let Some(scene) = &mut self.scene {
            scene.set_shadow_cache(enabled);
        }
    }

    /// Temporal antialiasing (see [`crate::scene_gpu::SceneRenderer::set_taa`]).
    pub fn set_taa(&mut self, enabled: bool) {
        if let Some(scene) = &mut self.scene {
            scene.set_taa(enabled);
        }
    }

    /// Ray tracing the scene (see [`crate::scene_gpu::SceneRenderer::set_ray_tracing`]).
    pub fn set_ray_tracing(&mut self, enabled: bool) {
        if let Some(scene) = &mut self.scene {
            scene.set_ray_tracing(enabled);
        }
    }

    /// The BLAS memory budget (see [`crate::scene_gpu::SceneRenderer::set_rt_blas_budget`]).
    pub fn set_rt_blas_budget(&mut self, bytes: u64) {
        if let Some(scene) = &mut self.scene {
            scene.set_rt_blas_budget(bytes);
        }
    }

    /// The TLAS instance budget (see
    /// [`crate::scene_gpu::SceneRenderer::set_rt_instance_budget`]).
    pub fn set_rt_instance_budget(&mut self, instances: u32) {
        if let Some(scene) = &mut self.scene {
            scene.set_rt_instance_budget(instances);
        }
    }

    /// Hit shading's local light budget (see
    /// [`crate::scene_gpu::SceneRenderer::set_rt_light_budget`]).
    pub fn set_rt_light_budget(&mut self, lights: u32) {
        if let Some(scene) = &mut self.scene {
            scene.set_rt_light_budget(lights);
        }
    }

    /// Probe GI's settings, or `None` for off (see
    /// [`crate::scene_gpu::SceneRenderer::set_gi`]).
    pub fn set_gi(&mut self, settings: Option<crate::gi::GiSettings>) {
        if let Some(scene) = &mut self.scene {
            scene.set_gi(settings);
        }
    }

    /// The world radiance cache's settings (GI v2 step 1), or `None` for off (see
    /// [`crate::scene_gpu::SceneRenderer::set_radiance_cache`]).
    pub fn set_radiance_cache(&mut self, settings: Option<crate::radiance_cache::CacheSettings>) {
        if let Some(scene) = &mut self.scene {
            scene.set_radiance_cache(settings);
        }
    }

    /// The screen probes' settings (GI v2 step 2), or `None` for off (see
    /// [`crate::scene_gpu::SceneRenderer::set_screen_probes`]).
    pub fn set_screen_probes(
        &mut self,
        settings: Option<crate::screen_probes::ScreenProbeSettings>,
    ) {
        if let Some(scene) = &mut self.scene {
            scene.set_screen_probes(settings);
        }
    }

    /// The temporal instability metric on or off (see
    /// [`crate::scene_gpu::SceneRenderer::set_stability_metric`]).
    pub fn set_stability_metric(&mut self, on: bool) {
        if let Some(scene) = &mut self.scene {
            scene.set_stability_metric(on);
        }
    }

    /// The frames the instability metric measured since the last call (see
    /// [`crate::scene_gpu::SceneRenderer::take_stability`]).
    pub fn take_stability(&mut self) -> Vec<crate::scene_gpu::StabilitySample> {
        self.scene
            .as_mut()
            .map(|s| s.take_stability())
            .unwrap_or_default()
    }

    /// Holds probe GI's light as it is (see [`crate::scene_gpu::SceneRenderer::hold_gi`]).
    pub fn hold_gi(&mut self, hold: bool) {
        if let Some(scene) = &mut self.scene {
            scene.hold_gi(hold);
        }
    }

    /// RT reflections' settings, or `None` for off (see
    /// [`crate::scene_gpu::SceneRenderer::set_reflections`]).
    pub fn set_reflections(&mut self, settings: Option<crate::reflections::ReflectionSettings>) {
        if let Some(scene) = &mut self.scene {
            scene.set_reflections(settings);
        }
    }

    /// Volumetric fog's settings, or `None` for the height fog alone (see
    /// [`crate::scene_gpu::SceneRenderer::set_volumetric_fog`]).
    pub fn set_volumetric_fog(&mut self, settings: Option<crate::fog::VolumetricFogSettings>) {
        if let Some(scene) = &mut self.scene {
            scene.set_volumetric_fog(settings);
        }
    }

    /// GTAO's settings, or `None` for off (see
    /// [`crate::scene_gpu::SceneRenderer::set_gtao`]).
    pub fn set_gtao(&mut self, settings: Option<crate::gtao::GtaoSettings>) {
        if let Some(scene) = &mut self.scene {
            scene.set_gtao(settings);
        }
    }

    /// Updates of the probes since they last started over (see
    /// [`crate::scene_gpu::SceneRenderer::gi_updates`]).
    pub fn gi_updates(&self) -> u32 {
        self.scene.as_ref().map_or(0, |s| s.gi_updates())
    }

    /// The reference path tracer's settings (see
    /// [`crate::scene_gpu::SceneRenderer::set_scene_reference`]).
    pub fn set_scene_reference(&mut self, settings: crate::scene_gpu::SceneReference) {
        if let Some(scene) = &mut self.scene {
            scene.set_scene_reference(settings);
        }
    }

    /// Samples per pixel the reference has accumulated (see
    /// [`crate::scene_gpu::SceneRenderer::reference_samples`]).
    pub fn reference_samples(&self) -> u32 {
        self.scene.as_ref().map_or(0, |s| s.reference_samples())
    }

    /// The render scale TAA upscales from (see
    /// [`crate::scene_gpu::SceneRenderer::set_render_scale`]).
    pub fn set_render_scale(&mut self, scale: f32) {
        if let Some(scene) = &mut self.scene {
            scene.set_render_scale(scale);
        }
    }

    /// The resolve pass's tone curve (see
    /// [`crate::scene_gpu::SceneRenderer::set_tonemapper`]).
    pub fn set_tonemapper(&mut self, tonemapper: crate::exposure::Tonemapper) {
        if let Some(scene) = &mut self.scene {
            scene.set_tonemapper(tonemapper);
        }
    }

    /// Multiple-scattering energy compensation in shading (see
    /// [`crate::scene_gpu::SceneRenderer::set_energy_compensation`]).
    pub fn set_energy_compensation(&mut self, enabled: bool) {
        if let Some(scene) = &mut self.scene {
            scene.set_energy_compensation(enabled);
        }
    }

    /// The visibility path's software raster threshold in pixels (0: off; see
    /// [`crate::scene_gpu::SceneRenderer::set_software_raster`]).
    pub fn set_software_raster(&mut self, pixels: f32) {
        if let Some(scene) = &mut self.scene {
            scene.set_software_raster(pixels);
        }
    }

    /// Tests: read back the visible cluster list of every frame (see
    /// [`crate::scene_gpu::SceneRenderer::visible_clusters`]).
    pub fn capture_scene_clusters(&mut self, max_clusters: u32) -> Result<()> {
        match &mut self.scene {
            Some(scene) => scene.capture_clusters(&self.device, max_clusters),
            None => Ok(()),
        }
    }

    /// Whether [`GpuPresenter::enable_scene`] succeeded.
    pub fn scene_enabled(&self) -> bool {
        self.scene.is_some()
    }

    /// Rebuilds the scene pipelines from a reloaded `Engine/Shaders/Scene`; `Ok(false)` if
    /// unchanged or the scene is not enabled.
    pub fn reload_scene(&mut self, library: &ShaderLibrary) -> Result<bool> {
        match &mut self.scene {
            Some(scene) => scene.reload(&self.device, library),
            None => Ok(false),
        }
    }

    /// The scene renderer (tests, stats), if enabled.
    pub fn scene_renderer(&self) -> Option<&SceneRenderer> {
        self.scene.as_ref()
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.device.wait_idle(gpu_timeout(&self.device))?;
        if let Some(swapchain) = &mut self.swapchain {
            swapchain.resize(&self.device, width, height)?;
        }
        // The old frame texture is released once the GPU is done (deferred destruction).
        self.targets = Targets::create(&self.device, width, height, self.output.mode)?;
        self.transients.clear();
        self.size = (width, height);
        tracing::debug!(width, height, "presenter resized");
        Ok(())
    }

    /// Renders and presents one frame at `size` (the surface's client size). A zero-sized
    /// surface (minimized window) skips the frame.
    pub fn present(&mut self, list: &DrawList, size: (u32, u32)) -> Result<()> {
        self.present_scene(list, None, size)
    }

    /// [`GpuPresenter::present`] with a 3D scene under the overlay (if the scene is active and
    /// scene rendering is enabled).
    pub fn present_scene(
        &mut self,
        list: &DrawList,
        scene: Option<&mut Scene>,
        size: (u32, u32),
    ) -> Result<()> {
        fe_core::profile_scope!("gpu present");
        if size.0 == 0 || size.1 == 0 {
            return Ok(());
        }
        if size != self.size {
            self.resize(size.0, size.1)?;
        }
        let slot = (self.frames % self.slots.len() as u64) as usize;
        let waiting = Instant::now();
        let timeout = gpu_timeout(&self.device);
        if self.spin_wait {
            self.device
                .wait_spinning(QueueKind::Graphics, self.slots[slot], timeout)?;
        } else {
            self.device
                .wait(QueueKind::Graphics, self.slots[slot], timeout)?;
        }
        self.gpu_wait += waiting.elapsed();
        let label = scene.as_ref().and_then(|s| s.frame_label);
        self.profiler.begin_frame(slot, label);

        let mut cmd = self.device.command_list(QueueKind::Graphics)?;
        let executed = self.record_frame(&mut cmd, list, scene, slot, true, false)?;
        self.profiler.end_frame(&mut cmd);
        let fence = self.device.submit(cmd)?;
        drop(executed);
        self.slots[slot] = fence;
        self.overlay.submitted(fence);
        if let Some(scene) = &mut self.scene {
            scene.submitted(fence);
        }

        if let Some(swapchain) = &self.swapchain {
            let presenting = Instant::now();
            let status = swapchain.present(&self.device, self.vsync)?;
            self.gpu_wait += presenting.elapsed();
            if status == PresentStatus::Occluded {
                self.occluded += 1;
                fe_core::stat_add!("render.occluded", 1);
            }
        }
        self.frames += 1;
        fe_core::stat_add!("render.frames", 1);
        self.device.collect_retired();
        Ok(())
    }

    /// Records the frame's render graph into `cmd` (timed by the profiler if `profile`).
    fn record_frame(
        &mut self,
        cmd: &mut CommandList,
        list: &DrawList,
        scene: Option<&mut Scene>,
        slot: usize,
        profile: bool,
        capture: bool,
    ) -> Result<Executed> {
        let size = self.size;
        let GpuPresenter {
            device,
            swapchain,
            targets: t,
            overlay,
            profiler,
            transients,
            scene: scene_renderer,
            hdr10,
            ..
        } = self;
        // The scene's uploads happen before the graph borrows the renderer.
        let scene_frame = match (scene_renderer.as_mut(), scene) {
            (Some(renderer), Some(scene)) if scene.is_active() => {
                Some(renderer.prepare(device, scene, size, slot)?)
            }
            _ => None,
        };
        let mut graph = RenderGraph::new();
        let frame = graph.import_texture(
            "frame",
            &t.frame,
            Some(&t.frame_rtv),
            t.frame_layout,
            TextureLayout::CopySource,
        );
        let device_ref: &Device = device;
        let background = scene_frame.is_none();
        if let (Some(renderer), Some(data)) = (scene_renderer.as_mut(), scene_frame) {
            renderer.add_passes(&mut graph, frame, size, data, slot);
        }
        graph
            .add_pass("overlay")
            .texture(frame, TextureUse::RenderTarget)
            .execute(move |ctx| {
                overlay.record(device_ref, ctx.cmd, list, ctx.res.rtv(frame), background)
            });
        // HDR10 (M6.8): the scRGB frame PQ-encoded into the swapchain's format.
        let mut shown = frame;
        if let (Some(target), Some(pipeline)) = (t.hdr10.as_mut(), hdr10.as_ref()) {
            let from = std::mem::replace(&mut target.layout, TextureLayout::CopySource);
            let encoded = graph.import_texture(
                "hdr output",
                &target.texture,
                Some(&target.rtv),
                from,
                TextureLayout::CopySource,
            );
            graph
                .add_pass("hdr-encode")
                .texture(frame, TextureUse::Sampled)
                .texture(encoded, TextureUse::RenderTarget)
                .execute(move |ctx| {
                    ctx.cmd.begin_render(&[ctx.res.rtv(encoded)], None);
                    ctx.cmd.set_graphics_pipeline(pipeline);
                    ctx.cmd
                        .set_constants(&crate::types::OverlayParams {
                            atlas: ctx.res.srv(frame),
                            ..crate::types::OverlayParams::default()
                        })
                        .map_err(|e| RhiError::Api {
                            call: "hdr-encode",
                            code: 0,
                            message: e.0,
                        })?;
                    ctx.cmd.draw(3, 1);
                    Ok(())
                });
            shown = encoded;
        }
        if let Some(swapchain) = swapchain.as_ref() {
            let back = graph.import_texture(
                "backbuffer",
                swapchain.current(),
                None,
                TextureLayout::Present,
                TextureLayout::Present,
            );
            graph
                .add_pass("blit")
                .texture(shown, TextureUse::CopySource)
                .texture(back, TextureUse::CopyDest)
                .execute(move |ctx| {
                    ctx.cmd
                        .copy_texture(ctx.res.texture(back), ctx.res.texture(shown));
                    Ok(())
                });
        }
        let executed = graph.execute(
            device,
            cmd,
            transients,
            profile.then_some(profiler),
            capture,
        )?;
        t.frame_layout = TextureLayout::CopySource;
        Ok(executed)
    }

    /// Native GPU capture (D-025) of `list` (normally the last presented draw list): records
    /// the frame again with every graph resource read back after its last use, waits for the
    /// GPU, and writes `manifest.json` plus one file per resource into `dir`. Nothing is
    /// presented, and GPU timings are not affected.
    pub fn capture_gpu_frame(
        &mut self,
        list: &DrawList,
        scene: Option<&mut Scene>,
        dir: &Path,
    ) -> Result<CaptureReport> {
        fe_core::profile_scope!("gpu frame capture");
        // Every frame slot is free (the scene reads its slot's statistics).
        self.device.wait_idle(gpu_timeout(&self.device))?;
        let slot = (self.frames % self.slots.len() as u64) as usize;
        let mut cmd = self.device.command_list(QueueKind::Graphics)?;
        let executed = self.record_frame(&mut cmd, list, scene, slot, false, true)?;
        let fence = self.device.submit(cmd)?;
        self.overlay.submitted(fence);
        if let Some(scene) = &mut self.scene {
            scene.submitted(fence);
        }
        self.device
            .wait(QueueKind::Graphics, fence, gpu_timeout(&self.device))?;
        let info = self.device.info();
        let frame = serde_json::json!({
            "presenter": self.name(),
            "frames_presented": self.frames,
            "width": self.size.0,
            "height": self.size.1,
            "adapter": info.name,
            "validation": self.device.validation(),
        });
        let pending = executed.capture.expect("capture requested");
        let report = pending.write(dir, frame).map_err(|e| RhiError::Api {
            call: "write GPU capture",
            code: 0,
            message: format!("{}: {e}", dir.display()),
        })?;
        tracing::info!(dir = %dir.display(), files = report.files.len(), "GPU frame captured");
        Ok(report)
    }

    /// The last presented frame, read back from the GPU (`None` before the first frame).
    pub fn capture(&mut self) -> Result<Option<Image>> {
        if self.frames == 0 {
            return Ok(None);
        }
        fe_core::profile_scope!("gpu capture");
        let t = &mut self.targets;
        if t.readback.is_none() {
            t.readback = Some(self.device.create_buffer(
                t.footprint.total_bytes,
                MemoryKind::Readback,
                "fe.frame.readback",
            )?);
        }
        let readback = t.readback.as_ref().expect("created above");
        let mut cmd = self.device.command_list(QueueKind::Graphics)?;
        debug_assert_eq!(t.frame_layout, TextureLayout::CopySource);
        cmd.copy_texture_to_buffer(&t.frame, readback, &t.footprint);
        let done = self.device.submit(cmd)?;
        self.device
            .wait(QueueKind::Graphics, done, gpu_timeout(&self.device))?;

        let (width, height) = self.size;
        let bytes = readback.readback();
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        // HDR frames (scRGB half floats) come back as SDR: paper white to 1, sRGB-encoded.
        let to_sdr = SCRGB_NITS / self.output.paper_white.max(1.0);
        for y in 0..height as usize {
            let row =
                &bytes[y * t.footprint.row_pitch as usize..][..t.footprint.row_bytes as usize];
            if self.output.mode == HdrOutput::Off {
                for bgra in row.as_chunks::<4>().0 {
                    rgba.extend_from_slice(&[bgra[2], bgra[1], bgra[0], 255]);
                }
            } else {
                for texel in row.as_chunks::<8>().0 {
                    let channel = |k: usize| {
                        let v = fe_platform::exr::f16_to_f32(u16::from_le_bytes([
                            texel[k * 2],
                            texel[k * 2 + 1],
                        ]));
                        fe_platform::draw::linear_to_srgb8(v * to_sdr)
                    };
                    rgba.extend_from_slice(&[channel(0), channel(1), channel(2), 255]);
                }
            }
        }
        Ok(Some(Image {
            width,
            height,
            rgba,
        }))
    }
}

impl Drop for GpuPresenter {
    fn drop(&mut self) {
        // Resources (and the swapchain) must outlive the GPU work that uses them.
        if let Err(e) = self.device.wait_idle(gpu_timeout(&self.device)) {
            tracing::warn!("GPU did not go idle before the presenter shut down: {e}");
        }
    }
}
