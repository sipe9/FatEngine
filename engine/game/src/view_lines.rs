//! The 3D lines a tool's view draws over a map ([`crate::view::MapView::set_lines`]): a
//! ground grid, a box around each selected placement, and the map's lights.

use fe_math::{Affine3A, Camera, Vec3};
use fe_render::debug::DebugDraw;
use fe_render::lighting::{LightShape, LocalLight};

/// Which lines a view draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewLines {
    /// A grid on the ground plane (y = 0) around the camera, its cells growing with height.
    pub grid: bool,
    /// A box around each selected placement, in its own axes.
    pub selection: bool,
    /// Each local light: a cross where it is, its range (a point light's sphere, a spot
    /// light's cone).
    pub lights: bool,
}

/// The selection's colour: the editor's accent (sRGB 255, 196, 0) in linear light.
pub const SELECTION_COLOR: [f32; 3] = [1.0, 0.552, 0.0];
/// Grid lines, the lines every [`GRID_MAJOR`] cells, and the world's X and Z axes.
pub const GRID_COLOR: [f32; 3] = [0.5, 0.5, 0.5];
pub const X_AXIS_COLOR: [f32; 3] = [0.8, 0.12, 0.08];
pub const Z_AXIS_COLOR: [f32; 3] = [0.1, 0.3, 0.9];
/// Every this many cells a grid line is stronger.
pub const GRID_MAJOR: i32 = 10;
/// Cells from the grid's centre to its edge, where it has faded out.
const GRID_CELLS: i32 = 60;
/// Cells per piece of a grid line (each piece fades by its distance from the centre).
const GRID_PIECE: i32 = 5;

/// The grid's cell: 1 m while the camera is within 50 m of the ground, 10 m within 500 m, and
/// so on.
pub fn grid_cell(camera: &Camera) -> f32 {
    let height = camera.position.y.abs().max(1.0);
    10f32.powi((height / 50.0).log10().floor().max(0.0) as i32)
}

/// A grid on y = 0 around the point under the camera, fading out towards its edge. Its
/// centre snaps to the major lines, so the lines stay put while the camera moves.
pub fn grid(debug: &mut DebugDraw, camera: &Camera) {
    let cell = grid_cell(camera);
    let major = cell * GRID_MAJOR as f32;
    let center = Vec3::new(
        (camera.position.x / major).round() * major,
        0.0,
        (camera.position.z / major).round() * major,
    );
    let extent = cell * GRID_CELLS as f32;
    let fade = |p: Vec3| {
        let t = (p - center).length() / extent;
        (1.0 - t * t).max(0.0)
    };
    for i in -GRID_CELLS..=GRID_CELLS {
        let offset = i as f32 * cell;
        // Which world line this is, for the axes and the major lines.
        for along_x in [true, false] {
            let fixed = if along_x {
                center.z + offset
            } else {
                center.x + offset
            };
            let index = (fixed / cell).round() as i64;
            let (color, alpha, width) = if index == 0 {
                (if along_x { X_AXIS_COLOR } else { Z_AXIS_COLOR }, 0.9, 2.0)
            } else if index % GRID_MAJOR as i64 == 0 {
                (GRID_COLOR, 0.5, 1.5)
            } else {
                (GRID_COLOR, 0.25, 1.0)
            };
            debug.set_width(width);
            let mut from = -GRID_CELLS;
            while from < GRID_CELLS {
                let to = (from + GRID_PIECE).min(GRID_CELLS);
                let point = |c: i32| {
                    let d = c as f32 * cell;
                    if along_x {
                        Vec3::new(center.x + d, 0.0, fixed)
                    } else {
                        Vec3::new(fixed, 0.0, center.z + d)
                    }
                };
                let (a, b) = (point(from), point(to));
                let a_fade = alpha * fade((a + b) * 0.5);
                if a_fade > 0.01 {
                    debug.line_alpha(a, b, color, a_fade);
                }
                from = to;
            }
        }
    }
    debug.set_width(DebugDraw::DEFAULT_WIDTH);
}

/// A box in `transform`'s space from `lo` to `hi`.
pub fn placement_box(debug: &mut DebugDraw, transform: &Affine3A, lo: Vec3, hi: Vec3) {
    let center = (lo + hi) * 0.5;
    let half = (hi - lo) * 0.5;
    debug.cuboid(
        &(*transform * Affine3A::from_translation(center)),
        half,
        SELECTION_COLOR,
    );
}

