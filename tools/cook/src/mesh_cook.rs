//! Mesh processor: intermediate mesh (`.fmesh` + bulk) → cooked mesh (`.cmesh`), the simple
//! path the M3 renderer draws (virtual geometry, M4, cooks the same source into clusters).
//!
//! - Streams are checked: finite values, unit normals (renormalized), indices in range.
//! - **Tangents:** meshes with `uv0` but no tangents (every OBJ, many glTF files) get
//!   MikkTSpace tangents, the convention normal-map bakers use. A vertex whose corners get
//!   different tangents (UV seams, mirrored UVs) is split; the others keep their order.
//! - Indices are 16-bit whenever every index fits.
//! - Every submesh records its bounds; every material reference must resolve.
//! - **Virtual geometry** (M4, `virtual_geometry` in the `.fmesh`): `fe_vgeo_build` cooks the
//!   cluster-LOD DAG (clusters, pages, BVH) into the cooked mesh, and the regular streams
//!   become its proxy mesh (the coarsest cut within ~1/32 of the triangles), compacted.
//! - **Streamed pages** (M4.6): a virtual mesh keeps its root pages inline; every other page is
//!   compressed on its own (GDeflate, so DirectStorage can decompress it) into the page section
//!   after the payload, which the runtime reads page by page.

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

    /// 2: virtual geometry. 3: streamed pages in a page section.
    fn version(&self) -> u32 {
        3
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
        let mut asset = build(&source, data).map_err(|e| CookError::invalid(&display, e))?;
        let section = split_pages(&mut asset).map_err(|e| CookError::invalid(&display, e))?;
        Ok(CookedAsset {
            guid: asset.guid,
            bytes: mesh::encode_with_pages(&asset, &section),
            derived: Vec::new(),
        })
    }
}

/// GDeflate level of streamed pages (the container writer's default range).
const PAGE_LEVEL: i32 = 9;

