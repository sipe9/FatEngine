//! Volumetric fog (M7.8, [lighting-and-shadows.md](../../../docs/features/lighting-and-shadows.md)):
//! the height fog's medium in a froxel volume lit by what lights surfaces, on the visibility path
//! (`fog_inject` and `fog_integrate` in `Engine/Shaders/Visibility.hlsl`, `vsm_mark_fog` in
//! `Shadows.hlsl`, the lookups in `Atmosphere.hlsli`).
//!
//! - **The volume:** froxels of [`VolumetricFogSettings::tile`]² pixels (half a light cluster's
//!   tile by default, so each froxel's column lies in one cluster column) × `slices` depth
//!   slices from the camera to [`VolumetricFogSettings::distance`], quadratic in view depth
//!   ([`FogGrid::slice_depth`]: thin near the camera, about as deep as wide far away). Slices sit
//!   side by side in one 2D texture ([`FogGrid::atlas_size`]).
//! - **Injection** (`fog_inject`, one thread per froxel): a sample at a point of the froxel that
//!   moves every frame (a Halton sequence) takes the medium there (the map's height fog:
//!   extinction `density · exp(−falloff · (y − height))`, scattering that times the albedo) and
//!   the light arriving there: the sun through its virtual shadow maps, the local lights of the
//!   sample's light cluster through theirs, and the ambient light, the probes' irradiance up and
//!   down with probe GI on (so fog indoors is as dark as the room) or the sky's average. A
//!   Henyey-Greenstein phase function weighs the sun and the local lights. The sample is blended
//!   into the froxel's history reprojected from the previous frame ([`VolumetricFogSettings::history`]).
//!   The froxels are in world space, so a moving camera, or one cut to elsewhere, reprojects
//!   what the previous frame lit correctly; what makes the history wrong is light that changed
//!   under it (a cut to another time of day). The history starts over when the sun or the sky
//!   change abruptly ([`crate::lighting::DistantLight::changed_abruptly`]) or the medium
//!   changes.
//! - **Ambient light** (`fog_ambient_update`, with probe GI): the probes' light varies slowly, so
//!   it is evaluated on a grid of half the froxels on each axis ([`FogGrid::ambient`]) and
//!   interpolated for each sample.
//! - **Shadows:** `vsm_mark_fog` marks the shadow pages the froxels need, at the level whose
//!   texels match a froxel, so the volume reads real depths and not just the pages the screen's
//!   pixels marked.
//! - **Integration** (`fog_integrate`, one thread per froxel column): front to back, each slice's
//!   in-scattering integrated exactly for a constant medium over the slice (Hillaire 2015), so
//!   each froxel holds the light scattered towards the camera and the transmittance from the
//!   camera to its far side.
//! - **Applied** in shading (`apply_atmosphere`, `sky_background`): a surface or the background
//!   reads the volume at its depth (trilinear); past the volume's distance the analytic height
//!   fog continues from there, so the fog's far reaches look as before.

/// Volumetric fog's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VolumetricFogSettings {
    /// How far the volume reaches, in metres of view depth (the height fog beyond).
    pub distance: f32,
    /// Depth slices.
    pub slices: u32,
    /// A froxel's width and height in pixels.
    pub tile: u32,
    /// The share of a froxel's history each frame keeps (0: none, each frame on its own).
    pub history: f32,
}

impl Default for VolumetricFogSettings {
    fn default() -> VolumetricFogSettings {
        VolumetricFogSettings {
            distance: 128.0,
            slices: 64,
            tile: 16,
            history: 0.9,
        }
    }
}

impl VolumetricFogSettings {
    /// The settings within their limits: 1 m to 10 km, 8 to 256 slices (a multiple of 8), tiles
    /// of 4 to 64 pixels, a history share of 0 to 0.99.
    pub fn validated(self) -> VolumetricFogSettings {
        let defaults = VolumetricFogSettings::default();
        let finite = |v: f32, default: f32| if v.is_finite() { v } else { default };
        VolumetricFogSettings {
            distance: finite(self.distance, defaults.distance).clamp(1.0, 10_000.0),
            slices: self.slices.clamp(8, 256).next_multiple_of(8).min(256),
            tile: self.tile.clamp(4, 64),
            history: finite(self.history, defaults.history).clamp(0.0, 0.99),
        }
    }

