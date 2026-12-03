//! Probe GI (M7.3, [global-illumination.md](../../../docs/features/global-illumination.md)): one
//! cascade of irradiance probes on a grid around the camera, updated by ray tracing every frame
//! (`Engine/Shaders/Probes.hlsli`, `gi_*` entries of `Scene.hlsl`).
//!
//! - **Probes:** a grid of [`GiSettings::probes`] probes [`GiSettings::spacing`] metres apart,
//!   placed around the camera on multiples of the spacing ([`grid_origin`]). When the camera
//!   crosses a cell the grid moves and the probes start over (the clipmap scrolls them, M7.5).
//! - **Tracing:** each probe traces [`GiSettings::rays`] rays a frame with inline ray queries: a
//!   spherical Fibonacci set ([`ray_direction`]) turned by a random rotation each frame
//!   ([`ray_rotation`]). Hits are shaded as `RtHit.hlsli`'s hit shading (direct light with shadow
//!   rays, emission; previous probes' light comes with M7.4); misses see the sky, so the sky term
//!   gets occlusion. A hit on a back face marks the ray (the probe sees inside geometry).
//! - **Storage:** each probe's irradiance (lux, octahedral, [`IRRADIANCE_TEXELS`]² texels) and
//!   visibility (mean and mean squared distance, [`VISIBILITY_TEXELS`]²), with a one-texel border
//!   copied across the octahedron's edges ([`border_source`]) so hardware bilinear filtering
//!   wraps. A probe's tiles are at column `x + probes.x · y`, row `z` of two atlases.
//! - **Update:** the new frame's estimate blended with the stored one by the hysteresis; after a
//!   reset the first frames are a running mean ([`GiState::hysteresis`]).
//! - **Shading:** the eight probes around a point, weighted trilinearly, by the direction to the
//!   probe against the normal and by visibility (Chebyshev), give the irradiance for the
//!   diffuse lobe and, along the reflection, for the specular one (reflections come with M7.7).

use fe_math::glam::IVec3;
use fe_math::{Mat3, Quat, Vec3};

/// Interior texels across a probe's irradiance tile (one more on each side for the border).
pub const IRRADIANCE_TEXELS: u32 = 8;
/// Interior texels across a probe's visibility tile.
pub const VISIBILITY_TEXELS: u32 = 16;
/// The most rays a probe traces a frame (`Probes.hlsli`'s `GI_MAX_RAYS`).
pub const MAX_RAYS: u32 = 256;
/// The most probes in the grid (rows of the ray texture).
pub const MAX_PROBES: u32 = 16_384;
/// The widest atlas (texels).
const MAX_ATLAS: u32 = 16_384;
/// How far shading moves a point off its surface before it looks up the probes, along the
/// geometric normal and towards the viewer (in probe spacings): the probes' visibility then
/// sees the point in front of the surface their rays hit.
pub const NORMAL_BIAS: f32 = 0.05;
pub const VIEW_BIAS: f32 = 0.2;

/// Settings of probe GI ([`crate::scene_gpu::SceneRenderer::set_gi`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GiSettings {
    /// Probes along x, y (up) and z.
    pub probes: [u32; 3],
    /// Metres between neighbouring probes.
    pub spacing: f32,
    /// Rays each probe traces a frame (at most [`MAX_RAYS`]).
    pub rays: u32,
    /// The share of a probe's previous value each update keeps (0: only this frame's rays).
    pub hysteresis: f32,
}

impl Default for GiSettings {
    fn default() -> Self {
        GiSettings {
            probes: [24, 12, 24],
            spacing: 2.0,
            rays: 128,
            hysteresis: 0.97,
        }
    }
}