/// Moves a virtual mesh's streamed pages into its page section (empty for other meshes).
pub(crate) fn split_pages(asset: &mut MeshAsset) -> Result<Vec<u8>, String> {
    match &mut asset.virtual_geometry {
        Some(vgeo) => vgeo.split_streamed(|page| fe_io::gdeflate::compress(page, PAGE_LEVEL)),
        None => Ok(Vec::new()),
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

    // Submesh index ranges: the source's, or the proxy's for virtual geometry. Every submesh
    // stays (clusters refer to materials by submesh index), even one the proxy cut leaves
    // empty.
    let mut ranges: Vec<(u32, u32)> = source
        .submeshes
        .iter()
        .map(|s| (s.first_index, s.index_count))
        .collect();
    let virtual_geometry = if source.virtual_geometry {
        let cooked = cook_virtual(source, &data)?;
        data = cooked.proxy;
        ranges = cooked.ranges;
        Some(cooked.vgeo)
    } else {
        None
    };
    let vertex_count = data.positions.len();
    let bounds = Aabb::of(data.positions.iter().copied()).ok_or("mesh has no vertices")?;
    let submeshes = source
        .submeshes
        .iter()
        .zip(ranges)
        .map(|(s, (first_index, index_count))| (s, first_index, index_count))
        .map(|(s, first_index, index_count)| {
            let range = first_index as usize..(first_index + index_count) as usize;
            let bounds = Aabb::of(
                data.indices[range]
                    .iter()
                    .map(|&i| data.positions[i as usize]),
            )
            .unwrap_or(bounds);
            MeshSubmesh {
                slot: s.slot.clone(),
                material: s.material.guid(),
                first_index,
                index_count,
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
        virtual_geometry,
    };
    asset.validate()?;
    Ok(asset)
}

/// A mesh's cooked virtual geometry and its proxy.
struct VirtualCook {
    vgeo: fe_asset::vgeo::VirtualGeometry,
    /// The proxy mesh, compacted, with the source's streams.
    proxy: MeshData,
    /// The proxy's index range per source submesh.
    ranges: Vec<(u32, u32)>,
}

/// Cooks the virtual geometry of a mesh.
fn cook_virtual(source: &MeshSource, data: &MeshData) -> Result<VirtualCook, String> {
    fe_core::profile_scope!("cook virtual geometry");
    let mut materials = vec![0u32; data.indices.len() / 3];
    for (m, s) in source.submeshes.iter().enumerate() {
        let first = s.first_index as usize / 3;
        for t in &mut materials[first..first + s.index_count as usize / 3] {
            *t = m as u32;
        }
    }
    let mesh = fe_vgeo_build::cook::SourceMesh {
        positions: &data.positions,
        normals: &data.normals,
        tangents: data.tangents.as_deref(),
        uv0: data.uv0.as_deref(),
        indices: &data.indices,
        materials: &materials,
    };
    let cooked = fe_vgeo_build::cook::cook(&mesh, &fe_vgeo_build::cook::CookSettings::default())
        .map_err(|e| format!("virtual geometry: {e}"))?;
    // The proxy: its triangles in submesh order, vertices compacted in first-use order.
    let mut remap: HashMap<u32, u32> = HashMap::new();
    let mut origin: Vec<u32> = Vec::new();
    let mut indices = Vec::new();
    let mut ranges = vec![(0u32, 0u32); source.submeshes.len()];
    for (material, list) in &cooked.proxy {
        let first = indices.len() as u32;
        for i in list {
            indices.push(*remap.entry(*i).or_insert_with(|| {
                origin.push(*i);
                (origin.len() - 1) as u32
            }));
        }
        ranges[*material as usize] = (first, indices.len() as u32 - first);
    }
    let pick = |v: &Option<Vec<[f32; 2]>>| {
        v.as_ref()
            .map(|s| origin.iter().map(|i| s[*i as usize]).collect())
    };
    let proxy = MeshData {
        positions: origin.iter().map(|i| data.positions[*i as usize]).collect(),
        normals: origin.iter().map(|i| data.normals[*i as usize]).collect(),
        tangents: data
            .tangents
            .as_ref()
            .map(|s| origin.iter().map(|i| s[*i as usize]).collect()),
        uv0: pick(&data.uv0),
        uv1: pick(&data.uv1),
        colors: data
            .colors
            .as_ref()
            .map(|s| origin.iter().map(|i| s[*i as usize]).collect()),
        indices,
    };
    Ok(VirtualCook {
        vgeo: cooked.vgeo,
        proxy,
        ranges,
    })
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
pub(crate) mod tests {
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
            virtual_geometry: false,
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

    /// A 64 × 64 grid (8,192 triangles) in the XZ plane facing up, with UVs.
    fn grid() -> MeshData {
        grid_of(64)
    }

    /// An `n` × `n` quad grid in the XZ plane, with UVs.
    fn grid_of(n: u32) -> MeshData {
        let mut data = MeshData {
            positions: Vec::new(),
            normals: Vec::new(),
            tangents: None,
            uv0: Some(Vec::new()),
            uv1: None,
            colors: None,
            indices: Vec::new(),
        };
        for z in 0..=n {
            for x in 0..=n {
                data.positions
                    .push([x as f32 / n as f32, 0.0, -(z as f32) / n as f32]);
                data.normals.push([0.0, 1.0, 0.0]);
                if let Some(uv) = &mut data.uv0 {
                    uv.push([x as f32 / n as f32, z as f32 / n as f32]);
                }
            }
        }
        let v = |x: u32, z: u32| z * (n + 1) + x;
        for z in 0..n {
            for x in 0..n {
                data.indices.extend([v(x, z), v(x + 1, z), v(x + 1, z + 1)]);
                data.indices.extend([v(x, z), v(x + 1, z + 1), v(x, z + 1)]);
            }
        }
        data
    }

    #[test]
    fn virtual_meshes_cook_a_dag_and_a_proxy() {
        let data = grid();
        let triangles = data.indices.len() / 3;
        let mut source = source_for(&data, 2);
        // Two materials: the first and second half of the triangles.
        let half = data.indices.len() as u32 / 2;
        source.submeshes[0].index_count = half;
        source.submeshes.push(imported::Submesh {
            slot: "Second".into(),
            material: AssetRef::new(Guid::from_u128(3)),
            first_index: half,
            index_count: half,
        });
        source.virtual_geometry = true;
        let mesh = build(&source, data).expect("build");
        let vgeo = mesh.virtual_geometry.as_ref().expect("virtual geometry");
        assert_eq!(vgeo.source_triangles as usize, triangles);
        assert!(vgeo.levels > 3, "{} levels", vgeo.levels);
        assert!(vgeo.clusters.iter().any(|c| c.material == 1));
        assert!(
            vgeo.clusters
                .iter()
                .all(|c| c.attributes & fe_asset::vgeo::attributes::TANGENTS != 0)
        );
        // The regular streams are the proxy: far fewer triangles, both submeshes kept.
        assert!(
            mesh.indices.len() / 3 <= triangles / 16,
            "{} proxy triangles",
            mesh.indices.len() / 3
        );
        assert_eq!(mesh.submeshes.len(), 2);
        assert!(mesh.vertex_count < 1000);
        // It survives the cooked encoding.
        let decoded = mesh::decode(&mesh::encode(&mesh)).expect("decode");
        assert_eq!(decoded, mesh);
    }

    /// A cooked virtual mesh with a page section, and its pages before the split (the root
    /// pages first).
    pub(crate) fn streamed_mesh() -> (Vec<u8>, Vec<fe_asset::vgeo::Page>) {
        let data = grid_of(192);
        let mut source = source_for(&data, 2);
        source.virtual_geometry = true;
        let mut mesh = build(&source, data).expect("build");
        let pages = mesh.virtual_geometry.as_ref().expect("vgeo").pages.clone();
        let section = split_pages(&mut mesh).expect("split");
        (mesh::encode_with_pages(&mesh, &section), pages)
    }

    #[test]
    fn virtual_meshes_stream_their_pages() {
        let data = grid_of(192);
        let mut source = source_for(&data, 2);
        source.virtual_geometry = true;
        let mesh = build(&source, data).expect("build");
        let vgeo = mesh.virtual_geometry.as_ref().expect("virtual geometry");
        // Streamed pages: the root pages stay inline, the rest go to the page section, and
        // decoding keeps that section so each page reads back intact.
        let pages = vgeo.pages.clone();
        let mut split = mesh.clone();
        let section = split_pages(&mut split).expect("split");
        let bytes = mesh::encode_with_pages(&split, &section);
        let decoded = mesh::decode(&bytes).expect("decode");
        let v = decoded.virtual_geometry.as_ref().expect("virtual geometry");
        assert!(pages.len() > v.root_pages as usize, "{} pages", pages.len());
        assert_eq!(v.pages.len(), v.root_pages as usize);
        assert_eq!(v.page_count(), pages.len());
        assert_eq!(
            mesh::page_section(&decoded, bytes.len() as u64),
            (bytes.len() - section.len()) as u64..bytes.len() as u64
        );
        let source = fe_io::vgeo_pages::SectionPages::new(v).expect("section kept");
        for (page, original) in pages.iter().enumerate().skip(v.root_pages as usize) {
            let (sender, receiver) = std::sync::mpsc::channel();
            fe_asset::vgeo::PageSource::read(
                &source,
                page as u32,
                Box::new(move |r| sender.send(r).expect("send")),
            );
            assert_eq!(
                receiver.recv().expect("done").expect("page"),
                original.bytes
            );
        }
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
