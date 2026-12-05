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

impl ViewEngine {
    /// Opens the project in `project_dir` (its `Content` folder, cooked on the fly) and a GPU
    /// (`gpu`: auto, WARP or an adapter index). Compiling the shader libraries can take a while
    /// the first time (later ones come from the DDC): call it off the UI thread.
    pub fn open(project_dir: &Path, gpu: GpuArg) -> Result<ViewEngine, RunError> {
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
        if !map.settings.scenes.is_empty() {
            let (_placement, placed) = Placement::place(&engine.assets, &map, &mut scene)
                .map_err(|e| RunError::Content(ContentError::Io(e)))?;
            bounds = placed.bounds;
            scene.activate();
        }
        Ok(MapWorld { map, scene, bounds })
    }

    pub fn map(&self) -> &MapAsset {
        &self.map
    }

    /// What the world holds, for framing a camera on it.
    pub fn bounds(&self) -> Option<Sphere> {
        self.bounds
    }

    /// Whether `map`, a new version of this world's map, can replace it in place
    /// ([`MapWorld::update`]): only its background and lighting differ. GI settings decide
    /// how views render, so changing them needs new views too.
    pub fn can_update(&self, map: &MapAsset) -> bool {
        let (old, new) = (&self.map.settings, &map.settings);
        old.scenes == new.scenes
            && old.instance_field == new.instance_field
            && old.lighting.gi == new.lighting.gi
    }

    /// Replaces the map with `map` (see [`MapWorld::can_update`]): background and lighting
    /// start over from the engine's defaults, then take the map's.
    pub fn update(&mut self, map: MapAsset) {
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
        Ok(MapView { presenter })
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

    /// Renders `world` from `camera` at `size` pixels (the swapchain follows the size). Waits
    /// for a frame slot, so a visible view paces the loop to the display.
    pub fn render(
        &mut self,
        world: &mut MapWorld,
        camera: Camera,
        size: (u32, u32),
    ) -> Result<(), RunError> {
        world.scene.camera = camera;
        match &mut self.presenter {
            Presenter::Gpu(p) => p
                .present_scene(
                    &DrawList::default(),
                    Some(&mut world.scene),
                    (size.0.max(1), size.1.max(1)),
                )
                .map_err(|e| RunError::Gpu(e.to_string())),
            Presenter::Software => Ok(()),
        }
    }
}
