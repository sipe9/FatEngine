//! The viewports (D-018): the runtime renderer in DirectComposition visuals under the web UI.
//!
//! - **The UI places them** (`viewports` requests): each has an id the UI chooses, a rectangle
//!   and the map document it shows. The UI leaves a transparent hole there; the viewport's
//!   visual sits under the web UI's, at the same place.
//! - **The renderer starts with the first viewport that shows a map:** opening the GPU and
//!   compiling shaders takes seconds the first time, so it runs on a thread of its own while
//!   the UI says "starting".
//! - **Each viewport renders its map from the open document,** as the game would load it
//!   (`MapSource::to_asset`, then `fe_game::view`). An edit to the document shows at once: a
//!   change to lighting or to the placements (moved, hidden, added, removed) updates the
//!   scene in place; the instance field, GI or a map's first placement rebuild it.
//! - **Cameras:** each viewport's camera starts framing its map and follows the mouse and keys
//!   the host routes to it (viewport_input.rs, camera.rs): look and fly, orbit, pan, dolly,
//!   frame.
//! - **Selection:** a left click asks the renderer which placement is under the cursor (a pick
//!   in the next frame, answered a couple of frames later) and changes the document's selection
//!   as a click in the Outliner would (pick.rs); the host applies it. Every frame each world
//!   outlines the placements the document has selected, however they were selected.
//! - **The transform gizmo** (gizmo.rs) stands on the selected placements when the UI's tool
//!   is move, rotate or scale: a left press on a handle drags it (its click selects nothing),
//!   and every move writes the placements' transforms to the document, one undo step per
//!   drag. Q W E R and X change the tool and the axes here and tell the UI.
//! - **Hover:** the placement under the cursor (no button down) is outlined more faintly. A
//!   move asks for a pick of its own (one at a time); a viewport renders while a pick waits,
//!   and briefly after the hovered placement changes.
//! - **A viewport renders after a change, until it settles:** a new or edited map, a new size,
//!   being shown again, a camera move. It renders for a few seconds (temporal effects and GI converge), then
//!   stops until the next change; a still scene costs nothing.
//! - **Frames that only redraw outlines hold the GI's light:** hovering, picking and selecting
//!   render a still view, and the probes' updates would show as noise on the walls; probe GI
//!   updates only in the few seconds after a change of the scene, the camera or the view.
//! - **Rendering shares the UI thread, at most half of it:** a frame that takes longer than a
//!   display refresh (a slow GPU, WARP) puts the next one off by as long, so input and IPC
//!   always get a turn. A render thread of their own is still to come.
//! - **For now each viewport has a world of its own:** the renderer's GPU scene takes each
//!   change from one CPU scene, so two views of one map hold two copies until views can
//!   share one.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fe_cook::MapSource;
use fe_cook::map_source::EditorEntitySource;
use fe_editor_ipc::{GizmoOptions, GizmoSpace, RendererState, ViewportLayout, ViewportStats};
use fe_editor_model::{DocId, EditorModel, Item, Path as JsonPath};
use fe_game::GpuArg;
use fe_game::view::{DebugView, MapView, MapWorld, ViewEngine, ViewLines, framing_camera};
use fe_math::{Camera, Vec2, Vec3};
use fe_platform::DrawList;

use crate::camera::ViewCamera;
use crate::gizmo;
use crate::viewport_input::{self, Drag, Event, GizmoKey, Pick};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDesktopDevice, IDCompositionVisual2,
};

use crate::BoxError;

/// What the renderer is doing.
enum Engine {
    Idle,
    Starting(mpsc::Receiver<Result<ViewEngine, String>>),
    Ready(Box<ViewEngine>),
    Unavailable,
}

/// What a viewport shows: its map's world and the view rendering it.
struct Shown {
    doc: DocId,
    /// The document's text the world was built from (a change rebuilds or updates it).
    text: String,
    world: MapWorld,
    view: MapView,
    /// Which placements the world has and which are locked ([`Placements`]).
    placements: Placements,
}

/// The document's placements as the world has them: hidden ones are left out, so the world's
/// placement `i` is the document's `kept[i]`. Locked ones are not picked.
#[derive(Debug, Clone, Default, PartialEq)]
struct Placements {
    kept: Vec<usize>,
    /// By document index.
    locked: Vec<bool>,
}

impl Placements {
    /// Takes what the editor hides out of `source` (placements and lights marked hidden in
    /// their editor section).
    fn take_hidden(source: &mut MapSource) -> Placements {
        let state = |e: &Option<EditorEntitySource>| e.clone().unwrap_or_default();
        let locked = source
            .settings
            .scenes
            .iter()
            .map(|p| state(&p.editor).locked)
            .collect();
        let kept = (0..source.settings.scenes.len())
            .filter(|&i| !state(&source.settings.scenes[i].editor).hidden)
            .collect();
        source.settings.scenes.retain(|p| !state(&p.editor).hidden);
        if let Some(lighting) = source.settings.lighting.as_mut() {
            lighting.lights.retain(|l| !state(&l.editor).hidden);
        }
        Placements { kept, locked }
    }

    /// The document's index of the world's placement `i`.
    fn doc_index(&self, i: usize) -> Option<usize> {
        self.kept.get(i).copied()
    }

    /// The world's index of the document's placement `i` (`None`: hidden).
    fn world_index(&self, i: usize) -> Option<usize> {
        self.kept.iter().position(|&k| k == i)
    }

    fn locked(&self, doc_index: usize) -> bool {
        self.locked.get(doc_index).copied().unwrap_or(false)
    }
}

