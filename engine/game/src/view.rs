//! Views of a map for tools that embed the renderer: the editor's viewports (D-018).
//!
//! - A [`ViewEngine`] opens the project's content (cooked on the fly, as editor-standalone
//!   reads it) and a GPU, once for every view.
//! - A [`MapWorld`] is a map's scene, built as the game builds it: background, lighting, the
//!   instance field and the placed scenes. A map that changes only its lighting updates in
//!   place; anything that changes what is placed needs a new world.
//! - A [`MapView`] renders a world into a DirectComposition swapchain with the game's
//!   settings for that map (GI, reflections, GTAO and fog when the map has GI settings), from
//!   a camera of its own.
//!
//! A world knows which instances each of the map's placements made, so a view's pick (the
//! instance under a pixel, [`MapView::request_pick`]) finds the placement, and selecting
//! placements ([`MapWorld::set_selection`]) or hovering one ([`MapWorld::set_hover`]) outlines
//! their instances.
//!
//! The renderer's GPU scene takes each change from one CPU scene, so for now every view has
//! a world of its own; views sharing one world is a renderer change still to come.

use std::path::Path;
use std::sync::Arc;

use fe_asset::map::MapAsset;
use fe_math::{Camera, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::scene::Scene;

use crate::content::{Content, ContentError};
use crate::data::DataRoots;
use crate::gpu::{self, Gpu, GpuArg};
use crate::placement::Placement;

/// The 3D lines a view draws, for [`MapView::set_lines`].
pub use crate::view_lines::ViewLines;
/// The renderer's debug views, for a view's [`MapView::set_debug_view`].
pub use fe_render::scene_gpu::DebugView;

/// What a world holds, for an editor's on-screen stats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorldStats {
    /// Live instances (placed scene nodes and the instance field).
    pub instances: u64,
    /// Meshes with at least one instance.
    pub meshes: u64,
    /// Triangles of every instance at full detail (virtual meshes: their source triangles).
    pub triangles: u64,
    /// Local lights (point and spot).
    pub lights: u64,
    /// The selected placements' instances and their triangles.
    pub selected_instances: u64,
    pub selected_triangles: u64,
}
use crate::present::Presenter;
use crate::shaders::Shaders;
use crate::{LaunchArgs, RunError, RunMode};

/// What every view shares: the GPU, the content and its shader libraries.
pub struct ViewEngine {
    gpu: Gpu,
    _content: Arc<Content>,
    assets: fe_io::AssetLoader,
    shaders: Shaders,
    font: fe_asset::font::FontAsset,
    /// The game's defaults (no command line): the scene settings views use.
    defaults: LaunchArgs,
}

impl std::fmt::Debug for ViewEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewEngine")
            .field("adapter", &self.adapter())
            .finish_non_exhaustive()
    }
}

/// The views' GI v2 flags, as the game's `--gi-cache` and `--gi-screen-probes` (`None`: the
/// game's default, screen probes on the world radiance cache wherever the map has GI).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewGi {
    pub cache: Option<bool>,
    pub screen_probes: Option<bool>,
}

impl ViewEngine {
    /// Opens the project in `project_dir` (its `Content` folder, cooked on the fly) and a GPU
    /// (`gpu`: auto, WARP or an adapter index). Compiling the shader libraries can take a while
    /// the first time (later ones come from the DDC): call it off the UI thread. `gi`: GI v2 in
    /// place of the map's probe GI.
    pub fn open(project_dir: &Path, gpu: GpuArg, gi: ViewGi) -> Result<ViewEngine, RunError> {
        let roots = DataRoots {
            config_dir: project_dir.join("Config"),
            content_dir: project_dir.join("Content"),
            project_dir: Some(project_dir.to_path_buf()),
        };
        let content =
            Arc::new(Content::open(RunMode::EditorStandalone, &roots).map_err(RunError::Content)?);
        let jobs = Arc::new(fe_core::jobs::JobSystem::with_reserved(1));
        let assets =
            fe_io::AssetLoader::new(Arc::clone(&content) as Arc<dyn fe_io::AssetSource>, jobs);
        let defaults = LaunchArgs {
            gpu: Some(gpu),
            gi_cache: gi.cache,
            gi_screen_probes: gi.screen_probes,
            ..LaunchArgs::default()
        };
        let plan = gpu::plan(&defaults, |_| None)
            .map_err(RunError::Gpu)?
            .ok_or_else(|| RunError::Gpu("views need a GPU (not --gpu none)".to_owned()))?;
        let gpu = Gpu::create(plan).map_err(RunError::Gpu)?;
        let shaders = Shaders::load(&content).map_err(RunError::Content)?;
        if shaders.get(fe_render::overlay::OVERLAY_LIBRARY).is_none() {
            return Err(RunError::Content(ContentError::NotInManifest(
                fe_render::overlay::OVERLAY_LIBRARY.to_owned(),
            )));
        }
        let font = content
            .load_font(fe_render::overlay::OVERLAY_FONT)
            .map_err(RunError::Content)?;
        Ok(ViewEngine {
            gpu,
            _content: content,
            assets,
            shaders,
            font,
            defaults,
        })
    }

