//! A viewport's camera and what the mouse and keys do to it.
//!
//! The camera looks at a target from a distance, turned by yaw and pitch (Y is up):
//!
//! - **Look** (right button): turns the camera where it stands.
//! - **Fly** (W A S D, Q down, E up, while looking): moves camera and target together at a
//!   speed scaled to the map's size; the wheel while looking changes the speed.
//! - **Orbit** (Alt + left button): turns the camera around its target.
//! - **Pan** (middle button): slides camera and target in the view plane, so the point under
//!   the target follows the mouse.
//! - **Dolly** (wheel, Alt + right button): moves towards the target, pushing the target ahead
//!   once it is very close.
//! - **Frame** (F): looks at the selection from where the camera looks now, or at the whole
//!   map again.

use fe_math::{Camera, Vec3};

/// Radians per pixel for look and orbit.
const TURN: f32 = 0.005;
/// How far the pitch goes either way (just short of straight up or down).
const MAX_PITCH: f32 = 89f32.to_radians();
/// The distance's factor per wheel notch.
const DOLLY_STEP: f32 = 0.85;
/// Flying speed in map sizes (bounds radii) per second, at speed 1.
const FLY: f32 = 0.5;
/// The speed's factor per wheel notch while looking, and its range.
const SPEED_STEP: f32 = 1.25;
const SPEEDS: (f32, f32) = (1.0 / 64.0, 64.0);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ViewCamera {
    pub target: Vec3,
    /// Around Y, 0 looking along +Z.
    pub yaw: f32,
    /// Up from the horizon.
    pub pitch: f32,
    /// From the camera to the target.
    pub distance: f32,
    pub fov_y: f32,
    pub near: f32,
    pub far: f32,
    /// The map's size (its bounds' radius): flying and the closest dolly follow it.
    pub scale: f32,
    /// Flying speed's multiplier.
    pub speed: f32,
}