struct Viewport {
    visual: IDCompositionVisual2,
    /// In physical pixels: x, y, width, height (width or height 0: hidden).
    rect: (i32, i32, u32, u32),
    doc: Option<DocId>,
    camera: Option<ViewCamera>,
    shown: Option<Shown>,
    /// The last problem reported for this viewport, so it is reported once.
    problem: Option<String>,
    /// Renders until then (after a change); `None`: settled.
    settle_until: Option<Instant>,
    /// Probe GI updates until then (after a change of the scene, the camera or the view);
    /// later frames, redrawn for outlines, hold its light.
    gi_until: Option<Instant>,
    /// A click waiting for its pick's answer, and what it does to the selection.
    pick: Option<Pick>,
    /// Where the last hover pick was asked (viewport pixels; `None`: not hovered), and
    /// whether its answer is still to come.
    hover_at: Option<(u32, u32)>,
    hover_pending: bool,
    /// What it shows instead of the lit picture (the UI's choice).
    debug: DebugView,
    /// Renders every frame (the UI's choice).
    realtime: bool,
    /// The 3D lines over the picture (the UI's choice).
    lines: ViewLines,
    /// Game view (the UI's choice, G): no lines, gizmo or outlines.
    game_view: bool,
    /// Sends its stats to the UI, the last ones sent, and when they were last worked out.
    stats: bool,
    sent: Option<ViewportStats>,
    stats_at: Option<Instant>,
    /// When the frames of the last second were rendered.
    frames: VecDeque<Instant>,
    /// The gizmo's tool, axes and action centre, and those the UI last sent (a key changes
    /// the first at once; the UI's layout changes it when the UI's choice changes).
    gizmo: GizmoOptions,
    ui_gizmo: GizmoOptions,
    /// The gizmo handle under the cursor.
    gizmo_hover: Option<gizmo::Handle>,
    /// A drag of a handle, and whether this gesture's press took a handle (its click then
    /// selects nothing).
    gizmo_drag: Option<GizmoDrag>,
    gizmo_press: bool,
}

/// A gizmo drag: the placements it moves (document indices; the primary last).
struct GizmoDrag {
    doc: DocId,
    placements: Vec<usize>,
    drag: gizmo::Drag,
}

impl Viewport {
    /// Renders every frame: asked to, or a path tracer adding samples.
    fn live(&self) -> bool {
        self.realtime || self.debug == DebugView::Reference
    }

    /// Something it shows changed: render until it settles again.
    fn changed(&mut self) {
        let until = Instant::now() + SETTLE;
        self.settle_until = Some(until);
        self.gi_until = Some(until);
    }

    fn visible(&self) -> bool {
        self.rect.2 > 0 && self.rect.3 > 0
    }
}

/// Every viewport, and the renderer they share.
pub(crate) struct Viewports {
    project: std::path::PathBuf,
    gpu: Option<GpuArg>,
    /// `--gi-cache on`, `--gi-screen-probes on`: GI v2 in place of the map's probe GI.
    gi: fe_game::view::ViewGi,
    engine: Engine,
    views: HashMap<String, Viewport>,
    /// A slow last frame: the next waits until then.
    next_frame: Option<Instant>,
    /// The last frame, for flying's time step.
    last_frame: Option<Instant>,
    /// Device pixels per CSS pixel (the gizmo's size).
    dpr: f32,
}

/// The longest time step a flying frame takes (after a stall it does not jump).
const MAX_STEP: f32 = 0.05;

/// A camera framing what `shown` shows.
fn framing(shown: &Shown) -> ViewCamera {
    let bounds = shown.world.bounds();
    let scale = bounds.map_or(5.0, |b| b.radius);
    ViewCamera::from_camera(&framing_camera(bounds), scale)
}

/// How long a viewport renders after a change: long enough for temporal effects and GI to
/// converge at display rate.
const SETTLE: Duration = Duration::from_secs(3);

/// How long a viewport renders after only its outlines changed (the scene is as it was).
const REDRAW: Duration = Duration::from_millis(250);

/// Pick tags: a click's, the cursor's.
const CLICK: u32 = 0;
const HOVER: u32 = 1;

/// A frame slower than this (about a 120 Hz refresh) puts the next one off by as long.
const SLOW_FRAME: Duration = Duration::from_millis(8);

/// What a frame of the viewports has to tell the UI.
#[derive(Default)]
pub(crate) struct Outcome {
    pub renderer: Option<RendererState>,
    /// Problems to show as notices (error notices).
    pub problems: Vec<String>,
    /// The composition tree changed: commit it.
    pub commit: bool,
    /// A click changed the selection to these (document, JSON pointers; the last the primary
    /// one): apply it.
    pub select: Option<(DocId, Vec<String>)>,
    /// Viewports' stats to send (those that changed), by viewport id.
    pub stats: Vec<(String, ViewportStats)>,
    /// A gizmo drag edited documents: send the events.
    pub edited: bool,
    /// Viewports whose keys changed their gizmo, for the UI.
    pub gizmo: Vec<(String, GizmoOptions)>,
}

/// How often a viewport's stats are worked out (and sent, when they changed).
const STATS_EVERY: Duration = Duration::from_millis(250);

