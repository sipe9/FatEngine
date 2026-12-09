//! Meshes, materials and textures of the scene (renderer side).
//!
//! - **Built-in meshes:** procedural cube, sphere and cone with outward normals,
//!   counter-clockwise seen from outside; [`MeshId`]s 0–2, drawn with the default material.
//! - **Loaded meshes:** cooked mesh assets (`fe_asset::mesh`) converted with
//!   [`MeshData::from_asset`]; every submesh has its own material.
//!
//! Everything is indexed (`u32` indices into one shared vertex buffer on the GPU).

use fe_asset::Guid;
use fe_asset::material::{MaterialAsset, ShadingModel, TextureSlot};
use fe_asset::mesh::MeshAsset;
use fe_math::{Sphere, Vec3};

use crate::types::SceneVertex;

/// A mesh of the scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MeshId(pub u32);

/// A material of the scene; [`MaterialId::DEFAULT`] is the built-in meshes' material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MaterialId(pub u32);

impl MaterialId {
    /// White, diffuse only: instance colors show as they are.
    pub const DEFAULT: MaterialId = MaterialId(0);
}

/// A texture of the scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TextureId(pub u32);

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

/// A range of a mesh's indices drawn with one material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Submesh {
    pub first_index: u32,
    pub index_count: u32,
    pub material: MaterialId,
}

/// Geometry of one mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshData {
    pub name: String,
    pub vertices: Vec<SceneVertex>,
    /// Triangle list into `vertices`.
    pub indices: Vec<u32>,
    pub submeshes: Vec<Submesh>,
    /// Object-space bounds.
    pub bounds: Sphere,
    /// The cluster-LOD DAG (M4) of a virtual mesh: the visibility buffer path draws its
    /// clusters, and `vertices`/`indices` hold the proxy the forward path draws. A cluster's
    /// material is `submeshes[cluster.material]`.
    pub virtual_geometry: Option<std::sync::Arc<fe_asset::vgeo::VirtualGeometry>>,
    /// Where the virtual mesh's pages stream from (M4.6). `None`: the pages that are inline in
    /// `virtual_geometry` (every page, for meshes built in memory).
    pub page_source: Option<PageSourceRef>,
}

/// A virtual mesh's [`fe_asset::vgeo::PageSource`] (meshes compare it by identity).
#[derive(Clone)]
pub struct PageSourceRef(pub std::sync::Arc<dyn fe_asset::vgeo::PageSource>);

impl PartialEq for PageSourceRef {
    fn eq(&self, other: &PageSourceRef) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for PageSourceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// No tangent basis: any unit tangent will do for meshes without normal maps.
const DEFAULT_TANGENT: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

impl MeshData {
    /// A cooked mesh asset; `material` maps each submesh's material GUID to a scene material.
    pub fn from_asset(asset: &MeshAsset, mut material: impl FnMut(Guid) -> MaterialId) -> MeshData {
        let n = asset.vertex_count as usize;
        let vertices = (0..n)
            .map(|i| SceneVertex {
                position: asset.positions[i],
                normal: asset.normals[i],
                tangent: asset.tangents.as_ref().map_or(DEFAULT_TANGENT, |t| t[i]),
                uv: asset.uv0.as_ref().map_or([0.0; 2], |t| t[i]),
            })
            .collect();
        let center = Vec3::from_array(asset.bounds.center());
        let mut radius = asset
            .positions
            .iter()
            .map(|p| Vec3::from_array(*p).distance(center))
            .fold(0.0, f32::max);
        // A virtual mesh's proxy may not reach every extreme: its source clusters do.
        if let Some(vgeo) = &asset.virtual_geometry {
            for c in vgeo.clusters.iter().filter(|c| c.level == 0) {
                let b = Vec3::new(c.bounds[0], c.bounds[1], c.bounds[2]);
                radius = radius.max(b.distance(center) + c.bounds[3]);
            }
        }
        MeshData {
            name: asset.name.clone(),
            vertices,
            indices: asset.indices.iter().collect(),
            submeshes: asset
                .submeshes
                .iter()
                .map(|s| Submesh {
                    first_index: s.first_index,
                    index_count: s.index_count,
                    material: material(s.material),
                })
                .collect(),
            bounds: Sphere::new(center, radius),
            virtual_geometry: asset.virtual_geometry.clone().map(std::sync::Arc::new),
            page_source: None,
        }
    }
}

/// A texture for the scene: the cooked asset and, for a virtual texture, where its tiles come
/// from (virtual-texturing.md; without one only the mip tail draws).
#[derive(Debug, Clone)]
pub struct TextureData {
    pub asset: fe_asset::texture::TextureAsset,
    pub tiles: Option<PageSourceRef>,
    /// Virtual textures with the same key (and size) stream as one stack (M5.5).
    pub stack: Option<u64>,
}

/// A texture the GPU scene has yet to take: cooked, or a layer of a composed stack.
#[derive(Debug, Clone)]
pub enum NewTexture {
    Cooked(TextureData),
    /// Layer `layer` (`crate::vtex::COMPOSED_LAYERS`) of composed stack `stack`, `size`
    /// texels across.
    Composed {
        stack: u64,
        layer: usize,
        size: u32,
    },
}

/// A material layer stack composed on the GPU into virtual texture tiles (D-031 slice 4): its
/// compose program (`fe_material::program` words) and the regular (not virtual) textures its
/// texture slots name, in slot order, with how each is read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComposeProgramData {
    pub words: Vec<u32>,
    pub textures: Vec<(TextureId, fe_asset::material::ComposeRead)>,
}

