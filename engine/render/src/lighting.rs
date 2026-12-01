//! Physical lighting (lighting-and-shadows.md, M6.1): lights in photometric units, the camera
//! exposure, and the BRDF lookup table the shaders integrate a uniform sky with.
//!
//! **Units:** lengths in metres; a directional light's illuminance in lux, local lights'
//! luminous power in lumens (a point light's intensity is `lm / 4π` candela; a spot light is a
//! point light masked by its cone, so changing the cone does not change its brightness), the sky
//! as a uniform luminance in nits. Shading writes *pre-exposed* luminance (multiplied by
//! [`Scene::exposure`](crate::scene::Scene)) to the scene color, which keeps half floats in range.
//!
//! **Defaults** keep the look of the M3 placeholder shading for the default material: at EV100
//! 15, the sun gives a white Lambertian surface facing it 0.75 and the sky 0.25 (the old
//! `color · (0.25 + 0.75 N·L)`).
//!
//! **The BRDF** is the reference path tracer's standard material (`ReferenceBsdf.hlsl`,
//! `fe_ref::bsdf`): GGX with height-correlated Smith visibility and Schlick Fresnel over a
//! Lambertian diffuse weighted by `1 − F`, with glTF's specular factor scaling the dielectric
//! Fresnel (`f0 = lerp(0.04 · specular, base, metallic)`, `f90 = lerp(specular, 1, metallic)`).
//! Multiple scattering adds the energy single-scattering GGX loses (Fdez-Agüera 2019).

use std::f64::consts::PI;
use std::sync::OnceLock;

use fe_math::Vec3;

use crate::types::GpuLight;

/// EV100 of the default exposure (a sunny day).
pub const DEFAULT_EV100: f32 = 15.0;

/// The exposure multiplier of a camera at `ev100` (`1 / (1.2 · 2^EV100)`: the saturation-based
/// sensitivity convention, Lagarde & de Rousiers 2014).
pub fn exposure_from_ev100(ev100: f32) -> f32 {
    1.0 / (1.2 * 2f32.powf(ev100))
}

/// The default exposure.
pub fn default_exposure() -> f32 {
    exposure_from_ev100(DEFAULT_EV100)
}

/// The default sun illuminance in lux: a white Lambertian surface facing it shows 0.75 at the
/// default exposure (about 92,650 lux).
pub fn default_sun_lux() -> f32 {
    0.75 * std::f32::consts::PI / default_exposure()
}

/// The default sky luminance in nits: a white Lambertian surface it lights alone shows 0.25 at
/// the default exposure (about 9,830 nits).
pub fn default_sky_nits() -> f32 {
    0.25 / default_exposure()
}

/// The directional light.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sun {
    /// World-space direction towards the light.
    pub direction: Vec3,
    /// Illuminance in lux on a surface facing it.
    pub illuminance: f32,
    /// Linear RGB tint.
    pub color: [f32; 3],
}

impl Default for Sun {
    fn default() -> Sun {
        Sun {
            direction: Vec3::new(0.4, 1.0, 0.3).normalize(),
            illuminance: default_sun_lux(),
            color: [1.0; 3],
        }
    }
}

/// A local light's shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LightShape {
    /// In every direction.
    Point,
    /// A cone around `direction` (where the light points): full within the `inner` half-angle,
    /// fading out to the `outer` one (radians).
    Spot {
        direction: Vec3,
        inner: f32,
        outer: f32,
    },
}

/// A point or spot light.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalLight {
    pub position: Vec3,
    pub shape: LightShape,
    /// Luminous power in lumens.
    pub lumens: f32,
    /// Linear RGB tint.
    pub color: [f32; 3],
    /// Distance where the light fades to nothing (a smooth window on the inverse-square law);
    /// 0: unlimited.
    pub range: f32,
}

impl LocalLight {
    /// A white point light.
    pub fn point(position: Vec3, lumens: f32, range: f32) -> LocalLight {
        LocalLight {
            position,
            shape: LightShape::Point,
            lumens,
            color: [1.0; 3],
            range,
        }
    }

    /// Luminous intensity in candela.
    pub fn intensity(&self) -> f32 {
        self.lumens / (4.0 * std::f32::consts::PI)
    }