    /// The GPU's name.
    pub fn adapter(&self) -> String {
        self.gpu.device().info().name.clone()
    }
}

/// A map's scene, as the game builds it.
#[derive(Debug)]
pub struct MapWorld {
    map: MapAsset,
    scene: Scene,
    bounds: Option<Sphere>,
    /// The placed scenes, kept to follow edits in place (`None`: the map placed none when
    /// built, so its views render no scene).
    placement: Option<Placement>,
    /// The instance keys of each placement (`settings.scenes`).
    placed: Vec<Vec<u64>>,
    /// The placements selected (indices into `settings.scenes`).
    selected: Vec<usize>,
    /// The placement under the cursor.
    hovered: Option<usize>,
    /// Whether the selected and hovered placements are outlined ([`MapWorld::show_marks`]).
    marks: bool,
}

impl MapWorld {
    /// Builds `map`'s scene, loading the scenes it places (and what they reference).
    pub fn build(engine: &ViewEngine, map: MapAsset) -> Result<MapWorld, RunError> {
        let mut scene = Scene::new();
        crate::map_scene(&mut scene, &map);
        let mut bounds = map.settings.instance_field.map(|f| Sphere {
            center: Vec3::ZERO,
            radius: fe_render::scene::InstanceField {
                count: f.count,
                seed: f.seed,
                spacing: f.spacing,
            }
            .extent(),
        });
        let mut keys = Vec::new();
        let mut kept = None;
        if !map.settings.scenes.is_empty() {
            let (placement, placed) = Placement::place(&engine.assets, &map, &mut scene)
                .map_err(|e| RunError::Content(ContentError::Io(e)))?;
            bounds = placed.bounds;
            keys = placement.scene_keys();
            scene.activate();
            kept = Some(placement);
        }
        Ok(MapWorld {
            map,
            scene,
            bounds,
            placement: kept,
            placed: keys,
            selected: Vec::new(),
            hovered: None,
            marks: true,
        })
    }

    /// The placement (index into `settings.scenes`) that made instance `key`.
    pub fn placement_of(&self, key: u64) -> Option<usize> {
        self.placed.iter().position(|keys| keys.contains(&key))
    }

    /// Selects placements `selected` (indices into `settings.scenes`; others are ignored):
    /// their instances are outlined in every view of this world. `false` if that was already
    /// the selection.
    pub fn set_selection(&mut self, selected: &[usize]) -> bool {
        let mut wanted: Vec<usize> = selected
            .iter()
            .copied()
            .filter(|&i| i < self.placed.len())
            .collect();
        wanted.sort_unstable();
        wanted.dedup();
        if wanted == self.selected {
            return false;
        }
        for (i, keys) in self.placed.iter().enumerate() {
            let on = self.marks && wanted.binary_search(&i).is_ok();
            for &key in keys {
                self.scene.set_selected(key, on);
            }
        }
        self.selected = wanted;
        true
    }

    /// The selected placements (sorted).
    pub fn selection(&self) -> &[usize] {
        &self.selected
    }

    /// Marks placement `hovered` (index into `settings.scenes`) as under the cursor, outlined
    /// more faintly than selected ones; `None` (or an index out of range) marks none. `false`
    /// if that was already so.
    pub fn set_hover(&mut self, hovered: Option<usize>) -> bool {
        let hovered = hovered.filter(|&i| i < self.placed.len());
        if hovered == self.hovered {
            return false;
        }
        for (index, on) in [(self.hovered, false), (hovered, self.marks)] {
            for &key in index.map_or(&[][..], |i| &self.placed[i]) {
                self.scene.set_hovered(key, on);
            }
        }
        self.hovered = hovered;
        true
    }

