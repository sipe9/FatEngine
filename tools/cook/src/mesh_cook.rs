//! Mesh processor: intermediate mesh (`.fmesh` + bulk) → cooked mesh (`.cmesh`), the simple
//! path the M3 renderer draws (virtual geometry, M4, cooks the same source into clusters).
//!
//! - Streams are checked: finite values, unit normals (renormalized), indices in range.
//! - **Tangents:** meshes with `uv0` but no tangents (every OBJ, many glTF files) get
//!   MikkTSpace tangents, the convention normal-map bakers use. A vertex whose corners get
//!   different tangents (UV seams, mirrored UVs) is split; the others keep their order.
//! - Indices are 16-bit whenever every index fits.
//! - Every submesh records its bounds; every material reference must resolve.

use std::collections::HashMap;

use fe_asset::manifest::AssetKind;
use fe_asset::mesh::{self, Aabb, Indices, MeshAsset, MeshSubmesh};

use crate::CookError;
use crate::detmath;
use crate::imported::{self, MESH_EXTENSION, MeshData, MeshSource};
use crate::session::{CookContext, CookedAsset, Processor};

/// Intermediate mesh (`.fmesh`) → cooked mesh (`.cmesh`).
#[derive(Debug, Clone, Copy, Default)]
pub struct MeshProcessor;

impl Processor for MeshProcessor {
    fn id(&self) -> &'static str {
        "fe.mesh"
    }

    fn version(&self) -> u32 {
        1
    }

    fn format_version(&self) -> u32 {
        mesh::COOKED_VERSION
    }

    fn source_extension(&self) -> &'static str {
        MESH_EXTENSION
    }

    fn cooked_extension(&self) -> &'static str {
        mesh::COOKED_EXTENSION
    }

    fn kind(&self) -> AssetKind {
        AssetKind::Mesh
    }

    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
        fe_core::profile_scope!("cook mesh", name);
        let display = ctx.display_path(&crate::source_path(name, MESH_EXTENSION));
        let bytes = ctx.read_source(self, name)?;
        let text =
            String::from_utf8(bytes).map_err(|_| CookError::invalid(&display, "not UTF-8"))?;
        let source: MeshSource = imported::parse(&text, &display)?;
        source
            .validate()
            .map_err(|e| CookError::invalid(&display, e))?;
        let bulk = ctx.read_bulk(self, name, &source.bulk[0])?;
        let data = source
            .decode(&bulk)
            .map_err(|e| CookError::invalid(&display, e))?;
        for submesh in &source.submeshes {
            ctx.resolve(submesh.material.guid()).map_err(|_| {
                CookError::invalid(
                    &display,
                    format!(
                        "submesh '{}' uses material {}, which is not in the project",
                        submesh.slot,
                        submesh.material.guid()
                    ),
                )
            })?;
        }
        let asset = build(&source, data).map_err(|e| CookError::invalid(&display, e))?;
        Ok(CookedAsset {
            guid: asset.guid,
            bytes: mesh::encode(&asset),
        })
    }
}

/// Turns decoded intermediate data into the cooked mesh.
fn build(source: &MeshSource, mut data: MeshData) -> Result<MeshAsset, String> {
    let finite = |v: &[f32]| v.iter().all(|x| x.is_finite());
    if !data.positions.iter().all(|p| finite(p)) {
        return Err("positions are not all finite".into());
    }
    for (i, n) in data.normals.iter_mut().enumerate() {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if !len.is_finite() || len < 1e-6 {
            return Err(format!("vertex {i} has a zero or invalid normal"));
        }
        *n = [n[0] / len, n[1] / len, n[2] / len];
    }
    let streams_finite = data.uv0.iter().flatten().all(|v| finite(v))
        && data.uv1.iter().flatten().all(|v| finite(v))
        && data.colors.iter().flatten().all(|v| finite(v))
        && data.tangents.iter().flatten().all(|v| finite(v));
    if !streams_finite {
        return Err("a vertex stream holds non-finite values".into());
    }
    if data.tangents.is_none() && data.uv0.is_some() {
        data = with_generated_tangents(data);
    }

    let vertex_count = data.positions.len();
    let bounds = Aabb::of(data.positions.iter().copied()).ok_or("mesh has no vertices")?;
    let submeshes = source
        .submeshes
        .iter()
        .map(|s| {
            let range = s.first_index as usize..(s.first_index + s.index_count) as usize;
            let bounds = Aabb::of(
                data.indices[range]
                    .iter()
                    .map(|&i| data.positions[i as usize]),
            )
            .expect("submeshes are non-empty (validated)");
            MeshSubmesh {
                slot: s.slot.clone(),
                material: s.material.guid(),
                first_index: s.first_index,
                index_count: s.index_count,
                bounds,
            }
        })
        .collect();
    let indices = if vertex_count <= usize::from(u16::MAX) + 1 {
        Indices::U16(data.indices.iter().map(|&i| i as u16).collect())
    } else {
        Indices::U32(data.indices)
    };
    let asset = MeshAsset {
        guid: source.guid,
        name: source.name.clone(),
        bounds,
        vertex_count: u32::try_from(vertex_count).map_err(|_| "too many vertices")?,
        positions: data.positions,
        normals: data.normals,
        tangents: data.tangents,
        uv0: data.uv0,
        uv1: data.uv1,
        colors: data.colors,
        indices,
        submeshes,
    };
    asset.validate()?;
    Ok(asset)
}

