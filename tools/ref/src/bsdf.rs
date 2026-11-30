//! Materials, evaluated in a local shading frame (normal = +Z, both directions pointing away
//! from the surface). The Rust counterpart of the engine BSDF module (D-024): the analytic
//! tests and the CPU↔GPU agreement test keep the two in step.

use std::f64::consts::{FRAC_1_PI, PI};

use fe_math::glam::DVec3;

use crate::sampling::{cosine_hemisphere, cosine_hemisphere_pdf};

/// Surface materials.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Material {
    /// Ideal diffuse reflection; `albedo` per channel in [0, 1].
    Lambert { albedo: DVec3 },
    /// The engine's standard model (glTF 2.0 metallic-roughness): GGX specular with a
    /// height-correlated Smith term and Schlick Fresnel (F0 = 0.04 for dielectrics), over a
    /// Lambertian diffuse weighted by `1 - F`. Single scattering: rough metals lose some energy
    /// (the GPU model adds multi-scatter compensation later; tests use quadrature as truth).
    Standard {
        base_color: DVec3,
        metallic: f64,
        /// Perceptual roughness; α = roughness².
        roughness: f64,
    },
    /// Reflects nothing (pure emitters, absorbers).
    Black,
}

/// A sampled direction.
#[derive(Debug, Clone, Copy)]
pub struct BsdfSample {
    /// Local incident direction (towards the light), `z > 0`.
    pub wi: DVec3,
    /// BSDF value for `(wo, wi)`.
    pub f: DVec3,
    /// Solid-angle density of the whole sampling procedure.
    pub pdf: f64,
}

pub fn luminance(c: DVec3) -> f64 {
    0.2126 * c.x + 0.7152 * c.y + 0.0722 * c.z
}

/// Smallest roughness: below this GGX becomes a near-delta the samplers cannot use well.
pub const MIN_ROUGHNESS: f64 = 0.02;

fn schlick(f0: DVec3, cos: f64) -> DVec3 {
    let m = (1.0 - cos).clamp(0.0, 1.0);
    let m2 = m * m;
    f0 + (DVec3::ONE - f0) * (m2 * m2 * m)
}

fn ggx_d(n_dot_h: f64, a2: f64) -> f64 {
    let d = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    a2 / (PI * d * d)
}

/// Height-correlated Smith visibility `G2 / (4 N·L N·V)`.
fn smith_v(n_dot_v: f64, n_dot_l: f64, a2: f64) -> f64 {
    let gv = n_dot_l * (n_dot_v * n_dot_v * (1.0 - a2) + a2).sqrt();
    let gl = n_dot_v * (n_dot_l * n_dot_l * (1.0 - a2) + a2).sqrt();
    0.5 / (gv + gl)
}

/// Smith masking `G1` for GGX.
fn smith_g1(n_dot_v: f64, a2: f64) -> f64 {
    2.0 * n_dot_v / (n_dot_v + (a2 + (1.0 - a2) * n_dot_v * n_dot_v).sqrt())
}

/// Heitz 2018: a GGX normal sampled from the distribution of normals visible from `wo`.
fn sample_vndf(wo: DVec3, alpha: f64, [u1, u2]: [f64; 2]) -> DVec3 {
    let vh = DVec3::new(alpha * wo.x, alpha * wo.y, wo.z).normalize();
    let len2 = vh.x * vh.x + vh.y * vh.y;
    let t1 = if len2 > 0.0 {
        DVec3::new(-vh.y, vh.x, 0.0) / len2.sqrt()
    } else {
        DVec3::X
    };
    let t2 = vh.cross(t1);
    let r = u1.sqrt();
    let phi = 2.0 * PI * u2;
    let p1 = r * phi.cos();
    let s = 0.5 * (1.0 + vh.z);
    let p2 = (1.0 - s) * (1.0 - p1 * p1).max(0.0).sqrt() + s * r * phi.sin();
    let nh = t1 * p1 + t2 * p2 + vh * (1.0 - p1 * p1 - p2 * p2).max(0.0).sqrt();
    DVec3::new(alpha * nh.x, alpha * nh.y, nh.z.max(0.0)).normalize()
}

struct Standard {
    diffuse: DVec3,
    f0: DVec3,
    a2: f64,
    alpha: f64,
}

