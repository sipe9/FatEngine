//! Probe GI (M7.3–M7.5, [global-illumination.md](../../../docs/features/global-illumination.md)):
//! a clipmap of irradiance probe grids around the camera, updated by ray tracing
//! (`Engine/Shaders/Probes.hlsli`, `gi_*` entries of `Scene.hlsl`).
//!
//! - **Cascades** (M7.5): [`GiSettings::cascades`] grids of [`GiSettings::probes`] probes each,
//!   cascade `k` [`GiSettings::spacing`] · 2^k metres apart, each centred on the camera on
//!   multiples of its spacing ([`grid_origin`]).
//! - **Scrolling:** a probe's storage slot is its world cell modulo the grid size
//!   ([`storage_coord`]), so as the camera moves the probes that stay keep their slots and their
//!   history; a slot whose stored cell differs from the cell it now stands for has just entered
//!   the grid and starts over (`GpuProbe::cell`).
//! - **Updates:** cascade `k`'s probes are updated every [`GiSettings::period`]`(k)` frames
//!   ([`GiSettings::update_period`] · 2^k), staggered by slot; probes just entered and probes
//!   whose light changed every frame.
//! - **Quality tiers** (M7.9, [`GiQuality`]): Low and Medium of global-illumination.md's table.
//! - **Relocation:** a probe whose rays see back faces moves out through the nearest one, a probe
//!   close to a surface moves away from it (at most 0.45 spacings); probes still inside geometry
//!   are inactive (shading skips them, they are updated less often).
//! - **Tracing:** each probe traces [`GiSettings::rays`] rays a frame with inline ray queries: a
//!   spherical Fibonacci set ([`ray_direction`]) turned by a random rotation each frame
//!   ([`ray_rotation`]). Hits are shaded as `RtHit.hlsli`'s hit shading (direct light with shadow
//!   rays, emission; previous probes' light comes with M7.4); misses see the sky, so the sky term
//!   gets occlusion. A hit on a back face marks the ray (the probe sees inside geometry).
//! - **Storage:** each probe's irradiance (lux, octahedral, [`IRRADIANCE_TEXELS`]² texels) and
//!   visibility (mean and mean squared distance, [`VISIBILITY_TEXELS`]²), with a one-texel border
//!   copied across the octahedron's edges ([`border_source`]) so hardware bilinear filtering
//!   wraps. A probe in slot `(x, y, z)` of cascade `k` has its tiles at column `x + probes.x · y`,
//!   row `z + probes.z · k` of two atlases ([`probe_tile`]).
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
/// The most probes of every cascade together (rows of the ray texture).
pub const MAX_PROBES: u32 = 32_768;
/// The most cascades.
pub const MAX_CASCADES: u32 = 6;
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
    /// Probes along x, y (up) and z, in each cascade.
    pub probes: [u32; 3],
    /// Metres between neighbouring probes of the finest cascade (each coarser one doubles it).
    pub spacing: f32,
    /// Cascades (1 to [`MAX_CASCADES`]).
    pub cascades: u32,
    /// Rays each probe traces a frame (at most [`MAX_RAYS`]).
    pub rays: u32,
    /// The share of a probe's previous value each update keeps (0: only this frame's rays).
    pub hysteresis: f32,
    /// Frames between updates of the finest cascade's probes (1 to 8; each coarser cascade
    /// doubles it).
    pub update_period: u32,
}

impl Default for GiSettings {
    fn default() -> Self {
        GiSettings {
            probes: [16, 8, 16],
            spacing: 1.0,
            cascades: 4,
            rays: 128,
            hysteresis: 0.97,
            update_period: 1,
        }
    }
}

