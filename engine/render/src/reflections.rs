//! RT reflections (M7.7, [global-illumination.md](../../../docs/features/global-illumination.md)):
//! ray traced specular reflections for smooth surfaces on the visibility path (`rt_reflect` and
//! the `reflect_*` entries of `Engine/Shaders/Scene.hlsl`).
//!
//! - **Which surfaces:** shading (`vis_shade`) hands surfaces smoother than
//!   [`ReflectionSettings::max_roughness`] (perceptual, the lobe's after specular antialiasing)
//!   to the reflections: their normal, roughness and distance, and the weight their reflected
//!   light takes (the split-sum specular weight with specular occlusion and the atmosphere's
//!   transmittance). Between [`ReflectionSettings::fade_from`] and the maximum the reflections
//!   take over from the probes' (or the sky's) specular light gradually.
//! - **Rays:** one per half-resolution texel (full-resolution pixel 2i), its direction a GGX
//!   visible normal sample of the surface's lobe, through the scene's TLAS. Hits are shaded as
//!   probe rays' are (direct light with shadow rays, emission, the probes' light from around
//!   them); misses see the sky (the sun's disc is the direct light's specular lobe already).
//! - **Denoising:** a temporal pass (the surface reprojected with the previous camera, history
//!   kept where its depth agrees, clipped to the new samples' neighbourhood, a running mean up to
//!   [`ReflectionSettings::max_frames`]), then a spatial pass whose radius grows with roughness
//!   (none for mirrors), weighted by depth and normal.
//! - **Composite:** upsampled by depth and normal into the scene colour, before TAA and exposure.

/// RT reflections' settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReflectionSettings {
    /// Surfaces this smooth or smoother (perceptual roughness) get ray traced reflections.
    pub max_roughness: f32,
    /// Below this roughness the reflections replace the probes' specular light entirely;
    /// between it and `max_roughness` they fade into it.
    pub fade_from: f32,
    /// The longest running mean of the temporal accumulation, in frames.
    pub max_frames: u32,
}

impl Default for ReflectionSettings {
    fn default() -> ReflectionSettings {
        ReflectionSettings {
            max_roughness: 0.35,
            fade_from: 0.25,
            max_frames: 32,
        }
    }
}

impl ReflectionSettings {
    /// The settings within their limits: roughness 0 to 1 with `fade_from` at most
    /// `max_roughness`, 1 to 256 frames.
    pub fn validated(self) -> ReflectionSettings {
        let finite = |v: f32, default: f32| if v.is_finite() { v } else { default };
        let defaults = ReflectionSettings::default();
        let max_roughness = finite(self.max_roughness, defaults.max_roughness).clamp(0.0, 1.0);
        let fade_from = finite(self.fade_from, defaults.fade_from).clamp(0.0, max_roughness);
        ReflectionSettings {
            max_roughness,
            fade_from,
            max_frames: self.max_frames.clamp(1, 256),
        }
    }

    /// The share of a surface's ambient specular light the reflections take at perceptual
    /// roughness `roughness` (`reflect_share` in `SceneShading.hlsli`).
    pub fn share(&self, roughness: f32) -> f32 {
        let range = (self.max_roughness - self.fade_from).max(1e-4);
        ((self.max_roughness - roughness) / range).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_share_fades_between_the_thresholds() {
        let s = ReflectionSettings::default();
        assert_eq!(s.share(0.0), 1.0);
        assert_eq!(s.share(0.25), 1.0);
        assert!((s.share(0.3) - 0.5).abs() < 1e-5);
        assert_eq!(s.share(0.35), 0.0);
        assert_eq!(s.share(0.9), 0.0);
    }

    #[test]
    fn settings_stay_within_limits() {
        let s = ReflectionSettings {
            max_roughness: 2.0,
            fade_from: f32::NAN,
            max_frames: 0,
        }
        .validated();
        assert_eq!(s.max_roughness, 1.0);
        assert_eq!(s.fade_from, 0.25);
        assert_eq!(s.max_frames, 1);
        let s = ReflectionSettings {
            max_roughness: 0.2,
            fade_from: 0.3,
            max_frames: 1000,
        }
        .validated();
        assert_eq!((s.fade_from, s.max_frames), (0.2, 256));
        // No fade range: a step at the maximum.
        assert_eq!(s.share(0.19), 1.0);
        assert_eq!(s.share(0.21), 0.0);
    }
}