    /// The froxel grid for a render of `size` pixels.
    pub fn grid(&self, size: (u32, u32)) -> FogGrid {
        FogGrid {
            tiles: (
                size.0.div_ceil(self.tile).max(1),
                size.1.div_ceil(self.tile).max(1),
            ),
            slices: self.slices,
            distance: self.distance,
        }
    }
}

/// Slices side by side in a row of the volume's texture.
pub const ATLAS_COLUMNS: u32 = 8;

/// The froxel grid of one view: tiles across and down, depth slices, and the depth the last one
/// ends at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogGrid {
    pub tiles: (u32, u32),
    pub slices: u32,
    pub distance: f32,
}

impl FogGrid {
    /// The view depth of slice boundary `s` (0: the camera, `slices`: the volume's end; a
    /// fraction is in between): `distance · (s / slices)²` (`fog_slice_depth`).
    pub fn slice_depth(&self, s: f32) -> f32 {
        let u = s / self.slices as f32;
        self.distance * u * u
    }

    /// The slice coordinate (a boundary index, fractional) of view depth `depth`, the inverse
    /// of [`FogGrid::slice_depth`] (`fog_slice_of`).
    pub fn slice_of(&self, depth: f32) -> f32 {
        (depth.max(0.0) / self.distance).sqrt() * self.slices as f32
    }

    /// The volume's texture: [`ATLAS_COLUMNS`] slices across, as many rows as they need.
    pub fn atlas_size(&self) -> (u32, u32) {
        (
            self.tiles.0 * ATLAS_COLUMNS,
            self.tiles.1 * self.slices.div_ceil(ATLAS_COLUMNS),
        )
    }

    /// The grid the ambient light is evaluated on: half the froxels across, down and deep
    /// (`fog_ambient_grid`).
    pub fn ambient(&self) -> FogGrid {
        FogGrid {
            tiles: (self.tiles.0.div_ceil(2), self.tiles.1.div_ceil(2)),
            slices: self.slices / 2,
            distance: self.distance,
        }
    }

    /// Where froxel `(x, y)` of slice `s` sits in the volume's texture (`fog_texel`).
    pub fn texel(&self, x: u32, y: u32, s: u32) -> (u32, u32) {
        (
            (s % ATLAS_COLUMNS) * self.tiles.0 + x,
            (s / ATLAS_COLUMNS) * self.tiles.1 + y,
        )
    }
}

/// The light a constant medium scatters towards the camera along `length` metres, with in-
/// scattered radiance `radiance` (per unit of scattering) and extinction `extinction` per metre:
/// `(albedo · radiance · (1 − T), T)` with `T = exp(−extinction · length)`, the integral
/// `fog_integrate` takes per slice (Hillaire 2015's energy-conserving form).
pub fn constant_medium(
    radiance: [f32; 3],
    albedo: [f32; 3],
    extinction: f32,
    length: f32,
) -> ([f32; 3], f32) {
    let t = (-extinction.max(0.0) * length.max(0.0)).exp();
    (
        std::array::from_fn(|i| albedo[i] * radiance[i] * (1.0 - t)),
        t,
    )
}

/// The jitter of frame `frame`'s samples within their froxels, in froxels (−0.5 to 0.5 on each
/// axis): the Halton sequence in bases 2, 3 and 5.
pub fn jitter(frame: u32) -> [f32; 3] {
    let i = frame % 1024 + 1;
    [halton(i, 2) - 0.5, halton(i, 3) - 0.5, halton(i, 5) - 0.5]
}

