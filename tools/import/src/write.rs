//! Writes an imported scene as intermediate assets and its import record.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use fe_asset::{AssetRef, Guid};
use fe_cook::bulk::BulkRef;
use fe_cook::hash::ContentHash;
use fe_cook::imported::{
    self, MATERIAL_EXTENSION, MATERIAL_FORMAT, MESH_EXTENSION, MESH_FORMAT, MaterialSource,
    MeshSource, SCENE_EXTENSION, SCENE_FORMAT, SceneNode, SceneSource, Submesh, TEXTURE_EXTENSION,
    TEXTURE_FORMAT, TextureBinding, TextureSettings, TextureSource,
};

use crate::model::ImportedScene;
use crate::record::{self, ImportRecord, RecordAsset};
use crate::{GuidSource, ImportError};

pub(crate) struct Target<'a> {
    pub content_dir: &'a Path,
    pub name: &'a str,
    pub reset_materials: bool,
    pub dry_run: bool,
}

/// What an import did.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub name: String,
    pub importer: String,
    /// Files written (new or changed), relative to `Content/`.
    pub written: Vec<String>,
    /// Files already up to date.
    pub unchanged: usize,
    /// Material files kept from an earlier import.
    pub kept: Vec<String>,
    /// Files of an earlier import this one no longer produces (deleted).
    pub removed: Vec<String>,
    /// One line per asset.
    pub summary: Vec<String>,
    pub warnings: Vec<String>,
    pub notes: Vec<String>,
    pub dry_run: bool,
}

/// `name` made safe for a file name.
fn sanitize(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "Unnamed".into()
    } else {
        clean
    }
}

/// Unique (case-insensitively, for Windows file systems) names within one folder.
#[derive(Default)]
struct Names(BTreeSet<String>);

