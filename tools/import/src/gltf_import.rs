//! glTF 2.0 importer (`.gltf` with external or embedded buffers, `.glb`).
//!
//! - Every glTF mesh becomes one mesh, its triangle primitives submeshes.
//! - The default scene's node hierarchy becomes the scene; meshes used by several nodes are
//!   imported once.
//! - glTF is Y up, metres, and assets face +Z: the default `forward` is `+z`, so imported
//!   assets face the engine's −Z. glTF texture coordinates already start at the top left.
//! - Materials map directly (metallic-roughness); images are imported as textures.
//! - Skins, morph targets and animations are not imported yet (a warning says so).

use std::collections::{BTreeMap, HashMap};

use base64::Engine as _;
use fe_cook::imported::{AlphaMode, MeshData, TextureSlot};
use gltf::mesh::Mode;

use crate::geometry::{Basis, smooth_normals};
use crate::model::{
    ImportedMaterial, ImportedMesh, ImportedNode, ImportedScene, ImportedSubmesh,
    unique_name as unique,
};
use crate::settings::{Axis, ImportSettings, NormalsMode};
use crate::{ImportError, Importer, SourceReader, TextureTable, bindings};

#[derive(Debug)]
pub struct GltfImporter;

impl Importer for GltfImporter {
    fn id(&self) -> &'static str {
        "fe.gltf"
    }

    fn version(&self) -> u32 {
        1
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["gltf", "glb"]
    }

    fn default_settings(&self) -> ImportSettings {
        ImportSettings {
            scale: 1.0,
            up: Axis::PosY,
            forward: Axis::PosZ,
            normals: NormalsMode::Import,
            discover_textures: false,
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
        // The `gltf` crate panics on some malformed files (found by fe_fuzz: an accessor
        // index its validation does not bounds-check, an image with neither a URI nor a
        // buffer view). A malformed source must be an import error, never a crashed tool.
        let main = reader.main().to_owned();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            import_gltf(reader, settings)
        }))
        .unwrap_or_else(|payload| {
            let reason = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            Err(ImportError::new(format!(
                "{main}: malformed glTF (the glTF parser failed: {reason})"
            )))
        })
    }
}

