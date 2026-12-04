//! FatEngine math: [glam] re-exports plus the bounds and visibility tests the renderer shares
//! between CPU and GPU (the culling shader mirrors [`Frustum::intersects_sphere`]).
//!
//! Positions are `f32` for now. D-014 (large worlds) adds `f64` world types and camera-relative
//! rendering; until then scenes stay within a few kilometres of the origin.

pub use glam;
pub use glam::{Affine3A, Mat3, Mat4, Quat, Vec2, Vec3, Vec3A, Vec4};

/// A bounding sphere.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Sphere {
    pub center: Vec3,
    pub radius: f32,
}

impl Sphere {
    pub const fn new(center: Vec3, radius: f32) -> Sphere {
        Sphere { center, radius }
    }

    /// The sphere transformed by `transform` (radius scaled by the largest axis scale, so it
    /// stays conservative under non-uniform scale).
    pub fn transformed(&self, transform: &Affine3A) -> Sphere {
        let m = transform.matrix3;
        let scale = m
            .x_axis
            .length()
            .max(m.y_axis.length())
            .max(m.z_axis.length());
        Sphere {
            center: transform.transform_point3(self.center),
            radius: self.radius * scale,
        }
    }

    /// `[x, y, z, radius]` (GPU layout).
    pub fn to_array(self) -> [f32; 4] {
        [self.center.x, self.center.y, self.center.z, self.radius]
    }
}

/// The six planes of a view-projection volume, each `n·p + d >= 0` inside, `n` unit length.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frustum {
    /// Left, right, bottom, top, near, far.
    pub planes: [Vec4; 6],
}

impl Frustum {
    /// Planes of a D3D-style clip space (`-w <= x, y <= w`, `0 <= z <= w`), from the
    /// view-projection matrix (Gribb–Hartmann). Works for standard and reversed depth.
    pub fn from_view_projection(m: &Mat4) -> Frustum {
        let rows = [m.row(0), m.row(1), m.row(2), m.row(3)];
        let raw = [
            rows[3] + rows[0],
            rows[3] - rows[0],
            rows[3] + rows[1],
            rows[3] - rows[1],
            rows[2],
            rows[3] - rows[2],
        ];
        Frustum {
            planes: raw.map(|p| p / p.truncate().length()),
        }
    }

    /// Conservative sphere test: `false` only if the sphere is entirely outside one plane
    /// (it may return `true` for spheres near a frustum corner that are actually outside).
    pub fn intersects_sphere(&self, sphere: &Sphere) -> bool {
        self.planes
            .iter()
            .all(|p| p.truncate().dot(sphere.center) + p.w >= -sphere.radius)
    }

    /// Whether a point is inside (all planes).
    pub fn contains_point(&self, point: Vec3) -> bool {
        self.planes
            .iter()
            .all(|p| p.truncate().dot(point) + p.w >= 0.0)
    }

    /// Plane coefficients as arrays (GPU layout).
    pub fn to_arrays(self) -> [[f32; 4]; 6] {
        self.planes.map(|p| p.to_array())
    }
}

/// A perspective camera (right-handed, Y up, looking down `-Z` in view space).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub position: Vec3,
    /// Point the camera looks at.
    pub target: Vec3,
    pub up: Vec3,
    /// Vertical field of view in radians.
    pub fov_y: f32,
    pub near: f32,
    pub far: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Camera {
            position: Vec3::new(0.0, 0.0, 5.0),
            target: Vec3::ZERO,
            up: Vec3::Y,
            fov_y: 60f32.to_radians(),
            near: 0.1,
            far: 2_000.0,
        }
    }
}

impl Camera {
    pub fn view(&self) -> Mat4 {
        Mat4::look_at_rh(self.position, self.target, self.up)
    }

    /// Reversed-depth projection (near → 1, far → 0) for better depth precision.
    pub fn projection(&self, aspect: f32) -> Mat4 {
        Mat4::perspective_rh(self.fov_y, aspect.max(1e-6), self.far, self.near)
    }

    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        self.projection(aspect) * self.view()
    }
}

/// The rotation of authored Euler angles in degrees `[x, y, z]` (D-016: right-handed, Y up):
/// roll about Z first, then pitch about X, then yaw about Y (glam's `EulerRot::YXZ`, the
/// camera's order). This is the only conversion from authored angles: the cooker turns map
/// placements into the runtime quaternion with it, and anything that previews an authored
/// rotation (the editor's viewport) must use it too, so a placement looks the same authored,
/// cooked and packaged.
///
/// Any angle is accepted and kept as typed in the source (1200 stays 1200, so animation and
/// interaction never see a flip); it is reduced to `[0, 360)` here, in `f64`, so angles a
/// whole turn apart give the identical quaternion (360 cooks exactly as 0).
pub fn rotation_from_euler_degrees(degrees: [f32; 3]) -> Quat {
    let [x, y, z] = degrees.map(|d| f64::from(d).rem_euclid(360.0).to_radians());
    glam::DQuat::from_euler(glam::EulerRot::YXZ, y, x, z)
        .normalize()
        .as_quat()
}