impl Standard {
    fn new(base_color: DVec3, metallic: f64, roughness: f64) -> Standard {
        let metallic = metallic.clamp(0.0, 1.0);
        let alpha = roughness.clamp(MIN_ROUGHNESS, 1.0).powi(2);
        Standard {
            diffuse: base_color * (1.0 - metallic),
            f0: DVec3::splat(0.04).lerp(base_color, metallic),
            a2: alpha * alpha,
            alpha,
        }
    }

    /// Probability of sampling the specular lobe; depends on `wo` only.
    fn specular_probability(&self, wo: DVec3) -> f64 {
        let f = schlick(self.f0, wo.z);
        let spec = luminance(f);
        let diff = luminance(self.diffuse) * (1.0 - spec);
        if diff <= 0.0 {
            1.0
        } else if spec <= 0.0 {
            0.0
        } else {
            (spec / (spec + diff)).clamp(0.1, 0.9)
        }
    }

    fn eval(&self, wo: DVec3, wi: DVec3) -> DVec3 {
        let h = (wo + wi).normalize();
        let f = schlick(self.f0, wo.dot(h));
        let spec = f * (ggx_d(h.z, self.a2) * smith_v(wo.z, wi.z, self.a2));
        let diffuse = (DVec3::ONE - f) * self.diffuse * FRAC_1_PI;
        spec + diffuse
    }

    fn specular_pdf(&self, wo: DVec3, wi: DVec3) -> f64 {
        let h = (wo + wi).normalize();
        // VNDF: D_v(h) / (4 wo·h) = G1(wo) D(h) / (4 wo.z).
        smith_g1(wo.z, self.a2) * ggx_d(h.z, self.a2) / (4.0 * wo.z)
    }

    fn pdf(&self, wo: DVec3, wi: DVec3) -> f64 {
        let p = self.specular_probability(wo);
        p * self.specular_pdf(wo, wi) + (1.0 - p) * cosine_hemisphere_pdf(wi.z)
    }
}

impl Material {
    /// The BSDF value; zero unless both directions are above the surface.
    pub fn eval(&self, wo: DVec3, wi: DVec3) -> DVec3 {
        if wo.z <= 0.0 || wi.z <= 0.0 {
            return DVec3::ZERO;
        }
        match *self {
            Material::Lambert { albedo } => albedo * FRAC_1_PI,
            Material::Standard {
                base_color,
                metallic,
                roughness,
            } => Standard::new(base_color, metallic, roughness).eval(wo, wi),
            Material::Black => DVec3::ZERO,
        }
    }

    /// Density with which [`Material::sample`] produces `wi`.
    pub fn pdf(&self, wo: DVec3, wi: DVec3) -> f64 {
        if wo.z <= 0.0 || wi.z <= 0.0 {
            return 0.0;
        }
        match *self {
            Material::Lambert { .. } => cosine_hemisphere_pdf(wi.z),
            Material::Standard {
                base_color,
                metallic,
                roughness,
            } => Standard::new(base_color, metallic, roughness).pdf(wo, wi),
            Material::Black => 0.0,
        }
    }

    /// Samples an incident direction from three uniform numbers.
    pub fn sample(&self, wo: DVec3, u: [f64; 3]) -> Option<BsdfSample> {
        if wo.z <= 0.0 {
            return None;
        }
        let wi = match *self {
            Material::Lambert { .. } => cosine_hemisphere([u[1], u[2]]),
            Material::Standard {
                base_color,
                metallic,
                roughness,
            } => {
                let s = Standard::new(base_color, metallic, roughness);
                if u[0] < s.specular_probability(wo) {
                    let h = sample_vndf(wo, s.alpha, [u[1], u[2]]);
                    2.0 * wo.dot(h) * h - wo
                } else {
                    cosine_hemisphere([u[1], u[2]])
                }
            }
            Material::Black => return None,
        };
        let pdf = self.pdf(wo, wi);
        if wi.z <= 0.0 || pdf <= 0.0 {
            return None;
        }
        Some(BsdfSample {
            wi,
            f: self.eval(wo, wi),
            pdf,
        })
    }