impl GiSettings {
    /// The settings made valid: at least 2 probes along each axis, the grid and its atlases
    /// within their limits, 16 to [`MAX_RAYS`] rays, a positive spacing, hysteresis in [0, 1).
    pub fn validated(self) -> GiSettings {
        let mut probes = self.probes.map(|n| n.clamp(2, 256));
        // The visibility atlas is the wider: x · y tiles across, z down.
        let tile = VISIBILITY_TEXELS + 2;
        while probes[0] * probes[1] * tile > MAX_ATLAS
            || probes[2] * tile > MAX_ATLAS
            || probes.iter().product::<u32>() > MAX_PROBES
        {
            let largest = (0..3).max_by_key(|&i| probes[i]).unwrap_or(0);
            probes[largest] -= 1;
        }
        GiSettings {
            probes,
            spacing: if self.spacing > 0.0 {
                self.spacing
            } else {
                1.0
            },
            rays: self.rays.clamp(16, MAX_RAYS),
            hysteresis: self.hysteresis.clamp(0.0, 0.999),
        }
    }

    /// Probes in the grid.
    pub fn probe_count(&self) -> u32 {
        self.probes.iter().product()
    }

    /// The irradiance atlas's size in texels.
    pub fn irradiance_size(&self) -> (u32, u32) {
        atlas_size(self.probes, IRRADIANCE_TEXELS)
    }

    /// The visibility atlas's size in texels.
    pub fn visibility_size(&self) -> (u32, u32) {
        atlas_size(self.probes, VISIBILITY_TEXELS)
    }

    /// The distance visibility saturates at: misses count as this far (metres).
    pub fn max_distance(&self) -> f32 {
        self.spacing * 3f32.sqrt() * 1.5
    }
}

fn atlas_size(probes: [u32; 3], texels: u32) -> (u32, u32) {
    let tile = texels + 2;
    (probes[0] * probes[1] * tile, probes[2] * tile)
}

/// The grid coordinates (in spacings) of the first probe for a camera at `camera`: the grid
/// centred on the camera's cell.
pub fn grid_origin(camera: Vec3, settings: &GiSettings) -> IVec3 {
    let cell = (camera / settings.spacing).floor().as_ivec3();
    let half = IVec3::new(
        settings.probes[0] as i32,
        settings.probes[1] as i32,
        settings.probes[2] as i32,
    ) / 2;
    cell - half + IVec3::ONE
}

/// Ray `i` of `n`: a spherical Fibonacci point (even over the sphere), before the frame's
/// rotation (`Probes.hlsli`'s `gi_ray_direction`).
pub fn ray_direction(i: u32, n: u32) -> Vec3 {
    let golden = 0.618_034_f32;
    let phi = std::f32::consts::TAU * (i as f32 * golden).fract();
    let cos_theta = 1.0 - (2.0 * i as f32 + 1.0) / n as f32;
    let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
    Vec3::new(phi.cos() * sin_theta, phi.sin() * sin_theta, cos_theta)
}

/// The random rotation of update `index`'s rays: a uniform random rotation (Shoemake) from a
/// hash of the index, so runs repeat.
pub fn ray_rotation(index: u32) -> Mat3 {
    let mut state = u64::from(index).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1u64 << 24) as f32
    };
    let (u1, u2, u3) = (next(), next(), next());
    let tau = std::f32::consts::TAU;
    let (a, b) = ((1.0 - u1).sqrt(), u1.sqrt());
    let q = Quat::from_xyzw(
        a * (tau * u2).sin(),
        a * (tau * u2).cos(),
        b * (tau * u3).sin(),
        b * (tau * u3).cos(),
    );
    Mat3::from_quat(q.normalize())
}

/// A unit direction's point on the octahedral square [-1, 1]² (`Probes.hlsli`'s
/// `gi_oct_encode`).
pub fn oct_encode(d: Vec3) -> [f32; 2] {
    let d = d / (d.x.abs() + d.y.abs() + d.z.abs());
    if d.z >= 0.0 {
        [d.x, d.y]
    } else {
        let sign = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
        [(1.0 - d.y.abs()) * sign(d.x), (1.0 - d.x.abs()) * sign(d.y)]
    }
}