fn import_gltf(
    reader: &mut SourceReader,
    settings: &ImportSettings,
) -> Result<ImportedScene, ImportError> {
    {
        let main = reader.main().to_owned();
        let bytes = reader.read(&main)?;
        let gltf =
            gltf::Gltf::from_slice(&bytes).map_err(|e| ImportError::new(format!("{main}: {e}")))?;
        // `Image::source` panics on an image with neither a URI nor a buffer view.
        if let Some(i) = gltf
            .document
            .as_json()
            .images
            .iter()
            .position(|img| img.uri.is_none() && img.buffer_view.is_none())
        {
            return Err(ImportError::new(format!(
                "{main}: image {i} has neither a URI nor a buffer view"
            )));
        }
        let basis = Basis::new(settings.up, settings.forward, settings.scale)?;
        let doc = &gltf.document;
        let mut scene = ImportedScene::default();
        let base_dir = main.rsplit_once('/').map_or("", |(d, _)| d).to_owned();

        if let Some(ext) = doc.extensions_required().next() {
            return Err(ImportError::new(format!(
                "{main}: requires the unsupported extension {ext}"
            )));
        }
        let unsupported = [
            (doc.skins().len(), "skins"),
            (doc.animations().len(), "animations"),
        ];
        for (count, what) in unsupported {
            if count > 0 {
                scene
                    .warnings
                    .push(format!("{count} {what} not imported (not supported yet)"));
            }
        }

        let mut buffers = Vec::new();
        for buffer in doc.buffers() {
            buffers.push(match buffer.source() {
                gltf::buffer::Source::Bin => gltf
                    .blob
                    .clone()
                    .ok_or_else(|| ImportError::new(format!("{main}: no binary chunk")))?,
                gltf::buffer::Source::Uri(uri) => load_uri(reader, &base_dir, uri)?,
            });
        }

        // Materials, with a default for primitives that have none.
        let mut table = TextureTable::default();
        let mut used_names = BTreeMap::new();
        for material in doc.materials() {
            let fallback = format!("Material{}", material.index().unwrap_or(0));
            let name = unique(&mut used_names, material.name().unwrap_or(&fallback));
            let pbr = material.pbr_metallic_roughness();
            let mut m = ImportedMaterial::named(&name);
            m.base_color = pbr.base_color_factor();
            m.metallic = pbr.metallic_factor();
            m.roughness = pbr.roughness_factor();
            // KHR_materials_emissive_strength scales the factor past glTF's limit of 1 (lights).
            let strength = material.emissive_strength().unwrap_or(1.0);
            m.emissive = material.emissive_factor().map(|c| c * strength);
            m.alpha_mode = match material.alpha_mode() {
                gltf::material::AlphaMode::Opaque => AlphaMode::Opaque,
                gltf::material::AlphaMode::Mask => AlphaMode::Mask,
                gltf::material::AlphaMode::Blend => AlphaMode::Blend,
            };
            m.alpha_cutoff = material.alpha_cutoff().unwrap_or(0.5);
            m.double_sided = material.double_sided();
            m.unlit = material.unlit();
            let mut bind = |slot, texture: gltf::Texture<'_>, uv: u32| -> Result<(), ImportError> {
                let t = load_image(
                    &mut table,
                    &mut scene,
                    reader,
                    &buffers,
                    &base_dir,
                    texture.source(),
                    slot,
                )?;
                m.textures.insert(slot, (t, uv.min(1)));
                Ok(())
            };
            if let Some(info) = pbr.base_color_texture() {
                bind(TextureSlot::BaseColor, info.texture(), info.tex_coord())?;
            }
            if let Some(info) = pbr.metallic_roughness_texture() {
                bind(
                    TextureSlot::MetallicRoughness,
                    info.texture(),
                    info.tex_coord(),
                )?;
            }
            if let Some(info) = material.normal_texture() {
                bind(TextureSlot::Normal, info.texture(), info.tex_coord())?;
            }
            if let Some(info) = material.occlusion_texture() {
                bind(TextureSlot::Occlusion, info.texture(), info.tex_coord())?;
            }
            if let Some(info) = material.emissive_texture() {
                bind(TextureSlot::Emissive, info.texture(), info.tex_coord())?;
            }
            scene.materials.push(m);
        }
        let mut default_material = None;

        let mut mesh_of = HashMap::new();
        let mut mesh_names = BTreeMap::new();
        for mesh in doc.meshes() {
            let fallback = format!("Mesh{}", mesh.index());
            let name = unique(&mut mesh_names, mesh.name().unwrap_or(&fallback));
            let mut data = MeshData::default();
            let mut parts = Vec::new();
            for primitive in mesh.primitives() {
                if primitive.mode() != Mode::Triangles {
                    scene.warnings.push(format!(
                        "mesh '{name}': a {:?} primitive skipped (only triangle lists)",
                        primitive.mode()
                    ));
                    continue;
                }
                let material = match primitive.material().index() {
                    Some(i) => i,
                    None => *default_material.get_or_insert_with(|| {
                        let unique_name = unique(&mut used_names, "Default");
                        scene.materials.push(ImportedMaterial::named(&unique_name));
                        scene.materials.len() - 1
                    }),
                };
                let part = read_primitive(&primitive, &buffers, &basis, settings.normals)
                    .map_err(|e| ImportError::new(format!("mesh '{name}': {e}")))?;
                parts.push((material, part));
            }
            if parts.is_empty() {
                scene
                    .warnings
                    .push(format!("mesh '{name}' has no triangles; skipped"));
                continue;
            }
            let submeshes = merge(&mut data, parts, &name, &mut scene.warnings);
            mesh_of.insert(mesh.index(), scene.meshes.len());
            scene.meshes.push(ImportedMesh {
                name,
                data,
                submeshes,
            });
        }

        let roots: Vec<gltf::Node<'_>> = match doc.default_scene().or_else(|| doc.scenes().next()) {
            Some(s) => s.nodes().collect(),
            None => Vec::new(),
        };
        let mut node_names = BTreeMap::new();
        let mut stack: Vec<(gltf::Node<'_>, Option<usize>)> =
            roots.into_iter().rev().map(|n| (n, None)).collect();
        while let Some((node, parent)) = stack.pop() {
            let fallback = format!("Node{}", node.index());
            let name = unique(&mut node_names, node.name().unwrap_or(&fallback));
            let (t, r, s) = node.transform().decomposed();
            let (translation, rotation, scale) = basis.transform(t, r, s);
            let index = scene.nodes.len();
            scene.nodes.push(ImportedNode {
                name,
                parent,
                translation,
                rotation,
                scale,
                mesh: node.mesh().and_then(|m| mesh_of.get(&m.index()).copied()),
            });
            let children: Vec<_> = node.children().collect();
            stack.extend(children.into_iter().rev().map(|c| (c, Some(index))));
        }
        if scene.nodes.is_empty() {
            // No scene: place every mesh at the origin.
            for (i, mesh) in scene.meshes.iter().enumerate() {
                scene.nodes.push(ImportedNode {
                    name: mesh.name.clone(),
                    parent: None,
                    translation: [0.0; 3],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0; 3],
                    mesh: Some(i),
                });
            }
        }
        bindings::finish_materials(&mut scene, settings, reader, &mut table)?;
        Ok(scene)
    }
}

