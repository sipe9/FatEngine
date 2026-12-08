//! Debug lines in the 3D scene: physics shapes, bounds, paths, anything a tool or a game wants
//! to see in place.
//!
//! A [`DebugDraw`] is a per-frame list of world-space line segments ([`crate::scene::Scene::debug`]).
//! The game loop empties it before each `present`, and whatever is added there is drawn that
//! frame: no handles, nothing to remove. The renderer draws the lines over the resolved frame
//! at the output size, anti-aliased and a constant width in pixels. In the visibility path a
//! line is solid where it is in front of the scene and faint where a surface hides it
//! ([`DebugDraw::HIDDEN_ALPHA`]); in the forward path lines are drawn in full.

use fe_math::{Affine3A, Quat, Vec3};

use crate::types::GpuDebugLine;

/// Points per circle of a sphere or a capsule outline.
const CIRCLE_SEGMENTS: usize = 32;

/// The frame's debug lines.
#[derive(Debug, Clone, Default)]
pub struct DebugDraw {
    lines: Vec<GpuDebugLine>,
    /// Width of the lines added from now on, in output pixels.
    width: f32,
}

impl DebugDraw {
    /// The alpha scale of the parts of lines behind a surface.
    pub const HIDDEN_ALPHA: f32 = 0.25;
    /// The default line width in pixels.
    pub const DEFAULT_WIDTH: f32 = 1.5;

    pub fn new() -> DebugDraw {
        DebugDraw {
            lines: Vec::new(),
            width: DebugDraw::DEFAULT_WIDTH,
        }
    }

    /// Removes every line (the game loop does this before each `present`).
    pub fn clear(&mut self) {
        self.lines.clear();
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The lines as the GPU takes them.
    pub fn lines(&self) -> &[GpuDebugLine] {
        &self.lines
    }

    /// Sets the width, in pixels, of the lines added from now on.
    pub fn set_width(&mut self, width: f32) {
        self.width = width.max(0.5);
    }

    fn width(&self) -> f32 {
        if self.width > 0.0 {
            self.width
        } else {
            DebugDraw::DEFAULT_WIDTH
        }
    }

    /// A segment from `a` to `b` in linear RGB.
    pub fn line(&mut self, a: Vec3, b: Vec3, color: [f32; 3]) {
        self.line_alpha(a, b, color, 1.0);
    }

    /// A segment with an alpha.
    pub fn line_alpha(&mut self, a: Vec3, b: Vec3, color: [f32; 3], alpha: f32) {
        let half = self.width() * 0.5;
        self.lines.push(GpuDebugLine {
            a: [a.x, a.y, a.z, half],
            b: [b.x, b.y, b.z, 0.0],
            color: [color[0], color[1], color[2], alpha],
        });
    }

    /// A closed loop through `points`.
    pub fn polyline_closed(&mut self, points: &[Vec3], color: [f32; 3]) {
        for (i, p) in points.iter().enumerate() {
            self.line(*p, points[(i + 1) % points.len()], color);
        }
    }

    /// The twelve edges of a box of `half_extents` placed by `transform`.
    pub fn cuboid(&mut self, transform: &Affine3A, half_extents: Vec3, color: [f32; 3]) {
        let corner = |i: usize| {
            let s = Vec3::new(
                if i & 1 == 0 { -1.0 } else { 1.0 },
                if i & 2 == 0 { -1.0 } else { 1.0 },
                if i & 4 == 0 { -1.0 } else { 1.0 },
            );
            transform.transform_point3(s * half_extents)
        };
        for i in 0..8 {
            for bit in [1, 2, 4] {
                if i & bit == 0 {
                    self.line(corner(i), corner(i | bit), color);
                }
            }
        }
    }

    /// A circle of `radius` around `center`, in the plane through it whose normal is `normal`.
    pub fn circle(&mut self, center: Vec3, normal: Vec3, radius: f32, color: [f32; 3]) {
        let n = normal.normalize_or(Vec3::Y);
        let (u, v) = n.any_orthonormal_pair();
        let points: Vec<Vec3> = (0..CIRCLE_SEGMENTS)
            .map(|i| {
                let a = i as f32 / CIRCLE_SEGMENTS as f32 * std::f32::consts::TAU;
                center + (u * a.cos() + v * a.sin()) * radius
            })
            .collect();
        self.polyline_closed(&points, color);
    }

    /// A sphere as three great circles in its own axes (`rotation` shows it turn).
    pub fn sphere(&mut self, center: Vec3, rotation: Quat, radius: f32, color: [f32; 3]) {
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            self.circle(center, rotation * axis, radius, color);
        }
    }

