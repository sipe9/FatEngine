//! USD importer (`.usd`, `.usda`, `.usdc`, `.usdz`) on `openusd`, a Rust implementation of
//! USD (text, binary and package formats, the composition engine, UsdGeom and UsdShade).
//!
//! The import has two halves: [`read_stage`] walks the composed stage into a plain
//! [`StageData`] (in the stage's own conventions, normalized to Y up and metres), and
//! [`build`] turns that into the engine's scene, checking every index (it is input).
//!
//! - **Space:** the stage's `upAxis` and `metersPerUnit` are applied to geometry and to every
//!   local transform (`C·L·C⁻¹`), giving right-handed, Y up, metres, +Z front; the settings
//!   then apply with glTF's defaults (`up +y`, `forward +z`).
//! - **Composition:** sublayers, references, payloads, variants, inherits and specializes as
//!   openusd composes them; instance proxies are traversed (instanced meshes are shared by
//!   prototype); inactive and invisible prims are skipped.
//! - **Geometry:** normals and texture coordinates (`st`, else the first 2D texture-coordinate
//!   primvar) expanded to face corners whatever their interpolation; left-handed meshes
//!   rewound; polygons fan-triangulated; corners welded; one submesh per material; texture
//!   coordinates flipped (USD's origin is the bottom left).
//! - **Materials:** the `UsdPreviewSurface` bound for preview (else for all purposes), with
//!   `GeomSubset` bindings giving faces their own material: values and `UsdUVTexture` files,
//!   including textures packaged inside a `.usdz`. Opacity below 1 blends, `opacityThreshold`
//!   masks; a double-sided mesh makes its materials double-sided.
//! - **Inputs:** every layer of the stage is hashed into the record, so editing a sublayer or
//!   a referenced file triggers reimport.
//! - Skeletons, blend shapes and animation are not imported yet.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use fe_cook::imported::{AlphaMode, MeshData, TextureSlot};
use fe_math::glam::{DMat4, DQuat, DVec3};
use openusd::ar::{self, Resolver as _};
use openusd::usd::SchemaBase as _;
use openusd::{gf, sdf, tf, usd};
use openusd_schemas::geom::{
    self, GprimSchema, ImageableExt, Interpolation, MeshSchema, PointBasedExt, PointBasedSchema,
    SubsetSchema, XformQuery,
};
use openusd_schemas::shade::{self, Channel, MaterialBindingAPI};

use crate::geometry::{Basis, smooth_normals};
use crate::model::{
    ImportedMaterial, ImportedMesh, ImportedNode, ImportedScene, ImportedSubmesh,
    unique_name as unique,
};
use crate::settings::{Axis, ImportSettings, NormalsMode};
use crate::{ImportError, Importer, SourceReader, TextureTable, bindings};

/// The largest polygon accepted (corners).
const MAX_POLYGON: u32 = 4096;

#[derive(Debug)]
pub struct UsdImporter;

/// A texture a material uses.
#[derive(Debug, Clone, PartialEq)]
enum TextureSource {
    /// A file: resolved (absolute) or as authored.
    File(String),
    /// An entry of a `.usdz` package, read already.
    Packaged {
        origin: String,
        name: String,
        bytes: Vec<u8>,
    },
}

#[derive(Debug, Default)]
struct StageMaterial {
    name: String,
    base_color: Option<[f32; 3]>,
    emissive: Option<[f32; 3]>,
    metallic: Option<f32>,
    roughness: Option<f32>,
    opacity: Option<f32>,
    opacity_threshold: Option<f32>,
    textures: Vec<(TextureSlot, TextureSource)>,
}

#[derive(Debug, Default)]
struct StageMesh {
    name: String,
    /// Normalized space (Y up, metres).
    points: Vec<[f32; 3]>,
    face_counts: Vec<u32>,
    face_indices: Vec<u32>,
    /// One per face corner.
    normals: Option<Vec<[f32; 3]>>,
    /// One per face corner.
    uvs: Option<Vec<[f32; 2]>>,
    /// Per face: an index into [`StageData::materials`], or `None`.
    face_materials: Vec<Option<usize>>,
    double_sided: bool,
}

