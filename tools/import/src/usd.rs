//! USD importer (`.usd`, `.usda`, `.usdc`, `.usdz`) through Pixar's USD in Python.
//!
//! There is no maintained USD reader for Rust, and USD is defined by its reference library
//! (composition, layers, schemas). So the import runs `fetools.usd_export` (tools/py, with the
//! `usd-core` package), which opens the stage and writes an **interchange** JSON document, and
//! builds the scene from that here. Records, GUIDs and reimport work as for every format.
//!
//! - **Converter:** `FE_USD_PYTHON` names the Python to run it with (`fe import` sets its own);
//!   otherwise the engine's `tools/py/.venv` Python, else `uv run`.
//! - **Space:** the interchange is right-handed, Y up, metres, +Z front (the converter applies
//!   the stage's `upAxis` and `metersPerUnit`), so the settings default to glTF's.
//! - **Geometry:** polygons fan-triangulated; per-corner normals and texture coordinates
//!   welded; one submesh per material; texture coordinates flipped (USD's origin is the
//!   bottom left).
//! - **Materials:** `UsdPreviewSurface` values and textures; opacity below 1 blends, or
//!   masks when `opacityThreshold` is set. A double-sided mesh makes its materials
//!   double-sided.
//! - **Inputs:** every layer and asset the stage depends on is hashed into the record, so
//!   editing a sublayer or a referenced file triggers reimport.
//! - Skeletons, blend shapes, animation and `.usdz`-packaged textures are not imported yet.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use fe_cook::imported::{AlphaMode, MeshData, TextureSlot};
use serde::Deserialize;

use crate::geometry::{Basis, smooth_normals};
use crate::model::{
    ImportedMaterial, ImportedMesh, ImportedNode, ImportedScene, ImportedSubmesh,
    unique_name as unique,
};
use crate::settings::{Axis, ImportSettings, NormalsMode};
use crate::{ImportError, Importer, SourceReader, TextureTable, bindings};

/// The interchange format the converter writes.
pub const FORMAT: &str = "fe.usd-interchange";
/// The interchange version this importer reads.
pub const VERSION: u32 = 1;
/// The largest polygon accepted (corners).
const MAX_POLYGON: u32 = 4096;

#[derive(Debug)]
pub struct UsdImporter;

#[derive(Debug, Deserialize)]
struct Interchange {
    format: String,
    version: u32,
    #[serde(default)]
    layers: Vec<String>,
    #[serde(default)]
    materials: Vec<UsdMaterial>,
    #[serde(default)]
    meshes: Vec<UsdMesh>,
    #[serde(default)]
    nodes: Vec<UsdNode>,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct UsdMaterial {
    name: String,
    base_color: Option<[f32; 3]>,
    emissive: Option<[f32; 3]>,
    metallic: Option<f32>,
    roughness: Option<f32>,
    opacity: Option<f32>,
    #[serde(rename = "opacityThreshold")]
    opacity_threshold: Option<f32>,
    #[serde(default)]
    textures: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct UsdMesh {
    name: String,
    points: Vec<[f32; 3]>,
    face_counts: Vec<u32>,
    face_indices: Vec<u32>,
    normals: Option<Vec<[f32; 3]>>,
    uvs: Option<Vec<[f32; 2]>>,
    #[serde(default)]
    face_materials: Vec<i64>,
    #[serde(default)]
    double_sided: bool,
}

#[derive(Debug, Deserialize)]
struct UsdNode {
    name: String,
    parent: Option<usize>,
    translation: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
    mesh: Option<usize>,
}

fn slot_named(name: &str) -> Option<TextureSlot> {
    Some(match name {
        "base_color" => TextureSlot::BaseColor,
        "roughness" => TextureSlot::Roughness,
        "metallic" => TextureSlot::Metallic,
        "emissive" => TextureSlot::Emissive,
        "normal" => TextureSlot::Normal,
        "occlusion" => TextureSlot::Occlusion,
        _ => return None,
    })
}

impl Importer for UsdImporter {
    fn id(&self) -> &'static str {
        "fe.usd"
    }

    fn version(&self) -> u32 {
        1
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
        }
    }

    fn import(
        &self,
        reader: &mut SourceReader,
        settings: &ImportSettings,
    ) -> Result<ImportedScene, ImportError> {
        let main = reader.main().to_owned();
        reader.read(&main)?;
        let json = convert(&reader.path_of(&main))?;
        build(&json, reader, settings)
    }
}