impl GiSettings {
    /// The settings made valid: 1 to [`MAX_CASCADES`] cascades, at least 2 probes along each
    /// axis, the grids and their atlases within their limits, 16 to [`MAX_RAYS`] rays, a positive
    /// spacing, hysteresis in [0, 1).
    pub fn validated(self) -> GiSettings {
        let cascades = self.cascades.clamp(1, MAX_CASCADES);
        let mut probes = self.probes.map(|n| n.clamp(2, 256));
        // The visibility atlas is the larger: x · y tiles across, z · cascades down.
        let tile = VISIBILITY_TEXELS + 2;
        while probes[0] * probes[1] * tile > MAX_ATLAS
            || probes[2] * cascades * tile > MAX_ATLAS
            || probes.iter().product::<u32>() * cascades > MAX_PROBES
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
            cascades,
            rays: self.rays.clamp(16, MAX_RAYS),
            hysteresis: self.hysteresis.clamp(0.0, 0.999),
            update_period: self.update_period.clamp(1, 8),
        }
    }

    /// Probes in one cascade.
    pub fn probe_count(&self) -> u32 {
        self.probes.iter().product()
    }

    /// Probes of every cascade.
    pub fn total_probes(&self) -> u32 {
        self.probe_count() * self.cascades
    }

    /// Metres between cascade `k`'s probes.
    pub fn cascade_spacing(&self, k: u32) -> f32 {
        self.spacing * (1u32 << k) as f32
    }

    /// Frames between updates of cascade `k`'s probes ([`GiSettings::update_period`] · 2^k): the
    /// coarse cascades change slowly as the camera moves, and the near ones decide most of what
    /// is seen.
    pub fn period(&self, k: u32) -> u32 {
        self.update_period << k
    }

    /// The irradiance atlas's size in texels.
    pub fn irradiance_size(&self) -> (u32, u32) {
        atlas_size(self.probes, self.cascades, IRRADIANCE_TEXELS)
    }

    /// The visibility atlas's size in texels.
    pub fn visibility_size(&self) -> (u32, u32) {
        atlas_size(self.probes, self.cascades, VISIBILITY_TEXELS)
    }

    /// The distance visibility saturates at in cascade `k`: misses count as this far (metres).
    pub fn max_distance(&self, k: u32) -> f32 {
        self.cascade_spacing(k) * 3f32.sqrt() * 1.5
    }
}

/// The quality tiers of probe GI v1 (global-illumination.md → Quality tiers, M7.9): what each
/// sets of the probes, GTAO and RT reflections. The targets at 1440p on an RTX 3070-class GPU:
/// Low 1.5 ms, Medium 3 ms, the GI passes and the probes' share of shading together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GiQuality {
    /// 64 rays a probe, every probe updated a third as often, GTAO with one slice a texel, no RT
    /// reflections (the probes' light along the reflection, and the sky past them).
    Low,
    /// 128 rays, the finest cascade updated every frame, GTAO with two slices, RT reflections.
    #[default]
    Medium,
}

impl GiQuality {
    /// `low` or `medium`.
    pub fn parse(name: &str) -> Option<GiQuality> {
        match name {
            "low" => Some(GiQuality::Low),
            "medium" => Some(GiQuality::Medium),
            _ => None,
        }
    }

    /// The probes' settings of the tier (spacing and cascades are the scene's).
    pub fn gi(self) -> GiSettings {
        let defaults = GiSettings::default();
        match self {
            GiQuality::Low => GiSettings {
                rays: 64,
                update_period: 3,
                ..defaults
            },
            GiQuality::Medium => defaults,
        }
    }

    /// GTAO's settings of the tier.
    pub fn gtao(self) -> crate::gtao::GtaoSettings {
        let defaults = crate::gtao::GtaoSettings::default();
        match self {
            GiQuality::Low => crate::gtao::GtaoSettings {
                slices: 1,
                ..defaults
            },
            GiQuality::Medium => defaults,
        }
    }

    /// Whether the tier traces reflections.
    pub fn reflections(self) -> bool {
        self == GiQuality::Medium
    }
}

fn atlas_size(probes: [u32; 3], cascades: u32, texels: u32) -> (u32, u32) {
    let tile = texels + 2;
    (probes[0] * probes[1] * tile, probes[2] * cascades * tile)
}

/// The storage slot of world cell `cell` in a grid of `probes`: the cell modulo the grid size, so
/// a probe keeps its slot while the grid scrolls (`Probes.hlsli`'s `gi_storage`).
pub fn storage_coord(cell: IVec3, probes: [u32; 3]) -> [u32; 3] {
    let n = IVec3::new(probes[0] as i32, probes[1] as i32, probes[2] as i32);
    let s = cell.rem_euclid(n);
    [s.x as u32, s.y as u32, s.z as u32]
}

/// The atlas tile (column, row) of world cell `cell` in cascade `k`.
pub fn probe_tile(cell: IVec3, k: u32, settings: &GiSettings) -> [u32; 2] {
    let [x, y, z] = storage_coord(cell, settings.probes);
    [x + settings.probes[0] * y, z + settings.probes[2] * k]
}

/// The index of world cell `cell`'s probe in cascade `k` among every cascade's probes (its row
/// in the ray texture, its probe state).
pub fn probe_index(cell: IVec3, k: u32, settings: &GiSettings) -> u32 {
    let [x, y, z] = storage_coord(cell, settings.probes);
    let [nx, ny, _] = settings.probes;
    k * settings.probe_count() + x + nx * (y + ny * z)
}