#[derive(Debug)]
struct StageNode {
    name: String,
    parent: Option<usize>,
    translation: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
    mesh: Option<usize>,
}

/// What the import needs of a stage, read out of openusd.
#[derive(Debug, Default)]
struct StageData {
    /// Files of the stage's layers.
    layers: Vec<String>,
    materials: Vec<StageMaterial>,
    meshes: Vec<StageMesh>,
    nodes: Vec<StageNode>,
    warnings: Vec<String>,
}

impl Importer for UsdImporter {
    fn id(&self) -> &'static str {
        "fe.usd"
    }

    /// 2: read with openusd (1 went through Python and `usd-core`).
    fn version(&self) -> u32 {
        2
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["usd", "usda", "usdc", "usdz"]
    }

    fn default_settings(&self) -> ImportSettings {
        ImportSettings {
            scale: 1.0,
            up: Axis::PosY,
            forward: Axis::PosZ,
            normals: NormalsMode::Import,
            discover_textures: true,
            textures: BTreeMap::new(),
            virtual_geometry: false,
            virtual_textures: false,
        }
    }

    fn import(
        &self,
        reader: &mut SourceReader,
        settings: &ImportSettings,
    ) -> Result<ImportedScene, ImportError> {
        let main = reader.main().to_owned();
        reader.read(&main)?;
        let path = reader.path_of(&main);
        // A parser bug must not take the tool down: malformed files are errors.
        let data = std::panic::catch_unwind(|| read_stage(&path))
            .map_err(|_| ImportError::new(format!("{main}: the USD reader failed on this file")))?
            .map_err(|e| ImportError::new(format!("{main}: {e}")))?;
        build(data, reader, settings)
    }
}

// ---------------------------------------------------------------------------------------------
// Reading the stage

type ReadResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// `path` without a Windows verbatim prefix (`\\?\C:\...`, as canonical paths come back), so
/// it compares with ordinary paths.
fn plain_path(path: &str) -> String {
    for prefix in [r"\\?\UNC\", "//?/UNC/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            return format!(r"\\{rest}");
        }
    }
    [r"\\?\", "//?/"]
        .iter()
        .find_map(|p| path.strip_prefix(p))
        .unwrap_or(path)
        .to_owned()
}

/// The last element of a prim path.
fn name_of(path: &sdf::Path) -> String {
    path.name().unwrap_or_default().to_owned()
}

/// The stage's conversion to Y up, metres (column vectors: `p' = C·p`).
struct Space {
    convert: DMat4,
    convert_inv: DMat4,
    /// The rotation part of `convert`.
    rotate: DMat4,
}

impl Space {
    fn new(z_up: bool, meters: f64) -> Space {
        // Z up → Y up: (x, y, z) → (x, z, −y), a −90° turn about X.
        let rotate = if z_up {
            DMat4::from_rotation_x(-std::f64::consts::FRAC_PI_2)
        } else {
            DMat4::IDENTITY
        };
        let convert = rotate * DMat4::from_scale(DVec3::splat(meters));
        Space {
            convert,
            convert_inv: convert.inverse(),
            rotate,
        }
    }

    fn point(&self, p: gf::Vec3f) -> [f32; 3] {
        let v = self.convert.transform_point3(DVec3::new(
            f64::from(p.x),
            f64::from(p.y),
            f64::from(p.z),
        ));
        [v.x as f32, v.y as f32, v.z as f32]
    }

    fn direction(&self, d: gf::Vec3f) -> [f32; 3] {
        let v = self.rotate.transform_vector3(DVec3::new(
            f64::from(d.x),
            f64::from(d.y),
            f64::from(d.z),
        ));
        [v.x as f32, v.y as f32, v.z as f32]
    }

