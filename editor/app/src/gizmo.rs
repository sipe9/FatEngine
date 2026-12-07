//! The transform gizmo: move, rotate and scale the selected placements in a viewport.
//!
//! - **Tools** (Q W E R, or the toolbar): select (no gizmo), move, rotate, scale. Scale is
//!   uniform (placements have one scale), so its three axis handles and its centre all do the
//!   same and light up together.
//! - **Axes** (X toggles World and Local, or the toolbar): World, the primary placement's own
//!   (Local), or the view's (Screen: right, up, towards the viewer).
//! - **Action centre** (the toolbar), as in Modo: where the gizmo stands and what rotation and
//!   scale turn about. Selection: the selection's bounds' centre. Pivot: the primary
//!   placement's origin. Individual: each placement about its own origin, and with Local axes
//!   along its own axes; the gizmo stands on the primary. Origin: the world's origin.
//! - **Handles:** axis arrows, plane squares and a centre square that moves in the view's
//!   plane; rings about each axis and one about the view direction; the scale tool's axes and
//!   centre. A handle lights up under the cursor; a drag shows only its handle and a readout.
//! - **Snapping** (the toolbar: on or off and a step for each kind; Ctrl while dragging turns
//!   it the other way): moves along World axes put the primary placement's position on a grid
//!   of the step, along other axes they snap the distance moved; turns snap the angle turned;
//!   scale snaps the primary placement's scale.
//!
//! The gizmo keeps its size on screen. This module is the geometry, hit testing, drag maths
//! and drawing (viewport.rs feeds it the camera, the selection and the mouse, and writes the
//! placements' new transforms as one undo step per drag).

use fe_editor_ipc::{ActionCenter, GizmoOptions, GizmoSnap, GizmoSpace, GizmoTool};
use fe_math::{Camera, Mat3, Quat, Vec2, Vec3};
use fe_platform::{DrawList, LinearRgb};

/// The gizmo's axis length on screen, in pixels at 1x.
const LENGTH_PX: f32 = 80.0;
/// How near a handle the cursor must be, in pixels at 1x.
const HIT_PX: f32 = 8.0;
/// Segments of a ring.
const RING_SEGMENTS: usize = 64;

const AXIS_COLORS: [LinearRgb; 3] = [[0.85, 0.06, 0.05], [0.18, 0.62, 0.04], [0.05, 0.22, 0.95]];
const HOVER_COLOR: LinearRgb = [1.0, 0.72, 0.0];
const VIEW_COLOR: LinearRgb = [0.75, 0.75, 0.75];
const SHADOW: LinearRgb = [0.0, 0.0, 0.0];

/// How the view projects: the camera's basis and the viewport's size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct View {
    eye: Vec3,
    forward: Vec3,
    right: Vec3,
    up: Vec3,
    tan_half: f32,
    aspect: f32,
    near: f32,
    size: Vec2,
    /// Device pixels per CSS pixel: handles keep their size on high-DPI screens.
    ui: f32,
}

impl View {
    /// The view of `camera` in a `size` pixels viewport (`look_at_rh` and a vertical field of
    /// view, as the renderer projects).
    pub(crate) fn new(camera: &Camera, size: (u32, u32), ui: f32) -> View {
        let forward = (camera.target - camera.position).normalize_or(Vec3::NEG_Z);
        let right = forward.cross(camera.up).normalize_or(Vec3::X);
        let up = right.cross(forward);
        let size = Vec2::new(size.0.max(1) as f32, size.1.max(1) as f32);
        View {
            eye: camera.position,
            forward,
            right,
            up,
            tan_half: (camera.fov_y * 0.5).tan(),
            aspect: size.x / size.y,
            near: camera.near,
            size,
            ui: if ui.is_finite() && ui > 0.0 { ui } else { 1.0 },
        }
    }

    /// `p` in viewport pixels (top-left origin); `None` behind the near plane.
    pub(crate) fn project(&self, p: Vec3) -> Option<Vec2> {
        let d = p - self.eye;
        let depth = d.dot(self.forward);
        if depth <= self.near {
            return None;
        }
        let x = d.dot(self.right) / (depth * self.tan_half * self.aspect);
        let y = d.dot(self.up) / (depth * self.tan_half);
        Some(Vec2::new(
            (x + 1.0) * 0.5 * self.size.x,
            (1.0 - y) * 0.5 * self.size.y,
        ))
    }

    /// The ray through pixel `at`: origin and unit direction.
    pub(crate) fn ray(&self, at: Vec2) -> (Vec3, Vec3) {
        let x = at.x / self.size.x * 2.0 - 1.0;
        let y = 1.0 - at.y / self.size.y * 2.0;
        let dir = self.forward
            + self.right * (x * self.tan_half * self.aspect)
            + self.up * (y * self.tan_half);
        (self.eye, dir.normalize())
    }

    /// World units per pixel at `p`'s depth.
    fn pixel_size(&self, p: Vec3) -> f32 {
        let depth = (p - self.eye).dot(self.forward).max(self.near);
        depth * 2.0 * self.tan_half / self.size.y
    }

    /// The view's axes as a rotation: right, up, towards the viewer.
    fn frame(&self) -> Quat {
        Quat::from_mat3(&Mat3::from_cols(self.right, self.up, -self.forward)).normalize()
    }
}

/// A placement's transform as the document has it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Transform {
    pub translation: Vec3,
    /// Euler degrees, as typed (`fe_math::rotation_from_euler_degrees`).
    pub rotation: [f32; 3],
    pub scale: f32,
}

impl Transform {
    fn quat(&self) -> Quat {
        fe_math::rotation_from_euler_degrees(self.rotation)
    }
}

/// A part of the gizmo the mouse can take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Handle {
    /// Along gizmo axis 0, 1 or 2 (the scale tool: uniform).
    Axis(usize),
    /// In the plane across axis `n` (move).
    Plane(usize),
    /// Move in the view's plane, or scale uniformly.
    Center,
    /// About gizmo axis 0, 1 or 2.
    Ring(usize),
    /// About the view direction.
    ViewRing,
}

/// Where the gizmo stands and how it is turned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Gizmo {
    pub tool: GizmoTool,
    pub pivot: Vec3,
    /// The gizmo's axes (columns of this rotation).
    pub frame: Quat,
    /// Its axis length in world units (constant on screen).
    pub length: f32,
}