/// The unit direction of a point on the octahedral square.
pub fn oct_decode(e: [f32; 2]) -> Vec3 {
    let mut d = Vec3::new(e[0], e[1], 1.0 - e[0].abs() - e[1].abs());
    if d.z < 0.0 {
        let sign = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
        let (x, y) = (d.x, d.y);
        d.x = (1.0 - y.abs()) * sign(x);
        d.y = (1.0 - x.abs()) * sign(y);
    }
    d.normalize()
}

/// The interior texel (in tile coordinates, 1 to `texels`) whose value a tile texel holds: itself
/// inside, and across the octahedron's edge for the border (`Probes.hlsli`'s
/// `gi_border_source`).
pub fn border_source(texel: [u32; 2], texels: u32) -> [u32; 2] {
    let last = texels + 1;
    let [x, y] = texel;
    let edge_x = x == 0 || x == last;
    let edge_y = y == 0 || y == last;
    match (edge_x, edge_y) {
        // Corners: the opposite corner.
        (true, true) => [
            if x == 0 { texels } else { 1 },
            if y == 0 { texels } else { 1 },
        ],
        // Top and bottom rows: mirrored across the tile.
        (false, true) => [last - x, if y == 0 { 1 } else { texels }],
        (true, false) => [if x == 0 { 1 } else { texels }, last - y],
        (false, false) => [x, y],
    }
}

/// The direction an interior texel's centre stands for.
pub fn texel_direction(texel: [u32; 2], texels: u32) -> Vec3 {
    let e = texel.map(|t| ((t - 1) as f32 + 0.5) / texels as f32 * 2.0 - 1.0);
    oct_decode(e)
}

/// What the probes hold from frame to frame: where the grid was and how many updates it has
/// had since it started over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GiState {
    pub origin: Option<IVec3>,
    pub updates: u32,
}

impl GiState {
    /// Places the grid for a camera at `camera`: a new origin starts the probes over.
    pub fn place(&mut self, camera: Vec3, settings: &GiSettings) -> IVec3 {
        let origin = grid_origin(camera, settings);
        if self.origin != Some(origin) {
            self.origin = Some(origin);
            self.updates = 0;
        }
        origin
    }