    /// The GPU record.
    pub fn gpu(&self) -> GpuLight {
        let i = self.intensity();
        let (kind, direction, scale, offset) = match self.shape {
            LightShape::Point => (0, [0.0, -1.0, 0.0], 0.0, 1.0),
            LightShape::Spot {
                direction,
                inner,
                outer,
            } => {
                let outer = outer.max(1e-3);
                let (cos_inner, cos_outer) = (inner.min(outer).cos(), outer.cos());
                let scale = 1.0 / (cos_inner - cos_outer).max(1e-4);
                (
                    1,
                    direction.normalize_or_zero().to_array(),
                    scale,
                    -cos_outer * scale,
                )
            }
        };
        GpuLight {
            position: self.position.to_array(),
            range: self.range.max(0.0),
            intensity: self.color.map(|c| c * i),
            kind,
            direction,
            spot_scale: scale,
            spot_offset: offset,
            reserved: [0; 3],
        }
    }
}

/// A procedural field of point lights (many-light test scenes, M6.3): `count` lights spread
/// uniformly over a square `2 · extent` metres across at `height` metres, each of `lumens`
/// with `range`, in saturated colours. The same seed gives the same lights.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightField {
    pub count: u32,
    pub seed: u64,
    pub extent: f32,
    pub height: f32,
    pub lumens: f32,
    pub range: f32,
}

impl LightField {
    pub fn lights(&self) -> Vec<LocalLight> {
        let mut rng = fe_math::SplitMix64(self.seed);
        let mut unit = move || (rng.next_u64() >> 40) as f32 / (1u64 << 24) as f32;
        (0..self.count)
            .map(|_| {
                let x = (unit() * 2.0 - 1.0) * self.extent;
                let z = (unit() * 2.0 - 1.0) * self.extent;
                // A hue around the colour wheel at full saturation.
                let hue = unit() * 6.0;
                let f = |n: f32| {
                    let k = (n + hue) % 6.0;
                    1.0 - (k.min(4.0 - k).clamp(0.0, 1.0))
                };
                LocalLight {
                    color: [f(5.0), f(3.0), f(1.0)],
                    ..LocalLight::point(Vec3::new(x, self.height, z), self.lumens, self.range)
                }
            })
            .collect()
    }
}

/// Entries per axis of the BRDF lookup table (view angle cosine × perceptual roughness).
pub const DFG_SIZE: usize = 32;
/// The smallest perceptual roughness (as the reference: α = roughness², at least 0.02²).
pub const MIN_ROUGHNESS: f64 = 0.02;
/// Stratified samples per axis for each table entry.
const DFG_STRATA: usize = 128;

/// Smith Λ of GGX for a direction at `cos_theta` from the normal.
fn smith_lambda(cos_theta: f64, alpha: f64) -> f64 {
    let c2 = cos_theta * cos_theta;
    let tan2 = (1.0 - c2).max(0.0) / c2.max(1e-12);
    (-1.0 + (1.0 + alpha * alpha * tan2).sqrt()) * 0.5
}