/// A material: metallic-roughness factors and the textures that modulate them.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterialData {
    pub name: String,
    /// Linear RGBA.
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    /// Linear RGB.
    pub emissive: [f32; 3],
    /// Alpha below this is discarded (0: opaque).
    pub alpha_cutoff: f32,
    /// Scales the dielectric F0 of 0.04 (0: diffuse only).
    pub specular: f32,
    /// How it is shaded: its program in the material table (D-031).
    pub shading: ShadingModel,
    /// The standard model's clear coat: its weight (0: none; above 0 the `standard-coat`
    /// program) and roughness.
    pub coat: f32,
    pub coat_roughness: f32,
    pub textures: Vec<(TextureSlot, TextureId)>,
}

impl MaterialData {
    /// [`MaterialId::DEFAULT`]: white, rough, no specular (instance colors as they are).
    pub fn default_material() -> MaterialData {
        MaterialData {
            name: "default".into(),
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            alpha_cutoff: 0.0,
            specular: 0.0,
            shading: ShadingModel::Standard,
            coat: 0.0,
            coat_roughness: 0.1,
            textures: Vec::new(),
        }
    }

    /// A cooked material; `texture` maps texture GUIDs to scene textures (`None`: the texture
    /// is unavailable and its factor applies alone).
    pub fn from_asset(
        asset: &MaterialAsset,
        mut texture: impl FnMut(Guid) -> Option<TextureId>,
    ) -> MaterialData {
        use fe_asset::material::AlphaMode;
        MaterialData {
            name: asset.name.clone(),
            base_color: asset.base_color,
            metallic: asset.metallic,
            roughness: asset.roughness,
            emissive: asset.emissive,
            alpha_cutoff: match asset.alpha_mode {
                AlphaMode::Mask => asset.alpha_cutoff.max(1e-3),
                // Blending arrives with the transparency pass (M6); drawn opaque until then.
                AlphaMode::Opaque | AlphaMode::Blend => 0.0,
            },
            specular: 1.0,
            shading: asset.shading,
            coat: asset.coat,
            coat_roughness: asset.coat_roughness,
            textures: asset
                .textures
                .iter()
                .filter_map(|t| texture(t.texture).map(|id| (t.slot, id)))
                .collect(),
        }
    }
}

/// One parameter of the standard material program (D-031). A material instance
/// ([`crate::scene::Scene::add_material_instance`]) overrides its parent's values with these;
/// changing one is a few bytes in the material table, never a shader or pipeline change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MaterialParam {
    /// Linear RGBA.
    BaseColor([f32; 4]),
    Metallic(f32),
    Roughness(f32),
    /// Linear RGB.
    Emissive([f32; 3]),
    /// Scales the dielectric F0 of 0.04.
    Specular(f32),
    /// The clear coat's weight (0: none) and roughness.
    Coat(f32),
    CoatRoughness(f32),
    /// The texture in a slot (`None`: no texture; the factor applies alone). The texture must
    /// exist ([`crate::scene::Scene::add_texture`]).
    Texture(TextureSlot, Option<TextureId>),
}

impl MaterialParam {
    /// Writes this value into `material`.
    pub fn apply(&self, material: &mut MaterialData) {
        match *self {
            MaterialParam::BaseColor(v) => material.base_color = v,
            MaterialParam::Metallic(v) => material.metallic = v,
            MaterialParam::Roughness(v) => material.roughness = v,
            MaterialParam::Emissive(v) => material.emissive = v,
            MaterialParam::Specular(v) => material.specular = v,
            MaterialParam::Coat(v) => material.coat = v,
            MaterialParam::CoatRoughness(v) => material.coat_roughness = v,
            MaterialParam::Texture(slot, texture) => {
                material.textures.retain(|(s, _)| *s != slot);
                if let Some(id) = texture {
                    material.textures.push((slot, id));
                    material.textures.sort_by_key(|(s, _)| *s);
                }
            }
        }
    }