impl ViewCamera {
    /// The controls' camera for `camera`, on a map of size `scale`.
    pub fn from_camera(camera: &Camera, scale: f32) -> ViewCamera {
        let to_target = camera.target - camera.position;
        let distance = to_target.length().max(1e-3);
        let dir = to_target / distance;
        ViewCamera {
            target: camera.target,
            yaw: dir.x.atan2(dir.z),
            pitch: dir.y.clamp(-1.0, 1.0).asin().clamp(-MAX_PITCH, MAX_PITCH),
            distance,
            fov_y: camera.fov_y,
            near: camera.near,
            far: camera.far,
            scale: if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            },
            speed: 1.0,
        }
    }

    pub fn camera(&self) -> Camera {
        Camera {
            position: self.position(),
            target: self.target,
            up: Vec3::Y,
            fov_y: self.fov_y,
            near: self.near,
            far: self.far,
        }
    }

    pub fn forward(&self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        Vec3::new(cp * sy, sp, cp * cy)
    }

    /// The view's right (screen right, as `look_at_rh` sees it).
    pub fn right(&self) -> Vec3 {
        self.forward().cross(Vec3::Y).normalize()
    }

    /// The view's up (screen up).
    pub fn up(&self) -> Vec3 {
        self.right().cross(self.forward())
    }

    pub fn position(&self) -> Vec3 {
        self.target - self.forward() * self.distance
    }

    fn turn(&mut self, dx: f32, dy: f32) {
        self.yaw -= dx * TURN;
        self.pitch = (self.pitch - dy * TURN).clamp(-MAX_PITCH, MAX_PITCH);
    }

    /// Turns where it stands, by a drag of `dx`, `dy` pixels (right and down).
    pub fn look(&mut self, dx: f32, dy: f32) {
        let position = self.position();
        self.turn(dx, dy);
        self.target = position + self.forward() * self.distance;
    }

    /// Turns around the target, by a drag of `dx`, `dy` pixels.
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.turn(dx, dy);
    }

    /// Slides by a drag of `dx`, `dy` pixels in a view `height` pixels tall: the plane through
    /// the target moves with the mouse.
    pub fn pan(&mut self, dx: f32, dy: f32, height: f32) {
        let per_pixel = 2.0 * self.distance * (self.fov_y * 0.5).tan() / height.max(1.0);
        self.target += (self.up() * dy - self.right() * dx) * per_pixel;
    }

    fn closest(&self) -> f32 {
        (self.scale * 0.01).max(self.near * 2.0)
    }

    /// Moves `notches` wheel notches towards the target (negative: away). Once at the closest
    /// distance it keeps going, pushing the target ahead.
    pub fn dolly(&mut self, notches: f32) {
        let wanted = self.distance * DOLLY_STEP.powf(notches);
        let closest = self.closest();
        if wanted < closest {
            let position = self.position();
            let step = (self.distance - wanted).max(closest * 0.5);
            self.distance = closest;
            self.target = position + self.forward() * (step + closest);
        } else {
            self.distance = wanted.min(self.far * 0.5);
        }
    }

    /// Dollies by a drag of `dy` pixels (down: closer), as Alt + right button does.
    pub fn dolly_drag(&mut self, dy: f32) {
        self.dolly(dy / 40.0);
    }

    /// Flies `seconds` long in `dir` (x right, y up, z forward, each -1 to 1), `boost`
    /// times as fast.
    pub fn fly(&mut self, dir: Vec3, seconds: f32, boost: f32) {
        if dir == Vec3::ZERO {
            return;
        }
        let along = self.right() * dir.x + Vec3::Y * dir.y + self.forward() * dir.z;
        self.target += along.normalize() * (FLY * self.scale * self.speed * boost * seconds);
    }

    /// Looks at the sphere at `center` of `radius` from the direction it looks now, from just
    /// far enough to see all of it.
    pub fn frame_sphere(&mut self, center: Vec3, radius: f32) {
        let radius = if radius.is_finite() && radius > 0.0 {
            radius
        } else {
            self.scale * 0.05
        };
        self.target = center;
        self.distance = (radius / (self.fov_y * 0.5).sin()).max(self.near * 4.0);
        self.near = self.near.min((self.distance * 0.002).clamp(0.01, 0.5));
    }

    /// Changes the flying speed by `notches` wheel notches.
    pub fn change_speed(&mut self, notches: f32) {
        self.speed = (self.speed * SPEED_STEP.powf(notches)).clamp(SPEEDS.0, SPEEDS.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start() -> ViewCamera {
        ViewCamera::from_camera(
            &Camera {
                position: Vec3::new(0.0, 5.0, -10.0),
                target: Vec3::ZERO,
                up: Vec3::Y,
                fov_y: 1.0,
                near: 0.1,
                far: 1000.0,
            },
            10.0,
        )
    }

    fn near(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-4
    }

    #[test]
    fn it_round_trips_a_camera() {
        let c = start();
        let cam = c.camera();
        assert!(near(cam.position, Vec3::new(0.0, 5.0, -10.0)), "{cam:?}");
        assert!(near(cam.target, Vec3::ZERO));
        assert!((c.distance - 125f32.sqrt()).abs() < 1e-4);
    }

    #[test]
    fn right_and_up_are_the_screens() {
        let c = start();
        // Looking along +Z (and down), screen right is -X in a right-handed view.
        assert!(near(c.right(), Vec3::NEG_X), "{:?}", c.right());
        assert!(c.up().y > 0.0 && c.up().dot(c.forward()).abs() < 1e-5);
        // The view matrix agrees: the right vector maps to view +X.
        let view = c.camera().view();
        let r = view.transform_vector3(c.right());
        assert!(near(r, Vec3::X), "{r:?}");
    }

    #[test]
    fn look_keeps_the_position_and_orbit_keeps_the_target() {
        let mut c = start();
        let position = c.position();
        c.look(40.0, -20.0);
        assert!(near(c.position(), position));
        assert!(!near(c.target, Vec3::ZERO));
        let mut o = start();
        o.orbit(40.0, -20.0);
        assert!(near(o.target, Vec3::ZERO));
        assert!(!near(o.position(), position));
        // Dragging right turns left (yaw down), dragging down looks down.
        assert!(o.yaw < start().yaw);
        let mut d = start();
        d.look(0.0, 30.0);
        assert!(d.forward().y < start().forward().y);
        // The pitch stops short of straight up.
        d.look(0.0, -100_000.0);
        assert!(d.pitch <= MAX_PITCH && d.forward().y < 1.0);
    }

    #[test]
    fn pan_moves_camera_and_target_together_with_the_mouse() {
        let mut c = start();
        let (position, target) = (c.position(), c.target);
        c.pan(100.0, 0.0, 500.0);
        let moved = c.target - target;
        assert!(near(c.position() - position, moved));
        // Dragging right moves the camera left, so the scene follows the mouse.
        assert!(moved.dot(start().right()) < 0.0);
        // A full view height of drag moves the target by the view's height at its distance.
        let mut h = start();
        h.pan(0.0, 500.0, 500.0);
        let expected = 2.0 * h.distance * 0.5f32.tan();
        assert!(((h.target - target).length() - expected).abs() < 1e-3);
    }

    #[test]
    fn dolly_closes_in_then_pushes_the_target() {
        let mut c = start();
        c.dolly(1.0);
        assert!((c.distance - 125f32.sqrt() * DOLLY_STEP).abs() < 1e-4);
        assert!(near(c.target, Vec3::ZERO));
        c.dolly(-1.0);
        assert!((c.distance - 125f32.sqrt()).abs() < 1e-3);
        let forward = c.forward();
        for _ in 0..100 {
            c.dolly(1.0);
        }
        assert!((c.distance - c.closest()).abs() < 1e-5);
        assert!(c.target.dot(forward) > 0.0, "the target moved ahead");
    }

    #[test]
    fn framing_a_sphere_keeps_the_direction() {
        let mut c = start();
        let forward = c.forward();
        c.frame_sphere(Vec3::new(3.0, 0.0, 3.0), 0.5);
        assert!(near(c.forward(), forward));
        assert!(near(c.target, Vec3::new(3.0, 0.0, 3.0)));
        // The sphere just fits the vertical field of view.
        assert!((c.distance - 0.5 / 0.5f32.sin()).abs() < 1e-4);
        assert!(c.near < c.distance - 0.5);
    }

    #[test]
    fn fly_follows_the_view_and_the_speed() {
        let mut c = start();
        let position = c.position();
        c.fly(Vec3::Z, 1.0, 1.0);
        let moved = c.position() - position;
        assert!(near(moved, start().forward() * FLY * 10.0), "{moved:?}");
        let mut e = start();
        e.change_speed(2.0);
        e.fly(Vec3::Y, 1.0, 1.0);
        assert!((e.position().y - 5.0 - FLY * 10.0 * SPEED_STEP * SPEED_STEP).abs() < 1e-3);
        e.change_speed(1000.0);
        assert_eq!(e.speed, SPEEDS.1);
    }
}