/// A visible normal of GGX (Heitz 2018) for `wo` (local frame, normal +Z).
fn sample_vndf(wo: [f64; 3], alpha: f64, u1: f64, u2: f64) -> [f64; 3] {
    let vh = normalize([alpha * wo[0], alpha * wo[1], wo[2]]);
    let len2 = vh[0] * vh[0] + vh[1] * vh[1];
    let t1 = if len2 > 0.0 {
        let l = len2.sqrt();
        [-vh[1] / l, vh[0] / l, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let t2 = cross(vh, t1);
    let r = u1.sqrt();
    let phi = 2.0 * PI * u2;
    let p1 = r * phi.cos();
    let s = 0.5 * (1.0 + vh[2]);
    let p2 = (1.0 - s) * (1.0 - p1 * p1).max(0.0).sqrt() + s * r * phi.sin();
    let p3 = (1.0 - p1 * p1 - p2 * p2).max(0.0).sqrt();
    let nh = [
        t1[0] * p1 + t2[0] * p2 + vh[0] * p3,
        t1[1] * p1 + t2[1] * p2 + vh[1] * p3,
        t1[2] * p1 + t2[2] * p2 + vh[2] * p3,
    ];
    normalize([alpha * nh[0], alpha * nh[1], nh[2].max(0.0)])
}

fn normalize(v: [f64; 3]) -> [f64; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-300);
    [v[0] / l, v[1] / l, v[2] / l]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// One table entry for view cosine `mu` and perceptual `roughness`:
/// - `x`, `y`: the GGX directional albedo split by Fresnel, `∫ F D V cos = f0 · x + f90 · y`
///   (Schlick `F = f0 (1 − s) + f90 s` with `s = (1 − v·h)⁵`);
/// - `z`: `∫ s cos / π` over the hemisphere, so a Lambertian lobe weighted by `1 − F` reflects
///   `1 − f0 − (f90 − f0) z` of a uniform sky (independent of roughness).
pub fn dfg_entry(mu: f64, roughness: f64) -> [f64; 3] {
    let mu = mu.clamp(1e-4, 1.0);
    let alpha = roughness.clamp(MIN_ROUGHNESS, 1.0).powi(2);
    let wo = [(1.0 - mu * mu).max(0.0).sqrt(), 0.0, mu];
    let lambda_o = smith_lambda(mu, alpha);
    let g1 = 1.0 / (1.0 + lambda_o);
    let (mut a, mut b, mut z) = (0.0, 0.0, 0.0);
    let n = DFG_STRATA;
    for i in 0..n {
        for j in 0..n {
            let u1 = (i as f64 + 0.5) / n as f64;
            let u2 = (j as f64 + 0.5) / n as f64;
            // Specular: visible normals; the estimator of ∫ D V cos is G2 / G1.
            let h = sample_vndf(wo, alpha, u1, u2);
            let vh = dot(wo, h);
            let wi = [
                2.0 * vh * h[0] - wo[0],
                2.0 * vh * h[1] - wo[1],
                2.0 * vh * h[2] - wo[2],
            ];
            if wi[2] > 0.0 {
                let g2 = 1.0 / (1.0 + lambda_o + smith_lambda(wi[2], alpha));
                let w = g2 / g1;
                let s = (1.0 - vh).clamp(0.0, 1.0).powi(5);
                a += (1.0 - s) * w;
                b += s * w;
            }
            // Diffuse: cosine-weighted directions; the estimator of ∫ s cos / π is s.
            let r = u1.sqrt();
            let phi = 2.0 * PI * u2;
            let wi = [r * phi.cos(), r * phi.sin(), (1.0 - u1).max(0.0).sqrt()];
            let h = normalize([wo[0] + wi[0], wo[1] + wi[1], wo[2] + wi[2]]);
            z += (1.0 - dot(wo, h)).clamp(0.0, 1.0).powi(5);
        }
    }
    let count = (n * n) as f64;
    [a / count, b / count, z / count]
}

/// The lookup table, row by row (perceptual roughness `j / (DFG_SIZE − 1)`), each row by view
/// cosine (`i / (DFG_SIZE − 1)`); `w` unused. Computed once.
pub fn dfg_table() -> &'static [[f32; 4]] {
    static TABLE: OnceLock<Vec<[f32; 4]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let last = (DFG_SIZE - 1) as f64;
        // The diffuse term does not depend on roughness: one row of it.
        let z: Vec<f64> = (0..DFG_SIZE)
            .map(|i| dfg_entry(i as f64 / last, 1.0)[2])
            .collect();
        let mut table = Vec::with_capacity(DFG_SIZE * DFG_SIZE);
        for j in 0..DFG_SIZE {
            for (i, zi) in z.iter().enumerate() {
                let [a, b, _] = dfg_entry(i as f64 / last, j as f64 / last);
                table.push([a as f32, b as f32, *zi as f32, 0.0]);
            }
        }
        table
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `∫ F D V cos` by (θ, φ) quadrature with the reference's formulas.
    fn quadrature(mu: f64, roughness: f64, f0: f64, f90: f64) -> f64 {
        let alpha = roughness.clamp(MIN_ROUGHNESS, 1.0).powi(2);
        let a2 = alpha * alpha;
        let wo = [(1.0 - mu * mu).sqrt(), 0.0, mu];
        let (nt, np) = (1024, 512);
        let mut sum = 0.0;
        for i in 0..nt {
            let theta = (i as f64 + 0.5) / nt as f64 * PI / 2.0;
            for j in 0..np {
                let phi = (j as f64 + 0.5) / np as f64 * 2.0 * PI;
                let wi = [
                    theta.sin() * phi.cos(),
                    theta.sin() * phi.sin(),
                    theta.cos(),
                ];
                let h = normalize([wo[0] + wi[0], wo[1] + wi[1], wo[2] + wi[2]]);
                let nh = h[2];
                let d = nh * nh * (a2 - 1.0) + 1.0;
                let dd = a2 / (PI * d * d);
                let (nv, nl) = (wo[2], wi[2]);
                let gv = nl * (nv * nv * (1.0 - a2) + a2).sqrt();
                let gl = nv * (nl * nl * (1.0 - a2) + a2).sqrt();
                let v = 0.5 / (gv + gl);
                let s = (1.0 - dot(wo, h)).max(0.0).powi(5);
                let f = f0 * (1.0 - s) + f90 * s;
                let dw = (PI / 2.0 / nt as f64) * (2.0 * PI / np as f64) * theta.sin();
                sum += f * dd * v * nl * dw;
            }
        }
        sum
    }

    #[test]
    fn the_table_matches_quadrature_of_the_reference_brdf() {
        for &(mu, roughness) in &[(0.9, 0.5), (0.5, 0.3), (0.2, 0.8), (0.7, 1.0)] {
            let [a, b, _] = dfg_entry(mu, roughness);
            for &(f0, f90) in &[(0.04, 1.0), (1.0, 1.0), (0.5, 0.8)] {
                let q = quadrature(mu, roughness, f0, f90);
                let t = f0 * a + f90 * b;
                assert!(
                    (t - q).abs() < 2e-3,
                    "μ {mu} roughness {roughness} f0 {f0}: table {t}, quadrature {q}"
                );
            }
        }
    }

    #[test]
    fn single_scattering_loses_energy_only_when_rough() {
        let [a, b, z] = dfg_entry(1.0, 0.0);
        assert!(
            (a + b - 1.0).abs() < 2e-3,
            "a smooth mirror keeps it all: {}",
            a + b
        );
        assert!(b < 1e-3, "no Fresnel boost at normal incidence: {b}");
        assert!(z > 0.0 && z < 0.1, "{z}");
        let [a, b, _] = dfg_entry(0.3, 1.0);
        assert!(
            a + b < 0.8,
            "a rough mirror loses energy at grazing view: {}",
            a + b
        );
        let table = dfg_table();
        assert_eq!(table.len(), DFG_SIZE * DFG_SIZE);
        assert!(
            table
                .iter()
                .all(|e| e[0] + e[1] <= 1.0 + 2e-3 && e[2] >= 0.0 && e[2] < 1.0)
        );
    }

    #[test]
    fn defaults_keep_the_m3_look() {
        let k = default_exposure();
        assert!((default_sun_lux() * k / std::f32::consts::PI - 0.75).abs() < 1e-6);
        assert!((default_sky_nits() * k - 0.25).abs() < 1e-6);
        assert!(
            (default_sun_lux() - 92_650.0).abs() < 100.0,
            "{}",
            default_sun_lux()
        );
    }

    #[test]
    fn light_fields_are_reproducible_and_within_their_square() {
        let field = LightField {
            count: 500,
            seed: 7,
            extent: 10.0,
            height: 1.5,
            lumens: 300.0,
            range: 4.0,
        };
        let lights = field.lights();
        assert_eq!(lights.len(), 500);
        assert_eq!(lights, field.lights(), "same seed, same lights");
        assert!(lights.iter().all(|l| l.position.x.abs() <= 10.0
            && l.position.z.abs() <= 10.0
            && l.position.y == 1.5
            && l.range == 4.0
            && l.color.iter().any(|c| *c > 0.99)));
        let other = LightField { seed: 8, ..field }.lights();
        assert_ne!(lights, other);
    }

    #[test]
    fn local_lights_pack_intensity_and_cones() {
        let p = LocalLight::point(Vec3::ONE, 4.0 * std::f32::consts::PI * 100.0, 5.0).gpu();
        assert!((p.intensity[0] - 100.0).abs() < 1e-3 && p.kind == 0 && p.range == 5.0);
        let s = LocalLight {
            shape: LightShape::Spot {
                direction: -Vec3::Y,
                inner: 0.2,
                outer: 0.4,
            },
            ..LocalLight::point(Vec3::ZERO, 1000.0, 0.0)
        }
        .gpu();
        // Full on the axis, nothing at the outer edge.
        let cone = |cos: f32| (cos * s.spot_scale + s.spot_offset).clamp(0.0, 1.0);
        assert!((cone(1.0) - 1.0).abs() < 1e-6 && cone(0.2f32.cos()) >= 1.0 - 1e-5);
        assert!(cone(0.4f32.cos()).abs() < 1e-5);
        assert_eq!(s.kind, 1);
    }
}