    /// Whether `other` sets the same parameter (a later override replaces an earlier one).
    pub fn same_param(&self, other: &MaterialParam) -> bool {
        match (self, other) {
            (MaterialParam::Texture(a, _), MaterialParam::Texture(b, _)) => a == b,
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }
}

fn vertex(position: Vec3, normal: Vec3) -> SceneVertex {
    SceneVertex {
        position: position.to_array(),
        normal: normal.normalize_or_zero().to_array(),
        tangent: DEFAULT_TANGENT,
        uv: [0.0; 2],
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
            let count = vertices.len() as u32;
            MeshData {
                name: mesh.name().to_owned(),
                vertices,
                // Unindexed triangle lists, drawn through the same indexed path.
                indices: (0..count).collect(),
                submeshes: vec![Submesh {
                    first_index: 0,
                    index_count: count,
                    material: MaterialId::DEFAULT,
                }],
                bounds: Sphere::new(Vec3::ZERO, radius),
                virtual_geometry: None,
                page_source: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use fe_asset::mesh::{Aabb, Indices, MeshSubmesh};

    use super::*;

    #[test]
    fn mesh_assets_convert_with_defaults_and_mapped_materials() {
        let positions = vec![[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]];
        let bounds = Aabb::of(positions.iter().copied()).unwrap();
        let asset = MeshAsset {
            guid: Guid::from_u128(1),
            name: "Tri".into(),
            bounds,
            vertex_count: 3,
            positions,
            normals: vec![[0.0, 0.0, 1.0]; 3],
            tangents: None,
            uv0: Some(vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]),
            uv1: None,
            colors: None,
            indices: Indices::U16(vec![0, 1, 2]),
            submeshes: vec![MeshSubmesh {
                slot: "S".into(),
                material: Guid::from_u128(9),
                first_index: 0,
                index_count: 3,
                bounds,
            }],
            virtual_geometry: None,
        };
        let mesh = MeshData::from_asset(&asset, |g| {
            assert_eq!(g, Guid::from_u128(9));
            MaterialId(4)
        });
        assert_eq!(mesh.indices, [0, 1, 2], "16-bit indices widen");
        assert_eq!(mesh.submeshes[0].material, MaterialId(4));
        assert_eq!(mesh.vertices[1].uv, [1.0, 0.0]);
        assert_eq!(mesh.vertices[1].tangent, DEFAULT_TANGENT);
        // The sphere is centred on the bounds and holds every vertex.
        assert_eq!(mesh.bounds.center, Vec3::new(1.0, 1.0, 0.0));
        assert!((mesh.bounds.radius - 2f32.sqrt()).abs() < 1e-6);
    }

    #[test]
    fn material_assets_convert_and_skip_missing_textures() {
        use fe_asset::material::{AlphaMode, MaterialTexture};
        let asset = MaterialAsset {
            guid: Guid::from_u128(1),
            name: "M".into(),
            base_color: [1.0, 0.5, 0.25, 1.0],
            metallic: 1.0,
            roughness: 0.25,
            emissive: [0.0; 3],
            shading: fe_asset::material::ShadingModel::Standard,
            coat: 0.0,
            coat_roughness: 0.1,
            alpha_mode: AlphaMode::Mask,
            alpha_cutoff: 0.5,
            double_sided: false,
            composed: None,
            textures: vec![
                MaterialTexture {
                    slot: TextureSlot::BaseColor,
                    texture: Guid::from_u128(2),
                    uv: 0,
                },
                MaterialTexture {
                    slot: TextureSlot::Normal,
                    texture: Guid::from_u128(3),
                    uv: 0,
                },
            ],
        };
        let m = MaterialData::from_asset(&asset, |g| {
            (g == Guid::from_u128(2)).then_some(TextureId(7))
        });
        assert_eq!(m.textures, [(TextureSlot::BaseColor, TextureId(7))]);
        assert_eq!((m.alpha_cutoff, m.specular), (0.5, 1.0));
        assert_eq!(MaterialData::default_material().specular, 0.0);
    }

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
            assert_eq!(mesh.indices.len(), mesh.vertices.len());
            let expected = match mesh.name.as_str() {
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
