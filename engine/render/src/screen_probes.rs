//! Screen probes (GI v2 step 2, docs/research/gi-v2-design.md; `Scene.hlsl`
//! `screen_probe_trace`, `Visibility.hlsl` `vis_screen_probe_place`): the visible surfaces' light
//! at screen density, on top of the world radiance cache ([`crate::radiance_cache`]), which they
//! need.
//!
//! - **Placement:** one probe per [`TILE`] x [`TILE`] pixel tile. Last frame's probe whose
//!   surface point lands in the tile and is still visible there keeps its exact position
//!   (GI-1.0's reprojection), so probes never move while the camera holds; a tile with none
//!   picks the pixel nearest the centre of the lowest-hashed power-of-two cell its pixels show.
//! - **Rays:** a probe is an 8 x 8 octahedral hemisphere about its geometric normal (as AMD's
//!   GI-1.0), [`CELLS`] rays a frame guided by its history (half spread evenly, half by each
//!   cell's light, as GI-1.0 and Lumen guide), jittered within their cells. Hits are shaded with
//!   direct light and the world cache, and allocate cache entries.
//! - **Temporal:** each probe takes the best of last frame's probes around its reprojected
//!   position (plane distance under the cell size, normals within about 18°), re-aims that
//!   probe's cells at their hit points from its own position (GI-1.0's parallax correction) and
//!   keeps a running mean of up to [`ScreenProbeSettings::max_history`] frames (id Tech 8's frame
//!   counter). A probe with no history starts from the world cache.
//! - **Filter and irradiance:** each cell averaged with the same direction's cells of the
//!   neighbouring tiles' probes on its plane (Lumen's 10° angle test against parallax), then a
//!   6 x 6 octahedral irradiance map per probe, the cells convolved with the cosine along their
//!   light's mean directions (L2 spherical harmonics overshoot at grazing angles).
//! - **Gather:** each pixel blends the four probes around it, cut off past the cell size from its
//!   plane, then the ring of 12 around them where those fit poorly, then the world cache.

/// A probe's tile, in pixels across and down (`SCREEN_TILE` in the shaders).
pub const TILE: u32 = 16;
/// Cells (rays) per probe: an 8 x 8 octahedral hemisphere.
pub const CELLS: u32 = 64;
/// Texels of a probe's irradiance map (6 x 6).
pub const IRRADIANCE_TEXELS: u32 = 36;

/// The screen probes' settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenProbeSettings {
    /// The longest running mean a cell keeps, in frames (then a moving mean of that length).
    pub max_history: u32,
    /// The world cache's light in a probe with no history counts as this many frames.
    pub prior: f32,
    /// The cell size every plane test uses, in pixels' footprint at the probe's distance.
    pub cell_pixels: f32,
}

impl Default for ScreenProbeSettings {
    fn default() -> Self {
        ScreenProbeSettings {
            max_history: 48,
            prior: 2.0,
            cell_pixels: 8.0,
        }
    }
}

impl ScreenProbeSettings {
    /// The settings made valid: 1 to 256 frames of history, a prior of 0 to 64 frames, a cell
    /// of 1 to 64 pixels.
    pub fn validated(self) -> ScreenProbeSettings {
        let finite_or = |v: f32, d: f32| if v.is_finite() { v } else { d };
        ScreenProbeSettings {
            max_history: self.max_history.clamp(1, 256),
            prior: finite_or(self.prior, 2.0).clamp(0.0, 64.0),
            cell_pixels: finite_or(self.cell_pixels, 8.0).clamp(1.0, 64.0),
        }
    }

    /// The cell size's factor for a render `height` pixels high with vertical field of view
    /// `fov_y` (radians): metres per metre of view distance, the footprint of
    /// [`Self::cell_pixels`] pixels at the screen's centre.
    pub fn cell_factor(&self, fov_y: f32, height: u32) -> f32 {
        self.cell_pixels * 2.0 * (fov_y * 0.5).tan() / height.max(1) as f32
    }
}

/// Probe tiles across and down for a render `size` (pixels).
pub fn tiles(size: (u32, u32)) -> (u32, u32) {
    (size.0.div_ceil(TILE).max(1), size.1.div_ceil(TILE).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validated_keeps_the_defaults() {
        assert_eq!(
            ScreenProbeSettings::default().validated(),
            ScreenProbeSettings::default()
        );
    }

    #[test]
    fn validated_clamps() {
        let s = ScreenProbeSettings {
            max_history: 0,
            prior: f32::NAN,
            cell_pixels: 1000.0,
        }
        .validated();
        assert_eq!((s.max_history, s.prior, s.cell_pixels), (1, 2.0, 64.0));
    }

    #[test]
    fn tiles_cover_the_render() {
        assert_eq!(tiles((1920, 1080)), (120, 68));
        assert_eq!(tiles((1, 1)), (1, 1));
        assert_eq!(tiles((0, 0)), (1, 1));
    }

    #[test]
    fn the_cell_is_its_pixels_footprint() {
        // 90° vertically over 1000 pixels: a pixel is 2 mm at 1 m.
        let s = ScreenProbeSettings::default();
        let f = s.cell_factor(std::f32::consts::FRAC_PI_2, 1000);
        assert!((f - 8.0 * 0.002).abs() < 1e-6, "{f}");
    }
}