/// Euler angles in degrees `[x, y, z]` of a rotation, in
/// [`rotation_from_euler_degrees`]'s order: yaw in `(-180, 180]`, pitch in `[-90, 90]`, roll
/// in `(-180, 180]`. One of the many angle triples of the rotation, for showing a quaternion
/// as degrees or migrating one to authored angles; rounded to 1e-4 degrees.
pub fn euler_degrees_from_rotation(rotation: Quat) -> [f32; 3] {
    let (y, x, z) = rotation
        .as_dquat()
        .normalize()
        .to_euler(glam::EulerRot::YXZ);
    // `+ 0.0` turns -0 into 0.
    [x, y, z].map(|r| ((r.to_degrees() * 1e4).round() / 1e4 + 0.0) as f32)
}

/// splitmix64: a small deterministic generator for procedural content (identical on every
/// machine; not for cryptography).
#[derive(Debug, Clone)]
pub struct SplitMix64(pub u64);

impl SplitMix64 {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)` with 24 bits of precision (exact in `f32`).
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    /// Uniform in `[lo, hi)`.
    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }

    /// Uniform in `0..n`.
    pub fn below(&mut self, n: u32) -> u32 {
        (((self.next_u64() >> 32) * u64::from(n)) >> 32) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same_rotation(a: Quat, b: Quat) -> bool {
        a.dot(b).abs() > 1.0 - 1e-6
    }

    #[test]
    fn euler_degrees_rotate_roll_then_pitch_then_yaw() {
        let q = rotation_from_euler_degrees([0.0, 90.0, 0.0]);
        assert!(
            (q * Vec3::NEG_Z - Vec3::NEG_X).length() < 1e-6,
            "yaw turns -Z to -X"
        );
        let q = rotation_from_euler_degrees([90.0, 0.0, 0.0]);
        assert!(
            (q * Vec3::NEG_Z - Vec3::Y).length() < 1e-6,
            "pitch raises -Z to +Y"
        );
        let q = rotation_from_euler_degrees([0.0, 0.0, 90.0]);
        assert!(
            (q * Vec3::X - Vec3::Y).length() < 1e-6,
            "roll turns +X to +Y"
        );
        // The camera's order: yaw outermost.
        let (x, y, z) = (0.3f32, 1.1f32, -0.7f32);
        let want = Quat::from_euler(glam::EulerRot::YXZ, y, x, z);
        let got = rotation_from_euler_degrees([x, y, z].map(f32::to_degrees));
        assert!(same_rotation(got, want), "{got} {want}");
        // The editor UI's mirror (editor/ui/src/kit/rotation.test.ts) checks the same numbers.
        let q = rotation_from_euler_degrees([10.0, 20.0, 30.0]);
        let ui = Quat::from_xyzw(0.127_679_44, 0.144_878_13, 0.239_298_34, 0.951_548_5);
        assert!((q - ui).length() < 1e-6, "{q}");
    }

    #[test]
    fn angles_a_whole_turn_apart_give_the_identical_quaternion() {
        assert_eq!(rotation_from_euler_degrees([0.0; 3]), Quat::IDENTITY);
        assert_eq!(
            rotation_from_euler_degrees([360.0, -720.0, 1080.0]),
            Quat::IDENTITY
        );
        assert_eq!(
            rotation_from_euler_degrees([1200.0, -90.0, 45.5]),
            rotation_from_euler_degrees([120.0, 270.0, 405.5]),
        );
        let q = rotation_from_euler_degrees([12.5, 1200.0, -33.0]);
        assert!(q.is_normalized());
    }

    #[test]
    fn degrees_of_a_rotation_give_it_back() {
        for d in [
            [0.0, 0.0, 0.0],
            [10.0, 20.0, 30.0],
            [-45.0, 170.0, -120.0],
            [89.0, -30.0, 5.0],
            [0.0, 180.0, 0.0],
        ] {
            let q = rotation_from_euler_degrees(d);
            let back = euler_degrees_from_rotation(q);
            assert!(
                same_rotation(rotation_from_euler_degrees(back), q),
                "{d:?} -> {back:?}"
            );
        }
        assert_eq!(euler_degrees_from_rotation(Quat::IDENTITY), [0.0; 3]);
        assert_eq!(
            euler_degrees_from_rotation(rotation_from_euler_degrees([10.0, 20.0, 30.0])),
            [10.0, 20.0, 30.0]
        );
    }

    fn camera() -> (Camera, Mat4) {
        let camera = Camera {
            position: Vec3::new(3.0, 2.0, 10.0),
            target: Vec3::new(0.0, 0.5, 0.0),
            near: 0.5,
            far: 50.0,
            ..Camera::default()
        };
        let m = camera.view_projection(16.0 / 9.0);
        (camera, m)
    }

    /// Clip-space containment: the definition the planes must agree with.
    fn clip_contains(m: &Mat4, p: Vec3) -> bool {
        let c = *m * p.extend(1.0);
        c.w > 0.0 && c.x.abs() <= c.w && c.y.abs() <= c.w && c.z >= 0.0 && c.z <= c.w
    }

    #[test]
    fn planes_agree_with_clip_space_on_points() {
        let (_, m) = camera();
        let frustum = Frustum::from_view_projection(&m);
        let mut rng = SplitMix64(1);
        let mut inside = 0;
        for _ in 0..100_000 {
            let p = Vec3::new(
                rng.range(-40.0, 40.0),
                rng.range(-40.0, 40.0),
                rng.range(-60.0, 20.0),
            );
            let clip = clip_contains(&m, p);
            // Points within float noise of a plane may go either way.
            let margin = frustum
                .planes
                .iter()
                .map(|pl| (pl.truncate().dot(p) + pl.w).abs())
                .fold(f32::MAX, f32::min);
            if margin > 1e-3 {
                assert_eq!(frustum.contains_point(p), clip, "{p}");
            }
            inside += usize::from(clip);
        }
        assert!(inside > 1_000, "the sample covers the frustum ({inside})");
    }

    #[test]
    fn sphere_test_has_no_false_negatives() {
        // Brute force: a sphere intersects the frustum if any sample point inside it does.
        let (_, m) = camera();
        let frustum = Frustum::from_view_projection(&m);
        let mut rng = SplitMix64(2);
        let (mut rejected, mut touching) = (0, 0);
        for _ in 0..20_000 {
            let sphere = Sphere::new(
                Vec3::new(
                    rng.range(-40.0, 40.0),
                    rng.range(-40.0, 40.0),
                    rng.range(-70.0, 30.0),
                ),
                rng.range(0.05, 6.0),
            );
            let touches = (0..64).any(|_| {
                let d = Vec3::new(
                    rng.range(-1.0, 1.0),
                    rng.range(-1.0, 1.0),
                    rng.range(-1.0, 1.0),
                );
                d.length() <= 1.0 && clip_contains(&m, sphere.center + d * sphere.radius)
            }) || clip_contains(&m, sphere.center);
            let accepted = frustum.intersects_sphere(&sphere);
            if touches {
                touching += 1;
                assert!(accepted, "false negative: {sphere:?}");
            }
            rejected += usize::from(!accepted);
        }
        assert!(
            rejected > 1_000 && touching > 1_000,
            "{rejected} rejected, {touching} touching"
        );
    }

    #[test]
    fn spheres_behind_the_camera_or_past_far_are_rejected() {
        let (camera, m) = camera();
        let frustum = Frustum::from_view_projection(&m);
        let back = (camera.position - camera.target).normalize();
        assert!(!frustum.intersects_sphere(&Sphere::new(camera.position + back * 5.0, 1.0)));
        assert!(!frustum.intersects_sphere(&Sphere::new(camera.position - back * 60.0, 1.0)));
        assert!(frustum.intersects_sphere(&Sphere::new(camera.target, 0.1)));
    }

    #[test]
    fn reversed_depth_maps_near_to_one() {
        let (camera, m) = camera();
        let forward = (camera.target - camera.position).normalize();
        let near = m * (camera.position + forward * camera.near).extend(1.0);
        let far = m * (camera.position + forward * camera.far).extend(1.0);
        assert!((near.z / near.w - 1.0).abs() < 1e-4);
        assert!((far.z / far.w).abs() < 1e-4);
    }

    #[test]
    fn transformed_sphere_is_conservative_under_scale() {
        let t = Affine3A::from_scale_rotation_translation(
            Vec3::new(1.0, 3.0, 0.5),
            Quat::from_rotation_z(0.7),
            Vec3::new(1.0, 2.0, 3.0),
        );
        let s = Sphere::new(Vec3::new(0.5, 0.0, 0.0), 1.0).transformed(&t);
        assert!((s.radius - 3.0).abs() < 1e-5);
        assert!(
            s.center
                .distance(t.transform_point3(Vec3::new(0.5, 0.0, 0.0)))
                < 1e-5
        );
    }

    #[test]
    fn splitmix_is_deterministic_and_in_range() {
        let mut a = SplitMix64(42);
        let mut b = SplitMix64(42);
        for _ in 0..1000 {
            let x = a.next_f32();
            assert!((0.0..1.0).contains(&x));
            assert_eq!(x.to_bits(), b.next_f32().to_bits());
            assert!(a.below(3) < 3);
            b.below(3);
        }
        assert_eq!(SplitMix64(0).next_u64(), 0xE220_A839_7B1D_CDAF);
    }
}