impl Gizmo {
    pub(crate) fn axis(&self, i: usize) -> Vec3 {
        self.frame * Vec3::AXES[i]
    }
}

/// The gizmo for `items` (the primary last) with `options`, standing where the action centre
/// says (`bounds_center`: the selection's bounds' centre). `None`: no tool, nothing selected,
/// or the pivot is behind the camera.
pub(crate) fn place(
    options: &GizmoOptions,
    items: &[Transform],
    bounds_center: Option<Vec3>,
    view: &View,
) -> Option<Gizmo> {
    if options.tool == GizmoTool::Select {
        return None;
    }
    let primary = items.last()?;
    let pivot = match options.center {
        ActionCenter::Selection => bounds_center.unwrap_or(primary.translation),
        ActionCenter::Pivot | ActionCenter::Individual => primary.translation,
        ActionCenter::Origin => Vec3::ZERO,
    };
    view.project(pivot)?;
    let frame = match options.space {
        GizmoSpace::World => Quat::IDENTITY,
        GizmoSpace::Local => primary.quat(),
        GizmoSpace::Screen => view.frame(),
    };
    Some(Gizmo {
        tool: options.tool,
        pivot,
        frame,
        length: LENGTH_PX * view.ui * view.pixel_size(pivot),
    })
}

/// Distance from `p` to the segment `a`..`b` (pixels).
fn segment_distance(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let t = if ab.length_squared() > 1e-6 {
        ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0)
    } else {
        0.0
    };
    p.distance(a + ab * t)
}

/// Whether `p` is inside the convex polygon `poly` (either winding).
fn inside(p: Vec2, poly: &[Vec2]) -> bool {
    let mut sign = 0.0f32;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        let c = (b - a).perp_dot(p - a);
        if c.abs() < 1e-6 {
            continue;
        }
        if sign == 0.0 {
            sign = c.signum();
        } else if c.signum() != sign {
            return false;
        }
    }
    true
}

/// How much axis `a` faces the viewer at the gizmo (1: straight at it, an arrow seen as a dot).
fn facing(g: &Gizmo, view: &View, a: Vec3) -> f32 {
    a.dot((g.pivot - view.eye).normalize_or(view.forward)).abs()
}

/// An axis seen nearly end-on is not drawn or hit.
const END_ON: f32 = 0.97;
/// A plane seen nearly edge-on is not drawn or hit.
const EDGE_ON: f32 = 0.2;

/// The plane handle across axis `n`: its corners.
fn plane_corners(g: &Gizmo, n: usize) -> [Vec3; 4] {
    let (u, v) = (g.axis((n + 1) % 3), g.axis((n + 2) % 3));
    let (lo, hi) = (0.22 * g.length, 0.42 * g.length);
    [
        g.pivot + u * lo + v * lo,
        g.pivot + u * hi + v * lo,
        g.pivot + u * hi + v * hi,
        g.pivot + u * lo + v * hi,
    ]
}

/// Ring `i`'s points (a closed loop: the last repeats the first).
fn ring_points(g: &Gizmo, i: usize) -> Vec<Vec3> {
    let (u, v) = (g.axis((i + 1) % 3), g.axis((i + 2) % 3));
    (0..=RING_SEGMENTS)
        .map(|k| {
            let a = k as f32 / RING_SEGMENTS as f32 * std::f32::consts::TAU;
            g.pivot + (u * a.cos() + v * a.sin()) * g.length
        })
        .collect()
}

/// The view ring's radius in pixels.
fn view_ring_px(view: &View) -> f32 {
    LENGTH_PX * 1.18 * view.ui
}

/// The handle under `at` (viewport pixels), if any.
pub(crate) fn hit(g: &Gizmo, view: &View, at: Vec2) -> Option<Handle> {
    let center = view.project(g.pivot)?;
    let reach = HIT_PX * view.ui;
    let mut best: Option<(f32, Handle)> = None;
    let consider = |best: &mut Option<(f32, Handle)>, d: f32, h: Handle| {
        if d <= reach && best.is_none_or(|(bd, _)| d < bd) {
            *best = Some((d, h));
        }
    };
    match g.tool {
        GizmoTool::Select => None,
        GizmoTool::Move | GizmoTool::Scale => {
            if at.distance(center) <= reach * 1.25 {
                return Some(Handle::Center);
            }
            for i in 0..3 {
                let a = g.axis(i);
                if facing(g, view, a) > END_ON {
                    continue;
                }
                let (Some(p0), Some(p1)) = (
                    view.project(g.pivot + a * g.length * 0.18),
                    view.project(g.pivot + a * g.length),
                ) else {
                    continue;
                };
                consider(&mut best, segment_distance(at, p0, p1), Handle::Axis(i));
            }
            if best.is_some() {
                return best.map(|(_, h)| h);
            }
            if g.tool == GizmoTool::Move {
                for n in 0..3 {
                    if facing(g, view, g.axis(n)) < EDGE_ON {
                        continue;
                    }
                    let corners: Option<Vec<Vec2>> = plane_corners(g, n)
                        .iter()
                        .map(|&p| view.project(p))
                        .collect();
                    if corners.is_some_and(|c| inside(at, &c)) {
                        return Some(Handle::Plane(n));
                    }
                }
            }
            None
        }
        GizmoTool::Rotate => {
            let toward = (view.eye - g.pivot).normalize_or(-view.forward);
            // Front halves first: a ring's back half lies behind the others' front.
            for front in [true, false] {
                for i in 0..3 {
                    let points = ring_points(g, i);
                    for pair in points.windows(2) {
                        let mid = (pair[0] + pair[1]) * 0.5;
                        if ((mid - g.pivot).dot(toward) >= -1e-4 * g.length) != front {
                            continue;
                        }
                        if let (Some(a), Some(b)) = (view.project(pair[0]), view.project(pair[1])) {
                            consider(&mut best, segment_distance(at, a, b), Handle::Ring(i));
                        }
                    }
                }
                if front {
                    consider(
                        &mut best,
                        (at.distance(center) - view_ring_px(view)).abs(),
                        Handle::ViewRing,
                    );
                }
                if best.is_some() {
                    break;
                }
            }
            best.map(|(_, h)| h)
        }
    }
}