/// Percent-decodes a relative glTF URI.
fn decode_uri(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(v) = u8::from_str_radix(&uri[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn load_uri(reader: &mut SourceReader, base_dir: &str, uri: &str) -> Result<Vec<u8>, ImportError> {
    if let Some(data) = uri.strip_prefix("data:") {
        let (_, payload) = data
            .split_once(";base64,")
            .ok_or_else(|| ImportError::new("only base64 data URIs are supported"))?;
        return base64::engine::general_purpose::STANDARD
            .decode(payload)
            .map_err(|e| ImportError::new(format!("bad base64 data URI: {e}")));
    }
    let path = decode_uri(uri);
    let key = reader
        .resolve(&path, base_dir)
        .ok_or_else(|| ImportError::new(format!("'{path}' not found")))?;
    reader.read(&key)
}

fn load_image(
    table: &mut TextureTable,
    scene: &mut ImportedScene,
    reader: &mut SourceReader,
    buffers: &[Vec<u8>],
    base_dir: &str,
    image: gltf::Image<'_>,
    slot: TextureSlot,
) -> Result<usize, ImportError> {
    let fallback = format!("image{}", image.index());
    match image.source() {
        gltf::image::Source::Uri { uri, .. } if !uri.starts_with("data:") => {
            let path = decode_uri(uri);
            let key = reader
                .resolve(&path, base_dir)
                .ok_or_else(|| ImportError::new(format!("image '{path}' not found")))?;
            table.load_file(scene, reader, &key, slot)
        }
        gltf::image::Source::Uri { uri, .. } => {
            let bytes = load_uri(reader, base_dir, uri)?;
            let name = image.name().unwrap_or(&fallback).to_owned();
            table.add_embedded(
                scene,
                &format!("#image{}", image.index()),
                &name,
                bytes,
                slot,
            )
        }
        gltf::image::Source::View { view, .. } => {
            let buffer = &buffers[view.buffer().index()];
            let bytes = buffer
                .get(view.offset()..view.offset() + view.length())
                .ok_or_else(|| ImportError::new("image buffer view out of range"))?
                .to_vec();
            let name = image.name().unwrap_or(&fallback).to_owned();
            table.add_embedded(
                scene,
                &format!("#image{}", image.index()),
                &name,
                bytes,
                slot,
            )
        }
    }
}

fn read_primitive(
    primitive: &gltf::Primitive<'_>,
    buffers: &[Vec<u8>],
    basis: &Basis,
    normals_mode: NormalsMode,
) -> Result<MeshData, String> {
    let reader = primitive.reader(|b| buffers.get(b.index()).map(Vec::as_slice));
    let positions: Vec<[f32; 3]> = reader
        .read_positions()
        .ok_or("a primitive has no positions")?
        .map(|p| basis.point(p))
        .collect();
    let count = positions.len();
    let indices: Vec<u32> = match reader.read_indices() {
        Some(i) => i.into_u32().collect(),
        None => (0..u32::try_from(count).map_err(|_| "too many vertices")?).collect(),
    };
    if !indices.len().is_multiple_of(3) {
        return Err("index count is not a multiple of 3".into());
    }
    if indices.iter().any(|i| *i as usize >= count) {
        return Err("an index is out of range".into());
    }
    let normals = match reader.read_normals() {
        Some(n) if normals_mode == NormalsMode::Import => n.map(|n| basis.direction(n)).collect(),
        _ => smooth_normals(&positions, &indices),
    };
    let check = |len: usize, what: &str| {
        if len == count {
            Ok(())
        } else {
            Err(format!("{what} count differs from the position count"))
        }
    };
    check(normals.len(), "normal")?;
    let tangents = reader
        .read_tangents()
        .map(|t| t.map(|t| basis.tangent(t)).collect::<Vec<_>>());
    let uv0 = reader
        .read_tex_coords(0)
        .map(|t| t.into_f32().collect::<Vec<_>>());
    let uv1 = reader
        .read_tex_coords(1)
        .map(|t| t.into_f32().collect::<Vec<_>>());
    let colors = reader
        .read_colors(0)
        .map(|c| c.into_rgba_f32().collect::<Vec<_>>());
    for (len, what) in [
        (tangents.as_ref().map(Vec::len), "tangent"),
        (uv0.as_ref().map(Vec::len), "uv0"),
        (uv1.as_ref().map(Vec::len), "uv1"),
        (colors.as_ref().map(Vec::len), "color"),
    ] {
        if let Some(len) = len {
            check(len, what)?;
        }
    }
    Ok(MeshData {
        positions,
        normals,
        tangents,
        uv0,
        uv1,
        colors,
        indices,
    })
}

/// Concatenates primitives into one vertex/index buffer. An attribute only some primitives
/// have is filled with defaults for the others (tangents are dropped instead: the mesh
/// processor generates them).
fn merge(
    data: &mut MeshData,
    parts: Vec<(usize, MeshData)>,
    name: &str,
    warnings: &mut Vec<String>,
) -> Vec<ImportedSubmesh> {
    let all = |f: fn(&MeshData) -> bool| parts.iter().all(|(_, p)| f(p));
    let any = |f: fn(&MeshData) -> bool| parts.iter().any(|(_, p)| f(p));
    let tangents = all(|p| p.tangents.is_some());
    let uv0 = any(|p| p.uv0.is_some());
    let uv1 = any(|p| p.uv1.is_some());
    let colors = any(|p| p.colors.is_some());
    if any(|p| p.tangents.is_some()) && !tangents {
        warnings.push(format!(
            "mesh '{name}': only some primitives have tangents; they will be generated"
        ));
    }
    if uv0 && !all(|p| p.uv0.is_some()) {
        warnings.push(format!(
            "mesh '{name}': some primitives have no texture coordinates (set to 0)"
        ));
    }
    data.tangents = tangents.then(Vec::new);
    data.uv0 = uv0.then(Vec::new);
    data.uv1 = uv1.then(Vec::new);
    data.colors = colors.then(Vec::new);
    let mut submeshes = Vec::new();
    for (material, part) in parts {
        let base = u32::try_from(data.positions.len()).unwrap_or(u32::MAX);
        let n = part.positions.len();
        let first_index = u32::try_from(data.indices.len()).unwrap_or(u32::MAX);
        data.indices.extend(part.indices.iter().map(|i| i + base));
        data.positions.extend(part.positions);
        data.normals.extend(part.normals);
        if let (Some(dst), Some(src)) = (&mut data.tangents, part.tangents) {
            dst.extend(src);
        }
        if let Some(dst) = &mut data.uv0 {
            dst.extend(part.uv0.unwrap_or_else(|| vec![[0.0; 2]; n]));
        }
        if let Some(dst) = &mut data.uv1 {
            dst.extend(part.uv1.unwrap_or_else(|| vec![[0.0; 2]; n]));
        }
        if let Some(dst) = &mut data.colors {
            dst.extend(part.colors.unwrap_or_else(|| vec![[1.0; 4]; n]));
        }
        submeshes.push(ImportedSubmesh {
            material,
            first_index,
            index_count: u32::try_from(part.indices.len()).unwrap_or(u32::MAX),
        });
    }
    submeshes
}
