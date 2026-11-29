//! Coordinate conversion (D-016) and normal generation.

use std::collections::HashMap;

use fe_math::{Mat3, Quat, Vec3};

use crate::settings::Axis;

/// Converts source coordinates into engine coordinates: the source's up becomes +Y, its
/// forward −Z, lengths are scaled into metres. Always a proper rotation (right-handed to
/// right-handed), so triangle winding is unchanged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Basis {
    rotation: Mat3,
    scale: f32,
}

impl Basis {
    pub fn new(up: Axis, forward: Axis, scale: f32) -> Result<Basis, String> {
        if !(scale.is_finite() && scale > 0.0) {
            return Err(format!("scale must be positive, is {scale}"));
        }
        let up_v = Vec3::from(up.vector());
        let forward_v = Vec3::from(forward.vector());
        if up_v.dot(forward_v).abs() > 0.5 {
            return Err(format!(
                "up ({up}) and forward ({forward}) must be different axes"
            ));
        }
        // Engine: right = forward × up = +X. The rows map source vectors onto X, Y and −Z.
        let right_v = forward_v.cross(up_v);
        let rotation = Mat3::from_cols(right_v, up_v, -forward_v).transpose();
        Ok(Basis { rotation, scale })
    }

    pub fn is_identity(&self) -> bool {
        self.rotation == Mat3::IDENTITY && self.scale == 1.0
    }

    pub fn point(&self, p: [f32; 3]) -> [f32; 3] {
        (self.rotation * Vec3::from(p) * self.scale).into()
    }

    pub fn direction(&self, d: [f32; 3]) -> [f32; 3] {
        (self.rotation * Vec3::from(d)).normalize_or_zero().into()
    }

    pub fn tangent(&self, t: [f32; 4]) -> [f32; 4] {
        let [x, y, z] = self.direction([t[0], t[1], t[2]]);
        [x, y, z, t[3]]
    }

    /// Converts a node's local transform: `B · T · B⁻¹`, so placing converted geometry with
    /// converted transforms gives the converted world.
    pub fn transform(
        &self,
        translation: [f32; 3],
        rotation: [f32; 4],
        scale: [f32; 3],
    ) -> ([f32; 3], [f32; 4], [f32; 3]) {
        let q = Quat::from_mat3(&self.rotation);
        let r = (q * Quat::from_array(rotation) * q.conjugate()).normalize();
        // The basis only permutes and negates axes, so the scale's components permute.
        let s = Mat3::from_cols(
            self.rotation.x_axis.abs(),
            self.rotation.y_axis.abs(),
            self.rotation.z_axis.abs(),
        ) * Vec3::from(scale);
        (self.point(translation), r.to_array(), s.into())
    }
}

/// Area-weighted smooth normals of an indexed triangle list. Vertices at the same position
/// share a normal, so texture seams do not show as creases.
pub fn smooth_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let key = |p: &[f32; 3]| p.map(f32::to_bits);
    let mut groups: HashMap<[u32; 3], usize> = HashMap::new();
    let group_of: Vec<usize> = positions
        .iter()
        .map(|p| {
            let next = groups.len();
            *groups.entry(key(p)).or_insert(next)
        })
        .collect();
    let mut sums = vec![Vec3::ZERO; groups.len()];
    for tri in indices.as_chunks::<3>().0 {
        let [a, b, c] = tri.map(|i| Vec3::from(positions[i as usize]));
        // Cross product length is twice the area: larger faces weigh more.
        let n = (b - a).cross(c - a);
        for i in tri {
            sums[group_of[*i as usize]] += n;
        }
    }
    group_of
        .iter()
        .map(|g| {
            let n = sums[*g].normalize_or_zero();
            if n == Vec3::ZERO {
                [0.0, 1.0, 0.0]
            } else {
                n.into()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    #[test]
    fn z_up_sources_become_y_up() {
        let basis = Basis::new(Axis::PosZ, Axis::PosY, 0.01).expect("basis");
        // Up (+Z) becomes +Y, forward (+Y) becomes −Z, right (+X) stays +X; cm → m.
        assert!(close(basis.point([0.0, 0.0, 100.0]), [0.0, 1.0, 0.0]));
        assert!(close(basis.point([0.0, 100.0, 0.0]), [0.0, 0.0, -1.0]));
        assert!(close(basis.point([100.0, 0.0, 0.0]), [1.0, 0.0, 0.0]));
        assert!((basis.rotation.determinant() - 1.0).abs() < 1e-6);
        // A node rotated 90° about the source up spins about the engine up.
        let q = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2).to_array();
        let (t, r, s) = basis.transform([0.0, 0.0, 200.0], q, [1.0, 2.0, 3.0]);
        assert!(close(t, [0.0, 2.0, 0.0]));
        let r = Quat::from_array(r);
        assert!(close((r * Vec3::X).into(), [0.0, 0.0, -1.0]));
        assert!(close(s, [1.0, 3.0, 2.0]));
        assert!(Basis::new(Axis::PosY, Axis::NegY, 1.0).is_err());
        assert!(
            Basis::new(Axis::PosY, Axis::NegZ, 1.0)
                .expect("id")
                .is_identity()
        );
    }

    #[test]
    fn smooth_normals_weld_seams_and_weigh_by_area() {
        // Two triangles of a flat quad with a duplicated (seam) vertex.
        let positions = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 0.0, -1.0],
            [0.0, 0.0, -1.0],
            [1.0, 0.0, 0.0],
        ];
        let normals = smooth_normals(&positions, &[0, 1, 2, 0, 2, 3]);
        assert!(normals.iter().all(|n| close(*n, [0.0, 1.0, 0.0])));
        // The unreferenced seam copy shares the welded normal of its position.
        assert!(close(normals[4], [0.0, 1.0, 0.0]));
    }
}
