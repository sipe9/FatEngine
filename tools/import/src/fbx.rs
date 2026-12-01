//! FBX importer (ufbx, MIT): binary and ASCII FBX.
//!
//! - **Space:** ufbx converts the file into right-handed, Y up, metres with +Z front (the
//!   glTF convention), honouring the file's own axes and unit scale (`UnitScaleFactor`), and
//!   bakes geometric transforms into helper nodes. The import settings then apply on top,
//!   with glTF's defaults (`up +y`, `forward +z`: assets turn to face −Z).
//! - **Meshes:** polygons triangulated by ufbx; `position/normal/uv` corners welded; one
//!   submesh per material slot; FBX texture coordinates start at the bottom left (flipped).
//! - **Materials:** ufbx's PBR view of the material (base color, roughness, metalness,
//!   emission, normal and occlusion maps), whatever shading model the file used.
//! - **Textures:** embedded image data, or files resolved next to the source (the stored
//!   path, then the file name); texture discovery fills slots the file leaves empty.
//! - Skins, blend shapes and animation are not imported yet.

use std::collections::{BTreeMap, HashMap};

use fe_cook::imported::{AlphaMode, MeshData, TextureSlot};

use crate::geometry::{Basis, smooth_normals};
use crate::model::{
    ImportedMaterial, ImportedMesh, ImportedNode, ImportedScene, ImportedSubmesh,
    unique_name as unique,
};
use crate::settings::{Axis, ImportSettings, NormalsMode};
use crate::{ImportError, Importer, SourceReader, TextureTable, bindings};

#[derive(Debug)]
pub struct FbxImporter;

fn load_options() -> ufbx::LoadOpts<'static> {
    ufbx::LoadOpts {
        target_axes: ufbx::CoordinateAxes {
            right: ufbx::CoordinateAxis::PositiveX,
            up: ufbx::CoordinateAxis::PositiveY,
            front: ufbx::CoordinateAxis::PositiveZ,
        },
        target_unit_meters: 1.0,
        space_conversion: ufbx::SpaceConversion::ModifyGeometry,
        geometry_transform_handling: ufbx::GeometryTransformHandling::HelperNodes,
        generate_missing_normals: true,
        load_external_files: false,
        ..Default::default()
    }
}

fn f32x3(v: ufbx::Vec3) -> [f32; 3] {
    [v.x as f32, v.y as f32, v.z as f32]
}