    /// A capsule along its local Y (`half_height` of cylinder between two hemispheres of
    /// `radius`): its end rings, four lines along its sides, and the hemispheres' arcs.
    pub fn capsule(
        &mut self,
        transform: &Affine3A,
        half_height: f32,
        radius: f32,
        color: [f32; 3],
    ) {
        let at = |p: Vec3| transform.transform_point3(p);
        let ring = |y: f32| -> Vec<Vec3> {
            (0..CIRCLE_SEGMENTS)
                .map(|i| {
                    let a = i as f32 / CIRCLE_SEGMENTS as f32 * std::f32::consts::TAU;
                    at(Vec3::new(a.cos() * radius, y, a.sin() * radius))
                })
                .collect()
        };
        self.polyline_closed(&ring(half_height), color);
        self.polyline_closed(&ring(-half_height), color);
        let half = CIRCLE_SEGMENTS / 2;
        for side in [Vec3::X, Vec3::Z] {
            for sign in [1.0, -1.0] {
                let s = side * radius * sign;
                self.line(
                    at(s + Vec3::Y * half_height),
                    at(s - Vec3::Y * half_height),
                    color,
                );
            }
            // A half circle over each end, in the plane of this side and Y.
            for (end, up) in [(half_height, 1.0f32), (-half_height, -1.0)] {
                let arc: Vec<Vec3> = (0..=half)
                    .map(|i| {
                        let a = i as f32 / half as f32 * std::f32::consts::PI;
                        at(side * radius * a.cos() + Vec3::Y * (end + up * radius * a.sin()))
                    })
                    .collect();
                for pair in arc.windows(2) {
                    self.line(pair[0], pair[1], color);
                }
            }
        }
    }

    /// An arrow from `from` to `to` with a small four-line head.
    pub fn arrow(&mut self, from: Vec3, to: Vec3, color: [f32; 3]) {
        self.line(from, to, color);
        let d = to - from;
        let length = d.length();
        if length < 1e-5 {
            return;
        }
        let dir = d / length;
        let (u, v) = dir.any_orthonormal_pair();
        let head = (length * 0.2).min(0.25);
        for side in [u, -u, v, -v] {
            self.line(to, to - dir * head + side * head * 0.4, color);
        }
    }

    /// A small three-axis cross at `at`.
    pub fn cross(&mut self, at: Vec3, size: f32, color: [f32; 3]) {
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            self.line(at - axis * size, at + axis * size, color);
        }
    }

    /// Red, green and blue axes of `transform`, each `length` long.
    pub fn axes(&mut self, transform: &Affine3A, length: f32) {
        let origin = transform.translation.into();
        for (axis, color) in [
            (Vec3::X, [0.9, 0.15, 0.1]),
            (Vec3::Y, [0.2, 0.8, 0.2]),
            (Vec3::Z, [0.15, 0.35, 0.95]),
        ] {
            let end = transform.transform_point3(axis * length);
            self.line(origin, end, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ends(draw: &DebugDraw) -> Vec<(Vec3, Vec3)> {
        draw.lines()
            .iter()
            .map(|l| {
                (
                    Vec3::new(l.a[0], l.a[1], l.a[2]),
                    Vec3::new(l.b[0], l.b[1], l.b[2]),
                )
            })
            .collect()
    }

    #[test]
    fn a_cuboid_is_its_twelve_edges() {
        let mut draw = DebugDraw::new();
        let half = Vec3::new(1.0, 2.0, 3.0);
        let at = Vec3::new(10.0, 0.0, -5.0);
        draw.cuboid(&Affine3A::from_translation(at), half, [1.0; 3]);
        let lines = ends(&draw);
        assert_eq!(lines.len(), 12);
        for (a, b) in lines {
            // Every edge joins two corners differing along one axis by that axis's full size.
            let d = (b - a).abs();
            let along = [d.x > 1e-4, d.y > 1e-4, d.z > 1e-4];
            assert_eq!(along.iter().filter(|x| **x).count(), 1, "{a} {b}");
            for p in [a, b] {
                assert!(
                    ((p - at).abs() - half).abs().max_element() < 1e-5,
                    "a corner: {p}"
                );
            }
        }
    }

    #[test]
    fn circles_and_spheres_lie_at_their_radius() {
        let mut draw = DebugDraw::new();
        let center = Vec3::new(1.0, 2.0, 3.0);
        draw.sphere(center, Quat::from_rotation_z(0.4), 0.75, [1.0; 3]);
        assert_eq!(draw.len(), 3 * CIRCLE_SEGMENTS);
        for (a, b) in ends(&draw) {
            assert!(((a - center).length() - 0.75).abs() < 1e-5);
            assert!(((b - center).length() - 0.75).abs() < 1e-5);
        }
    }

    #[test]
    fn a_capsule_stays_inside_its_bounds() {
        let mut draw = DebugDraw::new();
        draw.capsule(&Affine3A::IDENTITY, 1.0, 0.5, [1.0; 3]);
        let lines = ends(&draw);
        assert!(!lines.is_empty());
        let mut top = f32::MIN;
        for (a, b) in lines {
            for p in [a, b] {
                // Within `radius` of the core segment from y = -1 to 1.
                let core = Vec3::new(0.0, p.y.clamp(-1.0, 1.0), 0.0);
                assert!((p - core).length() < 0.5 + 1e-5, "{p}");
                top = top.max(p.y);
            }
        }
        assert!((top - 1.5).abs() < 1e-5, "the cap reaches the top: {top}");
    }

    #[test]
    fn width_and_colour_are_kept_per_line() {
        let mut draw = DebugDraw::new();
        draw.line(Vec3::ZERO, Vec3::X, [0.5, 0.25, 1.0]);
        draw.set_width(4.0);
        draw.line_alpha(Vec3::ZERO, Vec3::Y, [1.0; 3], 0.5);
        let lines = draw.lines();
        assert_eq!(lines[0].a[3], DebugDraw::DEFAULT_WIDTH * 0.5);
        assert_eq!(lines[0].color, [0.5, 0.25, 1.0, 1.0]);
        assert_eq!(lines[1].a[3], 2.0);
        assert_eq!(lines[1].color[3], 0.5);
        draw.clear();
        assert!(draw.is_empty());
    }
}