impl Names {
    fn take(&mut self, name: &str) -> String {
        let base = sanitize(name);
        let mut candidate = base.clone();
        let mut n = 2;
        while !self.0.insert(candidate.to_ascii_lowercase()) {
            candidate = format!("{base}_{n}");
            n += 1;
        }
        candidate
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub(crate) fn write(
    target: &Target<'_>,
    scene: ImportedScene,
    old: Option<&ImportRecord>,
    mut record: ImportRecord,
    guids: &mut GuidSource,
) -> Result<ImportReport, ImportError> {
    let name = target.name;
    let leaf = file_name(name);
    let image_only = scene.nodes.is_empty() && scene.meshes.is_empty() && scene.textures.len() == 1;
    if !image_only && scene.nodes.is_empty() {
        return Err(ImportError::new("the source holds nothing to import"));
    }
    let mut report = ImportReport {
        name: name.to_owned(),
        importer: record.importer.clone(),
        warnings: scene.warnings,
        notes: scene.notes,
        dry_run: target.dry_run,
        ..ImportReport::default()
    };
    let mut guid_for = |key: &str| -> Result<Guid, ImportError> {
        match old.and_then(|o| o.assets.get(key)) {
            Some(asset) => Ok(asset.guid),
            None => guids.new_guid(),
        }
    };
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let exists = |rel: &str| target.content_dir.join(rel).is_file();

    // Textures.
    let mut texture_guids = Vec::new();
    let mut texture_names = Names::default();
    for t in &scene.textures {
        let (key, path) = if image_only {
            ("texture".to_owned(), name.to_owned())
        } else {
            let file = texture_names.take(&t.name);
            (format!("texture/{file}"), format!("{name}/Textures/{file}"))
        };
        let guid = guid_for(&key)?;
        let intermediate = format!("{path}.{TEXTURE_EXTENSION}");
        let sidecar = format!("{intermediate}.{}", t.info.container.extension());
        // Settings are the user's: keep them from the existing file.
        let kept_settings = old
            .and_then(|o| o.assets.get(&key))
            .and_then(|a| a.files.first())
            .and_then(|f| std::fs::read_to_string(target.content_dir.join(f)).ok())
            .and_then(|text| serde_json::from_str::<TextureSource>(&text).ok())
            .map(|s| s.settings);
        let mut settings = kept_settings.unwrap_or_else(|| TextureSettings::for_usage(t.usage));
        if record.settings.virtual_textures
            && fe_asset::texture::can_be_virtual(t.info.width, t.info.height)
        {
            settings.virtual_texture = true;
        }
        let source = TextureSource {
            format: TEXTURE_FORMAT.into(),
            schema_version: imported::SCHEMA_VERSION,
            guid,
            name: t.name.clone(),
            image: t.info,
            settings,
            bulk: vec![BulkRef {
                file: file_name(&sidecar).to_owned(),
                hash: ContentHash::of(&t.bytes),
            }],
        };
        source
            .validate()
            .map_err(|e| ImportError::new(format!("texture '{}': {e}", t.name)))?;
        let i = t.info;
        report.summary.push(format!(
            "texture {}: {}x{}, {} channel(s) of {} bits, {:?}{}",
            t.name,
            i.width,
            i.height,
            i.channels,
            i.bits,
            settings.usage,
            if settings.srgb { ", sRGB" } else { "" }
        ));
        record.assets.insert(
            key,
            RecordAsset {
                guid,
                files: vec![intermediate.clone(), sidecar.clone()],
            },
        );
        files.push((
            intermediate,
            imported::to_canonical_json(&source).into_bytes(),
        ));
        files.push((sidecar, t.bytes.clone()));
        texture_guids.push(guid);
    }

    // Materials (kept once written, unless reset).
    let mut material_guids = Vec::new();
    let mut material_names = Names::default();
    let mut kept_files = Vec::new();
    for m in &scene.materials {
        let key = format!("material/{}", m.name);
        let previous = old.and_then(|o| o.assets.get(&key));
        let file = material_names.take(&m.name);
        if let Some(previous) = previous
            && !target.reset_materials
            && previous.files.first().is_some_and(|f| exists(f))
        {
            report.kept.extend(previous.files.iter().cloned());
            kept_files.extend(previous.files.iter().cloned());
            record.assets.insert(key, previous.clone());
            material_guids.push(previous.guid);
            report.summary.push(format!(
                "material {}: kept from the earlier import (--reset-materials rewrites it)",
                m.name
            ));
            continue;
        }
        let guid = guid_for(&key)?;
        let intermediate = format!("{name}/Materials/{file}.{MATERIAL_EXTENSION}");
        let textures = m
            .textures
            .iter()
            .map(|(slot, (t, uv))| {
                (
                    *slot,
                    TextureBinding {
                        texture: AssetRef::new(texture_guids[*t]),
                        uv: *uv,
                    },
                )
            })
            .collect();
        let source = MaterialSource {
            format: MATERIAL_FORMAT.into(),
            schema_version: imported::SCHEMA_VERSION,
            guid,
            name: m.name.clone(),
            base_color: m.base_color.map(|v| v.clamp(0.0, 1.0)),
            metallic: m.metallic.clamp(0.0, 1.0),
            roughness: m.roughness.clamp(0.0, 1.0),
            emissive: m.emissive,
            shading: if m.unlit {
                imported::ShadingModel::Unlit
            } else {
                imported::ShadingModel::Standard
            },
            coat: 0.0,
            coat_roughness: imported::DEFAULT_COAT_ROUGHNESS,
            alpha_mode: m.alpha_mode,
            alpha_cutoff: m.alpha_cutoff.clamp(0.0, 1.0),
            double_sided: m.double_sided,
            textures,
            layers: Vec::new(),
            bake_size: None,
            bake_virtual: false,
            compose: Default::default(),
        };
        source
            .validate()
            .map_err(|e| ImportError::new(format!("material '{}': {e}", m.name)))?;
        let bound: Vec<String> = m
            .textures
            .iter()
            .map(|(slot, (t, _))| format!("{} <- {}", slot.name(), scene.textures[*t].origin))
            .collect();
        report.summary.push(format!(
            "material {}: {}",
            m.name,
            if bound.is_empty() {
                "no textures".to_owned()
            } else {
                bound.join(", ")
            }
        ));
        record.assets.insert(
            key,
            RecordAsset {
                guid,
                files: vec![intermediate.clone()],
            },
        );
        files.push((
            intermediate,
            imported::to_canonical_json(&source).into_bytes(),
        ));
        material_guids.push(guid);
    }

    // Meshes.
    let mut mesh_guids = Vec::new();
    let mut mesh_names = Names::default();
    let single = scene.meshes.len() == 1;
    for mesh in &scene.meshes {
        let key = format!("mesh/{}", mesh.name);
        let guid = guid_for(&key)?;
        let display = if single {
            leaf.to_owned()
        } else {
            mesh.name.clone()
        };
        let file = mesh_names.take(&display);
        let intermediate = format!("{name}/Meshes/{file}.{MESH_EXTENSION}");
        let sidecar = format!("{intermediate}.bulk");
        let (bytes, streams, index_offset) = mesh.data.encode();
        let count = |n: usize, what: &str| {
            u32::try_from(n).map_err(|_| ImportError::new(format!("too many {what}")))
        };
        let source = MeshSource {
            format: MESH_FORMAT.into(),
            schema_version: imported::SCHEMA_VERSION,
            guid,
            name: display.clone(),
            vertex_count: count(mesh.data.positions.len(), "vertices")?,
            index_count: count(mesh.data.indices.len(), "indices")?,
            bounds: mesh.data.bounds(),
            streams,
            index_offset,
            submeshes: mesh
                .submeshes
                .iter()
                .map(|s| Submesh {
                    slot: scene.materials[s.material].name.clone(),
                    material: AssetRef::new(material_guids[s.material]),
                    first_index: s.first_index,
                    index_count: s.index_count,
                })
                .collect(),
            virtual_geometry: record.settings.virtual_geometry,
            bulk: vec![BulkRef {
                file: file_name(&sidecar).to_owned(),
                hash: ContentHash::of(&bytes),
            }],
        };
        source
            .validate()
            .map_err(|e| ImportError::new(format!("mesh '{}': {e}", mesh.name)))?;
        let b = source.bounds;
        report.summary.push(format!(
            "mesh {display}: {} vertices, {} triangles, {} submesh(es), {:.3} x {:.3} x {:.3} m",
            source.vertex_count,
            source.index_count / 3,
            source.submeshes.len(),
            b.max[0] - b.min[0],
            b.max[1] - b.min[1],
            b.max[2] - b.min[2]
        ));
        record.assets.insert(
            key,
            RecordAsset {
                guid,
                files: vec![intermediate.clone(), sidecar.clone()],
            },
        );
        files.push((
            intermediate,
            imported::to_canonical_json(&source).into_bytes(),
        ));
        files.push((sidecar, bytes));
        mesh_guids.push(guid);
    }

    // Scene.
    if !image_only {
        let guid = guid_for("scene")?;
        let intermediate = format!("{name}.{SCENE_EXTENSION}");
        let source = SceneSource {
            format: SCENE_FORMAT.into(),
            schema_version: imported::SCHEMA_VERSION,
            guid,
            name: leaf.to_owned(),
            nodes: scene
                .nodes
                .iter()
                .map(|n| SceneNode {
                    name: n.name.clone(),
                    parent: n.parent.map(|p| u32::try_from(p).unwrap_or(u32::MAX)),
                    translation: n.translation,
                    rotation: n.rotation,
                    scale: n.scale,
                    mesh: n.mesh.map(|m| AssetRef::new(mesh_guids[m])),
                })
                .collect(),
        };
        source
            .validate()
            .map_err(|e| ImportError::new(format!("scene: {e}")))?;
        report
            .summary
            .push(format!("scene {leaf}: {} node(s)", source.nodes.len()));
        record.assets.insert(
            "scene".into(),
            RecordAsset {
                guid,
                files: vec![intermediate.clone()],
            },
        );
        files.push((
            intermediate,
            imported::to_canonical_json(&source).into_bytes(),
        ));
    }

    let record_file = format!("{name}.{}", record::EXTENSION);
    files.push((record_file.clone(), record.to_canonical_json().into_bytes()));

    // Never overwrite a file another import (or a person) owns.
    let owned: BTreeSet<&str> = old
        .iter()
        .flat_map(|o| o.assets.values().flat_map(|a| a.files.iter()))
        .map(String::as_str)
        .chain([record_file.as_str()])
        .collect();
    for (file, _) in &files {
        if exists(file) && !owned.contains(file.as_str()) {
            return Err(ImportError::new(format!(
                "Content/{file} exists and is not from this import; choose another name"
            )));
        }
    }
    let new_files: BTreeSet<&str> = files
        .iter()
        .map(|(f, _)| f.as_str())
        .chain(kept_files.iter().map(String::as_str))
        .collect();
    let stale: Vec<String> = owned
        .iter()
        .filter(|f| !new_files.contains(**f) && exists(f))
        .map(|f| (*f).to_owned())
        .collect();

    let mut by_name: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (file, bytes) in files {
        by_name.insert(file, bytes);
    }
    for (file, bytes) in &by_name {
        let path = target.content_dir.join(file);
        if std::fs::read(&path).is_ok_and(|current| current == *bytes) {
            report.unchanged += 1;
            continue;
        }
        if !target.dry_run {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| ImportError::new(format!("{}: {e}", parent.display())))?;
            }
            std::fs::write(&path, bytes)
                .map_err(|e| ImportError::new(format!("{}: {e}", path.display())))?;
        }
        report.written.push(file.clone());
    }
    for file in &stale {
        if !target.dry_run {
            let path = target.content_dir.join(file);
            std::fs::remove_file(&path)
                .map_err(|e| ImportError::new(format!("{}: {e}", path.display())))?;
        }
    }
    report.removed = stale;
    Ok(report)
}