/// Viewport `v`'s stats, when it sends them, it is time and they changed.
fn take_stats(v: &mut Viewport, now: Instant) -> Option<ViewportStats> {
    while v
        .frames
        .front()
        .is_some_and(|&t| now.saturating_duration_since(t) > Duration::from_secs(1))
    {
        v.frames.pop_front();
    }
    if !v.stats || v.stats_at.is_some_and(|t| now < t + STATS_EVERY) {
        return None;
    }
    v.stats_at = Some(now);
    let shown = v.shown.as_ref()?;
    let world = shown.world.stats();
    let stats = ViewportStats {
        fps: v.frames.len() as f64,
        // Rounded to a tenth: noise below that would resend every time.
        gpu_ms: shown.view.gpu_ms().map(|ms| (ms * 10.0).round() / 10.0),
        width: v.rect.2,
        height: v.rect.3,
        instances: world.instances,
        meshes: world.meshes,
        triangles: world.triangles,
        lights: world.lights,
        selected_instances: world.selected_instances,
        selected_triangles: world.selected_triangles,
    };
    if v.sent == Some(stats) {
        return None;
    }
    v.sent = Some(stats);
    Some(stats)
}

/// The placements' list in a map document.
const SCENES: &str = "/settings/scenes";

/// The placements (indices into `settings.scenes`) the selection holds in `doc`.
fn selected_placements(model: &EditorModel, doc: DocId) -> Vec<usize> {
    model
        .selection()
        .iter()
        .filter(|item| item.doc == doc)
        .filter_map(|item| {
            let pointer = item.path.to_string();
            pointer
                .strip_prefix(SCENES)?
                .strip_prefix('/')?
                .parse()
                .ok()
        })
        .collect()
}

/// The selection's pointers in `doc`, in order.
fn selected_pointers(model: &EditorModel, doc: DocId) -> Vec<String> {
    model
        .selection()
        .iter()
        .filter(|item| item.doc == doc)
        .map(|item| item.path.to_string())
        .collect()
}

/// A number array's first three values (missing ones `default`).
fn vec3_of(value: Option<&serde_json::Value>, default: f32) -> [f32; 3] {
    let mut out = [default; 3];
    if let Some(values) = value.and_then(serde_json::Value::as_array) {
        for (o, v) in out.iter_mut().zip(values) {
            *o = v.as_f64().map_or(default, |v| v as f32);
        }
    }
    out
}

/// The transforms of the selected placements the gizmo moves in `shown`'s document: the
/// world has them (not hidden) and they are not locked; document indices and transforms, the
/// primary last.
fn gizmo_items(model: &EditorModel, shown: &Shown) -> (Vec<usize>, Vec<gizmo::Transform>) {
    let mut indices = Vec::new();
    let mut transforms = Vec::new();
    for i in selected_placements(model, shown.doc) {
        if shown.placements.world_index(i).is_none() || shown.placements.locked(i) {
            continue;
        }
        let Ok(Some(node)) = model.get(shown.doc, &format!("{SCENES}/{i}")) else {
            continue;
        };
        let Ok(value) = node.to_typed::<serde_json::Value>() else {
            continue;
        };
        indices.push(i);
        transforms.push(gizmo::Transform {
            translation: Vec3::from(vec3_of(value.get("translation"), 0.0)),
            rotation: vec3_of(value.get("rotation"), 0.0),
            scale: value
                .get("scale")
                .and_then(serde_json::Value::as_f64)
                .map_or(1.0, |s| s as f32),
        });
    }
    (indices, transforms)
}

/// The gizmo `v` shows now (its tool, a selection, a camera), the placements it moves and
/// the view it is seen in.
fn current_gizmo(
    model: &EditorModel,
    v: &Viewport,
    dpr: f32,
) -> Option<(gizmo::Gizmo, gizmo::View, Vec<usize>, Vec<gizmo::Transform>)> {
    // A game view has none.
    if v.game_view {
        return None;
    }
    let shown = v.shown.as_ref()?;
    let camera = v.camera?.camera();
    let view = gizmo::View::new(&camera, (v.rect.2, v.rect.3), dpr);
    let (indices, transforms) = gizmo_items(model, shown);
    let center = shown.world.selection_bounds().map(|b| b.center);
    let g = gizmo::place(&v.gizmo, &transforms, center, &view)?;
    Some((g, view, indices, transforms))
}

/// What the editor draws over `shown`'s picture: `lines`, and the selection's and hover's
/// outlines, or none of it in a game view.
fn show_editor_marks(lines: ViewLines, game_view: bool, shown: &mut Shown) {
    shown.view.set_lines(if game_view {
        ViewLines::default()
    } else {
        lines
    });
    shown.world.show_marks(!game_view);
}

/// Writes a gizmo drag's transforms to the document (merged into the drag's undo step).
fn write_transforms(
    model: &mut EditorModel,
    id: &str,
    d: &GizmoDrag,
    transforms: &[gizmo::Transform],
) -> Result<(), String> {
    model
        .transact_merging(d.drag.label(), &format!("gizmo:{id}"), |tx| {
            for (&i, t) in d.placements.iter().zip(transforms) {
                let at = format!("{SCENES}/{i}");
                tx.set(
                    d.doc,
                    &format!("{at}/translation"),
                    t.translation.to_array(),
                )?;
                tx.set(d.doc, &format!("{at}/rotation"), t.rotation)?;
                tx.set(d.doc, &format!("{at}/scale"), t.scale)?;
            }
            Ok(())
        })
        .map_err(|e| e.to_string())
}

/// The model's items for pointers in `doc` (pointers that do not parse are left out).
pub(crate) fn items(doc: DocId, pointers: &[String]) -> Vec<Item> {
    pointers
        .iter()
        .filter_map(|p| JsonPath::parse(p).ok())
        .map(|path| Item::new(doc, path))
        .collect()
}