    /// A local transform (openusd: row vectors, translation in the last row) in normalized
    /// space, as translation, rotation and scale.
    fn transform(&self, local: &gf::Mat4d) -> ([f32; 3], [f32; 4], [f32; 3]) {
        // Row-major row-vector data is the column-major layout of the column-vector matrix.
        let m = self.convert * DMat4::from_cols_array(&local.0) * self.convert_inv;
        let (s, r, t) = m.to_scale_rotation_translation();
        let r = if r.is_finite() {
            r.normalize()
        } else {
            DQuat::IDENTITY
        };
        (
            [t.x as f32, t.y as f32, t.z as f32],
            [r.x as f32, r.y as f32, r.z as f32, r.w as f32],
            [s.x as f32, s.y as f32, s.z as f32],
        )
    }
}

/// Expands a primvar's flattened values to one per face corner, or `None` if they do not fit.
fn per_corner<T: Copy>(
    values: &[T],
    interpolation: Interpolation,
    counts: &[u32],
    indices: &[u32],
) -> Option<Vec<T>> {
    match interpolation {
        Interpolation::Constant => values.first().map(|&v| vec![v; indices.len()]),
        Interpolation::Uniform if values.len() >= counts.len() => Some(
            counts
                .iter()
                .enumerate()
                .flat_map(|(face, &n)| std::iter::repeat_n(values[face], n as usize))
                .collect(),
        ),
        Interpolation::Vertex | Interpolation::Varying
            if indices.iter().all(|&i| (i as usize) < values.len()) =>
        {
            Some(indices.iter().map(|&i| values[i as usize]).collect())
        }
        Interpolation::FaceVarying if values.len() == indices.len() => Some(values.to_vec()),
        _ => None,
    }
}

struct Reader {
    stage: usd::Stage,
    space: Space,
    data: StageData,
    material_of: HashMap<String, Option<usize>>,
    mesh_of: HashMap<String, Option<usize>>,
    resolver: ar::DefaultResolver,
}

/// Reads the stage at `path`.
fn read_stage(path: &Path) -> ReadResult<StageData> {
    let path_str = path
        .to_str()
        .ok_or_else(|| "the path is not valid Unicode".to_owned())?;
    let stage = usd::Stage::builder()
        .schema_registry(openusd_schemas::schema_registry())
        .open(path_str)
        .map_err(err)?;
    let z_up = geom::stage_up_axis(&stage).map_err(err)? == geom::UpAxis::Z;
    let meters = geom::stage_meters_per_unit(&stage).map_err(err)?;
    let meters = if meters.is_finite() && meters > 0.0 {
        meters
    } else {
        1.0
    };
    let mut reader = Reader {
        stage,
        space: Space::new(z_up, meters),
        data: StageData::default(),
        material_of: HashMap::new(),
        mesh_of: HashMap::new(),
        resolver: ar::DefaultResolver::new(),
    };
    for diagnostic in reader.stage.composition_errors() {
        reader
            .data
            .warnings
            .push(format!("composition: {diagnostic:?}"));
    }
    let root = reader.stage.prim("/").map_err(err)?;
    reader.walk(&root, None)?;
    reader.data.layers = reader
        .stage
        .layer_identifiers()
        .into_iter()
        .filter(|l| !l.contains('[') && Path::new(l).is_file())
        .map(|l| plain_path(&l))
        .collect();
    Ok(reader.data)
}

impl Reader {
    /// Adds the transformable prims under `prim` as nodes, parents first.
    fn walk(&mut self, prim: &usd::Prim, parent: Option<usize>) -> ReadResult<()> {
        let children = prim
            .filtered_children(usd::PrimPredicate::DEFAULT_PROXIES)
            .map_err(err)?;
        for child in children {
            let Some(imageable) = geom::Imageable::from_prim(child.clone()).map_err(err)? else {
                continue;
            };
            if imageable.compute_visibility(None).map_err(err)? == geom::Visibility::Invisible {
                continue;
            }
            if geom::Xformable::from_prim(child.clone())
                .map_err(err)?
                .is_none()
            {
                // A scope: its children belong to the nearest transformable ancestor.
                self.walk(&child, parent)?;
                continue;
            }
            let local = XformQuery::for_prim(&child)
                .map_err(err)?
                .local_transform(None)
                .map_err(err)?;
            let (translation, rotation, scale) = self.space.transform(&local);
            let mesh = match geom::Mesh::from_prim(child.clone()).map_err(err)? {
                Some(mesh) => self.mesh(&child, &mesh)?,
                None => None,
            };
            let index = self.data.nodes.len();
            self.data.nodes.push(StageNode {
                name: name_of(child.path()),
                parent,
                translation,
                rotation,
                scale,
                mesh,
            });
            self.walk(&child, Some(index))?;
        }
        Ok(())
    }