/// Imports an interchange document (the converter's output) at `path` with default settings:
/// the importer without Python, for tests and fuzzing.
pub fn import_interchange(path: &Path) -> Result<ImportedScene, ImportError> {
    let mut reader = SourceReader::new(path)?;
    let main = reader.main().to_owned();
    let json = reader.read(&main)?;
    build(&json, &mut reader, &UsdImporter.default_settings())
}

/// The command that runs the converter.
fn converter() -> Command {
    let module = ["-m", "fetools.usd_export"];
    if let Some(python) = std::env::var_os("FE_USD_PYTHON") {
        let mut c = Command::new(python);
        c.args(module);
        return c;
    }
    let py = Path::new(env!("CARGO_MANIFEST_DIR")).join("../py");
    for venv in [".venv/Scripts/python.exe", ".venv/bin/python"] {
        let python = py.join(venv);
        if python.is_file() {
            let mut c = Command::new(python);
            c.args(module);
            return c;
        }
    }
    let mut c = Command::new("uv");
    c.args(["run", "--quiet", "--project"])
        .arg(&py)
        .arg("python")
        .args(module);
    c
}

/// Runs the converter on `source`; its interchange JSON.
fn convert(source: &Path) -> Result<Vec<u8>, ImportError> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let out: PathBuf = std::env::temp_dir().join(format!(
        "fe-usd-{}-{}.json",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut command = converter();
    command.arg(source).arg(&out);
    let result = command.output().map_err(|e| {
        ImportError::new(format!(
            "running the USD converter ({command:?}) failed: {e}; set FE_USD_PYTHON to a Python \
             with fetools and usd-core"
        ))
    });
    let json = std::fs::read(&out);
    let _ = std::fs::remove_file(&out);
    let output = result?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(8).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        return Err(ImportError::new(format!(
            "USD converter failed ({}): {}",
            output.status,
            tail.join("\n")
        )));
    }
    json.map_err(|e| ImportError::new(format!("USD converter wrote no output: {e}")))
}

/// The scene of an interchange document. Every index in it is checked: it is input.
fn build(
    json: &[u8],
    reader: &mut SourceReader,
    settings: &ImportSettings,
) -> Result<ImportedScene, ImportError> {
    let doc: Interchange = serde_json::from_slice(json)
        .map_err(|e| ImportError::new(format!("USD interchange: {e}")))?;
    if doc.format != FORMAT || doc.version != VERSION {
        return Err(ImportError::new(format!(
            "USD interchange is '{}' version {}, expected '{FORMAT}' version {VERSION} \
             (tools/py and fe-import out of step?)",
            doc.format, doc.version
        )));
    }
    let basis = Basis::new(settings.up, settings.forward, settings.scale)?;
    let mut scene = ImportedScene {
        warnings: doc.warnings.clone(),
        ..ImportedScene::default()
    };
    let mut table = TextureTable::default();

    let mut names = BTreeMap::new();
    for material in &doc.materials {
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
        for (slot_name, file) in &material.textures {
            let Some(slot) = slot_named(slot_name) else {
                scene.warnings.push(format!(
                    "material '{name}': unknown texture slot '{slot_name}'"
                ));
                continue;
            };
            match reader.resolve(file, "") {
                Some(key) => {
                    let t = table.load_file(&mut scene, reader, &key, slot)?;
                    m.textures.insert(slot, (t, 0));
                }
                None => scene.warnings.push(format!(
                    "material '{name}': {} texture '{file}' not found; the slot is left to \
                     texture discovery",
                    slot.name()
                )),
            }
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
                .and_then(|&m| usize::try_from(m).ok())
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
                "USD interchange: node {index} ('{}') comes before its parent",
                node.name
            )));
        }
        let rotation = fe_math::Quat::from_array(node.rotation);
        let rotation = if rotation.length_squared() > 1e-12 {
            rotation.normalize().to_array()
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        let (translation, rotation, scale) =
            basis.transform(node.translation, rotation, node.scale);
        scene.nodes.push(ImportedNode {
            name: unique(&mut node_names, &node.name),
            parent: node.parent,
            translation,
            rotation,
            scale,
            mesh: node.mesh.and_then(|m| mesh_of.get(&m).copied()),
        });
    }

    // Hash every other file the stage depends on (sublayers, references) into the record.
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