/// The parameter along the line `origin + t * dir` closest to the ray `(ro, rd)`.
fn line_param(origin: Vec3, dir: Vec3, ro: Vec3, rd: Vec3) -> Option<f32> {
    // Closest points of two lines.
    let w = origin - ro;
    let (a, b, c) = (dir.dot(dir), dir.dot(rd), rd.dot(rd));
    let (d, e) = (dir.dot(w), rd.dot(w));
    let denom = a * c - b * b;
    if denom.abs() < 1e-8 {
        return None;
    }
    Some((b * e - c * d) / denom)
}

/// Where the ray `(ro, rd)` meets the plane through `p` with normal `n`.
fn plane_hit(p: Vec3, n: Vec3, ro: Vec3, rd: Vec3) -> Option<Vec3> {
    let denom = rd.dot(n);
    if denom.abs() < 1e-6 {
        return None;
    }
    let t = (p - ro).dot(n) / denom;
    (t > 0.0).then(|| ro + rd * t)
}

fn snap(v: f32, step: f32) -> f32 {
    (v / step).round() * step
}

/// The equivalent of Euler angles `e` nearest `near` (the same rotation, angles unwrapped by
/// whole turns, or the other triple of the rotation): typed angles stay as typed while turning.
fn nearest_euler(q: Quat, near: [f32; 3]) -> [f32; 3] {
    let a = fe_math::euler_degrees_from_rotation(q);
    let b = [180.0 - a[0], a[1] + 180.0, a[2] + 180.0];
    let unwrap = |e: [f32; 3]| {
        let mut out = [0.0; 3];
        for k in 0..3 {
            out[k] = e[k] + ((near[k] - e[k]) / 360.0).round() * 360.0;
        }
        out
    };
    let (a, b) = (unwrap(a), unwrap(b));
    let cost = |e: [f32; 3]| (0..3).map(|k| (e[k] - near[k]).abs()).sum::<f32>();
    let pick = if cost(b) + 1e-3 < cost(a) { b } else { a };
    pick.map(|d| ((d * 1e4).round() / 1e4) + 0.0)
}

/// Rounds a document value (1e-4: millimetres in metres, ten-thousandths of a scale).
fn round4(v: f32) -> f32 {
    (v * 1e4).round() / 1e4 + 0.0
}

/// A drag of a handle, from the press to the release.
#[derive(Debug, Clone)]
pub(crate) struct Drag {
    pub handle: Handle,
    tool: GizmoTool,
    /// The axes and snapping at the press.
    space: GizmoSpace,
    snap: GizmoSnap,
    /// The gizmo at the press.
    start: Gizmo,
    /// The placements at the press, and what each turns about and along.
    items: Vec<Transform>,
    centers: Vec<Vec3>,
    frames: Vec<Quat>,
    press: Vec2,
    /// Move: the press's point on the axis (its parameter) or plane.
    grab: Vec3,
    grab_t: f32,
    /// Rotate: the press's direction from the pivot in the ring's plane, and the angle so far
    /// (radians, unwrapped across turns), the last raw angle, and whether the ring is seen
    /// face-on enough to follow the cursor round (else: along its tangent).
    from: Vec3,
    angle: f32,
    last_raw: f32,
    around: bool,
    /// Rotate edge-on: the tangent on screen at the press (unit) and the ring's radius there.
    tangent: Vec2,
    /// The latest amount, for the readout: move (gizmo axes), degrees, scale.
    pub amount: Vec3,
    /// How far the primary placement moved (the gizmo moves with it).
    moved: Vec3,
    /// Rotate: the angles last written, which the next stay near (whole turns count).
    turned: Vec<[f32; 3]>,
    /// The cursor now.
    pub at: Vec2,
}

impl Drag {
    /// Starts dragging `handle` of `g` at `at`, the placements as `items` (the primary last).
    pub(crate) fn start(
        g: &Gizmo,
        options: &GizmoOptions,
        view: &View,
        handle: Handle,
        at: Vec2,
        items: Vec<Transform>,
    ) -> Drag {
        let individual = options.center == ActionCenter::Individual;
        let centers = items
            .iter()
            .map(|t| if individual { t.translation } else { g.pivot })
            .collect();
        let frames = items
            .iter()
            .map(|t| {
                if individual && options.space == GizmoSpace::Local {
                    t.quat()
                } else {
                    g.frame
                }
            })
            .collect();
        let (ro, rd) = view.ray(at);
        let mut drag = Drag {
            handle,
            tool: g.tool,
            space: options.space,
            snap: options.snap,
            start: *g,
            items,
            centers,
            frames,
            press: at,
            grab: g.pivot,
            grab_t: 0.0,
            from: Vec3::ZERO,
            angle: 0.0,
            last_raw: 0.0,
            around: false,
            tangent: Vec2::X,
            amount: Vec3::ZERO,
            moved: Vec3::ZERO,
            turned: Vec::new(),
            at,
        };
        drag.turned = drag.items.iter().map(|t| t.rotation).collect();
        match (g.tool, handle) {
            (GizmoTool::Move, Handle::Axis(i)) => {
                drag.grab_t = line_param(g.pivot, g.axis(i), ro, rd).unwrap_or(0.0);
            }
            (GizmoTool::Move, Handle::Plane(n)) => {
                drag.grab = plane_hit(g.pivot, g.axis(n), ro, rd).unwrap_or(g.pivot);
            }
            (GizmoTool::Move, Handle::Center) => {
                drag.grab = plane_hit(g.pivot, view.forward, ro, rd).unwrap_or(g.pivot);
            }
            (GizmoTool::Rotate, _) => {
                let n = drag.rotation_axis(view);
                drag.around = n.dot(rd).abs() > 0.25;
                let on_plane = plane_hit(g.pivot, n, ro, rd)
                    .map(|p| p - g.pivot)
                    .filter(|v| v.length() > 1e-5 * g.length);
                // Edge-on, or the ray misses the plane: the ring point nearest the press.
                let from = on_plane.unwrap_or_else(|| {
                    let toward = ro + rd * rd.dot(g.pivot - ro) - g.pivot;
                    toward - n * toward.dot(n)
                });
                drag.from = from.normalize_or(g.axis(0));
                let point = g.pivot + drag.from * g.length;
                let along = n.cross(drag.from);
                if let (Some(a), Some(b)) = (
                    view.project(point),
                    view.project(point + along * g.length * 0.1),
                ) {
                    drag.tangent = (b - a).normalize_or(Vec2::X);
                }
            }
            _ => {}
        }
        drag
    }