    /// The material bound to `prim` (preview purpose, falling back to all purposes).
    fn bound(&mut self, prim: &usd::Prim) -> ReadResult<Option<usize>> {
        let binding = MaterialBindingAPI::from_prim_unchecked(prim.clone());
        match binding.bound_material("preview", true).map_err(err)? {
            Some(material) => self.material(material.path()),
            None => Ok(None),
        }
    }

    fn texture(&mut self, asset: &sdf::AssetPath) -> Option<TextureSource> {
        let resolved = asset.resolved_path().unwrap_or(&asset.authored_path);
        if !resolved.contains('[') {
            return Some(TextureSource::File(plain_path(resolved)));
        }
        // Inside a package: read the entry.
        let read = self
            .resolver
            .open_asset(&ar::ResolvedPath::new(resolved))
            .and_then(|mut a| a.read_all());
        match read {
            Ok(bytes) => {
                let inner = resolved
                    .rsplit_once('[')
                    .map_or(resolved, |(_, i)| i.trim_end_matches(']'));
                let file = inner.rsplit(['/', '\\']).next().unwrap_or(inner);
                let name = file.rsplit_once('.').map_or(file, |(s, _)| s).to_owned();
                Some(TextureSource::Packaged {
                    origin: format!("#usdz:{inner}"),
                    name,
                    bytes,
                })
            }
            Err(e) => {
                self.data.warnings.push(format!(
                    "texture '{}' in the package: {e}",
                    asset.authored_path
                ));
                None
            }
        }
    }

    fn material(&mut self, path: &sdf::Path) -> ReadResult<Option<usize>> {
        let key = path.as_str().to_owned();
        if let Some(&known) = self.material_of.get(&key) {
            return Ok(known);
        }
        let mut m = StageMaterial {
            name: name_of(path),
            ..StageMaterial::default()
        };
        match shade::read_preview_surface(&self.stage, path).map_err(err)? {
            Some(ps) => {
                let color = |v: &gf::Vec3f| [v.x, v.y, v.z];
                m.base_color = ps.diffuse_color.value().map(color);
                m.emissive = ps.emissive_color.value().map(color);
                m.metallic = ps.metallic.value().copied();
                m.roughness = ps.roughness.value().copied();
                m.opacity = ps.opacity.value().copied();
                m.opacity_threshold = ps.opacity_threshold.value().copied();
                let textures: [(TextureSlot, Option<&sdf::AssetPath>); 6] = [
                    (TextureSlot::BaseColor, ps.diffuse_color.texture()),
                    (TextureSlot::Emissive, ps.emissive_color.texture()),
                    (TextureSlot::Metallic, ps.metallic.texture()),
                    (TextureSlot::Roughness, ps.roughness.texture()),
                    (TextureSlot::Normal, ps.normal.texture()),
                    (TextureSlot::Occlusion, ps.occlusion.texture()),
                ];
                for (slot, asset) in textures {
                    if let Some(source) = asset.and_then(|a| self.texture(a)) {
                        m.textures.push((slot, source));
                    }
                }
                if matches!(ps.opacity, Channel::Texture(_)) {
                    self.data.warnings.push(format!(
                        "material '{key}': an opacity texture is not supported; opaque"
                    ));
                }
            }
            None => self.data.warnings.push(format!(
                "material '{key}' has no UsdPreviewSurface; imported as a neutral material"
            )),
        }
        let index = Some(self.data.materials.len());
        self.data.materials.push(m);
        self.material_of.insert(key, index);
        Ok(index)
    }

