//! A pinhole camera with the engine's conventions (`fe_math::Camera`): right-handed, `up`
//! usually +Y, vertical field of view, planar perspective (the rasterizer's projection).

use fe_math::glam::DVec3;

use crate::geometry::Ray;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub position: DVec3,
    pub target: DVec3,
    pub up: DVec3,
    /// Vertical field of view in radians.
    pub fov_y: f64,
}

impl Camera {
    /// The same view as an engine camera.
    pub fn from_engine(camera: &fe_math::Camera) -> Camera {
        Camera {
            position: camera.position.as_dvec3(),
            target: camera.target.as_dvec3(),
            up: camera.up.as_dvec3(),
            fov_y: f64::from(camera.fov_y),
        }
    }

    pub(crate) fn frame(&self, width: u32, height: u32) -> CameraFrame {
        let forward = (self.target - self.position).normalize();
        let right = forward.cross(self.up).normalize();
        let up = right.cross(forward);
        let half_h = (self.fov_y * 0.5).tan();
        let half_w = half_h * f64::from(width) / f64::from(height);
        CameraFrame {
            origin: self.position,
            forward,
            right: right * half_w,
            up: up * half_h,
            width: f64::from(width),
            height: f64::from(height),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CameraFrame {
    origin: DVec3,
    forward: DVec3,
    right: DVec3,
    up: DVec3,
    width: f64,
    height: f64,
}

impl CameraFrame {
    /// The ray through film position `(x, y)` in pixels (top-left origin, `(0.5, 0.5)` is the
    /// first pixel's center).
    pub fn ray(&self, x: f64, y: f64) -> Ray {
        let ndc_x = 2.0 * x / self.width - 1.0;
        let ndc_y = 1.0 - 2.0 * y / self.height;
        Ray {
            origin: self.origin,
            dir: (self.forward + self.right * ndc_x + self.up * ndc_y).normalize(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_engine_view_projection() {
        let engine = fe_math::Camera {
            position: fe_math::Vec3::new(1.0, 2.0, 3.0),
            target: fe_math::Vec3::new(-1.0, 0.5, -2.0),
            ..fe_math::Camera::default()
        };
        let frame = Camera::from_engine(&engine).frame(160, 90);
        let vp = engine.view_projection(160.0 / 90.0).as_dmat4();
        for (x, y) in [(0.5, 0.5), (80.0, 45.0), (159.5, 10.0), (12.0, 89.5)] {
            let ray = frame.ray(x, y);
            let p = vp.project_point3(ray.at(7.0));
            // Projecting a point on the ray lands on the same pixel.
            let px = (p.x + 1.0) * 0.5 * 160.0;
            let py = (1.0 - p.y) * 0.5 * 90.0;
            assert!(
                (px - x).abs() < 1e-3 && (py - y).abs() < 1e-3,
                "{x},{y} -> {px},{py}"
            );
        }
    }
}