/// MikkTSpace's two transcendental operations, computed identically on every platform.
struct DeterministicOps;

impl bevy_mikktspace::Ops for DeterministicOps {
    fn sqrt(x: f32) -> f32 {
        x.sqrt() // correctly rounded by IEEE 754
    }

    fn acos(x: f32) -> f32 {
        detmath::acos(f64::from(x)) as f32
    }
}

/// The triangle list as MikkTSpace sees it; tangents are written per corner.
struct TangentInput<'a> {
    data: &'a MeshData,
    uv: &'a [[f32; 2]],
    corners: Vec<[f32; 4]>,
}

impl bevy_mikktspace::Geometry<DeterministicOps> for TangentInput<'_> {
    fn num_faces(&self) -> usize {
        self.data.indices.len() / 3
    }

    fn num_vertices_of_face(&self, _face: usize) -> usize {
        3
    }

    fn position(&self, face: usize, vert: usize) -> [f32; 3] {
        self.data.positions[self.data.indices[face * 3 + vert] as usize]
    }

    fn normal(&self, face: usize, vert: usize) -> [f32; 3] {
        self.data.normals[self.data.indices[face * 3 + vert] as usize]
    }

    fn tex_coord(&self, face: usize, vert: usize) -> [f32; 2] {
        self.uv[self.data.indices[face * 3 + vert] as usize]
    }

    fn set_tangent(
        &mut self,
        tangent_space: Option<bevy_mikktspace::TangentSpace>,
        face: usize,
        vert: usize,
    ) {
        if let Some(space) = tangent_space {
            self.corners[face * 3 + vert] = space.tangent_encoded();
        }
    }
}

/// Generates MikkTSpace tangents for `uv0`; vertices whose corners disagree are split.
fn with_generated_tangents(data: MeshData) -> MeshData {
    fe_core::profile_scope!("generate tangents");
    let uv = data.uv0.clone().unwrap_or_default();
    let corner_count = data.indices.len();
    let corners = {
        let mut input = TangentInput {
            data: &data,
            uv: &uv,
            // Corners MikkTSpace leaves unset (degenerate triangles without neighbours) get a
            // tangent perpendicular to their normal below.
            corners: vec![[f32::NAN; 4]; corner_count],
        };
        // The error type has no variants: generation cannot fail.
        let _ = bevy_mikktspace::generate_tangents(&mut input);
        input.corners
    };

    // One output vertex per distinct (source vertex, tangent); first use decides the order.
    let mut remap: HashMap<(u32, [u32; 4]), u32> = HashMap::new();
    let mut origin: Vec<u32> = Vec::new();
    let mut tangents: Vec<[f32; 4]> = Vec::new();
    let mut indices = Vec::with_capacity(corner_count);
    for (corner, &source) in data.indices.iter().enumerate() {
        let mut t = corners[corner];
        if t.iter().any(|v| !v.is_finite()) {
            t = perpendicular(data.normals[source as usize]);
        }
        let key = (source, t.map(f32::to_bits));
        let index = *remap.entry(key).or_insert_with(|| {
            origin.push(source);
            tangents.push(t);
            (origin.len() - 1) as u32
        });
        indices.push(index);
    }
    let pick = |v: &[[f32; 3]]| origin.iter().map(|&o| v[o as usize]).collect::<Vec<_>>();
    let pick2 = |v: &Option<Vec<[f32; 2]>>| {
        v.as_ref()
            .map(|v| origin.iter().map(|&o| v[o as usize]).collect::<Vec<_>>())
    };
    MeshData {
        positions: pick(&data.positions),
        normals: pick(&data.normals),
        tangents: Some(tangents),
        uv0: pick2(&data.uv0),
        uv1: pick2(&data.uv1),
        colors: data
            .colors
            .as_ref()
            .map(|v| origin.iter().map(|&o| v[o as usize]).collect()),
        indices,
    }
}

