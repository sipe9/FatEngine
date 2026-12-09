//! Hex tiling of a texture set (D-031 slice 3d), after Mikkelsen, "Practical Real-Time
//! Hex-Tiling" (JCGT 2022): each point blends three reads of the texture, one per corner of the
//! lattice triangle it falls in, each corner reading the texture rotated and shifted by its own
//! hash, so a tiled texture no longer shows its repeats.
//!
//! The lattice is the square grid of `cells` per UV unit split along a diagonal (a sheared hex
//! grid: each corner has six neighbours), not Mikkelsen's equilateral one, because an
//! equilateral grid cannot repeat across a square: this one wraps at `cells`, so a baked texture
//! still tiles. Rotations come from a fixed table of sixteen angles, so the GPU reads the same
//! sines and cosines as the CPU.

use crate::Transform;
use crate::noise::{hash, unit};

/// Hex tiling settings: `cells` lattice cells per UV unit (each way), corner weights raised to
/// `sharpness` (1 or more: higher, narrower blends), random rotations if `rotate`, and a seed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HexTiling {
    pub cells: [u32; 2],
    pub sharpness: u32,
    pub rotate: bool,
    pub seed: u32,
}

/// Cosine and sine of `k × 22.5°` for `k` in 0 to 15.
pub const ROTATIONS: [[f32; 2]; 16] = [
    [1.0, 0.0],
    [0.923_879_5, 0.382_683_43],
    [0.707_106_77, 0.707_106_77],
    [0.382_683_43, 0.923_879_5],
    [0.0, 1.0],
    [-0.382_683_43, 0.923_879_5],
    [-0.707_106_77, 0.707_106_77],
    [-0.923_879_5, 0.382_683_43],
    [-1.0, 0.0],
    [-0.923_879_5, -0.382_683_43],
    [-0.707_106_77, -0.707_106_77],
    [-0.382_683_43, -0.923_879_5],
    [0.0, -1.0],
    [0.382_683_43, -0.923_879_5],
    [0.707_106_77, -0.707_106_77],
    [0.923_879_5, -0.382_683_43],
];

/// One of the three reads at a point: where to read the texture, the rotation applied there
/// (cosine, sine), and its normalized weight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HexRead {
    pub uv: [f32; 2],
    pub rotation: [f32; 2],
    pub weight: f32,
}

impl HexRead {
    /// A tangent-space normal read at this corner, turned back into the surface's frame.
    pub fn unrotate(&self, n: [f32; 3]) -> [f32; 3] {
        let [c, s] = self.rotation;
        [c * n[0] + s * n[1], c * n[1] - s * n[0], n[2]]
    }
}

fn wrap(v: i32, n: u32) -> u32 {
    v.rem_euclid(n as i32) as u32
}

impl HexTiling {
    /// The three reads of a texture tiled by `transform` at `uv`.
    pub fn reads(&self, uv: [f32; 2], transform: &Transform) -> [HexRead; 3] {
        let cells = [self.cells[0] as f32, self.cells[1] as f32];
        let q = [uv[0] * cells[0], uv[1] * cells[1]];
        let c = [q[0].floor(), q[1].floor()];
        let f = [q[0] - c[0], q[1] - c[1]];
        let (cx, cy) = (c[0] as i32, c[1] as i32);
        let (corners, weights) = if f[0] + f[1] < 1.0 {
            ([(0, 0), (1, 0), (0, 1)], [1.0 - f[0] - f[1], f[0], f[1]])
        } else {
            (
                [(1, 1), (0, 1), (1, 0)],
                [f[0] + f[1] - 1.0, 1.0 - f[0], 1.0 - f[1]],
            )
        };
        let powered = weights.map(|w| {
            let mut p = w.max(0.0);
            for _ in 1..self.sharpness.max(1) {
                p *= w.max(0.0);
            }
            p
        });
        let total = powered[0] + powered[1] + powered[2];
        std::array::from_fn(|i| {
            let (dx, dy) = corners[i];
            let h = hash(
                wrap(cx + dx, self.cells[0]),
                wrap(cy + dy, self.cells[1]),
                self.seed,
            );
            let rotation = if self.rotate {
                ROTATIONS[(h & 15) as usize]
            } else {
                [1.0, 0.0]
            };
            let offset = [unit(h), unit(hash(h, 0x2F7A_1C35, self.seed))];
            // From the corner, in texture space; the same at every repeat of the lattice.
            let d = [
                (f[0] - dx as f32) / cells[0] * transform.scale[0],
                (f[1] - dy as f32) / cells[1] * transform.scale[1],
            ];
            let [co, si] = rotation;
            HexRead {
                uv: [
                    co * d[0] - si * d[1] + offset[0] + transform.offset[0],
                    si * d[0] + co * d[1] + offset[1] + transform.offset[1],
                ],
                rotation,
                weight: powered[i] / total,
            }
        })
    }
}