    /// The world axis a rotation turns about (the gizmo's).
    fn rotation_axis(&self, view: &View) -> Vec3 {
        match self.handle {
            Handle::Ring(i) => self.start.axis(i),
            _ => -view.forward,
        }
    }

    /// The gizmo now: where it was at the press, moved with the primary placement.
    pub(crate) fn gizmo(&self) -> Gizmo {
        Gizmo {
            pivot: self.start.pivot + self.moved,
            ..self.start
        }
    }

    /// What an undo entry calls the drag.
    pub(crate) fn label(&self) -> &'static str {
        match self.tool {
            GizmoTool::Rotate => "Rotate",
            GizmoTool::Scale => "Scale",
            _ => "Move",
        }
    }

    /// Snaps a move of the primary placement: on World axes its position lands on the grid
    /// (per component in `axes`), on others the move itself.
    fn snap_move(&self, d: Vec3, axes: [bool; 3], step: f32) -> Vec3 {
        let p0 = self.items.last().map_or(Vec3::ZERO, |t| t.translation);
        let mut out = d;
        for k in 0..3 {
            if axes[k] {
                out[k] = if self.space == GizmoSpace::World {
                    snap(p0[k] + d[k], step) - p0[k]
                } else {
                    snap(d[k], step)
                };
            }
        }
        out
    }

    /// The cursor moved to `at` (`invert`: Ctrl, which turns snapping the other way): the
    /// placements' new transforms, in order.
    pub(crate) fn update(&mut self, view: &View, at: Vec2, invert: bool) -> Vec<Transform> {
        self.at = at;
        let g = self.start;
        let (ro, rd) = view.ray(at);
        let on = |enabled: bool, step: f32| (enabled != invert && step > 0.0).then_some(step);
        let snap_move = on(self.snap.move_on, self.snap.move_step);
        let snap_turn = on(self.snap.rotate_on, self.snap.rotate_step);
        let snap_scale = on(self.snap.scale_on, self.snap.scale_step);
        match self.tool {
            GizmoTool::Move => {
                // The move in the gizmo's axes (Center: in the world, the same for every one).
                let local = match self.handle {
                    Handle::Axis(i) => {
                        let t = line_param(g.pivot, g.axis(i), ro, rd).unwrap_or(self.grab_t);
                        let mut l = Vec3::AXES[i] * (t - self.grab_t);
                        if let Some(step) = snap_move {
                            let mut axes = [false; 3];
                            axes[i] = true;
                            l = self.snap_move(l, axes, step);
                        }
                        l
                    }
                    Handle::Plane(n) => {
                        let hit = plane_hit(g.pivot, g.axis(n), ro, rd).unwrap_or(self.grab);
                        let mut l = g.frame.inverse() * (hit - self.grab);
                        l[n] = 0.0;
                        if let Some(step) = snap_move {
                            let mut axes = [true; 3];
                            axes[n] = false;
                            l = self.snap_move(l, axes, step);
                        }
                        l
                    }
                    _ => {
                        let hit = plane_hit(g.pivot, view.forward, ro, rd).unwrap_or(self.grab);
                        let mut d = hit - self.grab;
                        if let Some(step) = snap_move {
                            // In the world's axes whatever the gizmo's: a grid position.
                            let p0 = self.items.last().map_or(Vec3::ZERO, |t| t.translation);
                            d = (p0 + d).map(|v| snap(v, step)) - p0;
                        }
                        self.amount = d;
                        self.moved = d;
                        return self
                            .items
                            .iter()
                            .map(|t| Transform {
                                translation: (t.translation + d).map(round4),
                                ..*t
                            })
                            .collect();
                    }
                };
                self.amount = local;
                self.moved = self.frames.last().map_or(Vec3::ZERO, |f| *f * local);
                self.items
                    .iter()
                    .zip(&self.frames)
                    .map(|(t, f)| Transform {
                        translation: (t.translation + *f * local).map(round4),
                        ..*t
                    })
                    .collect()
            }
            GizmoTool::Rotate => {
                let n = self.rotation_axis(view);
                if self.around {
                    if let Some(p) = plane_hit(g.pivot, n, ro, rd) {
                        let v = p - g.pivot;
                        if v.length() > 1e-5 * g.length {
                            let raw = n.dot(self.from.cross(v)).atan2(self.from.dot(v));
                            let mut step = raw - self.last_raw;
                            if step > std::f32::consts::PI {
                                step -= std::f32::consts::TAU;
                            } else if step < -std::f32::consts::PI {
                                step += std::f32::consts::TAU;
                            }
                            self.angle += step;
                            self.last_raw = raw;
                        }
                    }
                } else {
                    let radius = (LENGTH_PX * view.ui).max(1.0);
                    self.angle = (at - self.press).dot(self.tangent) / radius;
                }
                let mut degrees = self.angle.to_degrees();
                if let Some(step) = snap_turn {
                    degrees = snap(degrees, step);
                }
                self.amount = Vec3::splat(degrees);
                let radians = degrees.to_radians();
                let out: Vec<Transform> = self
                    .items
                    .iter()
                    .zip(self.centers.iter().zip(&self.frames))
                    .zip(&self.turned)
                    .map(|((t, (c, f)), near)| {
                        let axis = match self.handle {
                            Handle::Ring(i) => *f * Vec3::AXES[i],
                            _ => n,
                        };
                        let turn = Quat::from_axis_angle(axis.normalize(), radians);
                        Transform {
                            translation: (*c + turn * (t.translation - *c)).map(round4),
                            rotation: nearest_euler(turn * t.quat(), *near),
                            scale: t.scale,
                        }
                    })
                    .collect();
                self.turned = out.iter().map(|t| t.rotation).collect();
                out
            }
            _ => {
                // Uniform scale: along the axis on screen, or right and up for the centre.
                let length_px = (LENGTH_PX * view.ui).max(1.0);
                let d = at - self.press;
                let along = match self.handle {
                    Handle::Axis(i) => {
                        let (Some(a), Some(b)) = (
                            view.project(g.pivot),
                            view.project(g.pivot + g.axis(i) * g.length),
                        ) else {
                            return self.items.clone();
                        };
                        d.dot((b - a).normalize_or(Vec2::X))
                    }
                    _ => d.x - d.y,
                };
                let mut s = (1.0 + along / length_px).max(0.01);
                if let Some(step) = snap_scale {
                    // The primary placement's scale on the step (never below one step).
                    let s0 = self.items.last().map_or(1.0, |t| t.scale).max(1e-4);
                    s = snap(s0 * s, step).max(step) / s0;
                }
                self.amount = Vec3::splat(s);
                self.items
                    .iter()
                    .zip(&self.centers)
                    .map(|(t, c)| Transform {
                        translation: (*c + (t.translation - *c) * s).map(round4),
                        rotation: t.rotation,
                        scale: round4((t.scale * s).max(1e-4)),
                    })
                    .collect()
            }
        }
    }

    /// The readout by the cursor: the move in the gizmo's axes, the angle or the scale.
    pub(crate) fn readout(&self) -> String {
        let a = self.amount;
        match self.tool {
            GizmoTool::Rotate => format!("{:.1}°", a.x),
            GizmoTool::Scale => format!("×{:.2}", a.x),
            _ => format!("{:.2}  {:.2}  {:.2} m", a.x, a.y, a.z),
        }
    }
}

