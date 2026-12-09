//! Tileable procedural noise for masks (D-031 slice 3d), the reference for `MaterialNodes.hlsli`.
//!
//! Noise is evaluated over UV with an integer period per axis, so it repeats exactly once per
//! UV unit and a baked texture tiles without seams. Everything is integer hashing and
//! polynomials (no transcendental functions), so the GPU computes the same values.

/// What kind of noise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseKind {
    /// Random values at lattice points, smoothly interpolated.
    Value,
    /// Random gradients at lattice points (Perlin-style).
    Gradient,
    /// The distance to the nearest random feature point (Worley F1), 0 at a point.
    Cellular,
}

/// Noise with `octaves` (1 or more) of fractal detail: each octave doubles the frequency and
/// multiplies the amplitude by `gain`. `period` is the first octave's cells per UV unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Noise {
    pub kind: NoiseKind,
    pub period: [u32; 2],
    pub octaves: u32,
    pub gain: f32,
    pub seed: u32,
}

/// A 32-bit hash of a lattice point and a seed.
pub fn hash(x: u32, y: u32, seed: u32) -> u32 {
    let mut h =
        x.wrapping_mul(0x8DA6_B343) ^ y.wrapping_mul(0xD816_3841) ^ seed.wrapping_mul(0xCB1A_B31F);
    h = (h ^ (h >> 16)).wrapping_mul(0x7FEB_352D);
    h = (h ^ (h >> 15)).wrapping_mul(0x846C_A68B);
    h ^ (h >> 16)
}

/// A hash as a float in [0, 1) (24 bits, exact).
pub fn unit(h: u32) -> f32 {
    (h >> 8) as f32 / 16_777_216.0
}

fn wrap(v: i32, n: u32) -> u32 {
    v.rem_euclid(n as i32) as u32
}

/// The quintic fade 6t⁵ − 15t⁴ + 10t³.
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

const DIAGONAL: f32 = 0.707_106_77;

/// One of eight unit gradients.
fn gradient(h: u32) -> [f32; 2] {
    match h & 7 {
        0 => [1.0, 0.0],
        1 => [-1.0, 0.0],
        2 => [0.0, 1.0],
        3 => [0.0, -1.0],
        4 => [DIAGONAL, DIAGONAL],
        5 => [-DIAGONAL, DIAGONAL],
        6 => [DIAGONAL, -DIAGONAL],
        _ => [-DIAGONAL, -DIAGONAL],
    }
}

/// One octave at `uv` with `period` cells per UV unit, in [0, 1].
pub fn octave(kind: NoiseKind, uv: [f32; 2], period: [u32; 2], seed: u32) -> f32 {
    let p = [uv[0] * period[0] as f32, uv[1] * period[1] as f32];
    let cell = [p[0].floor(), p[1].floor()];
    let f = [p[0] - cell[0], p[1] - cell[1]];
    let (cx, cy) = (cell[0] as i32, cell[1] as i32);
    let at = |dx: i32, dy: i32| hash(wrap(cx + dx, period[0]), wrap(cy + dy, period[1]), seed);
    match kind {
        NoiseKind::Value | NoiseKind::Gradient => {
            let corner = |dx: i32, dy: i32| {
                let h = at(dx, dy);
                if kind == NoiseKind::Value {
                    unit(h)
                } else {
                    let g = gradient(h);
                    let n = g[0] * (f[0] - dx as f32) + g[1] * (f[1] - dy as f32);
                    // ±√½ at most: to [0, 1].
                    n * DIAGONAL + 0.5
                }
            };
            let (u, v) = (fade(f[0]), fade(f[1]));
            let top = corner(0, 0) + (corner(1, 0) - corner(0, 0)) * u;
            let bottom = corner(0, 1) + (corner(1, 1) - corner(0, 1)) * u;
            (top + (bottom - top) * v).clamp(0.0, 1.0)
        }
        NoiseKind::Cellular => {
            let mut nearest = 2.0f32;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let h = at(dx, dy);
                    let point = [
                        dx as f32 + unit(h),
                        dy as f32 + unit(hash(h, 0x68E3_1DA4, seed)),
                    ];
                    let d = [point[0] - f[0], point[1] - f[1]];
                    nearest = nearest.min(d[0] * d[0] + d[1] * d[1]);
                }
            }
            nearest.sqrt().min(1.0)
        }
    }
}

impl Noise {
    /// The noise at `uv`, in [0, 1].
    pub fn evaluate(&self, uv: [f32; 2]) -> f32 {
        let mut sum = 0.0f32;
        let mut total = 0.0f32;
        let mut amplitude = 1.0f32;
        let mut period = self.period;
        for o in 0..self.octaves.max(1) {
            sum += amplitude * octave(self.kind, uv, period, self.seed.wrapping_add(o));
            total += amplitude;
            amplitude *= self.gain;
            period = [period[0] * 2, period[1] * 2];
        }
        if total > 0.0 { sum / total } else { 0.0 }
    }
}