    /// The placement under the cursor.
    pub fn hovered(&self) -> Option<usize> {
        self.hovered
    }

    /// Whether the selected and hovered placements are outlined ([`MapWorld::show_marks`]).
    pub fn marks_shown(&self) -> bool {
        self.marks
    }

    /// Outlines the selected and hovered placements (`true`, at first) or not (a game view):
    /// the selection and hover are kept either way. `false` if that was already so.
    pub fn show_marks(&mut self, on: bool) -> bool {
        if on == self.marks {
            return false;
        }
        self.marks = on;
        self.remark();
        true
    }

    /// What the selected placements hold, for framing a camera on them.
    pub fn selection_bounds(&self) -> Option<Sphere> {
        let spheres: Vec<Sphere> = self
            .selected
            .iter()
            .flat_map(|&i| &self.placed[i])
            .filter_map(|&key| self.scene.slot_of(key))
            .map(|slot| {
                let b = self.scene.slot(slot as usize).bounds;
                Sphere::new(Vec3::new(b[0], b[1], b[2]), b[3])
            })
            .collect();
        crate::placement::enclosing(&spheres)
    }

    /// Fills the scene's debug lines for a frame from `camera`: what `lines` asks for.
    fn draw_lines(&mut self, lines: ViewLines, camera: &Camera) {
        let boxes: Vec<_> = match (&self.placement, lines.selection) {
            (Some(placement), true) => self
                .selected
                .iter()
                .filter_map(|&i| placement.placed_box(i, &self.scene))
                .collect(),
            _ => Vec::new(),
        };
        let debug = &mut self.scene.debug;
        debug.clear();
        if lines.grid {
            crate::view_lines::grid(debug, camera);
        }
        for (transform, lo, hi) in boxes {
            crate::view_lines::placement_box(debug, &transform, lo, hi);
        }
        if lines.lights {
            for light in &self.scene.lights {
                crate::view_lines::light(debug, light);
            }
        }
    }

    pub fn map(&self) -> &MapAsset {
        &self.map
    }

    /// Counts of what the world holds and of the selection.
    pub fn stats(&self) -> WorldStats {
        let scene = &self.scene;
        let triangles = scene.mesh_triangles();
        let mut stats = WorldStats {
            instances: scene.len() as u64,
            lights: scene.lights.len() as u64,
            ..WorldStats::default()
        };
        for (mesh, &count) in scene.mesh_instances().iter().enumerate() {
            if count > 0 {
                stats.meshes += 1;
                stats.triangles += u64::from(count) * triangles.get(mesh).copied().unwrap_or(0);
            }
        }
        for key in self.selected.iter().flat_map(|&i| &self.placed[i]) {
            if let Some(slot) = scene.slot_of(*key) {
                let mesh = scene.slot(slot as usize).mesh as usize;
                stats.selected_instances += 1;
                stats.selected_triangles += triangles.get(mesh).copied().unwrap_or(0);
            }
        }
        stats
    }

    /// What the world holds, for framing a camera on it.
    pub fn bounds(&self) -> Option<Sphere> {
        self.bounds
    }

    /// Whether `map`, a new version of this world's map, can replace it in place
    /// ([`MapWorld::update`]): its background, lighting and placements may differ, not its
    /// instance field. GI settings decide how views render, and a world built without
    /// placements has views without a scene, so changing those needs new views too.
    pub fn can_update(&self, map: &MapAsset) -> bool {
        let (old, new) = (&self.map.settings, &map.settings);
        old.instance_field == new.instance_field
            && old.lighting.gi == new.lighting.gi
            && (self.placement.is_some() || new.scenes.is_empty())
    }