    pub fn is_black(&self) -> bool {
        matches!(self, Material::Black)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampling::{Rng, uniform_sphere};

    fn materials() -> Vec<Material> {
        let mut list = vec![Material::Lambert {
            albedo: DVec3::new(0.9, 0.5, 0.1),
        }];
        // Down to the roughness the quadrature below resolves (the peak is ~α wide).
        for roughness in [0.3, 0.6, 1.0] {
            for metallic in [0.0, 1.0] {
                list.push(Material::Standard {
                    base_color: DVec3::new(0.95, 0.64, 0.54),
                    metallic,
                    roughness,
                });
            }
        }
        list
    }

    fn direction(theta: f64) -> DVec3 {
        DVec3::new(theta.sin(), 0.0, theta.cos())
    }

    /// `∫ g(wi) dωi` over the upper hemisphere by the midpoint rule in (θ, φ) with the
    /// `sin θ` Jacobian: a code path independent of the samplers, fine at the pole where
    /// normal-incidence peaks are.
    fn quadrature(g: impl Fn(DVec3) -> DVec3) -> DVec3 {
        let (ntheta, nphi) = (1024, 768);
        let (dt, dp) = (0.5 * PI / f64::from(ntheta), 2.0 * PI / f64::from(nphi));
        let mut sum = DVec3::ZERO;
        for i in 0..ntheta {
            let theta = (f64::from(i) + 0.5) * dt;
            let (sin, cos) = theta.sin_cos();
            for j in 0..nphi {
                let phi = (f64::from(j) + 0.5) * dp;
                sum += g(DVec3::new(sin * phi.cos(), sin * phi.sin(), cos)) * sin;
            }
        }
        sum * (dt * dp)
    }

    #[test]
    fn bsdfs_are_reciprocal() {
        let mut rng = Rng::for_sample(5, 0, 0);
        for m in materials() {
            for _ in 0..200 {
                let mut a = uniform_sphere(rng.next2());
                let mut b = uniform_sphere(rng.next2());
                a.z = a.z.abs();
                b.z = b.z.abs();
                let (fab, fba) = (m.eval(a, b), m.eval(b, a));
                assert!(
                    (fab - fba).length() <= 1e-12 * (1.0 + fab.length()),
                    "{m:?}"
                );
            }
        }
    }

    #[test]
    fn sampling_densities_integrate_to_at_most_one() {
        for m in materials() {
            for theta in [0.0, 0.7, 1.3] {
                let wo = direction(theta);
                let total = quadrature(|wi| DVec3::splat(m.pdf(wo, wi))).x;
                // Specular samples reflected below the horizon are rejected (mass < 1).
                assert!(total <= 1.0 + 2e-3, "{m:?} θ={theta}: ∫pdf = {total}");
                if matches!(m, Material::Lambert { .. }) {
                    assert!((total - 1.0).abs() < 1e-3, "{total}");
                }
            }
        }
    }

    /// Importance-sampled directional albedo equals quadrature (catches pdf/sampler mismatch)
    /// and never exceeds 1 (energy conservation).
    #[test]
    fn importance_sampling_agrees_with_quadrature() {
        let n = 200_000;
        for m in materials() {
            for theta in [0.0, 0.7, 1.3] {
                let wo = direction(theta);
                let truth = quadrature(|wi| m.eval(wo, wi) * wi.z);
                let mut sum = DVec3::ZERO;
                let mut sum2 = DVec3::ZERO;
                for k in 0..n {
                    let mut rng = Rng::for_sample(11, k, 0);
                    let u = [rng.next_f64(), rng.next_f64(), rng.next_f64()];
                    if let Some(s) = m.sample(wo, u) {
                        let w = s.f * s.wi.z / s.pdf;
                        sum += w;
                        sum2 += w * w;
                    }
                }
                let mean = sum / f64::from(n as u32);
                let var = sum2 / f64::from(n as u32) - mean * mean;
                let sigma = (var / f64::from(n as u32)).max_element().sqrt();
                let err = (mean - truth).abs().max_element();
                assert!(
                    err < 5.0 * sigma + 2e-3,
                    "{m:?} θ={theta}: sampled {mean} vs quadrature {truth} (σ {sigma})"
                );
                // Energy: Lambert and metals never exceed 1. The glTF dielectric mixing
                // (diffuse × (1 − F(v·h))) is not energy conserving at grazing angles: at
                // roughness 0.3 and 74° it reflects ~1.095 of a 0.95 base color. A known
                // property of the model, bounded here (reference-validation.md, open
                // questions: the engine BSDF module's diffuse/specular coupling).
                let dielectric = matches!(m, Material::Standard { metallic, .. } if metallic < 1.0);
                let limit = if dielectric { 1.10 } else { 1.0 + 1e-3 };
                assert!(truth.max_element() <= limit, "{m:?} gains energy: {truth}");
            }
        }
    }
}