/// A light: a cross where it is in its colour, and its range (a point light's sphere; a
/// spot light's cone, two metres long when its range is unlimited).
pub fn light(debug: &mut DebugDraw, light: &LocalLight) {
    let peak = light.color.iter().copied().fold(0.0, f32::max).max(1e-3);
    let color = light.color.map(|c| c / peak);
    let p = light.position;
    debug.cross(p, 0.2, color);
    match light.shape {
        LightShape::Point => {
            if light.range > 0.0 {
                for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
                    debug.circle(p, axis, light.range, color);
                }
            }
        }
        LightShape::Spot {
            direction, outer, ..
        } => {
            let d = direction.normalize_or(Vec3::NEG_Y);
            let length = if light.range > 0.0 { light.range } else { 2.0 };
            let end = p + d * length;
            let radius = length * outer.min(1.5).tan();
            debug.circle(end, d, radius, color);
            let (u, v) = d.any_orthonormal_pair();
            for side in [u, -u, v, -v] {
                debug.line(p, end + side * radius, color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera_at(position: Vec3) -> Camera {
        Camera {
            position,
            target: Vec3::ZERO,
            up: Vec3::Y,
            fov_y: 0.8,
            near: 0.1,
            far: 1000.0,
        }
    }

    #[test]
    fn the_grid_cell_grows_with_height() {
        assert_eq!(grid_cell(&camera_at(Vec3::new(0.0, 2.0, 0.0))), 1.0);
        assert_eq!(grid_cell(&camera_at(Vec3::new(0.0, -30.0, 0.0))), 1.0);
        assert_eq!(grid_cell(&camera_at(Vec3::new(0.0, 120.0, 0.0))), 1.0);
        assert_eq!(grid_cell(&camera_at(Vec3::new(0.0, 600.0, 0.0))), 10.0);
        assert_eq!(grid_cell(&camera_at(Vec3::new(0.0, 6000.0, 0.0))), 100.0);
    }

    #[test]
    fn the_grid_lies_on_the_ground_with_its_axes_coloured() {
        let mut debug = DebugDraw::new();
        // Off the origin, but within the grid: both axes show.
        grid(&mut debug, &camera_at(Vec3::new(13.0, 5.0, -7.0)));
        assert!(!debug.is_empty());
        let mut x_axis = 0;
        let mut z_axis = 0;
        for line in debug.lines() {
            assert_eq!((line.a[1], line.b[1]), (0.0, 0.0), "on y = 0");
            assert!(line.color[3] > 0.0 && line.color[3] <= 0.9);
            let color = [line.color[0], line.color[1], line.color[2]];
            if color == X_AXIS_COLOR {
                assert_eq!((line.a[2], line.b[2]), (0.0, 0.0), "the X axis is at z = 0");
                x_axis += 1;
            }
            if color == Z_AXIS_COLOR {
                assert_eq!((line.a[0], line.b[0]), (0.0, 0.0), "the Z axis is at x = 0");
                z_axis += 1;
            }
        }
        assert!(x_axis > 0 && z_axis > 0, "{x_axis} {z_axis}");
        // Centred on the major line nearest the camera, so it does not move with small steps.
        let mut moved = DebugDraw::new();
        grid(&mut moved, &camera_at(Vec3::new(13.4, 5.0, -7.2)));
        assert_eq!(moved.lines(), debug.lines());
    }

    #[test]
    fn a_placement_box_turns_with_its_placement() {
        let mut debug = DebugDraw::new();
        let transform = Affine3A::from_rotation_translation(
            fe_math::Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            Vec3::new(5.0, 0.0, 0.0),
        );
        placement_box(
            &mut debug,
            &transform,
            Vec3::new(0.0, 0.0, -1.0),
            Vec3::new(4.0, 1.0, 1.0),
        );
        assert_eq!(debug.len(), 12);
        // Turned a quarter about Y: the box's 4 m along X now runs along -Z from x = 5.
        for line in debug.lines() {
            for p in [line.a, line.b] {
                assert!((4.0 - 1e-4..=6.0 + 1e-4).contains(&p[0]), "{p:?}");
                assert!((-4.0 - 1e-4..=1e-4).contains(&p[2]), "{p:?}");
            }
        }
    }

    #[test]
    fn lights_show_their_range() {
        let mut debug = DebugDraw::new();
        light(
            &mut debug,
            &LocalLight::point(Vec3::new(1.0, 2.0, 3.0), 800.0, 4.0),
        );
        let points = debug.len();
        assert!(points > 3, "a cross and three circles");
        let far = debug
            .lines()
            .iter()
            .map(|l| (Vec3::new(l.a[0], l.a[1], l.a[2]) - Vec3::new(1.0, 2.0, 3.0)).length())
            .fold(0.0, f32::max);
        assert!((far - 4.0).abs() < 1e-4, "the range: {far}");

        let mut spot = LocalLight::point(Vec3::ZERO, 800.0, 0.0);
        spot.shape = LightShape::Spot {
            direction: Vec3::NEG_Y,
            inner: 0.3,
            outer: 0.5,
        };
        let mut debug = DebugDraw::new();
        light(&mut debug, &spot);
        let lowest = debug
            .lines()
            .iter()
            .flat_map(|l| [l.a[1], l.b[1]])
            .fold(0.0, f32::min);
        assert!(
            (lowest + 2.0).abs() < 1e-4,
            "an unlimited spot's cone is 2 m: {lowest}"
        );
    }
}