impl Importer for FbxImporter {
    fn id(&self) -> &'static str {
        "fe.fbx"
    }

    fn version(&self) -> u32 {
        1
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["fbx"]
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
        let bytes = reader.read(&main)?;
        let fbx = ufbx::load_memory(&bytes, load_options())
            .map_err(|e| ImportError::new(format!("{main}: {}", &*e.description)))?;
        let basis = Basis::new(settings.up, settings.forward, settings.scale)?;
        let mut scene = ImportedScene::default();
        let mut table = TextureTable::default();

        // Materials, by element id.
        let mut material_of: HashMap<u32, usize> = HashMap::new();
        let mut names = BTreeMap::new();
        for material in fbx.materials.iter() {
            let name = unique(&mut names, &material.element.name);
            let mut m = ImportedMaterial::named(&name);
            let pbr = &material.pbr;
            if pbr.base_color.has_value {
                let c = pbr.base_color.value_vec4;
                m.base_color = [c.x as f32, c.y as f32, c.z as f32, 1.0];
            }
            if pbr.roughness.has_value {
                m.roughness = pbr.roughness.value_vec4.x as f32;
            }
            if pbr.metalness.has_value {
                m.metallic = pbr.metalness.value_vec4.x as f32;
            }
            if pbr.emission_color.has_value {
                let c = pbr.emission_color.value_vec4;
                m.emissive = [c.x as f32, c.y as f32, c.z as f32];
            }
            if pbr.opacity.has_value && pbr.opacity.value_vec4.x < 1.0 {
                m.base_color[3] = pbr.opacity.value_vec4.x.clamp(0.0, 1.0) as f32;
                m.alpha_mode = AlphaMode::Blend;
            }
            for (slot, map) in [
                (TextureSlot::BaseColor, &pbr.base_color),
                (TextureSlot::Roughness, &pbr.roughness),
                (TextureSlot::Metallic, &pbr.metalness),
                (TextureSlot::Emissive, &pbr.emission_color),
                (TextureSlot::Normal, &pbr.normal_map),
                (TextureSlot::Occlusion, &pbr.ambient_occlusion),
            ] {
                let Some(texture) = &map.texture else {
                    continue;
                };
                match load_texture(&mut table, &mut scene, reader, texture, slot) {
                    Ok(Some(t)) => {
                        m.textures.insert(slot, (t, 0));
                    }
                    Ok(None) => scene.warnings.push(format!(
                        "material '{name}': {} texture '{}' not found; the slot is left to texture \
                         discovery",
                        slot.name(),
                        &*texture.filename
                    )),
                    Err(e) => return Err(e),
                }
            }
            material_of.insert(material.element.element_id, scene.materials.len());
            scene.materials.push(m);
        }
        let mut default_material = None;

        // Meshes, by element id.
        let mut mesh_of: HashMap<u32, usize> = HashMap::new();
        let mut mesh_names = BTreeMap::new();
        for mesh in fbx.meshes.iter() {
            let name = unique(&mut mesh_names, &mesh.element.name);
            let slots: Vec<usize> = mesh
                .materials
                .iter()
                .map(|m| material_of.get(&m.element.element_id).copied())
                .collect::<Option<Vec<_>>>()
                .unwrap_or_default();
            let mut data = MeshData {
                uv0: mesh.vertex_uv.exists.then(Vec::new),
                ..MeshData::default()
            };
            let mut welded: HashMap<[u32; 8], u32> = HashMap::new();
            let mut buckets: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
            let mut corners = vec![0u32; mesh.max_face_triangles * 3];
            for (f, face) in mesh.faces.iter().enumerate() {
                let triangles = mesh.triangulate_face(&mut corners, *face) as usize;
                let material = match mesh
                    .face_material
                    .get(f)
                    .and_then(|&k| slots.get(k as usize))
                {
                    Some(&m) => m,
                    None => *default_material.get_or_insert_with(|| {
                        let n = unique(&mut names, "Default");
                        scene.materials.push(ImportedMaterial::named(&n));
                        scene.materials.len() - 1
                    }),
                };
                for &corner in &corners[..triangles * 3] {
                    let i = corner as usize;
                    let p = basis.point(f32x3(mesh.vertex_position[i]));
                    let n = if mesh.vertex_normal.exists {
                        basis.direction(f32x3(mesh.vertex_normal[i]))
                    } else {
                        [0.0; 3]
                    };
                    let uv = if mesh.vertex_uv.exists {
                        let t = mesh.vertex_uv[i];
                        [t.x as f32, 1.0 - t.y as f32]
                    } else {
                        [0.0; 2]
                    };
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
            if settings.normals == NormalsMode::Generate || !mesh.vertex_normal.exists {
                data.normals = smooth_normals(&data.positions, &data.indices);
            }
            mesh_of.insert(mesh.element.element_id, scene.meshes.len());
            scene.meshes.push(ImportedMesh {
                name,
                data,
                submeshes,
            });
        }

        // The node hierarchy below the root, parents first.
        let mut node_names = BTreeMap::new();
        let mut stack: Vec<(&ufbx::Node, Option<usize>)> = fbx
            .root_node
            .children
            .iter()
            .rev()
            .map(|n| (&**n, None))
            .collect();
        while let Some((node, parent)) = stack.pop() {
            let t = &node.local_transform;
            let (translation, rotation, scale) = basis.transform(
                f32x3(t.translation),
                [
                    t.rotation.x as f32,
                    t.rotation.y as f32,
                    t.rotation.z as f32,
                    t.rotation.w as f32,
                ],
                f32x3(t.scale),
            );
            let index = scene.nodes.len();
            scene.nodes.push(ImportedNode {
                name: unique(&mut node_names, &node.element.name),
                parent,
                translation,
                rotation,
                scale,
                mesh: node
                    .mesh
                    .as_ref()
                    .and_then(|m| mesh_of.get(&m.element.element_id).copied()),
            });
            stack.extend(node.children.iter().rev().map(|c| (&**c, Some(index))));
        }
        if !fbx.anim_stacks.is_empty() || !fbx.skin_deformers.is_empty() {
            scene
                .warnings
                .push("skins and animation are not imported yet".into());
        }
        bindings::finish_materials(&mut scene, settings, reader, &mut table)?;
        Ok(scene)
    }
}

/// An FBX texture: embedded data, else the file next to the source. `None`: not found.
fn load_texture(
    table: &mut TextureTable,
    scene: &mut ImportedScene,
    reader: &mut SourceReader,
    texture: &ufbx::Texture,
    slot: TextureSlot,
) -> Result<Option<usize>, ImportError> {
    let file = if texture.relative_filename.is_empty() {
        &*texture.filename
    } else {
        &*texture.relative_filename
    };
    if !texture.content.is_empty() {
        let name = file
            .rsplit(['/', '\\'])
            .next()
            .and_then(|f| f.rsplit_once('.').map(|(s, _)| s))
            .filter(|s| !s.is_empty())
            .unwrap_or(&texture.element.name)
            .to_owned();
        let origin = format!("#embedded:{}", texture.element.element_id);
        return table
            .add_embedded(scene, &origin, &name, texture.content.to_vec(), slot)
            .map(Some);
    }
    for candidate in [file, &*texture.filename] {
        if candidate.is_empty() {
            continue;
        }
        if let Some(key) = reader.resolve(candidate, "") {
            return table.load_file(scene, reader, &key, slot).map(Some);
        }
    }
    Ok(None)
}
