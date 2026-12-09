//! Choosing how frames reach the screen (M2.2).
//!
//! - **GPU** (a device exists): [`fe_render::GpuPresenter`] — a D3D12 swapchain for windows,
//!   an offscreen target for headless runs with `--gpu`. Screenshots are GPU readbacks.
//! - **Software** (`--gpu none`, headless without a GPU): the surface's own CPU/GDI presenter,
//!   kept for simulation-only runs, servers and machines without a usable GPU.

use fe_platform::{DrawList, Image, Surface, WindowMode};
use fe_render::scene::Scene;

use crate::RunError;
use crate::args::LaunchArgs;
use crate::gpu::Gpu;

/// The run's presenter.
#[derive(Debug)]
pub(crate) enum Presenter {
    Software,
    #[cfg(windows)]
    Gpu(Box<fe_render::GpuPresenter>),
}

/// Vsync default: on for windows someone looks at; off where nobody does (tests).
fn vsync(args: &LaunchArgs) -> bool {
    args.vsync
        .unwrap_or(!args.headless && args.window != WindowMode::Hidden)
}

/// Command-line choices for the 3D scene (`--scene-path`, `--vgeo-debug`, `--occlusion`,
/// `--software-raster`, `--lod-threshold`); `None` keeps the renderer's default.
#[derive(Debug, Clone, Copy, Default)]
#[cfg_attr(not(windows), allow(dead_code, reason = "GPU presenter only"))]
pub(crate) struct SceneOptions<'a> {
    pub path: Option<&'a str>,
    pub debug_view: Option<&'a str>,
    pub occlusion: Option<bool>,
    pub software_raster: Option<bool>,
    pub lod_threshold: Option<f32>,
    pub page_pool_mib: Option<u32>,
    /// `--shadow-pool` (MiB of shadow pages, 64 KiB each).
    pub shadow_pool_mib: Option<u32>,
    pub vt_cache_mib: Option<u32>,
    /// `Engine/Shaders/Shadows` (sun shadows, M6.4) and `--shadows`.
    pub shadows_library: Option<&'a fe_asset::shader::ShaderLibrary>,
    pub shadows: Option<bool>,
    /// `--shadow-cache` (M6.5).
    pub shadow_cache: Option<bool>,
    /// `--soft-shadows`, `--contact-shadows` (M6.6).
    pub soft_shadows: Option<bool>,
    pub contact_shadows: Option<bool>,
    /// `--tonemap` (M6.8): the game's default is AgX.
    pub tonemap: Option<&'a str>,
    /// `--taa` (the game's default is on) and `--render-scale` (M6.8).
    pub taa: Option<bool>,
    pub render_scale: Option<f32>,
    /// `--ray-tracing` (M7.1; off by default).
    pub ray_tracing: Option<bool>,
    /// `--gi` with `--gi-spacing` and `--gi-rays` (M7.3; off by default).
    pub gi: Option<fe_render::gi::GiSettings>,
    /// `--gi-cache` (GI v2 step 1): the world radiance cache's settings, lighting shading in
    /// place of the probes (off by default).
    pub radiance_cache: Option<fe_render::radiance_cache::CacheSettings>,
    /// `--gi-screen-probes` (GI v2 step 2): the screen probes' settings, on top of the cache
    /// (off by default).
    pub screen_probes: Option<fe_render::screen_probes::ScreenProbeSettings>,
    /// `--ao` (M7.6): GTAO's settings (on with probe GI by default).
    pub ao: Option<fe_render::gtao::GtaoSettings>,
    /// `--reflections` (M7.7): RT reflections' settings (on with probe GI by default).
    pub reflections: Option<fe_render::reflections::ReflectionSettings>,
    /// `--volumetric-fog` (M7.8): volumetric fog's settings (on with probe GI by default).
    pub volumetric_fog: Option<fe_render::fog::VolumetricFogSettings>,
}

/// Consecutive settled frames [`Presenter::settle_streaming`] waits for (the page requests
/// read back lag the frame that made them).
pub(crate) const SETTLED_FRAMES: u32 = 4;