    fn mesh(&mut self, prim: &usd::Prim, mesh: &geom::Mesh) -> ReadResult<Option<usize>> {
        // Instance proxies share their prototype's mesh.
        let key = match prim.prim_in_prototype().map_err(err)? {
            Some(p) if prim.is_instance_proxy().map_err(err)? => p.path().as_str().to_owned(),
            _ => prim.path().as_str().to_owned(),
        };
        if let Some(&known) = self.mesh_of.get(&key) {
            return Ok(known);
        }
        let index = self.read_mesh(prim, mesh, &key)?;
        self.mesh_of.insert(key, index);
        Ok(index)
    }

    fn read_mesh(
        &mut self,
        prim: &usd::Prim,
        mesh: &geom::Mesh,
        key: &str,
    ) -> ReadResult<Option<usize>> {
        let points: Vec<gf::Vec3f> = mesh.points_attr().get().map_err(err)?.unwrap_or_default();
        let counts: Vec<i32> = mesh
            .face_vertex_counts_attr()
            .get()
            .map_err(err)?
            .unwrap_or_default();
        let indices: Vec<i32> = mesh
            .face_vertex_indices_attr()
            .get()
            .map_err(err)?
            .unwrap_or_default();
        if points.is_empty() || counts.is_empty() || indices.is_empty() {
            self.data
                .warnings
                .push(format!("mesh '{key}' has no polygons; skipped"));
            return Ok(None);
        }
        if counts.iter().any(|&c| c < 0) || indices.iter().any(|&i| i < 0) {
            self.data.warnings.push(format!(
                "mesh '{key}' has negative counts or indices; skipped"
            ));
            return Ok(None);
        }
        let counts: Vec<u32> = counts.into_iter().map(|c| c as u32).collect();
        let mut indices: Vec<u32> = indices.into_iter().map(|i| i as u32).collect();

        let primvars = geom::PrimvarsAPI::from_prim_unchecked(prim.clone());
        let mut normals = None;
        if let Ok(pv) = primvars.primvar("normals")
            && let Some(values) = pv.flattened::<Vec<gf::Vec3f>>(None).map_err(err)?
        {
            normals = per_corner(&values, pv.interpolation().map_err(err)?, &counts, &indices);
        } else if let Some(values) = mesh.normals_attr().get::<Vec<gf::Vec3f>>().map_err(err)? {
            let interpolation = mesh.normals_interpolation().map_err(err)?;
            normals = per_corner(&values, interpolation, &counts, &indices);
        }
        let normals = normals.map(|n| n.iter().map(|&v| self.space.direction(v)).collect());

        let mut uvs = None;
        let mut candidates = Vec::new();
        if let Ok(st) = primvars.primvar("st") {
            candidates.push(st);
        }
        candidates.extend(
            primvars
                .primvars_with_values()
                .map_err(err)?
                .into_iter()
                .filter(|p| {
                    p.primvar_name() != "st"
                        && p.attribute()
                            .type_name()
                            .is_ok_and(|t| t.is_some_and(|t| t.as_str().starts_with("texCoord2")))
                }),
        );
        for pv in candidates {
            if let Some(values) = pv.flattened::<Vec<gf::Vec2f>>(None).map_err(err)? {
                let interpolation = pv.interpolation().map_err(err)?;
                uvs = per_corner(&values, interpolation, &counts, &indices)
                    .map(|v| v.iter().map(|t| [t.x, t.y]).collect::<Vec<[f32; 2]>>());
                if uvs.is_some() {
                    break;
                }
            }
        }

        let orientation: Option<tf::Token> = mesh.orientation_attr().get().map_err(err)?;
        let mut normals: Option<Vec<[f32; 3]>> = normals;
        if orientation.as_deref() == Some("leftHanded") {
            // Reverse each face's corners (and their per-corner values).
            let mut order = Vec::with_capacity(indices.len());
            let mut start = 0usize;
            for &n in &counts {
                order.extend((start..start + n as usize).rev());
                start += n as usize;
            }
            if order.iter().all(|&i| i < indices.len()) {
                indices = order.iter().map(|&i| indices[i]).collect();
                normals = normals.map(|n| order.iter().map(|&i| n[i]).collect());
                uvs = uvs.map(|u| order.iter().map(|&i| u[i]).collect());
            }
        }

        let whole = self.bound(prim)?;
        let mut face_materials = vec![whole; counts.len()];
        let binding = MaterialBindingAPI::from_prim_unchecked(prim.clone());
        for subset in binding.subsets().map_err(err)? {
            let material = self.bound(subset.prim())?;
            let faces: Vec<i32> = subset
                .indices_attr()
                .get()
                .map_err(err)?
                .unwrap_or_default();
            for face in faces {
                if let Some(slot) = usize::try_from(face)
                    .ok()
                    .and_then(|f| face_materials.get_mut(f))
                {
                    *slot = material;
                }
            }
        }

        let index = self.data.meshes.len();
        self.data.meshes.push(StageMesh {
            name: name_of(prim.path()),
            points: points.iter().map(|&p| self.space.point(p)).collect(),
            face_counts: counts,
            face_indices: indices,
            normals,
            uvs,
            face_materials,
            double_sided: mesh
                .double_sided_attr()
                .get()
                .map_err(err)?
                .unwrap_or(false),
        });
        Ok(Some(index))
    }
}