    /// Replaces the map with `map` (see [`MapWorld::can_update`]): background and lighting
    /// start over from the engine's defaults, then take the map's; placements move in place
    /// and a placement of another scene is placed again (loading it if the world has none of
    /// it). The selection and hover marks stay on the same placement indices.
    pub fn update(&mut self, engine: &ViewEngine, map: MapAsset) -> Result<(), RunError> {
        if let Some(placement) = self.placement.as_mut()
            && self.map.settings.scenes != map.settings.scenes
        {
            let result = placement.update(&engine.assets, &mut self.scene, &map.settings.scenes);
            self.placed = placement.scene_keys();
            self.bounds = placement.bounds(&self.scene).or(self.bounds);
            self.remark();
            result.map_err(|e| RunError::Content(ContentError::Io(e)))?;
        }
        self.update_lighting(map);
        Ok(())
    }

    /// Marks the selected and hovered placements' instances again (placed again, they are new
    /// instances), dropping indices past the end.
    fn remark(&mut self) {
        let count = self.placed.len();
        self.selected.retain(|&i| i < count);
        self.hovered = self.hovered.filter(|&i| i < count);
        for (i, keys) in self.placed.iter().enumerate() {
            let selected = self.marks && self.selected.binary_search(&i).is_ok();
            let hovered = self.marks && self.hovered == Some(i);
            for &key in keys {
                self.scene.set_selected(key, selected);
                self.scene.set_hovered(key, hovered);
            }
        }
    }

    fn update_lighting(&mut self, map: MapAsset) {
        let fresh = Scene::new();
        let scene = &mut self.scene;
        scene.sun = fresh.sun;
        scene.sky = fresh.sky;
        scene.exposure = fresh.exposure;
        scene.auto_exposure = None;
        scene.atmosphere = None;
        scene.fog = None;
        scene.lights.clear();
        scene.background = map.settings.clear_color;
        crate::apply_lighting(scene, &map.settings.lighting);
        self.map = map;
    }
}

/// A camera that frames `bounds` (the whole sphere in view, from above and to the side), or
/// looks at the origin from a few metres away when there is nothing to frame.
pub fn framing_camera(bounds: Option<Sphere>) -> Camera {
    let (center, radius) = bounds
        .filter(|b| b.radius.is_finite() && b.radius > 0.0)
        .map_or((Vec3::ZERO, 5.0), |b| (b.center, b.radius));
    let fov_y = 60f32.to_radians();
    let distance = radius / (fov_y * 0.5).sin();
    let direction = Vec3::new(0.6, 0.45, 0.66).normalize();
    Camera {
        position: center + direction * distance,
        target: center,
        up: Vec3::Y,
        fov_y,
        near: (distance * 0.002).clamp(0.01, 0.5),
        far: distance * 4.0 + 1000.0,
    }
}

/// Renders a world into a DirectComposition swapchain.
#[derive(Debug)]
pub struct MapView {
    presenter: Presenter,
    lines: ViewLines,
}

impl MapView {
    /// A view of `world` at `width` x `height` pixels, with the game's scene settings for its
    /// map.
    pub fn new(
        engine: &ViewEngine,
        world: &MapWorld,
        width: u32,
        height: u32,
    ) -> Result<MapView, RunError> {
        let library = engine
            .shaders
            .get(fe_render::overlay::OVERLAY_LIBRARY)
            .expect("checked by ViewEngine::open");
        let gpu = fe_render::GpuPresenter::new(
            Arc::clone(engine.gpu.device()),
            fe_render::PresenterDesc {
                target: fe_render::PresentTarget::Composition,
                width: width.max(1),
                height: height.max(1),
                vsync: true,
                frames_in_flight: 2,
            },
            library,
            engine.font.clone(),
        )
        .map_err(|e| RunError::Gpu(e.to_string()))?;
        let mut presenter = Presenter::Gpu(Box::new(gpu));
        presenter.enable_scene(
            engine.shaders.get(fe_render::scene_gpu::SCENE_LIBRARY),
            world.scene.is_active(),
        );
        presenter.configure_scene(
            engine.shaders.get(fe_render::scene_gpu::VISIBILITY_LIBRARY),
            crate::scene_options(&engine.defaults, &world.map, &engine.shaders, None),
        )?;
        presenter.enable_debug_lines(engine.shaders.get(fe_render::scene_gpu::DEBUG_LIBRARY));
        presenter.enable_compose(engine.shaders.get(fe_render::scene_gpu::COMPOSE_LIBRARY));
        if let Presenter::Gpu(p) = &mut presenter
            && let Some(library) = engine.shaders.get(fe_render::scene_gpu::SELECT_LIBRARY)
            && let Err(e) = p.enable_selection(library)
        {
            tracing::error!("viewport picking unavailable: {e}");
        }
        Ok(MapView {
            presenter,
            lines: ViewLines::default(),
        })
    }

