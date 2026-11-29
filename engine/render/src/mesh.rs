//! The built-in mesh set (until mesh assets arrive with the M3 importers): procedural,
//! non-indexed triangle lists with outward normals, counter-clockwise seen from outside.

use fe_math::{Sphere, Vec3};

use crate::types::SceneVertex;

/// A mesh of the scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MeshId(pub u32);

/// The built-in meshes, in [`MeshId`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinMesh {
    /// Unit cube centred at the origin (−0.5…0.5).
    Cube,
    /// Radius 0.5, 16 × 12 segments.
    Sphere,
    /// Radius 0.5, height 1 (−0.5…0.5 on Y), 16 segments.
    Cone,
}

impl BuiltinMesh {
    pub const ALL: [BuiltinMesh; 3] = [BuiltinMesh::Cube, BuiltinMesh::Sphere, BuiltinMesh::Cone];

    pub const fn id(self) -> MeshId {
        MeshId(self as u32)
    }

    pub const fn name(self) -> &'static str {
        match self {
            BuiltinMesh::Cube => "cube",
            BuiltinMesh::Sphere => "sphere",
            BuiltinMesh::Cone => "cone",
        }
    }
}

/// Geometry of one mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshData {
    pub name: &'static str,
    pub vertices: Vec<SceneVertex>,
    /// Object-space bounds.
    pub bounds: Sphere,
}

fn vertex(position: Vec3, normal: Vec3) -> SceneVertex {
    SceneVertex {
        position: position.to_array(),
        normal: normal.normalize_or_zero().to_array(),
    }
}

/// Appends triangle `a, b, c` (counter-clockwise seen from outside) with a flat normal.
fn flat(out: &mut Vec<SceneVertex>, a: Vec3, b: Vec3, c: Vec3) {
    let n = (b - a).cross(c - a);
    out.extend([vertex(a, n), vertex(b, n), vertex(c, n)]);
}

fn cube() -> Vec<SceneVertex> {
    let mut out = Vec::with_capacity(36);
    for axis in 0..3 {
        for sign in [-1.0f32, 1.0] {
            let mut n = Vec3::ZERO;
            n[axis] = sign;
            // Two in-plane axes with u × v = n.
            let u = {
                let mut u = Vec3::ZERO;
                u[(axis + 1) % 3] = 1.0;
                u
            };
            let v = n.cross(u);
            let c = n * 0.5;
            let (p00, p10, p11, p01) = (
                c - u * 0.5 - v * 0.5,
                c + u * 0.5 - v * 0.5,
                c + u * 0.5 + v * 0.5,
                c - u * 0.5 + v * 0.5,
            );
            flat(&mut out, p00, p10, p11);
            flat(&mut out, p00, p11, p01);
        }
    }
    out
}

fn sphere(segments: u32, rings: u32) -> Vec<SceneVertex> {
    let point = |s: u32, r: u32| {
        let theta = std::f32::consts::PI * r as f32 / rings as f32; // 0 at +Y
        let phi = std::f32::consts::TAU * s as f32 / segments as f32;
        Vec3::new(
            theta.sin() * phi.cos(),
            theta.cos(),
            -theta.sin() * phi.sin(),
        )
    };
    let mut out = Vec::new();
    for r in 0..rings {
        for s in 0..segments {
            let (a, b, c, d) = (
                point(s, r),
                point(s, r + 1),
                point(s + 1, r + 1),
                point(s + 1, r),
            );
            // Smooth normals: the unit-sphere position.
            let mut tri = |p: Vec3, q: Vec3, t: Vec3| {
                out.extend([vertex(p * 0.5, p), vertex(q * 0.5, q), vertex(t * 0.5, t)]);
            };
            if r > 0 {
                tri(a, b, d);
            }
            if r + 1 < rings {
                tri(d, b, c);
            }
        }
    }
    out
}

fn cone(segments: u32) -> Vec<SceneVertex> {
    let apex = Vec3::new(0.0, 0.5, 0.0);
    let center = Vec3::new(0.0, -0.5, 0.0);
    let rim = |s: u32| {
        let phi = std::f32::consts::TAU * s as f32 / segments as f32;
        Vec3::new(0.5 * phi.cos(), -0.5, -0.5 * phi.sin())
    };
    let mut out = Vec::new();
    for s in 0..segments {
        let (a, b) = (rim(s), rim(s + 1));
        flat(&mut out, a, b, apex);
        flat(&mut out, center, b, a);
    }
    out
}

/// The built-in meshes in [`MeshId`] order.
pub fn builtin_meshes() -> Vec<MeshData> {
    BuiltinMesh::ALL
        .iter()
        .map(|&mesh| {
            let vertices = match mesh {
                BuiltinMesh::Cube => cube(),
                BuiltinMesh::Sphere => sphere(16, 12),
                BuiltinMesh::Cone => cone(16),
            };
            let radius = vertices
                .iter()
                .map(|v| Vec3::from_array(v.position).length())
                .fold(0.0, f32::max);
            MeshData {
                name: mesh.name(),
                vertices,
                bounds: Sphere::new(Vec3::ZERO, radius),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meshes_are_closed_outward_and_bounded() {
        for mesh in builtin_meshes() {
            assert_eq!(mesh.vertices.len() % 3, 0, "{}", mesh.name);
            for tri in mesh.vertices.as_chunks::<3>().0 {
                let [a, b, c] = [0, 1, 2].map(|i| Vec3::from_array(tri[i].position));
                let face = (b - a).cross(c - a);
                assert!(face.length() > 1e-6, "{}: degenerate triangle", mesh.name);
                // Counter-clockwise from outside: the face normal points away from the centre.
                let centroid = (a + b + c) / 3.0;
                assert!(
                    face.dot(centroid) > 0.0,
                    "{}: inward triangle at {centroid}",
                    mesh.name
                );
                for v in tri {
                    let n = Vec3::from_array(v.normal);
                    assert!((n.length() - 1.0).abs() < 1e-4);
                    assert!(Vec3::from_array(v.position).length() <= mesh.bounds.radius + 1e-6);
                }
            }
            // Closed surface: the signed volume is positive and matches the shape.
            let volume: f32 = mesh
                .vertices
                .as_chunks::<3>()
                .0
                .iter()
                .map(|t| {
                    let [a, b, c] = [0, 1, 2].map(|i| Vec3::from_array(t[i].position));
                    a.dot(b.cross(c)) / 6.0
                })
                .sum();
            let expected = match mesh.name {
                "cube" => 1.0,
                "sphere" => 4.0 / 3.0 * std::f32::consts::PI * 0.125,
                _ => std::f32::consts::PI * 0.25 / 3.0,
            };
            assert!(
                (volume - expected).abs() < expected * 0.06,
                "{}: volume {volume}",
                mesh.name
            );
        }
    }
}