/// Some unit tangent perpendicular to `n` (sign +1), for corners without a UV basis.
fn perpendicular(n: [f32; 3]) -> [f32; 4] {
    // Cross with the axis least aligned with n.
    let axis = if n[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let dot = axis[0] * n[0] + axis[1] * n[1] + axis[2] * n[2];
    let t = [
        axis[0] - n[0] * dot,
        axis[1] - n[1] * dot,
        axis[2] - n[2] * dot,
    ];
    let len = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
    [t[0] / len, t[1] / len, t[2] / len, 1.0]
}

#[cfg(test)]
mod tests {
    use fe_asset::{AssetRef, Guid};

    use super::*;
    use crate::bulk::BulkRef;
    use crate::hash::ContentHash;

    /// A unit quad in the XY plane facing +Z, UVs from the top left, as two triangles.
    pub(crate) fn quad() -> MeshData {
        MeshData {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            normals: vec![[0.0, 0.0, 2.0]; 4], // not unit: renormalized
            tangents: None,
            uv0: Some(vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]),
            uv1: None,
            colors: None,
            indices: vec![0, 1, 2, 0, 2, 3],
        }
    }

    pub(crate) fn source_for(data: &MeshData, material: u128) -> MeshSource {
        let (bytes, streams, index_offset) = data.encode();
        MeshSource {
            format: imported::MESH_FORMAT.into(),
            schema_version: imported::SCHEMA_VERSION,
            guid: Guid::from_u128(0x10),
            name: "Quad".into(),
            vertex_count: data.positions.len() as u32,
            index_count: data.indices.len() as u32,
            bounds: data.bounds(),
            streams,
            index_offset,
            submeshes: vec![imported::Submesh {
                slot: "Default".into(),
                material: AssetRef::new(Guid::from_u128(material)),
                first_index: 0,
                index_count: data.indices.len() as u32,
            }],
            bulk: vec![BulkRef {
                file: "Quad.fmesh.bulk".into(),
                hash: ContentHash::of(&bytes),
            }],
        }
    }

    #[test]
    fn tangents_follow_u_and_indices_shrink() {
        let data = quad();
        let mesh = build(&source_for(&data, 2), data).expect("build");
        assert_eq!(mesh.vertex_count, 4, "a seamless quad needs no split");
        assert!(matches!(mesh.indices, Indices::U16(_)));
        assert!(mesh.normals.iter().all(|n| *n == [0.0, 0.0, 1.0]));
        // U grows along +X, so the tangent is +X. V grows downward (top-left origin, D-016)
        // while N × T points up, so the bitangent sign is −1.
        for t in mesh.tangents.as_ref().expect("generated") {
            assert!((t[0] - 1.0).abs() < 1e-5 && t[1].abs() < 1e-5, "{t:?}");
            assert_eq!(t[3], -1.0);
        }
        assert_eq!(mesh.submeshes[0].bounds.max, [1.0, 1.0, 0.0]);
    }

    #[test]
    fn mirrored_uvs_split_vertices() {
        // Two quads sharing an edge, the second with U mirrored: shared vertices get
        // tangents of opposite sign and must be split.
        let mut data = quad();
        data.positions.extend([[2.0, 0.0, 0.0], [2.0, 1.0, 0.0]]);
        data.normals.extend([[0.0, 0.0, 1.0]; 2]);
        data.uv0.as_mut().unwrap().extend([[0.0, 1.0], [0.0, 0.0]]);
        data.indices.extend([1, 4, 5, 1, 5, 2]);
        let mesh = build(&source_for(&data, 2), data).expect("build");
        assert!(mesh.vertex_count > 6, "seam vertices were not split");
        let signs: Vec<f32> = mesh.tangents.unwrap().iter().map(|t| t[0]).collect();
        assert!(signs.iter().any(|&x| x > 0.5) && signs.iter().any(|&x| x < -0.5));
    }

    #[test]
    fn invalid_streams_are_rejected() {
        let mut data = quad();
        data.normals[2] = [0.0; 3];
        let err = build(&source_for(&data, 2), data).unwrap_err();
        assert!(err.contains("vertex 2"), "{err}");
        let mut data = quad();
        data.positions[0][1] = f32::NAN;
        assert!(build(&source_for(&data, 2), data).is_err());
    }

    #[test]
    fn perpendicular_is_unit_and_orthogonal() {
        for n in [[0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.6, 0.8, 0.0]] {
            let t = perpendicular(n);
            let dot = t[0] * n[0] + t[1] * n[1] + t[2] * n[2];
            let len = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
            assert!(dot.abs() < 1e-6 && (len - 1.0).abs() < 1e-6);
        }
    }
}