/// Draws `g` into `out`: `hover` lights up, and during `drag` only the dragged handle shows
/// (moved with the selection), with the readout by the cursor.
pub(crate) fn draw(
    g: &Gizmo,
    view: &View,
    hover: Option<Handle>,
    drag: Option<&Drag>,
    out: &mut DrawList,
) {
    let ui = view.ui;
    let lit = |h: Handle| -> bool {
        let shown = drag.map(|d| d.handle).or(hover);
        match (g.tool, shown) {
            (_, None) => false,
            // Every scale handle does the same: they light up together.
            (GizmoTool::Scale, Some(_)) => true,
            (_, Some(s)) => s == h,
        }
    };
    let visible = |h: Handle| drag.is_none_or(|d| d.handle == h || g.tool == GizmoTool::Scale);
    let color = |h: Handle, base: LinearRgb| if lit(h) { HOVER_COLOR } else { base };
    let line = |out: &mut DrawList, a: Vec2, b: Vec2, width: f32, c: LinearRgb, alpha: f32| {
        out.line(a.into(), b.into(), width + 2.0 * ui, SHADOW, alpha * 0.45);
        out.line(a.into(), b.into(), width, c, alpha);
    };
    let square = |out: &mut DrawList, p: Vec2, half: f32, c: LinearRgb, alpha: f32| {
        let (a, b, cc, d) = (
            p + Vec2::new(-half, -half),
            p + Vec2::new(half, -half),
            p + Vec2::new(half, half),
            p + Vec2::new(-half, half),
        );
        let edge = ui;
        out.triangle(
            [
                (a - Vec2::splat(edge)).into(),
                (b + Vec2::new(edge, -edge)).into(),
                (cc + Vec2::splat(edge)).into(),
            ],
            SHADOW,
            alpha * 0.45,
        );
        out.triangle(
            [
                (a - Vec2::splat(edge)).into(),
                (cc + Vec2::splat(edge)).into(),
                (d + Vec2::new(-edge, edge)).into(),
            ],
            SHADOW,
            alpha * 0.45,
        );
        out.triangle([a.into(), b.into(), cc.into()], c, alpha);
        out.triangle([a.into(), cc.into(), d.into()], c, alpha);
    };
    let Some(center) = view.project(g.pivot) else {
        return;
    };
    // Far handles first.
    let mut order = [0usize, 1, 2];
    let depth = |i: usize| (g.pivot + g.axis(i) * g.length - view.eye).dot(view.forward);
    order.sort_by(|&a, &b| depth(b).total_cmp(&depth(a)));
    match g.tool {
        GizmoTool::Select => {}
        GizmoTool::Move | GizmoTool::Scale => {
            if g.tool == GizmoTool::Move {
                for &n in &order {
                    let h = Handle::Plane(n);
                    if !visible(h) || facing(g, view, g.axis(n)) < EDGE_ON {
                        continue;
                    }
                    let corners: Option<Vec<Vec2>> = plane_corners(g, n)
                        .iter()
                        .map(|&p| view.project(p))
                        .collect();
                    let Some(c) = corners else { continue };
                    let base = color(h, AXIS_COLORS[n]);
                    let alpha = if lit(h) { 0.6 } else { 0.3 };
                    out.triangle([c[0].into(), c[1].into(), c[2].into()], base, alpha);
                    out.triangle([c[0].into(), c[2].into(), c[3].into()], base, alpha);
                    for k in 0..4 {
                        out.line(c[k].into(), c[(k + 1) % 4].into(), ui, base, 0.9);
                    }
                }
            }
            for &i in &order {
                let h = Handle::Axis(i);
                let a = g.axis(i);
                if !visible(h) || facing(g, view, a) > END_ON {
                    continue;
                }
                let tip_at = if g.tool == GizmoTool::Move { 0.8 } else { 0.92 };
                let (Some(p0), Some(p1), Some(tip)) = (
                    view.project(g.pivot + a * g.length * 0.18),
                    view.project(g.pivot + a * g.length * tip_at),
                    view.project(g.pivot + a * g.length),
                ) else {
                    continue;
                };
                let c = color(h, AXIS_COLORS[i]);
                line(out, p0, p1, 2.5 * ui, c, 1.0);
                if g.tool == GizmoTool::Move {
                    // A cone: a triangle from the tip to its base's width on screen.
                    let side = (tip - p1).perp().normalize_or(Vec2::Y) * 6.0 * ui;
                    let pts = [tip, p1 + side, p1 - side];
                    out.triangle(
                        [
                            (tip + (tip - p1).normalize_or(Vec2::X) * ui).into(),
                            (pts[1] + side.normalize_or(Vec2::Y) * ui).into(),
                            (pts[2] - side.normalize_or(Vec2::Y) * ui).into(),
                        ],
                        SHADOW,
                        0.45,
                    );
                    out.triangle([pts[0].into(), pts[1].into(), pts[2].into()], c, 1.0);
                } else {
                    square(out, tip, 5.0 * ui, c, 1.0);
                }
            }
            if visible(Handle::Center) {
                let c = color(Handle::Center, VIEW_COLOR);
                let half = if g.tool == GizmoTool::Scale { 6.0 } else { 5.0 } * ui;
                square(out, center, half, c, 0.95);
            }
        }
        GizmoTool::Rotate => {
            let toward = (view.eye - g.pivot).normalize_or(-view.forward);
            if visible(Handle::ViewRing) {
                let c = color(Handle::ViewRing, VIEW_COLOR);
                let r = view_ring_px(view);
                let n = RING_SEGMENTS;
                for k in 0..n {
                    let a0 = k as f32 / n as f32 * std::f32::consts::TAU;
                    let a1 = (k + 1) as f32 / n as f32 * std::f32::consts::TAU;
                    let p0 = center + Vec2::new(a0.cos(), a0.sin()) * r;
                    let p1 = center + Vec2::new(a1.cos(), a1.sin()) * r;
                    line(out, p0, p1, 2.0 * ui, c, 0.9);
                }
            }
            // Back halves, then front halves.
            for front in [false, true] {
                for &i in &order {
                    let h = Handle::Ring(i);
                    if !visible(h) {
                        continue;
                    }
                    let c = color(h, AXIS_COLORS[i]);
                    let points = ring_points(g, i);
                    for pair in points.windows(2) {
                        let mid = (pair[0] + pair[1]) * 0.5;
                        if ((mid - g.pivot).dot(toward) >= -1e-4 * g.length) != front {
                            continue;
                        }
                        let (Some(a), Some(b)) = (view.project(pair[0]), view.project(pair[1]))
                        else {
                            continue;
                        };
                        if front {
                            line(out, a, b, 2.5 * ui, c, 1.0);
                        } else {
                            out.line(a.into(), b.into(), 1.5 * ui, c, 0.35);
                        }
                    }
                }
            }
            // The angle swept so far, as a pie in the ring's plane.
            if let Some(d) = drag {
                let n = d.rotation_axis(view).normalize();
                let degrees = d.amount.x;
                let steps = ((degrees.abs() / 5.0).ceil() as usize).clamp(1, 72);
                let sweep = degrees.clamp(-360.0, 360.0).to_radians();
                let radius = g.length * 0.95;
                let point = |k: usize| {
                    let a = sweep * k as f32 / steps as f32;
                    view.project(g.pivot + Quat::from_axis_angle(n, a) * d.from * radius)
                };
                for k in 0..steps {
                    if let (Some(a), Some(b)) = (point(k), point(k + 1)) {
                        out.triangle([center.into(), a.into(), b.into()], HOVER_COLOR, 0.22);
                    }
                }
                if let Some(a) = point(0) {
                    line(out, center, a, 1.5 * ui, HOVER_COLOR, 0.9);
                }
                if let Some(b) = point(steps) {
                    line(out, center, b, 1.5 * ui, HOVER_COLOR, 0.9);
                }
            }
        }
    }
    if let Some(d) = drag {
        let text = d.readout();
        let size = (14.0 * ui).round() as u32;
        let x = (d.at.x + 18.0 * ui).round() as i32;
        let y = (d.at.y + 14.0 * ui).round() as i32;
        let width = (text.chars().count() as f32 * size as f32 * 0.6 + 10.0 * ui) as u32;
        out.rect(
            x - (5.0 * ui) as i32,
            y - (3.0 * ui) as i32,
            width,
            size + (6.0 * ui) as u32,
            [0.02, 0.02, 0.02],
        );
        out.text(x, y, size, [0.95, 0.95, 0.95], text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera() -> Camera {
        Camera {
            position: Vec3::new(0.0, 0.0, 10.0),
            target: Vec3::ZERO,
            up: Vec3::Y,
            fov_y: 60f32.to_radians(),
            near: 0.1,
            far: 1000.0,
        }
    }

    fn view() -> View {
        View::new(&camera(), (800, 600), 1.0)
    }

    fn options(tool: GizmoTool, space: GizmoSpace, center: ActionCenter) -> GizmoOptions {
        GizmoOptions {
            tool,
            space,
            center,
            snap: GizmoSnap::default(),
        }
    }

    fn at(translation: [f32; 3], rotation: [f32; 3]) -> Transform {
        Transform {
            translation: Vec3::from(translation),
            rotation,
            scale: 1.0,
        }
    }

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-3
    }

    #[test]
    fn projection_and_rays_agree() {
        let v = view();
        let center = v.project(Vec3::ZERO).unwrap();
        assert!((center - Vec2::new(400.0, 300.0)).length() < 1e-3);
        // Right on screen is +x, up on screen is +y.
        assert!(v.project(Vec3::X).unwrap().x > 400.0);
        assert!(v.project(Vec3::Y).unwrap().y < 300.0);
        assert!(v.project(Vec3::new(0.0, 0.0, 20.0)).is_none(), "behind");
        let p = Vec3::new(1.5, -2.0, 3.0);
        let (o, d) = v.ray(v.project(p).unwrap());
        let along = (p - o).dot(d);
        assert!(close(o + d * along, p));
    }

    #[test]
    fn the_gizmo_stands_where_the_action_centre_says_and_turns_with_the_axes() {
        let v = view();
        let items = [
            at([1.0, 0.0, 0.0], [0.0, 0.0, 0.0]),
            at([3.0, 1.0, 0.0], [0.0, 90.0, 0.0]),
        ];
        let bounds = Some(Vec3::new(2.0, 0.5, 0.0));
        let place_with = |space, center| {
            place(&options(GizmoTool::Move, space, center), &items, bounds, &v).unwrap()
        };
        assert_eq!(
            place_with(GizmoSpace::World, ActionCenter::Selection).pivot,
            Vec3::new(2.0, 0.5, 0.0)
        );
        assert_eq!(
            place_with(GizmoSpace::World, ActionCenter::Pivot).pivot,
            Vec3::new(3.0, 1.0, 0.0)
        );
        assert_eq!(
            place_with(GizmoSpace::World, ActionCenter::Origin).pivot,
            Vec3::ZERO
        );
        let local = place_with(GizmoSpace::Local, ActionCenter::Pivot);
        // Yaw 90 degrees: the local x axis points along -z.
        assert!(close(local.axis(0), Vec3::NEG_Z), "{:?}", local.axis(0));
        let screen = place_with(GizmoSpace::Screen, ActionCenter::Pivot);
        assert!(close(screen.axis(2), Vec3::Z), "towards the viewer");
        assert!(
            place(
                &options(GizmoTool::Select, GizmoSpace::World, ActionCenter::Pivot),
                &items,
                bounds,
                &v
            )
            .is_none()
        );
        // The same size on screen near and far.
        let near = place(
            &options(GizmoTool::Move, GizmoSpace::World, ActionCenter::Pivot),
            &[at([0.0, 0.0, 5.0], [0.0; 3])],
            None,
            &v,
        )
        .unwrap();
        let far = place_with(GizmoSpace::World, ActionCenter::Origin);
        let px = |g: &Gizmo| {
            (v.project(g.pivot + Vec3::X * g.length).unwrap() - v.project(g.pivot).unwrap())
                .length()
        };
        assert!((px(&near) - LENGTH_PX).abs() < 0.5 && (px(&far) - LENGTH_PX).abs() < 0.5);
    }

    #[test]
    fn handles_are_hit_where_they_are_drawn() {
        let v = view();
        let items = [at([0.0; 3], [0.0; 3])];
        let g = place(
            &options(GizmoTool::Move, GizmoSpace::World, ActionCenter::Pivot),
            &items,
            None,
            &v,
        )
        .unwrap();
        let c = v.project(Vec3::ZERO).unwrap();
        assert_eq!(hit(&g, &v, c), Some(Handle::Center));
        assert_eq!(hit(&g, &v, c + Vec2::new(60.0, 2.0)), Some(Handle::Axis(0)));
        assert_eq!(
            hit(&g, &v, c + Vec2::new(-1.0, -50.0)),
            Some(Handle::Axis(1))
        );
        // The z axis points at the viewer: not drawn, not hit; its plane (xy) faces it.
        assert_eq!(
            hit(&g, &v, c + Vec2::new(25.0, -25.0)),
            Some(Handle::Plane(2))
        );
        assert_eq!(hit(&g, &v, c + Vec2::new(-60.0, 60.0)), None);
        let rot = Gizmo {
            tool: GizmoTool::Rotate,
            ..g
        };
        // The z ring faces the viewer: a circle of the axis length (x and y are edge-on lines).
        assert_eq!(
            hit(
                &rot,
                &v,
                c + Vec2::splat(LENGTH_PX * std::f32::consts::FRAC_1_SQRT_2)
            ),
            Some(Handle::Ring(2))
        );
        assert_eq!(
            hit(&rot, &v, c + Vec2::new(LENGTH_PX * 1.18, 0.0)),
            Some(Handle::ViewRing)
        );
    }

    #[test]
    fn moving_along_an_axis_follows_the_cursor_in_world_and_local_axes() {
        let v = view();
        let items = vec![at([0.0; 3], [0.0, 90.0, 0.0])];
        for (space, expect) in [
            (GizmoSpace::World, Vec3::new(1.0, 0.0, 0.0)),
            (GizmoSpace::Local, Vec3::new(0.0, 0.0, -1.0)),
        ] {
            // Seen from above at an angle, so every axis shows.
            let cam = Camera {
                position: Vec3::new(6.0, 8.0, 10.0),
                ..camera()
            };
            let v = View::new(&cam, (800, 600), 1.0);
            let o = options(GizmoTool::Move, space, ActionCenter::Pivot);
            let g = place(&o, &items, None, &v).unwrap();
            let a = g.axis(0);
            let press = v.project(g.pivot + a * g.length * 0.5).unwrap();
            let mut drag = Drag::start(&g, &o, &v, Handle::Axis(0), press, items.clone());
            let to = v.project(g.pivot + a * (g.length * 0.5 + 1.0)).unwrap();
            let moved = drag.update(&v, to, false);
            assert!(
                close(moved[0].translation, expect),
                "{space:?}: {:?}",
                moved[0]
            );
            assert_eq!(moved[0].rotation, [0.0, 90.0, 0.0]);
        }
        let _ = v;
    }

    #[test]
    fn rotating_turns_about_the_action_centre() {
        let v = view();
        let items = vec![at([1.0, 0.0, 0.0], [0.0; 3]), at([3.0, 0.0, 0.0], [0.0; 3])];
        let start = |center| {
            let o = options(GizmoTool::Rotate, GizmoSpace::World, center);
            let g = place(&o, &items, Some(Vec3::new(2.0, 0.0, 0.0)), &v).unwrap();
            // The z ring faces the viewer: press at its right, drag to its top (90 degrees).
            let p = |a: Vec3| v.project(g.pivot + a * g.length).unwrap();
            let mut drag = Drag::start(&g, &o, &v, Handle::Ring(2), p(Vec3::X), items.clone());
            drag.update(&v, p(Vec3::new(1.0, 1.0, 0.0).normalize()), false);
            drag.update(&v, p(Vec3::Y), false)
        };
        let shared = start(ActionCenter::Selection);
        assert!(
            close(shared[0].translation, Vec3::new(2.0, -1.0, 0.0)),
            "{shared:?}"
        );
        assert!(close(shared[1].translation, Vec3::new(2.0, 1.0, 0.0)));
        assert!((shared[0].rotation[2] - 90.0).abs() < 1e-2, "{shared:?}");
        let each = start(ActionCenter::Individual);
        assert!(
            close(each[0].translation, Vec3::new(1.0, 0.0, 0.0)),
            "in place"
        );
        assert!(close(each[1].translation, Vec3::new(3.0, 0.0, 0.0)));
        assert!((each[1].rotation[2] - 90.0).abs() < 1e-2);
    }

    #[test]
    fn turning_keeps_typed_angles_and_counts_whole_turns() {
        // 370 typed: a small turn stays near it rather than jumping to 10 + 2.
        let q = Quat::from_rotation_y(2f32.to_radians())
            * fe_math::rotation_from_euler_degrees([0.0, 370.0, 0.0]);
        let e = nearest_euler(q, [0.0, 370.0, 0.0]);
        assert!((e[1] - 372.0).abs() < 1e-2, "{e:?}");
        let v = view();
        let items = vec![at([0.0; 3], [0.0; 3])];
        let o = options(GizmoTool::Rotate, GizmoSpace::World, ActionCenter::Pivot);
        let g = place(&o, &items, None, &v).unwrap();
        let p = |deg: f32| {
            let r = deg.to_radians();
            v.project(g.pivot + Vec3::new(r.cos(), r.sin(), 0.0) * g.length)
                .unwrap()
        };
        let mut drag = Drag::start(&g, &o, &v, Handle::Ring(2), p(0.0), items);
        let mut last = Vec::new();
        for k in 1..=16 {
            last = drag.update(&v, p(k as f32 * 30.0), false);
        }
        // 480 degrees about z, counted through both turns.
        assert!((drag.amount.x - 480.0).abs() < 0.1, "{}", drag.amount.x);
        assert!((last[0].rotation[2] - 480.0).abs() < 0.1, "{last:?}");
        // Snapped to 15 degrees.
        let snapped = drag.update(&v, p(487.0), true);
        assert!(
            (snapped[0].rotation[2] - 495.0).abs() < 1e-2
                || (snapped[0].rotation[2] - 480.0).abs() < 1e-2
        );
    }

    #[test]
    fn snapping_puts_world_moves_on_the_grid_and_snaps_local_moves_turns_and_scale() {
        let cam = Camera {
            position: Vec3::new(6.0, 8.0, 10.0),
            ..camera()
        };
        let v = View::new(&cam, (800, 600), 1.0);
        let items = vec![at([0.1, 0.0, 0.0], [0.0, 90.0, 0.0])];
        let drag_x = |space, on: bool, invert: bool, metres: f32| {
            let mut o = options(GizmoTool::Move, space, ActionCenter::Pivot);
            o.snap.move_on = on;
            o.snap.move_step = 0.5;
            let g = place(&o, &items, None, &v).unwrap();
            let a = g.axis(0);
            let press = v.project(g.pivot + a * g.length * 0.5).unwrap();
            let mut d = Drag::start(&g, &o, &v, Handle::Axis(0), press, items.clone());
            let to = v.project(g.pivot + a * (g.length * 0.5 + metres)).unwrap();
            d.update(&v, to, invert)[0].translation
        };
        // World: 0.1 + 0.6 lands on 0.5; off, it is 0.7; Ctrl turns snapping on.
        assert!(close(
            drag_x(GizmoSpace::World, true, false, 0.6),
            Vec3::new(0.5, 0.0, 0.0)
        ));
        assert!(close(
            drag_x(GizmoSpace::World, false, false, 0.6),
            Vec3::new(0.7, 0.0, 0.0)
        ));
        assert!(close(
            drag_x(GizmoSpace::World, false, true, 0.6),
            Vec3::new(0.5, 0.0, 0.0)
        ));
        assert!(close(
            drag_x(GizmoSpace::World, true, true, 0.6),
            Vec3::new(0.7, 0.0, 0.0)
        ));
        // Local (yaw 90: x is -z): the move itself snaps, 0.6 to 0.5.
        let local = drag_x(GizmoSpace::Local, true, false, 0.6);
        assert!(close(local, Vec3::new(0.1, 0.0, -0.5)), "{local:?}");

        let v = view();
        let items = vec![at([0.0; 3], [0.0; 3])];
        let mut o = options(GizmoTool::Rotate, GizmoSpace::World, ActionCenter::Pivot);
        o.snap.rotate_on = true;
        o.snap.rotate_step = 45.0;
        let g = place(&o, &items, None, &v).unwrap();
        let p = |deg: f32| {
            let r = deg.to_radians();
            v.project(g.pivot + Vec3::new(r.cos(), r.sin(), 0.0) * g.length)
                .unwrap()
        };
        let mut d = Drag::start(&g, &o, &v, Handle::Ring(2), p(0.0), items.clone());
        d.update(&v, p(30.0), false);
        let turned = d.update(&v, p(60.0), false);
        assert!((turned[0].rotation[2] - 45.0).abs() < 1e-2, "{turned:?}");

        let items = vec![Transform {
            scale: 0.3,
            ..at([0.0; 3], [0.0; 3])
        }];
        let mut o = options(GizmoTool::Scale, GizmoSpace::World, ActionCenter::Pivot);
        o.snap.scale_on = true;
        o.snap.scale_step = 0.25;
        let g = place(&o, &items, None, &v).unwrap();
        let tip = v.project(g.pivot + Vec3::X * g.length).unwrap();
        let mut d = Drag::start(&g, &o, &v, Handle::Axis(0), tip, items);
        // x1.5 makes 0.45, which snaps to 0.5.
        let scaled = d.update(&v, tip + Vec2::new(LENGTH_PX * 0.5, 0.0), false);
        assert!((scaled[0].scale - 0.5).abs() < 1e-4, "{scaled:?}");
    }

    #[test]
    fn scale_is_uniform_about_the_action_centre() {
        let v = view();
        let items = vec![at([1.0, 0.0, 0.0], [0.0; 3]), at([3.0, 0.0, 0.0], [0.0; 3])];
        let o = options(GizmoTool::Scale, GizmoSpace::World, ActionCenter::Selection);
        let g = place(&o, &items, Some(Vec3::new(2.0, 0.0, 0.0)), &v).unwrap();
        let tip = v.project(g.pivot + Vec3::X * g.length).unwrap();
        let mut drag = Drag::start(&g, &o, &v, Handle::Axis(0), tip, items);
        let out = drag.update(&v, tip + Vec2::new(LENGTH_PX, 0.0), false);
        assert!((out[0].scale - 2.0).abs() < 1e-3, "{out:?}");
        assert!(close(out[0].translation, Vec3::ZERO));
        assert!(close(out[1].translation, Vec3::new(4.0, 0.0, 0.0)));
        assert_eq!(drag.readout(), "×2.00");
    }

    #[test]
    fn drawing_shows_the_dragged_handle_and_the_readout() {
        let v = view();
        let items = vec![at([0.0; 3], [0.0; 3])];
        let o = options(GizmoTool::Move, GizmoSpace::World, ActionCenter::Pivot);
        let g = place(&o, &items, None, &v).unwrap();
        let mut idle = DrawList::default();
        draw(&g, &v, None, None, &mut idle);
        let mut dragging = DrawList::default();
        let c = v.project(Vec3::ZERO).unwrap();
        let mut d = Drag::start(&g, &o, &v, Handle::Axis(0), c + Vec2::new(50.0, 0.0), items);
        d.update(&v, c + Vec2::new(80.0, 0.0), false);
        draw(&g, &v, None, Some(&d), &mut dragging);
        assert!(dragging.cmds.len() < idle.cmds.len());
        assert!(
            dragging.cmds.iter().any(
                |c| matches!(c, fe_platform::DrawCmd::Text { text, .. } if text.ends_with(" m"))
            )
        );
    }
}
