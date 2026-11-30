//! Random numbers and warps. Every pixel sample has its own counter-based stream, so a render
//! is bit-identical however the work is split across threads.

use std::f64::consts::{FRAC_1_PI, PI, TAU};

use fe_math::glam::DVec3;

/// The splitmix64 finalizer: a good 64-bit mixing function.
const fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The random stream of one pixel sample (splitmix64 seeded from seed, pixel and sample).
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn for_sample(seed: u64, pixel: u64, sample: u64) -> Rng {
        Rng(mix(seed ^ 0x5851_F42D_4C95_7F2D)
            ^ mix(pixel.wrapping_mul(0x9E37_79B9_7F4A_7C15))
            ^ mix(sample.wrapping_mul(0xD1B5_4A32_D192_ED03).wrapping_add(1)))
    }

    /// Uniform in [0, 1), 53 random bits.
    pub fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        (mix(self.0) >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    pub fn next2(&mut self) -> [f64; 2] {
        [self.next_f64(), self.next_f64()]
    }
}

/// An orthonormal basis around a unit normal (Duff et al. 2017, branchless).
#[derive(Debug, Clone, Copy)]
pub struct Frame {
    pub t: DVec3,
    pub b: DVec3,
    pub n: DVec3,
}

impl Frame {
    pub fn new(n: DVec3) -> Frame {
        let sign = 1f64.copysign(n.z);
        let a = -1.0 / (sign + n.z);
        let b = n.x * n.y * a;
        Frame {
            t: DVec3::new(1.0 + sign * n.x * n.x * a, sign * b, -sign * n.x),
            b: DVec3::new(b, sign + n.y * n.y * a, -n.y),
            n,
        }
    }

    pub fn to_local(self, v: DVec3) -> DVec3 {
        DVec3::new(v.dot(self.t), v.dot(self.b), v.dot(self.n))
    }

    pub fn to_world(self, v: DVec3) -> DVec3 {
        self.t * v.x + self.b * v.y + self.n * v.z
    }
}

/// Cosine-weighted direction about +Z; pdf `cos θ / π`.
pub fn cosine_hemisphere([u1, u2]: [f64; 2]) -> DVec3 {
    let r = u1.sqrt();
    let phi = TAU * u2;
    DVec3::new(r * phi.cos(), r * phi.sin(), (1.0 - u1).max(0.0).sqrt())
}

pub fn cosine_hemisphere_pdf(cos_theta: f64) -> f64 {
    cos_theta.max(0.0) * FRAC_1_PI
}

/// Uniform direction on the unit sphere; pdf `1 / 4π`.
pub fn uniform_sphere([u1, u2]: [f64; 2]) -> DVec3 {
    let z = 1.0 - 2.0 * u1;
    let r = (1.0 - z * z).max(0.0).sqrt();
    let phi = TAU * u2;
    DVec3::new(r * phi.cos(), r * phi.sin(), z)
}

/// Uniform direction in the cone about +Z with `1 - cos θmax = one_minus_cos_max`; pdf
/// `1 / (2π · one_minus_cos_max)`.
pub fn uniform_cone([u1, u2]: [f64; 2], one_minus_cos_max: f64) -> DVec3 {
    let one_minus_cos = u1 * one_minus_cos_max;
    let cos = 1.0 - one_minus_cos;
    // sin² = (1 - cos)(1 + cos), accurate for tiny cones.
    let sin = (one_minus_cos * (2.0 - one_minus_cos)).max(0.0).sqrt();
    let phi = TAU * u2;
    DVec3::new(sin * phi.cos(), sin * phi.sin(), cos)
}

pub fn uniform_cone_pdf(one_minus_cos_max: f64) -> f64 {
    1.0 / (TAU * one_minus_cos_max)
}

/// Uniform barycentrics on a triangle: `(b1, b2)`, with `b0 = 1 - b1 - b2`.
pub fn uniform_triangle([u1, u2]: [f64; 2]) -> (f64, f64) {
    let su = u1.sqrt();
    (u2 * su, 1.0 - su)
}

/// Veach's power heuristic (β = 2) for the strategy with density `a` against `b`.
pub fn power_heuristic(a: f64, b: f64) -> f64 {
    let (a2, b2) = (a * a, b * b);
    if a2 + b2 == 0.0 { 0.0 } else { a2 / (a2 + b2) }
}

pub const INV_FOUR_PI: f64 = 1.0 / (4.0 * PI);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_are_uniform_and_independent() {
        let mut a = Rng::for_sample(1, 0, 0);
        let mut b = Rng::for_sample(1, 0, 1);
        let n = 100_000;
        let mean: f64 = (0..n).map(|_| a.next_f64()).sum::<f64>() / f64::from(n);
        assert!((mean - 0.5).abs() < 0.005, "{mean}");
        assert_ne!(Rng::for_sample(1, 0, 0).next_f64(), b.next_f64());
        assert_ne!(
            Rng::for_sample(1, 7, 3).next_f64(),
            Rng::for_sample(2, 7, 3).next_f64()
        );
    }

    #[test]
    fn frames_are_orthonormal() {
        for n in [
            DVec3::Z,
            -DVec3::Z,
            DVec3::X,
            DVec3::new(0.3, -0.5, 0.81).normalize(),
        ] {
            let f = Frame::new(n);
            for (a, b) in [(f.t, f.b), (f.b, f.n), (f.t, f.n)] {
                assert!(a.dot(b).abs() < 1e-12);
            }
            assert!((f.t.cross(f.b) - n).length() < 1e-12, "right-handed");
            let v = DVec3::new(0.1, 0.7, -0.2);
            assert!((f.to_world(f.to_local(v)) - v).length() < 1e-12);
        }
    }

    #[test]
    fn warps_stay_on_their_domains() {
        let mut rng = Rng::for_sample(3, 1, 2);
        for _ in 0..1000 {
            let c = cosine_hemisphere(rng.next2());
            assert!(c.z >= 0.0 && (c.length() - 1.0).abs() < 1e-12);
            let s = uniform_sphere(rng.next2());
            assert!((s.length() - 1.0).abs() < 1e-12);
            let k = uniform_cone(rng.next2(), 1e-6);
            assert!(k.z >= 1.0 - 1e-6 - 1e-15 && (k.length() - 1.0).abs() < 1e-12);
            let (b1, b2) = uniform_triangle(rng.next2());
            assert!(b1 >= 0.0 && b2 >= 0.0 && b1 + b2 <= 1.0);
        }
        assert_eq!(power_heuristic(1.0, 1.0), 0.5);
        assert_eq!(power_heuristic(0.0, 0.0), 0.0);
    }
}
