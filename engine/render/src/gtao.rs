//! Ground-truth ambient occlusion (M7.6, [global-illumination.md](../../../docs/features/global-illumination.md)):
//! Jimenez et al.'s GTAO on the visibility buffer (`vis_gtao` and `vis_gtao_blur` in
//! `Engine/Shaders/Visibility.hlsl`), for the small-scale occlusion the probes cannot resolve.
//!
//! - **Half resolution:** one texel per 2 × 2 pixels, from the visibility buffer's depth (normals
//!   from the neighbours' positions).
//! - **Horizons:** [`GtaoSettings::slices`] slices per texel, turned uniformly around the view
//!   vector and rotated over a 4 × 4 pattern (and each frame with TAA, which accumulates them),
//!   each marched along its projection on the screen for [`GtaoSettings::steps`] steps a side
//!   out to [`GtaoSettings::radius`], the horizons' cosine-weighted visibility integrated exactly
//!   per slice. Samples interpolate depth between pixels (exact on planes). Occluders fade out
//!   from 0.385 of the radius to the radius. Sparse steps miss thin horizons: the result is
//!   brighter than the truth by up to a few hundredths at the default steps.
//! - **Blur:** 5 × 5 texels, one period of the slice pattern, weighted by depth.
//! - **Shading:** upsampled by depth, combined with the material's occlusion (the smaller), it
//!   scales the ambient light (the sky's or the probes'): the diffuse lobe through the
//!   multiple-bounce fit ([`multi_bounce`]), the specular one through specular occlusion
//!   ([`specular_occlusion`]). Direct light is not occluded (it has shadows).

/// GTAO's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GtaoSettings {
    /// Occluders count within this distance in metres (fading out from 0.385 of it).
    pub radius: f32,
    /// The largest radius on screen, as a fraction of the render height (near surfaces).
    pub max_screen_radius: f32,
    /// Slices per half-resolution texel (1 to 8).
    pub slices: u32,
    /// Steps on each side of a slice (1 to 32).
    pub steps: u32,
}

impl Default for GtaoSettings {
    fn default() -> GtaoSettings {
        GtaoSettings {
            radius: 1.0,
            max_screen_radius: 0.15,
            slices: 2,
            steps: 8,
        }
    }
}

impl GtaoSettings {
    /// The settings within their limits: a radius of 1 cm to 100 m, a screen radius of 1 % to
    /// half the height, 1 to 8 slices, 1 to 32 steps.
    pub fn validated(self) -> GtaoSettings {
        let radius = if self.radius.is_finite() {
            self.radius.clamp(0.01, 100.0)
        } else {
            GtaoSettings::default().radius
        };
        let max_screen_radius = if self.max_screen_radius.is_finite() {
            self.max_screen_radius.clamp(0.01, 0.5)
        } else {
            GtaoSettings::default().max_screen_radius
        };
        GtaoSettings {
            radius,
            max_screen_radius,
            slices: self.slices.clamp(1, 8),
            steps: self.steps.clamp(1, 32),
        }
    }
}

/// The half-resolution size GTAO works at for a render size.
pub fn half_size(render: (u32, u32)) -> (u32, u32) {
    (render.0.div_ceil(2).max(1), render.1.div_ceil(2).max(1))
}

/// Jimenez et al.'s fit of ambient occlusion with interreflections: the visibility `ao` seen by
/// a surface of `albedo`, its light bounced between the occluders (`gtao_multi_bounce`).
pub fn multi_bounce(ao: f32, albedo: f32) -> f32 {
    let a = 2.0404 * albedo - 0.3324;
    let b = -4.7951 * albedo + 0.6417;
    let c = 2.7552 * albedo + 0.6903;
    ao.max(((ao * a + b) * ao + c) * ao)
}

/// Specular occlusion from ambient occlusion (Lagarde and de Rousiers, `specular_occlusion`): the
/// visibility of the specular lobe for perceptual `roughness`.
pub fn specular_occlusion(n_dot_v: f32, ao: f32, roughness: f32) -> f32 {
    ((n_dot_v + ao).abs().powf((-16.0 * roughness - 1.0).exp2()) - 1.0 + ao).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_bounce_keeps_the_ends_and_brightens_with_albedo() {
        for albedo in [0.0, 0.5, 1.0] {
            assert!((multi_bounce(1.0, albedo) - 1.0).abs() < 2e-3, "{albedo}");
            assert_eq!(multi_bounce(0.0, albedo), 0.0);
        }
        // Never darker than the occlusion, brighter for brighter surfaces.
        let mut previous = 0.0;
        for albedo in [0.0, 0.25, 0.5, 0.75, 1.0] {
            let v = multi_bounce(0.5, albedo);
            assert!(v >= 0.5 && v >= previous, "{albedo}: {v}");
            previous = v;
        }
    }

    #[test]
    fn specular_occlusion_follows_the_occlusion_for_rough_surfaces() {
        assert_eq!(specular_occlusion(0.7, 1.0, 0.3), 1.0);
        let rough = specular_occlusion(0.7, 0.4, 1.0);
        assert!((rough - 0.4).abs() < 0.01, "{rough}");
    }

    #[test]
    fn settings_stay_within_limits() {
        let s = GtaoSettings {
            radius: f32::NAN,
            max_screen_radius: 2.0,
            slices: 0,
            steps: 100,
        }
        .validated();
        assert_eq!(s.radius, 1.0);
        assert_eq!(s.max_screen_radius, 0.5);
        assert_eq!((s.slices, s.steps), (1, 32));
        assert_eq!(half_size((1919, 1080)), (960, 540));
    }
}