/// The world cell (in cascade `k`'s spacings) of cascade `k`'s first probe for a camera at
/// `camera`: the grid centred on the camera's cell.
pub fn grid_origin(camera: Vec3, settings: &GiSettings, k: u32) -> IVec3 {
    let cell = (camera / settings.cascade_spacing(k)).floor().as_ivec3();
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

/// What the probes hold from frame to frame: where each cascade's grid is and how many frames
/// they have been updated since they started (the probes' own states keep the rest).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GiState {
    pub origins: Vec<IVec3>,
    pub updates: u32,
}

impl GiState {
    /// Places every cascade for a camera at `camera` (the grids scroll: probes keep their slots).
    pub fn place(&mut self, camera: Vec3, settings: &GiSettings) -> &[IVec3] {
        self.origins = (0..settings.cascades)
            .map(|k| grid_origin(camera, settings, k))
            .collect();
        &self.origins
    }

    /// A probe's hysteresis after `n` updates of its own: a running mean until the settings'
    /// hysteresis is reached (its first update takes only its own rays; `Scene.hlsl`'s
    /// `gi_probe_hysteresis`).
    pub fn hysteresis(n: u32, settings: &GiSettings) -> f32 {
        let n = n as f32;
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
    fn every_cascade_centres_on_the_camera_and_snaps() {
        let s = GiSettings::default();
        let camera = Vec3::splat(0.5);
        for k in 0..s.cascades {
            let spacing = s.cascade_spacing(k);
            assert_eq!(spacing, s.spacing * (1 << k) as f32);
            let o = grid_origin(camera, &s, k);
            let first = o.as_vec3() * spacing;
            let n = IVec3::new(s.probes[0] as i32, s.probes[1] as i32, s.probes[2] as i32);
            let last = (o + n - IVec3::ONE).as_vec3() * spacing;
            assert!(first.cmplt(camera).all() && last.cmpgt(camera).all());
            let centre = (first + last) * 0.5;
            assert!(centre.distance(camera) < spacing * 1.5, "{centre}");
            // Moving within a cell keeps the grid; crossing one moves it.
            assert_eq!(grid_origin(camera + Vec3::splat(spacing * 0.4), &s, k), o);
            assert_ne!(grid_origin(camera + Vec3::X * spacing, &s, k), o);
        }
        assert_eq!(GiState::hysteresis(0, &s), 0.0);
        assert_eq!(GiState::hysteresis(1, &s), 0.5);
        assert_eq!(GiState::hysteresis(1000, &s), s.hysteresis);
    }

    /// Scrolling: a cell keeps its slot while the grid moves, and the slots of a grid's cells are
    /// all different.
    #[test]
    fn slots_follow_world_cells() {
        let s = GiSettings::default();
        let o = grid_origin(Vec3::ZERO, &s, 1);
        let moved = o + IVec3::new(3, -1, 2);
        let n = IVec3::new(s.probes[0] as i32, s.probes[1] as i32, s.probes[2] as i32);
        let mut seen = std::collections::HashSet::new();
        for z in 0..n.z {
            for y in 0..n.y {
                for x in 0..n.x {
                    let cell = moved + IVec3::new(x, y, z);
                    assert!(seen.insert(probe_index(cell, 1, &s)), "{cell}");
                    let index = probe_index(cell, 1, &s);
                    assert!((s.probe_count()..2 * s.probe_count()).contains(&index));
                    let [col, row] = probe_tile(cell, 1, &s);
                    assert!(col < s.probes[0] * s.probes[1]);
                    assert!((s.probes[2]..2 * s.probes[2]).contains(&row));
                }
            }
        }
        // A cell in both grids has the same slot in both.
        let shared = o + IVec3::new(5, 2, 7);
        assert!((shared - moved).cmpge(IVec3::ZERO).all());
        assert_eq!(
            storage_coord(shared, s.probes),
            storage_coord(shared + n, s.probes)
        );
        assert_eq!(
            storage_coord(IVec3::new(-1, 0, 0), s.probes),
            [s.probes[0] - 1, 0, 0]
        );
    }

    #[test]
    fn settings_stay_within_the_atlas_limits() {
        let s = GiSettings {
            probes: [64, 64, 64],
            spacing: -1.0,
            cascades: 9,
            rays: 4096,
            hysteresis: 2.0,
            update_period: 0,
        }
        .validated();
        assert_eq!(s.update_period, 1);
        assert_eq!(s.cascades, MAX_CASCADES);
        assert!(s.total_probes() <= MAX_PROBES);
        assert!(s.visibility_size().0 <= MAX_ATLAS && s.visibility_size().1 <= MAX_ATLAS);
        assert_eq!(s.rays, MAX_RAYS);
        assert!(s.spacing > 0.0 && s.hysteresis < 1.0);
        assert_eq!(GiSettings::default().validated(), GiSettings::default());
    }
}