impl Viewports {
    /// `gpu`: the adapter to render on; `None` turns the viewports off (`--gpu none`).
    /// `gi`: GI v2 in place of the map's probe GI (`--gi-cache on`, `--gi-screen-probes on`).
    pub(crate) fn new(project: &Path, gpu: Option<GpuArg>, gi: fe_game::view::ViewGi) -> Viewports {
        Viewports {
            project: project.to_path_buf(),
            gpu,
            gi,
            engine: Engine::Idle,
            views: HashMap::new(),
            next_frame: None,
            last_frame: None,
            dpr: 1.0,
        }
    }

    /// How long the main loop may wait for input before the next frame: `None` when no
    /// viewport is on screen and settling; zero when one is (presenting paces the loop to
    /// the display), longer after a slow frame.
    pub(crate) fn wait(&self) -> Option<Duration> {
        let now = Instant::now();
        let flying = viewport_input::flying().is_some_and(|(_, dir, _)| dir != fe_math::Vec3::ZERO);
        let rendering = matches!(self.engine, Engine::Ready(_))
            && (flying
                || self.views.values().any(|v| {
                    v.shown.as_ref().is_some_and(|s| {
                        v.visible()
                            && (v.live()
                                || v.settle_until.is_some_and(|t| now < t)
                                || s.view.pick_pending())
                    })
                }));
        if rendering {
            return Some(self.next_frame.map_or(Duration::ZERO, |t| {
                t.saturating_duration_since(Instant::now())
            }));
        }
        // Stats on screen: a frame rate that fell to nothing still shows as such.
        self.views
            .values()
            .any(|v| v.stats && v.visible())
            .then_some(STATS_EVERY)
    }