impl Presenter {
    /// The GPU presenter needs the overlay shader library and font (engine content); without
    /// a GPU, or if they are missing (minimal test content), the software presenter is used.
    pub(crate) fn create(
        gpu: Option<&Gpu>,
        surface: &dyn Surface,
        args: &LaunchArgs,
        overlay: Option<(&fe_asset::shader::ShaderLibrary, fe_asset::font::FontAsset)>,
    ) -> Result<Presenter, RunError> {
        let Some(gpu) = gpu else {
            tracing::info!(presenter = "software", "presenter ready");
            return Ok(Presenter::Software);
        };
        #[cfg(windows)]
        {
            let Some((library, font)) = overlay else {
                tracing::warn!(
                    "overlay shader or font not in the content; using the software presenter"
                );
                tracing::info!(presenter = "software", "presenter ready");
                return Ok(Presenter::Software);
            };
            let target = match surface.raw_handle() {
                fe_platform::RawSurfaceHandle::Win32 { hwnd, .. } => {
                    fe_render::PresentTarget::Window { hwnd }
                }
                fe_platform::RawSurfaceHandle::None => fe_render::PresentTarget::Offscreen,
            };
            let (width, height) = surface.client_size();
            let mut presenter = fe_render::GpuPresenter::new(
                std::sync::Arc::clone(gpu.device()),
                fe_render::PresenterDesc {
                    target,
                    width,
                    height,
                    vsync: vsync(args),
                    frames_in_flight: 2,
                },
                library,
                font,
            )
            .map_err(|e| RunError::Gpu(e.to_string()))?;
            presenter.set_spin_wait(args.wait_spin);
            // HDR output (M6.8): `--hdr`, falling back to SDR if the display cannot show it.
            if let Some(mode) = args.hdr.as_deref() {
                let defaults = fe_render::exposure::DisplayOutput::default();
                let output = fe_render::exposure::DisplayOutput {
                    mode: mode.parse().map_err(RunError::Environment)?,
                    paper_white: args.paper_white.unwrap_or(defaults.paper_white),
                    peak: args.peak_nits.unwrap_or(defaults.peak),
                };
                if let Err(e) = presenter.set_output(output, library) {
                    tracing::error!("HDR output unavailable, using SDR: {e}");
                    presenter
                        .set_output(defaults, library)
                        .map_err(|e| RunError::Gpu(e.to_string()))?;
                }
            }
            Ok(Presenter::Gpu(Box::new(presenter)))
        }
        #[cfg(not(windows))]
        {
            let _ = (gpu, surface, args, overlay);
            Err(RunError::Gpu(
                "no GPU presenter on this platform yet".to_owned(),
            ))
        }
    }