fn halton(mut i: u32, base: u32) -> f32 {
    let mut f = 1.0f32;
    let mut r = 0.0f32;
    while i > 0 {
        f /= base as f32;
        r += f * (i % base) as f32;
        i /= base;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_stay_within_limits() {
        let s = VolumetricFogSettings {
            distance: f32::NAN,
            slices: 3,
            tile: 100,
            history: 2.0,
        }
        .validated();
        assert_eq!(s.distance, 128.0);
        assert_eq!(s.slices, 8);
        assert_eq!(s.tile, 64);
        assert_eq!(s.history, 0.99);
        let s = VolumetricFogSettings {
            distance: 0.0,
            slices: 100,
            tile: 1,
            history: -1.0,
        }
        .validated();
        assert_eq!(
            (s.distance, s.slices, s.tile, s.history),
            (1.0, 104, 4, 0.0)
        );
        assert_eq!(
            VolumetricFogSettings {
                slices: 1000,
                ..VolumetricFogSettings::default()
            }
            .validated()
            .slices,
            256
        );
    }

    #[test]
    fn slices_cover_the_distance_quadratically() {
        let grid = VolumetricFogSettings::default().grid((2560, 1440));
        assert_eq!(grid.tiles, (160, 90));
        assert_eq!(grid.slice_depth(0.0), 0.0);
        assert_eq!(grid.slice_depth(64.0), 128.0);
        assert!((grid.slice_depth(32.0) - 32.0).abs() < 1e-4);
        for s in [0.0f32, 0.5, 7.0, 31.25, 63.9, 64.0] {
            assert!((grid.slice_of(grid.slice_depth(s)) - s).abs() < 1e-3, "{s}");
        }
        // Past the end the coordinate keeps growing (callers clamp).
        assert!(grid.slice_of(512.0) > 127.9);
        // The last slice is a few metres deep, about twice a froxel's width there at 60°.
        let last = grid.slice_depth(64.0) - grid.slice_depth(63.0);
        assert!((3.9..4.0).contains(&last), "{last}");
    }

    #[test]
    fn the_atlas_holds_every_froxel_once() {
        for size in [(2560, 1440), (7680, 4320), (17, 9)] {
            let grid = VolumetricFogSettings::default().grid(size);
            let (w, h) = grid.atlas_size();
            assert!(w <= 16_384 && h <= 16_384, "{size:?}: {w} × {h}");
            let mut seen = std::collections::HashSet::new();
            for s in 0..grid.slices {
                for y in 0..grid.tiles.1 {
                    for x in 0..grid.tiles.0 {
                        let (u, v) = grid.texel(x, y, s);
                        assert!(u < w && v < h);
                        assert!(seen.insert((u, v)));
                    }
                }
            }
        }
    }

    #[test]
    fn a_constant_medium_conserves_energy() {
        // Thin: radiance × albedo × extinction × length; thick: radiance × albedo.
        let (s, t) = constant_medium([2.0; 3], [0.5; 3], 1e-4, 1.0);
        assert!((s[0] - 1e-4).abs() < 1e-7 && (t - 1.0).abs() < 1e-3);
        let (s, t) = constant_medium([2.0; 3], [0.5; 3], 10.0, 100.0);
        assert!((s[0] - 1.0).abs() < 1e-6 && t < 1e-30);
        // Two halves in sequence give the whole.
        let (a, ta) = constant_medium([1.0; 3], [1.0; 3], 0.3, 1.0);
        let (b, tb) = constant_medium([1.0; 3], [1.0; 3], 0.3, 1.0);
        let (w, tw) = constant_medium([1.0; 3], [1.0; 3], 0.3, 2.0);
        assert!((a[0] + ta * b[0] - w[0]).abs() < 1e-6 && (ta * tb - tw).abs() < 1e-6);
    }

    #[test]
    fn jitter_stays_within_the_froxel() {
        let mut mean = [0.0f32; 3];
        for frame in 0..256 {
            let j = jitter(frame);
            assert!(j.iter().all(|v| (-0.5..0.5).contains(v)));
            for (m, v) in mean.iter_mut().zip(j) {
                *m += v / 256.0;
            }
        }
        assert!(mean.iter().all(|m| m.abs() < 0.02), "{mean:?}");
    }
}