    /// Takes in the UI's layout: creates, moves and removes visuals (under `web`, the web UI's
    /// visual, in `root`).
    pub(crate) fn layout(
        &mut self,
        layout: ViewportLayout,
        dcomp: &IDCompositionDesktopDevice,
        root: &IDCompositionVisual2,
        web: &IDCompositionVisual2,
    ) -> Result<(), BoxError> {
        let dpr = if layout.dpr.is_finite() && layout.dpr > 0.0 {
            layout.dpr
        } else {
            1.0
        };
        self.dpr = dpr as f32;
        let ids: Vec<&str> = layout.viewports.iter().map(|v| v.id.as_str()).collect();
        let gone: Vec<String> = self
            .views
            .keys()
            .filter(|id| !ids.contains(&id.as_str()))
            .cloned()
            .collect();
        for id in gone {
            if let Some(v) = self.views.remove(&id) {
                // SAFETY: a visual of ours in `root`.
                unsafe { root.RemoveVisual(&v.visual)? };
            }
        }
        for r in &layout.viewports {
            let px = |v: f64| (v * dpr).round();
            let rect = (
                px(r.x) as i32,
                px(r.y) as i32,
                px(r.width).max(0.0) as u32,
                px(r.height).max(0.0) as u32,
            );
            let v = match self.views.entry(r.id.clone()) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    // SAFETY: a new visual, behind the web UI's (FALSE: below the reference).
                    let visual = unsafe {
                        let visual = dcomp.CreateVisual()?;
                        root.AddVisual(&visual, false, web)?;
                        visual
                    };
                    e.insert(Viewport {
                        visual,
                        rect: (0, 0, 0, 0),
                        doc: None,
                        camera: None,
                        shown: None,
                        problem: None,
                        settle_until: None,
                        gi_until: None,
                        pick: None,
                        hover_at: None,
                        hover_pending: false,
                        debug: DebugView::Off,
                        realtime: false,
                        lines: ViewLines::default(),
                        game_view: false,
                        stats: false,
                        sent: None,
                        stats_at: None,
                        frames: VecDeque::new(),
                        gizmo: GizmoOptions::default(),
                        ui_gizmo: GizmoOptions::default(),
                        gizmo_hover: None,
                        gizmo_drag: None,
                        gizmo_press: false,
                    })
                }
            };
            // An unknown name shows the lit picture.
            let debug = match r.debug_view.as_str() {
                "" => DebugView::Off,
                name => name.parse().unwrap_or(DebugView::Off),
            };
            if v.debug != debug {
                v.debug = debug;
                if let Some(shown) = v.shown.as_mut() {
                    shown.view.set_debug_view(debug);
                }
                v.changed();
            }
            v.realtime = r.realtime;
            let lines = ViewLines {
                grid: r.show.grid,
                selection: r.show.bounds,
                lights: r.show.lights,
            };
            if v.lines != lines || v.game_view != r.game_view {
                v.lines = lines;
                v.game_view = r.game_view;
                v.gizmo_hover = None;
                if let Some(shown) = v.shown.as_mut() {
                    show_editor_marks(v.lines, v.game_view, shown);
                }
                v.settle_until = Some(Instant::now() + REDRAW);
            }
            // The UI's choice changed (a toolbar button, or the UI took a key's change).
            if r.gizmo != v.ui_gizmo {
                v.ui_gizmo = r.gizmo;
                if v.gizmo != r.gizmo {
                    v.gizmo = r.gizmo;
                    v.gizmo_hover = None;
                    v.settle_until = Some(Instant::now() + REDRAW);
                }
            }
            if v.stats != r.stats {
                v.stats = r.stats;
                v.sent = None;
                v.stats_at = None;
            }
            if v.rect.2 != rect.2 || v.rect.3 != rect.3 {
                v.changed();
            }
            v.rect = rect;
            if v.doc != r.doc {
                v.doc = r.doc;
                v.camera = None;
                v.pick = None;
                v.changed();
            }
            // Hidden viewports move off-screen and keep their content.
            let (x, y) = if rect.2 == 0 || rect.3 == 0 {
                (-100_000.0, -100_000.0)
            } else {
                (rect.0 as f32, rect.1 as f32)
            };
            // SAFETY: a visual of ours; the caller commits.
            unsafe {
                v.visual.SetOffsetX2(x)?;
                v.visual.SetOffsetY2(y)?;
            }
        }
        // The host routes input by these places (in client pixels, as window messages have).
        let visible = self
            .views
            .iter()
            .filter(|(_, v)| v.visible())
            .map(|(id, v)| {
                (
                    id.clone(),
                    v.rect.0,
                    v.rect.1,
                    v.rect.2 as i32,
                    v.rect.3 as i32,
                )
            })
            .collect();
        let px = |v: f64| (v * dpr).round() as i32;
        let occluders = layout
            .occluders
            .iter()
            .map(|r| (px(r.x), px(r.y), px(r.width), px(r.height)))
            .collect();
        viewport_input::set_layout(visible, occluders);
        Ok(())
    }

    /// Viewport `id`'s place in the window's client area, in physical pixels.
    pub(crate) fn rect(&self, id: &str) -> Option<(i32, i32, u32, u32)> {
        self.views.get(id).map(|v| v.rect)
    }

    /// The placement under the cursor in viewport `id`.
    pub(crate) fn hovered(&self, id: &str) -> Option<usize> {
        let shown = self.views.get(id)?.shown.as_ref()?;
        shown.placements.doc_index(shown.world.hovered()?)
    }

    /// What viewport `id` shows instead of the lit picture (`None`: no such viewport).
    pub(crate) fn debug_view(&self, id: &str) -> Option<DebugView> {
        self.views.get(id).map(|v| v.debug)
    }

    /// Whether viewport `id` is in game view, checked against what it draws: in game view no
    /// lines and no outlines, else the UI's lines and outlines (`None`: no view yet, or what
    /// it draws does not match).
    pub(crate) fn game_view(&self, id: &str) -> Option<bool> {
        let v = self.views.get(id)?;
        let shown = v.shown.as_ref()?;
        let lines = shown.view.lines();
        let marks = shown.world.marks_shown();
        match v.game_view {
            true if lines == ViewLines::default() && !marks => Some(true),
            false if lines == v.lines && marks => Some(false),
            _ => None,
        }
    }

    /// The 3D lines viewport `id`'s view draws (`None`: no view yet).
    pub(crate) fn lines(&self, id: &str) -> Option<ViewLines> {
        self.views.get(id)?.shown.as_ref().map(|s| s.view.lines())
    }

    /// Where viewport `id`'s gizmo has axis `axis`'s handle (client pixels, at 60 % of its
    /// length) and the axis's direction on screen (for the automated run).
    pub(crate) fn gizmo_axis(
        &self,
        id: &str,
        model: &EditorModel,
        axis: usize,
    ) -> Option<((i32, i32), (f32, f32))> {
        let v = self.views.get(id)?;
        let (g, view, ..) = current_gizmo(model, v, self.dpr)?;
        let a = view.project(g.pivot + g.axis(axis) * g.length * 0.6)?;
        let b = view.project(g.pivot + g.axis(axis) * g.length)?;
        let dir = (b - a).normalize_or(Vec2::X);
        Some((
            (v.rect.0 + a.x.round() as i32, v.rect.1 + a.y.round() as i32),
            (dir.x, dir.y),
        ))
    }

    /// Whether a click in viewport `id` still waits for its pick's answer (or to be taken).
    pub(crate) fn clicking(&self, id: &str) -> bool {
        viewport_input::click_queued(id) || self.views.get(id).is_some_and(|v| v.pick.is_some())
    }

    /// Viewport `id`'s camera now (`None` before it shows a map).
    pub(crate) fn camera(&self, id: &str) -> Option<Camera> {
        self.views.get(id)?.camera.map(|c| c.camera())
    }

    /// The camera that frames what viewport `id` shows.
    pub(crate) fn framing_camera(&self, id: &str) -> Option<Camera> {
        self.views
            .get(id)?
            .shown
            .as_ref()
            .map(|s| framing(s).camera())
    }

    /// Applies the input the host routed since the last frame to the cameras and the gizmos
    /// (whose drags edit `model`).
    fn steer(&mut self, model: &mut EditorModel, out: &mut Outcome) {
        let now = Instant::now();
        let step = self
            .last_frame
            .map_or(0.0, |t| (now - t).as_secs_f32().min(MAX_STEP));
        self.last_frame = Some(now);
        let flying = viewport_input::flying();
        let events = viewport_input::take_events();
        let camera = |v: &mut Viewport| -> Option<ViewCamera> {
            let shown = v.shown.as_ref()?;
            Some(*v.camera.get_or_insert_with(|| framing(shown)))
        };
        let dpr = self.dpr;
        for event in events {
            let id = match &event {
                Event::Drag { viewport, .. }
                | Event::Wheel { viewport, .. }
                | Event::Frame { viewport }
                | Event::Click { viewport, .. }
                | Event::Press { viewport, .. }
                | Event::Move { viewport, .. }
                | Event::Release { viewport }
                | Event::Gizmo { viewport, .. } => viewport.clone(),
            };
            let Some(v) = self.views.get_mut(&id) else {
                continue;
            };
            let (left, top) = (v.rect.0, v.rect.1);
            match event {
                Event::Press { x, y, .. } => {
                    v.gizmo_press = false;
                    // A drag whose release never came (the capture went elsewhere) ends.
                    if v.gizmo_drag.take().is_some() {
                        model.seal();
                    }
                    let at = Vec2::new((x - left) as f32, (y - top) as f32);
                    if let Some((g, view, placements, transforms)) = current_gizmo(model, v, dpr)
                        && let Some(handle) = gizmo::hit(&g, &view, at)
                        && let Some(shown) = v.shown.as_ref()
                    {
                        model.seal();
                        let drag = gizmo::Drag::start(&g, &v.gizmo, &view, handle, at, transforms);
                        v.gizmo_drag = Some(GizmoDrag {
                            doc: shown.doc,
                            placements,
                            drag,
                        });
                        v.gizmo_press = true;
                        v.settle_until = Some(Instant::now() + REDRAW);
                    }
                    continue;
                }
                Event::Move { x, y, snap, .. } => {
                    let Some(camera) = v.camera.map(|c| c.camera()) else {
                        continue;
                    };
                    let Some(d) = v.gizmo_drag.as_mut() else {
                        continue;
                    };
                    let view = gizmo::View::new(&camera, (v.rect.2, v.rect.3), dpr);
                    let at = Vec2::new((x - left) as f32, (y - top) as f32);
                    let transforms = d.drag.update(&view, at, snap);
                    match write_transforms(model, &id, d, &transforms) {
                        Ok(()) => out.edited = true,
                        Err(e) => {
                            out.problems.push(format!("Viewport: {e}"));
                            v.gizmo_drag = None;
                            model.seal();
                        }
                    }
                    v.settle_until = Some(Instant::now() + REDRAW);
                    continue;
                }
                Event::Release { .. } => {
                    if v.gizmo_drag.take().is_some() {
                        model.seal();
                        v.settle_until = Some(Instant::now() + REDRAW);
                    }
                    continue;
                }
                Event::Gizmo { key, .. } => {
                    match key {
                        GizmoKey::Tool(tool) => v.gizmo.tool = tool,
                        GizmoKey::ToggleSpace => {
                            v.gizmo.space = match v.gizmo.space {
                                GizmoSpace::World => GizmoSpace::Local,
                                _ => GizmoSpace::World,
                            }
                        }
                    }
                    v.gizmo_hover = None;
                    v.settle_until = Some(Instant::now() + REDRAW);
                    out.gizmo.push((id.clone(), v.gizmo));
                    continue;
                }
                // A click that pressed a gizmo handle selects nothing.
                Event::Click { .. } if v.gizmo_press => continue,
                _ => {}
            }
            if let Event::Click { x, y, pick, .. } = event {
                let (left, top, w, h) = v.rect;
                let (px, py) = (x - left, y - top);
                if let Some(shown) = v.shown.as_mut()
                    && (0..w as i32).contains(&px)
                    && (0..h as i32).contains(&py)
                {
                    shown.view.request_pick((px as u32, py as u32), CLICK);
                    v.pick = Some(pick);
                    // Renders for the answer and the new outlines; the scene is as it was.
                    v.settle_until = Some(Instant::now() + SETTLE);
                }
                continue;
            }
            let Some(mut cam) = camera(v) else { continue };
            match event {
                Event::Drag { drag, dx, dy, .. } => match drag {
                    Drag::Look => cam.look(dx, dy),
                    Drag::Orbit => cam.orbit(dx, dy),
                    Drag::Pan => cam.pan(dx, dy, v.rect.3 as f32),
                    Drag::Dolly => cam.dolly_drag(dy),
                },
                Event::Wheel { notches, .. } => {
                    if flying.as_ref().is_some_and(|(f, ..)| *f == id) {
                        cam.change_speed(notches);
                    } else {
                        cam.dolly(notches);
                    }
                }
                Event::Frame { .. } => {
                    if let Some(shown) = v.shown.as_ref() {
                        match shown.world.selection_bounds() {
                            Some(b) => cam.frame_sphere(b.center, b.radius),
                            None => cam = framing(shown),
                        }
                    }
                }
                Event::Click { .. }
                | Event::Press { .. }
                | Event::Move { .. }
                | Event::Release { .. }
                | Event::Gizmo { .. } => unreachable!("handled above"),
            }
            v.camera = Some(cam);
            v.changed();
        }
        if let Some((id, dir, boost)) = flying
            && dir != fe_math::Vec3::ZERO
            && let Some(v) = self.views.get_mut(&id)
            && let Some(mut cam) = camera(v)
        {
            cam.fly(dir, step, boost);
            v.camera = Some(cam);
            v.changed();
        }
    }

    /// Starts the renderer when a viewport first needs it, follows the documents, and
    /// renders every visible viewport.
    pub(crate) fn frame(&mut self, model: &mut EditorModel) -> Outcome {
        let mut out = Outcome::default();
        let wanted = self.views.values().any(|v| v.doc.is_some());
        self.poll_engine(wanted, &mut out);
        if !matches!(self.engine, Engine::Ready(_)) {
            return out;
        }
        self.steer(model, &mut out);
        let model: &EditorModel = model;
        let dpr = self.dpr;
        let Engine::Ready(engine) = &self.engine else {
            return out;
        };
        let started = Instant::now();
        if self.next_frame.is_some_and(|t| started < t) {
            return out;
        }
        let hover = viewport_input::hover();
        for (id, v) in self.views.iter_mut() {
            let (left, top, w, h) = v.rect;
            // Renders a little longer, for a change of outlines only.
            let redraw = |settle: &mut Option<Instant>| {
                let until = started + REDRAW;
                *settle = Some(settle.map_or(until, |t| t.max(until)));
            };
            let hovering = hover
                .as_ref()
                .filter(|(over, ..)| over == id)
                .map(|&(_, x, y)| (x - left, y - top))
                .filter(|&(x, y)| (0..w as i32).contains(&x) && (0..h as i32).contains(&y))
                .map(|(x, y)| (x as u32, y as u32));
            let result = follow(engine, model, v, &mut out).and_then(|()| {
                let Some(shown) = v.shown.as_mut() else {
                    return Ok(());
                };
                // The document's selection, outlined (a new world starts with none).
                let selected: Vec<usize> = selected_placements(model, shown.doc)
                    .into_iter()
                    .filter_map(|i| shown.placements.world_index(i))
                    .collect();
                if shown.world.set_selection(&selected) {
                    v.settle_until = Some(started + SETTLE);
                }
                for (tag, hit) in shown.view.take_picks(&shown.world) {
                    // In document indices; a locked placement is seen through.
                    let hit = hit.and_then(|i| shown.placements.doc_index(i));
                    let locked = hit.is_some_and(|i| shown.placements.locked(i));
                    if tag == HOVER {
                        let hit = if locked {
                            None
                        } else {
                            hit.and_then(|i| shown.placements.world_index(i))
                        };
                        v.hover_pending = false;
                        if v.hover_at.is_some() && shown.world.set_hover(hit) {
                            redraw(&mut v.settle_until);
                        }
                        continue;
                    }
                    let Some(pick) = v.pick.take() else { continue };
                    if locked {
                        // A click on a locked placement changes nothing.
                        continue;
                    }
                    let current = selected_pointers(model, shown.doc);
                    let hit = hit.map(|i| format!("{SCENES}/{i}"));
                    let next = crate::pick::next_selection(&current, hit.as_deref(), pick);
                    // Hitting something shows the selection in Details even when it was
                    // already selected.
                    if next != current || hit.is_some() {
                        out.select = Some((shown.doc, next));
                    }
                }
                // The gizmo: the handle under the cursor lights up.
                let shown_gizmo = match &v.gizmo_drag {
                    Some(_) => None,
                    None => current_gizmo(model, v, dpr).map(|(g, view, ..)| (g, view)),
                };
                let handle = shown_gizmo
                    .as_ref()
                    .zip(hovering)
                    .and_then(|((g, view), at)| {
                        gizmo::hit(g, view, Vec2::new(at.0 as f32, at.1 as f32))
                    });
                if handle != v.gizmo_hover {
                    v.gizmo_hover = handle;
                    redraw(&mut v.settle_until);
                }
                let Some(shown) = v.shown.as_mut() else {
                    return Ok(());
                };
                // The cursor's placement: picked again once it moved and the last answer came.
                match hovering {
                    None => {
                        v.hover_at = None;
                        if shown.world.set_hover(None) {
                            redraw(&mut v.settle_until);
                        }
                    }
                    Some(at) if v.hover_at != Some(at) && !v.hover_pending => {
                        shown.view.request_pick(at, HOVER);
                        v.hover_at = Some(at);
                        v.hover_pending = true;
                    }
                    Some(_) => {}
                }
                if w == 0 || h == 0 {
                    return Ok(());
                }
                let live = v.realtime || v.debug == DebugView::Reference;
                match v.settle_until {
                    Some(t) if started < t => {}
                    // A pick waits for frames to answer it.
                    _ if shown.view.pick_pending() => {}
                    _ if live => {}
                    _ => {
                        v.settle_until = None;
                        return Ok(());
                    }
                }
                let camera = v.camera.get_or_insert_with(|| framing(shown)).camera();
                let mut overlay = DrawList::default();
                if let Some(d) = &v.gizmo_drag {
                    let view = gizmo::View::new(&camera, (w, h), dpr);
                    gizmo::draw(&d.drag.gizmo(), &view, None, Some(&d.drag), &mut overlay);
                } else if let Some((g, view)) = &shown_gizmo {
                    gizmo::draw(g, view, v.gizmo_hover, None, &mut overlay);
                }
                shown.view.hold_gi(v.gi_until.is_none_or(|t| started >= t));
                shown
                    .view
                    .render(&mut shown.world, camera, (w, h), &overlay)
                    .map_err(|e| e.to_string())?;
                v.frames.push_back(Instant::now());
                Ok(())
            });
            if let Some(stats) = take_stats(v, started) {
                out.stats.push((id.clone(), stats));
            }
            match result {
                Ok(()) => v.problem = None,
                Err(e) => {
                    if v.problem.as_deref() != Some(e.as_str()) {
                        out.problems.push(format!("Viewport: {e}"));
                        v.problem = Some(e);
                    }
                }
            }
        }
        let took = started.elapsed();
        self.next_frame = (took > SLOW_FRAME).then(|| Instant::now() + took);
        out
    }

    /// Whether viewports render at all (not `--gpu none`).
    pub(crate) fn enabled(&self) -> bool {
        self.gpu.is_some()
    }

    /// The renderer's state now (for the automated run's checks).
    pub(crate) fn renderer(&self) -> &'static str {
        match self.engine {
            Engine::Idle => "idle",
            Engine::Starting(_) => "starting",
            Engine::Ready(_) => "ready",
            Engine::Unavailable => "unavailable",
        }
    }

    /// Viewport `id`'s last frame and the map file it shows (`None`: nothing rendered yet).
    pub(crate) fn capture(
        &mut self,
        id: &str,
        model: &EditorModel,
    ) -> Result<Option<(std::path::PathBuf, fe_platform::Image)>, String> {
        let Some(shown) = self.views.get_mut(id).and_then(|v| v.shown.as_mut()) else {
            return Ok(None);
        };
        let file = model
            .file(shown.doc)
            .map_err(|e| e.to_string())?
            .to_path_buf();
        let image = shown.view.capture().map_err(|e| e.to_string())?;
        Ok(image.map(|i| (file, i)))
    }

    fn poll_engine(&mut self, wanted: bool, out: &mut Outcome) {
        match &self.engine {
            Engine::Idle if wanted => match self.gpu {
                None => {
                    self.engine = Engine::Unavailable;
                    out.renderer = Some(RendererState::Unavailable {
                        reason: "turned off (--gpu none)".to_owned(),
                    });
                }
                Some(gpu) => {
                    let (tx, rx) = mpsc::channel();
                    let project = self.project.clone();
                    let gi = self.gi;
                    let spawned = std::thread::Builder::new()
                        .name("viewport-renderer".to_owned())
                        .spawn(move || {
                            let _ = tx.send(
                                ViewEngine::open(&project, gpu, gi).map_err(|e| e.to_string()),
                            );
                        });
                    match spawned {
                        Ok(_) => {
                            self.engine = Engine::Starting(rx);
                            out.renderer = Some(RendererState::Starting);
                        }
                        Err(e) => {
                            self.engine = Engine::Unavailable;
                            out.renderer = Some(RendererState::Unavailable {
                                reason: e.to_string(),
                            });
                        }
                    }
                }
            },
            Engine::Starting(rx) => match rx.try_recv() {
                Ok(Ok(engine)) => {
                    out.renderer = Some(RendererState::Ready {
                        adapter: engine.adapter(),
                    });
                    self.engine = Engine::Ready(Box::new(engine));
                }
                Ok(Err(reason)) => {
                    out.problems
                        .push(format!("The viewports' renderer did not start: {reason}"));
                    out.renderer = Some(RendererState::Unavailable { reason });
                    self.engine = Engine::Unavailable;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    let reason = "its thread stopped".to_owned();
                    out.renderer = Some(RendererState::Unavailable {
                        reason: reason.clone(),
                    });
                    out.problems
                        .push(format!("The viewports' renderer did not start: {reason}"));
                    self.engine = Engine::Unavailable;
                }
            },
            _ => {}
        }
    }
}