    /// Shows `view` instead of the lit picture ([`DebugView::Off`]: the lit picture again).
    pub fn set_debug_view(&mut self, view: DebugView) {
        if let Presenter::Gpu(p) = &mut self.presenter {
            p.set_debug_view(view);
        }
    }

    /// Holds probe GI's light as it is (`true`) rather than update it each frame, for frames
    /// that redraw a still view (an outline changed): they show the same light, not the
    /// updates' noise. Let go for frames after a change (the camera, the world, the size).
    pub fn hold_gi(&mut self, hold: bool) {
        if let Presenter::Gpu(p) = &mut self.presenter {
            p.hold_gi(hold);
        }
    }

    /// The GPU's time for a frame, the median of recent frames, in milliseconds (`None`
    /// before the first frames are timed).
    pub fn gpu_ms(&self) -> Option<f64> {
        match &self.presenter {
            Presenter::Gpu(p) => p
                .gpu_timings()
                .into_iter()
                .find(|t| t.name == fe_render::profiler::FRAME_SCOPE)
                .map(|t| t.median_ms),
            Presenter::Software => None,
        }
    }

    /// Asks which placement is at `pixel` (from the top left) of the next frame rendered; the
    /// answer, with `tag`, comes from [`MapView::take_picks`] a couple of frames later.
    pub fn request_pick(&mut self, pixel: (u32, u32), tag: u32) {
        if let Presenter::Gpu(p) = &mut self.presenter {
            p.request_pick(pixel, tag);
        }
    }

    /// The picks answered since the last call, as (tag, placement): `None` when nothing
    /// placed was there (the background, the instance field).
    pub fn take_picks(&mut self, world: &MapWorld) -> Vec<(u32, Option<usize>)> {
        match &mut self.presenter {
            Presenter::Gpu(p) => p
                .take_picks()
                .into_iter()
                .map(|picked| {
                    let placement = picked.key.and_then(|key| world.placement_of(key));
                    (picked.tag, placement)
                })
                .collect(),
            Presenter::Software => Vec::new(),
        }
    }

    /// Whether a pick waits for frames to answer it.
    pub fn pick_pending(&self) -> bool {
        match &self.presenter {
            Presenter::Gpu(p) => p.pick_pending(),
            Presenter::Software => false,
        }
    }

    /// The swapchain, for a composition visual's content.
    pub fn swapchain(&self) -> Option<&fe_rhi_d3d12::Swapchain> {
        match &self.presenter {
            Presenter::Gpu(p) => p.swapchain(),
            Presenter::Software => None,
        }
    }

    /// The last frame rendered, read back from the GPU (`None` before the first).
    pub fn capture(&mut self) -> Result<Option<fe_platform::Image>, RunError> {
        match &mut self.presenter {
            Presenter::Gpu(p) => p.capture().map_err(|e| RunError::Gpu(e.to_string())),
            Presenter::Software => Ok(None),
        }
    }

    /// Draws `lines` in 3D over the frames from now on (none at first).
    pub fn set_lines(&mut self, lines: ViewLines) {
        self.lines = lines;
    }

    pub fn lines(&self) -> ViewLines {
        self.lines
    }

    /// Renders `world` from `camera` at `size` pixels (the swapchain follows the size), with
    /// the view's 3D lines ([`MapView::set_lines`]) and `overlay` drawn over it (the editor's
    /// gizmos). Waits for a frame slot, so a visible view paces the loop to the display.
    pub fn render(
        &mut self,
        world: &mut MapWorld,
        camera: Camera,
        size: (u32, u32),
        overlay: &DrawList,
    ) -> Result<(), RunError> {
        world.scene.camera = camera;
        world.draw_lines(self.lines, &camera);
        match &mut self.presenter {
            Presenter::Gpu(p) => p
                .present_scene(
                    overlay,
                    Some(&mut world.scene),
                    (size.0.max(1), size.1.max(1)),
                )
                .map_err(|e| RunError::Gpu(e.to_string())),
            Presenter::Software => Ok(()),
        }
    }
}