    /// `software`, `d3d12-swapchain` or `d3d12-offscreen`.
    #[cfg_attr(
        not(feature = "automation"),
        allow(dead_code, reason = "automation only")
    )]
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Presenter::Software => "software",
            #[cfg(windows)]
            Presenter::Gpu(p) => p.name(),
        }
    }

    /// Presents one frame: `scene` (if active and supported) under `list`. A GPU failure
    /// (device removed, hang) ends the run.
    pub(crate) fn present(
        &mut self,
        surface: &mut dyn Surface,
        list: &DrawList,
        scene: &mut Scene,
    ) -> Result<(), RunError> {
        match self {
            Presenter::Software => {
                surface.present(list);
                Ok(())
            }
            #[cfg(windows)]
            Presenter::Gpu(p) => p
                .present_scene(list, Some(scene), surface.client_size())
                .map_err(|e| {
                    fe_platform::crash::set_context("gpu_error", e.to_string());
                    RunError::Gpu(e.to_string())
                }),
        }
    }

    /// Enables 3D rendering with `Engine/Shaders/Scene` on the GPU presenter. Without it (no
    /// GPU, or the library is missing) an active scene is not drawn, with a warning.
    pub(crate) fn enable_scene(
        &mut self,
        library: Option<&fe_asset::shader::ShaderLibrary>,
        scene_active: bool,
    ) {
        match (&mut *self, library) {
            #[cfg(windows)]
            (Presenter::Gpu(p), Some(library)) => match p.enable_scene(library) {
                Ok(()) => tracing::info!("scene rendering enabled"),
                Err(e) => tracing::error!("scene rendering unavailable: {e}"),
            },
            _ if scene_active => tracing::warn!(
                "the map has a 3D scene, but this presenter cannot draw it (needs --gpu and \
                 Engine/Shaders/Scene)"
            ),
            _ => {}
        }
    }

    /// Adds the visibility buffer path and chooses the scene path (`--scene-path`, default
    /// visibility when `Engine/Shaders/Visibility` is there, forward otherwise).
    #[cfg_attr(not(windows), allow(dead_code, reason = "GPU presenter only"))]
    pub(crate) fn configure_scene(
        &mut self,
        visibility: Option<&fe_asset::shader::ShaderLibrary>,
        options: SceneOptions<'_>,
    ) -> Result<(), RunError> {
        let SceneOptions {
            path: requested,
            debug_view,
            occlusion,
            software_raster,
            lod_threshold,
            page_pool_mib,
            shadow_pool_mib,
            vt_cache_mib,
            shadows_library,
            shadows,
            shadow_cache,
            soft_shadows,
            contact_shadows,
            tonemap,
            taa,
            render_scale,
            ray_tracing,
            gi,
            radiance_cache,
            screen_probes,
            ao,
            reflections,
            volumetric_fog,
        } = options;
        #[cfg(windows)]
        if let Presenter::Gpu(p) = self {
            use fe_render::scene_gpu::ScenePath;
            if !p.scene_enabled() {
                return Ok(());
            }
            if let Some(library) = visibility
                && let Err(e) = p.enable_visibility(library)
            {
                tracing::error!("visibility buffer path unavailable: {e}");
            }
            if let Some(library) = shadows_library
                && let Err(e) = p.enable_shadows(library)
            {
                tracing::error!("sun shadows unavailable: {e}");
            }
            if let Some(enabled) = shadows {
                p.set_shadows(enabled);
                tracing::info!(enabled, "sun shadows");
            }
            if let Some(enabled) = shadow_cache {
                p.set_shadow_cache(enabled);
                tracing::info!(enabled, "shadow page cache");
            }
            if let Some(enabled) = soft_shadows {
                p.set_soft_shadows(enabled);
                tracing::info!(enabled, "soft shadows");
            }
            if let Some(enabled) = contact_shadows {
                p.set_contact_shadows(enabled);
                tracing::info!(enabled, "contact shadows");
            }
            let tonemapper = tonemap
                .unwrap_or("agx")
                .parse::<fe_render::exposure::Tonemapper>()
                .map_err(RunError::Environment)?;
            p.set_tonemapper(tonemapper);
            tracing::info!(tonemapper = tonemapper.as_str(), "tonemapper");
            if let Some(enabled) = ray_tracing {
                p.set_ray_tracing(enabled);
                tracing::info!(enabled, "ray tracing");
            }
            if let Some(settings) = gi {
                p.set_gi(Some(settings));
                tracing::info!(
                    probes = ?settings.probes,
                    spacing = settings.spacing,
                    rays = settings.rays,
                    "probe gi"
                );
            }
            p.set_radiance_cache(radiance_cache);
            if let Some(settings) = radiance_cache {
                tracing::info!(
                    slots = settings.slots(),
                    cell = settings.cell,
                    near = settings.near,
                    "world radiance cache"
                );
            }
            p.set_screen_probes(screen_probes);
            if screen_probes.is_some() {
                tracing::info!("screen probes");
            }
            p.set_gtao(ao);
            p.set_reflections(reflections);
            p.set_volumetric_fog(volumetric_fog);
            if let Some(settings) = volumetric_fog {
                tracing::info!(distance = settings.distance, "volumetric fog");
            }
            if let Some(settings) = reflections {
                tracing::info!(max_roughness = settings.max_roughness, "rt reflections");
            }
            if let Some(settings) = ao {
                tracing::info!(radius = settings.radius, "gtao");
            }
            let taa = taa.unwrap_or(true);
            p.set_taa(taa);
            if let Some(scale) = render_scale {
                p.set_render_scale(scale);
            }
            tracing::info!(
                enabled = taa,
                render_scale = render_scale.unwrap_or(1.0),
                "taa"
            );
            let path = match requested {
                Some(text) => text.parse::<ScenePath>().map_err(RunError::Environment)?,
                None if visibility.is_some() => ScenePath::Visibility,
                None => ScenePath::Forward,
            };
            let path = match p.set_scene_path(path) {
                Ok(()) => path,
                Err(e) if requested.is_some() => return Err(RunError::Gpu(e.to_string())),
                Err(_) => ScenePath::Forward,
            };
            // Smoke tests check this line.
            tracing::info!(path = path.as_str(), "scene path");
            if let Some(enabled) = occlusion {
                p.set_occlusion(enabled);
                tracing::info!(enabled, "visibility occlusion culling");
            }
            if let Some(enabled) = software_raster {
                p.set_software_raster(if enabled {
                    fe_render::scene_gpu::DEFAULT_SOFTWARE_RASTER
                } else {
                    0.0
                });
                tracing::info!(enabled, "visibility software raster");
            }
            if let Some(pixels) = lod_threshold {
                p.set_lod_threshold(pixels);
                tracing::info!(pixels, "virtual geometry LOD threshold");
            }
            if let Some(mib) = page_pool_mib {
                p.set_page_pool(u64::from(mib) << 20);
                tracing::info!(mib, "virtual geometry page pool");
            }
            if let Some(mib) = shadow_pool_mib {
                p.set_shadow_pool(mib.saturating_mul(16));
                tracing::info!(mib, "shadow page pool");
            }
            if let Some(mib) = vt_cache_mib {
                p.set_vt_cache(u64::from(mib) << 20);
                tracing::info!(mib, "virtual texture cache per format");
            }
            if let Some(text) = debug_view {
                let view = text
                    .parse::<fe_render::scene_gpu::DebugView>()
                    .map_err(RunError::Environment)?;
                p.set_debug_view(view);
                tracing::info!(view = text, "visibility debug view");
            }
        }
        #[cfg(not(windows))]
        let _ = (
            visibility,
            requested,
            debug_view,
            occlusion,
            software_raster,
            lod_threshold,
            page_pool_mib,
            shadow_pool_mib,
            vt_cache_mib,
            shadows_library,
            shadows,
            shadow_cache,
            soft_shadows,
            contact_shadows,
        );
        Ok(())
    }

    /// Rebuilds the shadow pipelines after `Engine/Shaders/Shadows` was hot reloaded.
    #[cfg_attr(not(windows), allow(dead_code, reason = "GPU presenter only"))]
    pub(crate) fn reload_shadows(&mut self, library: &fe_asset::shader::ShaderLibrary) {
        #[cfg(windows)]
        if let Presenter::Gpu(p) = self {
            match p.enable_shadows(library) {
                Ok(true) => tracing::info!(
                    library = fe_render::scene_gpu::SHADOWS_LIBRARY,
                    count = 1,
                    "pipelines rebuilt"
                ),
                Ok(false) => {}
                Err(e) => tracing::error!(
                    "shadow pipeline rebuild failed, keeping the previous pipelines: {e}"
                ),
            }
        }
        #[cfg(not(windows))]
        let _ = library;
    }

    /// Adds the compose kernel from `Engine/Shaders/Compose` (composed material stacks, D-031
    /// slice 4), or rebuilds it after it was hot reloaded. Without the library composed stacks
    /// draw nothing.
    #[cfg_attr(not(windows), allow(dead_code, reason = "GPU presenter only"))]
    pub(crate) fn enable_compose(&mut self, library: Option<&fe_asset::shader::ShaderLibrary>) {
        #[cfg(windows)]
        if let (Presenter::Gpu(p), Some(library)) = (&mut *self, library) {
            match p.enable_compose(library) {
                Ok(true) => tracing::debug!(
                    library = fe_render::scene_gpu::COMPOSE_LIBRARY,
                    "compose pipeline built"
                ),
                Ok(false) => {}
                Err(e) => tracing::error!("composed material stacks unavailable: {e}"),
            }
        }
        #[cfg(not(windows))]
        let _ = library;
    }

    /// Adds debug lines ([`fe_render::debug`]) from `Engine/Shaders/Debug`, or rebuilds them
    /// after it was hot reloaded. Without the library the scene's debug lines are not drawn.
    #[cfg_attr(not(windows), allow(dead_code, reason = "GPU presenter only"))]
    pub(crate) fn enable_debug_lines(&mut self, library: Option<&fe_asset::shader::ShaderLibrary>) {
        #[cfg(windows)]
        if let (Presenter::Gpu(p), Some(library)) = (&mut *self, library) {
            match p.enable_debug_lines(library) {
                Ok(true) => tracing::debug!(
                    library = fe_render::scene_gpu::DEBUG_LIBRARY,
                    "debug line pipelines built"
                ),
                Ok(false) => {}
                Err(e) => tracing::error!("debug lines unavailable: {e}"),
            }
        }
        #[cfg(not(windows))]
        let _ = library;
    }

    /// Rebuilds the visibility pipelines after `Engine/Shaders/Visibility` was hot reloaded.
    #[cfg_attr(not(windows), allow(dead_code, reason = "GPU presenter only"))]
    pub(crate) fn reload_visibility(&mut self, library: &fe_asset::shader::ShaderLibrary) {
        #[cfg(windows)]
        if let Presenter::Gpu(p) = self {
            match p.enable_visibility(library) {
                Ok(true) => tracing::info!(
                    library = fe_render::scene_gpu::VISIBILITY_LIBRARY,
                    count = 1,
                    "pipelines rebuilt"
                ),
                Ok(false) => {}
                Err(e) => tracing::error!(
                    "visibility pipeline rebuild failed, keeping the previous pipelines: {e}"
                ),
            }
        }
        #[cfg(not(windows))]
        let _ = library;
    }

    /// Rebuilds the scene pipelines after `Engine/Shaders/Scene` was hot reloaded.
    #[cfg_attr(not(windows), allow(dead_code, reason = "GPU presenter only"))]
    pub(crate) fn reload_scene(&mut self, library: &fe_asset::shader::ShaderLibrary) {
        #[cfg(windows)]
        if let Presenter::Gpu(p) = self {
            match p.reload_scene(library) {
                Ok(true) => tracing::info!(
                    library = fe_render::scene_gpu::SCENE_LIBRARY,
                    count = 1,
                    "pipelines rebuilt"
                ),
                Ok(false) => {}
                Err(e) => tracing::error!(
                    "scene pipeline rebuild failed, keeping the previous pipelines: {e}"
                ),
            }
        }
        #[cfg(not(windows))]
        let _ = library;
    }

    /// Rebuilds the overlay pipeline after `Engine/Shaders/Overlay` was hot reloaded.
    #[cfg_attr(not(windows), allow(dead_code, reason = "GPU presenter only"))]
    pub(crate) fn reload_overlay(&mut self, library: &fe_asset::shader::ShaderLibrary) {
        #[cfg(windows)]
        if let Presenter::Gpu(p) = self {
            match p.reload_overlay(library) {
                Ok(true) => tracing::info!(
                    library = fe_render::overlay::OVERLAY_LIBRARY,
                    count = 1,
                    "pipelines rebuilt"
                ),
                Ok(false) => {}
                Err(e) => tracing::error!(
                    "overlay pipeline rebuild failed, keeping the previous pipeline: {e}"
                ),
            }
        }
        #[cfg(not(windows))]
        let _ = library;
    }

    /// CPU time spent blocked on the GPU since the last call.
    pub(crate) fn take_gpu_wait(&mut self) -> std::time::Duration {
        match self {
            Presenter::Software => std::time::Duration::ZERO,
            #[cfg(windows)]
            Presenter::Gpu(p) => p.take_gpu_wait(),
        }
    }

    /// Virtual geometry streaming counters; `None` without a GPU scene renderer.
    pub(crate) fn streaming(&self) -> Option<fe_render::vgeo_stream::StreamStats> {
        match self {
            Presenter::Software => None,
            #[cfg(windows)]
            Presenter::Gpu(p) => p.scene_renderer().map(|s| s.streaming()),
        }
    }

    /// Virtual texture streaming counters; `None` without a GPU scene renderer.
    pub(crate) fn vt_streaming(&self) -> Option<fe_render::vtex_stream::VtStats> {
        match self {
            Presenter::Software => None,
            #[cfg(windows)]
            Presenter::Gpu(p) => p.scene_renderer().map(|s| s.virtual_textures().stats()),
        }
    }

    /// The temporal instability metric on or off (`--stability-report`; GPU scene renderer
    /// only, see `fe_render::scene_gpu::SceneRenderer::set_stability_metric`).
    pub(crate) fn set_stability_metric(&mut self, on: bool) {
        match self {
            Presenter::Software => {}
            #[cfg(windows)]
            Presenter::Gpu(p) => p.set_stability_metric(on),
        }
    }

    /// The scene renderer's number for the frame last presented; `None` without one.
    pub(crate) fn scene_frame(&self) -> Option<u32> {
        match self {
            Presenter::Software => None,
            #[cfg(windows)]
            Presenter::Gpu(p) => p.scene_renderer().map(|s| s.frame_index()),
        }
    }

    /// The frames the instability metric measured since the last call, oldest first.
    pub(crate) fn take_stability(&mut self) -> Vec<crate::stability::Sample> {
        match self {
            Presenter::Software => Vec::new(),
            #[cfg(windows)]
            Presenter::Gpu(p) => p
                .take_stability()
                .into_iter()
                .map(|s| crate::stability::Sample {
                    frame: s.frame,
                    change: s.change,
                    measured: s.measured,
                })
                .collect(),
        }
    }

    /// Whether virtual geometry and virtual texture streaming have both settled (scenes
    /// without streamed data have; `None` without a GPU scene renderer).
    fn all_settled(&self) -> Option<bool> {
        let geometry = self.streaming()?;
        let textures = self.vt_streaming()?;
        Some((geometry.pages == 0 || geometry.settled()) && textures.settled())
    }

    /// Presents `list` over `scene` again (same camera) until virtual geometry streaming has
    /// been settled for [`SETTLED_FRAMES`] frames in a row, or `timeout` passes, so a capture
    /// taken next shows the complete LOD cut whatever the I/O timing (golden images, editor /
    /// packaged parity). Returns the frames presented and whether streaming settled. Scenes
    /// without streamed pages settle at once.
    pub(crate) fn settle_streaming(
        &mut self,
        surface: &mut dyn Surface,
        list: &DrawList,
        scene: &mut Scene,
        timeout: std::time::Duration,
    ) -> Result<(u32, bool), RunError> {
        let started = std::time::Instant::now();
        let mut frames = 0;
        let mut settled = 0;
        let streams = match (self.streaming(), self.vt_streaming()) {
            (Some(geometry), Some(textures)) => geometry.pages > 0 || textures.tiles > 0,
            _ => false,
        };
        if !streams {
            return Ok((frames, true));
        }
        while settled < SETTLED_FRAMES {
            if started.elapsed() > timeout {
                return Ok((frames, false));
            }
            self.present(surface, list, scene)?;
            frames += 1;
            settled = match self.all_settled() {
                Some(true) => settled + 1,
                _ => 0,
            };
        }
        Ok((frames, true))
    }

    /// Per-pass GPU timings for automation (`engine_stats.gpu_pass_ms`).
    #[cfg_attr(
        not(feature = "automation"),
        allow(dead_code, reason = "automation only")
    )]
    pub(crate) fn gpu_timings(&self) -> serde_json::Value {
        match self {
            Presenter::Software => serde_json::Value::Null,
            #[cfg(windows)]
            Presenter::Gpu(p) => p
                .gpu_timings()
                .into_iter()
                .map(|t| {
                    (
                        t.name.to_owned(),
                        serde_json::json!({
                            "last": t.last_ms,
                            "median": t.median_ms,
                            "p95": t.p95_ms,
                            "samples": t.samples,
                        }),
                    )
                })
                .collect::<serde_json::Map<_, _>>()
                .into(),
        }
    }

    /// Keeps every GPU pass sample (perf reports).
    pub(crate) fn record_gpu_samples(&mut self) {
        #[cfg(windows)]
        if let Presenter::Gpu(p) = self {
            p.profiler_mut().record_all();
        }
    }

    /// Every recorded GPU pass sample (empty without a GPU presenter).
    pub(crate) fn gpu_samples(&mut self) -> std::collections::BTreeMap<String, Vec<f64>> {
        match self {
            Presenter::Software => std::collections::BTreeMap::new(),
            #[cfg(windows)]
            Presenter::Gpu(p) => p.profiler_mut().recorded(),
        }
    }

    /// Native GPU capture of `list` into `dir` (D-025); a summary for automation.
    #[cfg_attr(
        not(feature = "automation"),
        allow(dead_code, reason = "automation only")
    )]
    pub(crate) fn gpu_capture(
        &mut self,
        list: &DrawList,
        scene: &mut Scene,
        dir: &std::path::Path,
    ) -> Result<serde_json::Value, String> {
        match self {
            Presenter::Software => {
                let _ = (list, scene, dir);
                Err("GPU frame capture needs the GPU presenter (run with --gpu)".to_owned())
            }
            #[cfg(windows)]
            Presenter::Gpu(p) => {
                if p.frames() == 0 {
                    return Err("no frame has been presented yet".to_owned());
                }
                let report = p
                    .capture_gpu_frame(list, Some(scene), dir)
                    .map_err(|e| format!("GPU frame capture failed: {e}"))?;
                let manifest: serde_json::Value = std::fs::read_to_string(&report.manifest)
                    .ok()
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_default();
                let names = |key: &str| -> Vec<serde_json::Value> {
                    manifest[key]
                        .as_array()
                        .map(|items| items.iter().map(|i| i["name"].clone()).collect())
                        .unwrap_or_default()
                };
                Ok(serde_json::json!({
                    "dir": report.dir,
                    "manifest": report.manifest,
                    "files": report.files.len(),
                    "passes": names("passes"),
                    "resources": names("resources"),
                    "culled": manifest["culled"],
                    "memory": manifest["memory"],
                }))
            }
        }
    }

    /// The last presented frame (GPU readback on the GPU path).
    pub(crate) fn capture(&mut self, surface: &mut dyn Surface) -> Option<Image> {
        match self {
            Presenter::Software => surface.capture(),
            #[cfg(windows)]
            Presenter::Gpu(p) => p.capture().unwrap_or_else(|e| {
                tracing::error!("GPU frame capture failed: {e}");
                None
            }),
        }
    }
}

/// A new directory for a GPU capture: `<temp>/FatEngine/captures/<project>-t<tick>-<ms>[-label]`.
/// Agents choose at most the label, never the path.
#[cfg_attr(
    not(feature = "automation"),
    allow(dead_code, reason = "automation only")
)]
pub(crate) fn capture_dir(project: &str, tick: u64, label: Option<&str>) -> std::path::PathBuf {
    let clean = |text: &str| -> String {
        text.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(48)
            .collect()
    };
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut name = format!("{}-t{tick}-{millis}", clean(project));
    if let Some(label) = label.map(clean).filter(|l| !l.is_empty()) {
        name.push('-');
        name.push_str(&label);
    }
    std::env::temp_dir()
        .join("FatEngine")
        .join("captures")
        .join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vsync_defaults_follow_visibility() {
        assert!(vsync(&LaunchArgs::default()));
        assert!(!vsync(&LaunchArgs::headless_ticks(1)));
        let hidden = LaunchArgs {
            window: WindowMode::Hidden,
            ..LaunchArgs::default()
        };
        assert!(!vsync(&hidden));
        let forced = LaunchArgs {
            vsync: Some(true),
            ..hidden
        };
        assert!(vsync(&forced));
    }
}