// ---------------------------------------------------------------------------------------------
// Building the scene

/// The scene of a read stage. Every index in it is checked: it is input.
fn build(
    doc: StageData,
    reader: &mut SourceReader,
    settings: &ImportSettings,
) -> Result<ImportedScene, ImportError> {
    let basis = Basis::new(settings.up, settings.forward, settings.scale)?;
    let mut scene = ImportedScene {
        warnings: doc.warnings,
        ..ImportedScene::default()
    };
    let mut table = TextureTable::default();

    let mut names = BTreeMap::new();
    for material in doc.materials {
        let name = unique(&mut names, &material.name);
        let mut m = ImportedMaterial::named(&name);
        if let Some([r, g, b]) = material.base_color {
            m.base_color = [r, g, b, 1.0];
        }
        if let Some(e) = material.emissive {
            m.emissive = e;
        }
        if let Some(v) = material.metallic {
            m.metallic = v.clamp(0.0, 1.0);
        }
        if let Some(v) = material.roughness {
            m.roughness = v.clamp(0.0, 1.0);
        }
        let threshold = material.opacity_threshold.unwrap_or(0.0);
        if threshold > 0.0 {
            m.alpha_mode = AlphaMode::Mask;
            m.alpha_cutoff = threshold.clamp(0.0, 1.0);
        } else if let Some(opacity) = material.opacity.filter(|o| *o < 1.0) {
            m.base_color[3] = opacity.clamp(0.0, 1.0);
            m.alpha_mode = AlphaMode::Blend;
        }
        for (slot, source) in material.textures {
            let texture = match source {
                TextureSource::File(file) => match reader.resolve(&file, "") {
                    Some(key) => table.load_file(&mut scene, reader, &key, slot)?,
                    None => {
                        scene.warnings.push(format!(
                            "material '{name}': {} texture '{file}' not found; the slot is \
                             left to texture discovery",
                            slot.name()
                        ));
                        continue;
                    }
                },
                TextureSource::Packaged {
                    origin,
                    name: texture_name,
                    bytes,
                } => table.add_embedded(&mut scene, &origin, &texture_name, bytes, slot)?,
            };
            m.textures.insert(slot, (texture, 0));
        }
        scene.materials.push(m);
    }
    let material_count = scene.materials.len();
    let mut default_material = None;

    let mut mesh_of: HashMap<usize, usize> = HashMap::new();
    let mut mesh_names = BTreeMap::new();
    let mut double_sided = vec![false; material_count];
    for (source_index, mesh) in doc.meshes.iter().enumerate() {
        let name = unique(&mut mesh_names, &mesh.name);
        let corners = mesh.face_indices.len();
        let counted: u64 = mesh.face_counts.iter().map(|&c| u64::from(c)).sum();
        let fits = |len: usize| len == corners;
        if counted != corners as u64
            || mesh
                .face_indices
                .iter()
                .any(|&i| i as usize >= mesh.points.len())
            || mesh.normals.as_ref().is_some_and(|n| !fits(n.len()))
            || mesh.uvs.as_ref().is_some_and(|u| !fits(u.len()))
        {
            scene
                .warnings
                .push(format!("mesh '{name}' has inconsistent topology; skipped"));
            continue;
        }
        let mut data = MeshData {
            uv0: mesh.uvs.as_ref().map(|_| Vec::new()),
            ..MeshData::default()
        };
        let mut welded: HashMap<[u32; 8], u32> = HashMap::new();
        let mut buckets: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
        let mut start = 0usize;
        let mut skipped_faces = 0usize;
        for (face, &count) in mesh.face_counts.iter().enumerate() {
            let first = start;
            start += count as usize;
            if !(3..=MAX_POLYGON).contains(&count) {
                skipped_faces += 1;
                continue;
            }
            let material = match mesh
                .face_materials
                .get(face)
                .copied()
                .flatten()
                .filter(|&m| m < material_count)
            {
                Some(m) => m,
                None => *default_material.get_or_insert_with(|| {
                    let n = unique(&mut names, "Default");
                    scene.materials.push(ImportedMaterial::named(&n));
                    double_sided.push(false);
                    scene.materials.len() - 1
                }),
            };
            if mesh.double_sided {
                double_sided[material] = true;
            }
            for k in 1..count as usize - 1 {
                for corner in [first, first + k, first + k + 1] {
                    let p = basis.point(mesh.points[mesh.face_indices[corner] as usize]);
                    let n = mesh
                        .normals
                        .as_ref()
                        .map_or([0.0; 3], |n| basis.direction(n[corner]));
                    let uv = mesh
                        .uvs
                        .as_ref()
                        .map_or([0.0; 2], |u| [u[corner][0], 1.0 - u[corner][1]]);
                    let key = [p[0], p[1], p[2], n[0], n[1], n[2], uv[0], uv[1]].map(f32::to_bits);
                    let index = *welded.entry(key).or_insert_with(|| {
                        data.positions.push(p);
                        data.normals.push(n);
                        if let Some(uvs) = &mut data.uv0 {
                            uvs.push(uv);
                        }
                        (data.positions.len() - 1) as u32
                    });
                    buckets.entry(material).or_default().push(index);
                }
            }
        }
        if skipped_faces > 0 {
            scene.warnings.push(format!(
                "mesh '{name}': {skipped_faces} faces with fewer than 3 or more than \
                 {MAX_POLYGON} corners skipped"
            ));
        }
        let mut submeshes = Vec::new();
        for (material, indices) in buckets {
            submeshes.push(ImportedSubmesh {
                material,
                first_index: data.indices.len() as u32,
                index_count: indices.len() as u32,
            });
            data.indices.extend(indices);
        }
        if data.indices.is_empty() {
            scene
                .warnings
                .push(format!("mesh '{name}' has no polygons; skipped"));
            continue;
        }
        if settings.normals == NormalsMode::Generate || mesh.normals.is_none() {
            data.normals = smooth_normals(&data.positions, &data.indices);
        }
        mesh_of.insert(source_index, scene.meshes.len());
        scene.meshes.push(ImportedMesh {
            name,
            data,
            submeshes,
        });
    }
    for (material, two_sided) in scene.materials.iter_mut().zip(double_sided) {
        material.double_sided |= two_sided;
    }

    let mut node_names = BTreeMap::new();
    for (index, node) in doc.nodes.iter().enumerate() {
        if node.parent.is_some_and(|p| p >= index) {
            return Err(ImportError::new(format!(
                "node {index} ('{}') comes before its parent",
                node.name
            )));
        }
        let (translation, rotation, scale) =
            basis.transform(node.translation, node.rotation, node.scale);
        scene.nodes.push(ImportedNode {
            name: unique(&mut node_names, &node.name),
            parent: node.parent,
            translation,
            rotation,
            scale,
            mesh: node.mesh.and_then(|m| mesh_of.get(&m).copied()),
        });
    }

    // Hash every other layer of the stage (sublayers, references) into the record.
    for layer in &doc.layers {
        if let Some(key) = reader.resolve(layer, "")
            && !reader.inputs.contains_key(&key)
        {
            reader.read(&key)?;
        }
    }
    bindings::finish_materials(&mut scene, settings, reader, &mut table)?;
    Ok(scene)
}