    /// This update's hysteresis: a running mean until the settings' hysteresis is reached
    /// (the first update after a reset takes only its own rays).
    pub fn hysteresis(&self, settings: &GiSettings) -> f32 {
        let n = self.updates as f32;
        (n / (n + 1.0)).min(settings.hysteresis)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ray_directions_cover_the_sphere_evenly() {
        let n = 128;
        let dirs: Vec<Vec3> = (0..n).map(|i| ray_direction(i, n)).collect();
        for d in &dirs {
            assert!((d.length() - 1.0).abs() < 1e-5);
        }
        // The mean of a uniform set is near zero, and any hemisphere holds about half.
        let mean = dirs.iter().sum::<Vec3>() / n as f32;
        assert!(mean.length() < 0.02, "{mean}");
        for axis in [
            Vec3::X,
            Vec3::Y,
            Vec3::Z,
            Vec3::new(1.0, 1.0, 1.0).normalize(),
        ] {
            let up = dirs.iter().filter(|d| d.dot(axis) > 0.0).count();
            assert!((up as i32 - 64).abs() <= 3, "{axis}: {up}");
            // E[max(0, cos)] over the sphere is 1/4.
            let cosine = dirs.iter().map(|d| d.dot(axis).max(0.0)).sum::<f32>() / n as f32;
            assert!((cosine - 0.25).abs() < 0.005, "{axis}: {cosine}");
        }
    }

    #[test]
    fn rotations_are_rotations_and_vary() {
        let a = ray_rotation(0);
        let b = ray_rotation(1);
        for m in [a, b] {
            assert!((m.determinant() - 1.0).abs() < 1e-5);
            let identity = m * m.transpose();
            assert!(identity.abs_diff_eq(Mat3::IDENTITY, 1e-5));
        }
        assert!(!a.abs_diff_eq(b, 0.1));
        assert_eq!(ray_rotation(7), ray_rotation(7));
    }

    #[test]
    fn octahedral_mapping_round_trips() {
        for i in 0..500 {
            let d = ray_direction(i, 500);
            let back = oct_decode(oct_encode(d));
            assert!(back.distance(d) < 1e-5, "{d} -> {back}");
        }
    }

    /// The border holds the texel across the octahedron's edge: a texel just outside the tile
    /// and its source are neighbours on the sphere.
    #[test]
    fn border_texels_continue_across_the_edges() {
        for texels in [IRRADIANCE_TEXELS, VISIBILITY_TEXELS] {
            let last = texels + 1;
            let step = 2.0 / texels as f32;
            for y in 0..=last {
                for x in 0..=last {
                    let src = border_source([x, y], texels);
                    assert!((1..=texels).contains(&src[0]) && (1..=texels).contains(&src[1]));
                    if (1..=texels).contains(&x) && (1..=texels).contains(&y) {
                        assert_eq!(src, [x, y]);
                        continue;
                    }
                    // The border texel's centre, outside the square, folded back onto it.
                    let e = [x, y].map(|t| (t as f32 - 0.5) * step - 1.0);
                    let fold = |v: f32| {
                        if v > 1.0 {
                            2.0 - v
                        } else if v < -1.0 {
                            -2.0 - v
                        } else {
                            v
                        }
                    };
                    let outside = [e[0].abs() > 1.0, e[1].abs() > 1.0];
                    // Over an edge the square mirrors across its centre line.
                    let folded = match outside {
                        // Past a corner: mirrored over both edges, the opposite corner.
                        [true, true] => [-fold(e[0]), -fold(e[1])],
                        [false, true] => [-e[0], fold(e[1])],
                        [true, false] => [fold(e[0]), -e[1]],
                        [false, false] => e,
                    };
                    let want = oct_decode(folded);
                    let got = texel_direction(src, texels);
                    assert!(
                        want.distance(got) < 1e-4,
                        "texels {texels} border ({x}, {y}) -> {src:?}: {want} vs {got}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_grid_centres_on_the_camera_and_snaps() {
        let s = GiSettings::default();
        let o = grid_origin(Vec3::new(0.5, 0.5, 0.5), &s);
        let first = o.as_vec3() * s.spacing;
        let last = (o + IVec3::new(23, 11, 23)).as_vec3() * s.spacing;
        let camera = Vec3::splat(0.5);
        assert!(first.cmplt(camera).all() && last.cmpgt(camera).all());
        let centre = (first + last) * 0.5;
        assert!(centre.distance(camera) < s.spacing * 1.5, "{centre}");
        // Moving within a cell keeps the grid.
        assert_eq!(grid_origin(Vec3::new(1.9, 1.9, 1.9), &s), o);
        assert_ne!(grid_origin(Vec3::new(2.1, 0.5, 0.5), &s), o);
        let mut state = GiState::default();
        state.place(camera, &s);
        assert_eq!(state.hysteresis(&s), 0.0);
        state.updates = 1;
        assert_eq!(state.hysteresis(&s), 0.5);
        state.updates = 1000;
        assert_eq!(state.hysteresis(&s), s.hysteresis);
        state.place(camera + Vec3::X * 0.1, &s);
        assert_eq!(state.updates, 1000);
        state.place(camera + Vec3::X * 2.0, &s);
        assert_eq!(state.updates, 0);
    }

    #[test]
    fn settings_stay_within_the_atlas_limits() {
        let s = GiSettings {
            probes: [64, 64, 64],
            spacing: -1.0,
            rays: 4096,
            hysteresis: 2.0,
        }
        .validated();
        assert!(s.probe_count() <= MAX_PROBES);
        assert!(s.visibility_size().0 <= MAX_ATLAS && s.visibility_size().1 <= MAX_ATLAS);
        assert_eq!(s.rays, MAX_RAYS);
        assert!(s.spacing > 0.0 && s.hysteresis < 1.0);
        assert_eq!(GiSettings::default().validated(), GiSettings::default());
    }
}