/// Brings what `v` shows up to date with its document: builds the world and view the first
/// time, updates the world in place after a change to lighting or placements (moved, hidden,
/// added, removed), and rebuilds both after any other (the instance field, GI, a first
/// placement in a map that had none).
fn follow(
    engine: &ViewEngine,
    model: &EditorModel,
    v: &mut Viewport,
    out: &mut Outcome,
) -> Result<(), String> {
    let Some(doc) = v.doc else {
        v.shown = None;
        return Ok(());
    };
    let (Ok(file), Ok(text)) = (model.file(doc), model.text(doc)) else {
        // Closed: the UI will drop the viewport's document.
        v.shown = None;
        return Ok(());
    };
    if v.shown
        .as_ref()
        .is_some_and(|s| s.doc == doc && s.text == text)
    {
        return Ok(());
    }
    if file.extension().is_none_or(|e| e != "fmap") {
        v.shown = None;
        return Err(format!("{} is not a map", file.display()));
    }
    let mut source = MapSource::parse(&text, file).map_err(|e| e.to_string())?;
    let placements = Placements::take_hidden(&mut source);
    let map = source.to_asset(file).map_err(|e| e.to_string())?;
    if let Some(shown) = v.shown.as_mut()
        && shown.doc == doc
        && shown.world.can_update(&map)
    {
        // Placements hidden or shown: the world's indices mean other placements now, so the
        // cursor's placement is asked again.
        if shown.placements.kept != placements.kept {
            shown.world.set_hover(None);
            v.hover_at = None;
        }
        shown.placements = placements;
        let result = shown.world.update(engine, map).map_err(|e| e.to_string());
        if result.is_ok() {
            shown.text = text;
        }
        v.changed();
        return result;
    }
    let world = MapWorld::build(engine, map).map_err(|e| e.to_string())?;
    let (_, _, w, h) = v.rect;
    let mut view = MapView::new(engine, &world, w.max(1), h.max(1)).map_err(|e| e.to_string())?;
    view.set_debug_view(v.debug);
    let swapchain = view
        .swapchain()
        .ok_or("the view has no swapchain")?
        .raw()
        .clone();
    // SAFETY: the swapchain lives in `view`, which the viewport keeps while the visual shows
    // it (a new view sets new content first).
    unsafe { v.visual.SetContent(&swapchain) }.map_err(|e| e.to_string())?;
    out.commit = true;
    if v.shown.as_ref().is_none_or(|s| s.doc != doc) {
        v.camera = None;
    }
    // Picks asked of the old view are not answered by the new one.
    v.pick = None;
    v.hover_at = None;
    v.hover_pending = false;
    v.changed();
    let mut shown = Shown {
        doc,
        text,
        world,
        view,
        placements,
    };
    show_editor_marks(v.lines, v.game_view, &mut shown);
    v.shown = Some(shown);
    Ok(())
}
