//! Wavefront OBJ + MTL importer.
//!
//! - Polygons are fan-triangulated; `v/vt/vn` triples become vertices (welded when equal).
//! - One mesh per file with a submesh per `usemtl` material, in order of first use.
//! - OBJ texture coordinates have their origin at the bottom left: `v` is flipped.
//! - MTL has no standard PBR model: `Kd`, `d`, `Ke`, `Pr`, `Pm` (or `Ns`, converted to
//!   roughness) give the factors, and the `map_*` statements, `norm` and `bump` the textures.
//!   A factor whose texture is bound is set to 1, because MTL files often keep a placeholder
//!   `Kd 0.8` next to the real color map.
//! - Slots the MTL leaves empty, or names files that do not exist, are filled by texture
//!   discovery (see [`crate::textures::role_of`]).

use std::collections::{BTreeMap, HashMap};

use fe_cook::imported::{AlphaMode, MeshData, TextureSlot};

use crate::geometry::{Basis, smooth_normals};
use crate::model::{ImportedMaterial, ImportedMesh, ImportedNode, ImportedScene, ImportedSubmesh};
use crate::settings::{Axis, ImportSettings, NormalsMode};
use crate::{ImportError, Importer, SourceReader, TextureTable, bindings};

#[derive(Debug)]
pub struct ObjImporter;

impl Importer for ObjImporter {
    fn id(&self) -> &'static str {
        "fe.obj"
    }

    fn version(&self) -> u32 {
        1
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["obj"]
    }

    fn default_settings(&self) -> ImportSettings {
        ImportSettings {
            scale: 1.0,
            up: Axis::PosY,
            forward: Axis::NegZ,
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
        let text = String::from_utf8_lossy(&bytes);
        let obj = parse_obj(&text).map_err(|e| ImportError::new(format!("{main}: {e}")))?;
        let basis = Basis::new(settings.up, settings.forward, settings.scale)?;

        let mut scene = ImportedScene::default();
        let mut library: BTreeMap<String, MtlMaterial> = BTreeMap::new();
        for lib in &obj.mtllibs {
            let Some(key) = reader.resolve(lib, "") else {
                scene
                    .warnings
                    .push(format!("material library '{lib}' not found"));
                continue;
            };
            let text = String::from_utf8_lossy(&reader.read(&key)?).into_owned();
            for (name, material) in parse_mtl(&text) {
                library.entry(name).or_insert(material);
            }
        }
        if obj.skipped_elements > 0 {
            scene.warnings.push(format!(
                "{} point/line elements skipped (only faces are imported)",
                obj.skipped_elements
            ));
        }
        if obj.degenerate_faces > 0 {
            scene.warnings.push(format!(
                "{} faces with fewer than 3 corners skipped",
                obj.degenerate_faces
            ));
        }

        let mut table = TextureTable::default();
        for name in &obj.materials {
            let mut material = ImportedMaterial::named(name);
            match library.get(name) {
                Some(mtl) => {
                    mtl.apply_factors(&mut material);
                    for (slot, raw) in &mtl.maps {
                        if material.textures.contains_key(slot) {
                            continue;
                        }
                        match reader.resolve(raw, "") {
                            Some(key) => {
                                let t = table.load_file(&mut scene, reader, &key, *slot)?;
                                material.textures.insert(*slot, (t, 0));
                            }
                            None => scene.warnings.push(format!(
                                "material '{name}': {} file '{raw}' not found; the slot is left to \
                                 texture discovery",
                                slot.name()
                            )),
                        }
                    }
                }
                None if obj.mtllibs.is_empty() => {}
                None => scene
                    .warnings
                    .push(format!("material '{name}' is not in any material library")),
            }
            scene.materials.push(material);
        }
        bindings::finish_materials(&mut scene, settings, reader, &mut table)?;
        // MTL factors are placeholders where a texture carries the data.
        for material in &mut scene.materials {
            if material.textures.contains_key(&TextureSlot::BaseColor) {
                let alpha = material.base_color[3];
                material.base_color = [1.0, 1.0, 1.0, alpha];
            }
            if material.textures.contains_key(&TextureSlot::Roughness) {
                material.roughness = 1.0;
            }
            if material.textures.contains_key(&TextureSlot::Metallic) {
                material.metallic = 1.0;
            }
            if material.textures.contains_key(&TextureSlot::Emissive)
                && material.emissive == [0.0; 3]
            {
                material.emissive = [1.0; 3];
            }
        }

        let mesh = build_mesh(&obj, &basis, settings.normals, &mut scene.warnings)?;
        let stem = main.rsplit('/').next().unwrap_or(&main);
        let stem = stem.rsplit_once('.').map_or(stem, |(s, _)| s).to_owned();
        scene.meshes.push(ImportedMesh {
            name: stem.clone(),
            data: mesh.0,
            submeshes: mesh.1,
        });
        scene.nodes.push(ImportedNode {
            name: stem,
            parent: None,
            translation: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            mesh: Some(0),
        });
        Ok(scene)
    }
}

// ---------------------------------------------------------------------------------------------
// OBJ

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Corner {
    v: u32,
    t: Option<u32>,
    n: Option<u32>,
}

#[derive(Debug, Default)]
struct Obj {
    positions: Vec<[f32; 3]>,
    colors: Vec<Option<[f32; 3]>>,
    uvs: Vec<[f32; 2]>,
    normals: Vec<[f32; 3]>,
    /// (material index, corners).
    faces: Vec<(usize, std::ops::Range<usize>)>,
    corners: Vec<Corner>,
    /// Material names in order of first use.
    materials: Vec<String>,
    mtllibs: Vec<String>,
    skipped_elements: usize,
    degenerate_faces: usize,
}

fn floats<const N: usize>(parts: &[&str], line: usize, min: usize) -> Result<[f32; N], String> {
    if parts.len() < min {
        return Err(format!("line {line}: expected {min} numbers"));
    }
    let mut out = [0.0; N];
    for (i, slot) in out.iter_mut().enumerate().take(parts.len().min(N)) {
        *slot = parts[i]
            .parse()
            .map_err(|_| format!("line {line}: '{}' is not a number", parts[i]))?;
    }
    Ok(out)
}

/// Resolves a 1-based (or negative, relative) OBJ index into a 0-based one.
fn resolve_index(text: &str, count: usize, line: usize) -> Result<u32, String> {
    let i: i64 = text
        .parse()
        .map_err(|_| format!("line {line}: '{text}' is not an index"))?;
    let resolved = if i > 0 {
        i - 1
    } else {
        i64::try_from(count).unwrap_or(i64::MAX) + i
    };
    if i == 0 || resolved < 0 || resolved >= i64::try_from(count).unwrap_or(i64::MAX) {
        return Err(format!(
            "line {line}: index {i} is out of range ({count} elements)"
        ));
    }
    u32::try_from(resolved).map_err(|_| format!("line {line}: index too large"))
}

fn parse_obj(text: &str) -> Result<Obj, String> {
    let mut obj = Obj::default();
    let mut current: Option<usize> = None;
    let mut pending = String::new();
    for (number, raw) in text.lines().enumerate() {
        let line_no = number + 1;
        // `\` at the end of a line continues it.
        if let Some(stripped) = raw.strip_suffix('\\') {
            pending.push_str(stripped);
            pending.push(' ');
            continue;
        }
        pending.push_str(raw);
        let line = std::mem::take(&mut pending);
        let line = line.split('#').next().unwrap_or("").trim();
        let mut parts = line.split_whitespace();
        let Some(keyword) = parts.next() else {
            continue;
        };
        let parts: Vec<&str> = parts.collect();
        match keyword {
            "v" => {
                let p: [f32; 6] = floats(&parts, line_no, 3)?;
                obj.positions.push([p[0], p[1], p[2]]);
                // `v x y z r g b`: a common vertex-color extension (`v x y z w` has 4).
                obj.colors
                    .push((parts.len() >= 6).then_some([p[3], p[4], p[5]]));
            }
            "vt" => {
                let t: [f32; 2] = floats(&parts, line_no, 1)?;
                obj.uvs.push(t);
            }
            "vn" => obj.normals.push(floats(&parts, line_no, 3)?),
            "f" => {
                let material = *current.get_or_insert_with(|| {
                    obj.materials.push("Default".to_owned());
                    obj.materials.len() - 1
                });
                let start = obj.corners.len();
                for corner in &parts {
                    let mut fields = corner.split('/');
                    let v =
                        resolve_index(fields.next().unwrap_or(""), obj.positions.len(), line_no)?;
                    let t = match fields.next() {
                        Some(s) if !s.is_empty() => Some(resolve_index(s, obj.uvs.len(), line_no)?),
                        _ => None,
                    };
                    let n = match fields.next() {
                        Some(s) if !s.is_empty() => {
                            Some(resolve_index(s, obj.normals.len(), line_no)?)
                        }
                        _ => None,
                    };
                    obj.corners.push(Corner { v, t, n });
                }
                if parts.len() < 3 {
                    obj.corners.truncate(start);
                    obj.degenerate_faces += 1;
                } else {
                    obj.faces.push((material, start..obj.corners.len()));
                }
            }
            "usemtl" => {
                let name = parts.join(" ");
                let name = if name.is_empty() {
                    "Default".to_owned()
                } else {
                    name
                };
                current = Some(match obj.materials.iter().position(|m| *m == name) {
                    Some(i) => i,
                    None => {
                        obj.materials.push(name);
                        obj.materials.len() - 1
                    }
                });
            }
            "mtllib" => {
                // File names may contain spaces; most exporters write one library.
                let name = parts.join(" ");
                if !name.is_empty() {
                    obj.mtllibs.push(name);
                }
            }
            "l" | "p" => obj.skipped_elements += 1,
            // Groups, objects, smoothing groups and free-form geometry carry no mesh data
            // the engine uses yet.
            _ => {}
        }
    }
    if obj.faces.is_empty() {
        return Err("no faces".into());
    }
    Ok(obj)
}

type BuiltMesh = (MeshData, Vec<ImportedSubmesh>);

fn build_mesh(
    obj: &Obj,
    basis: &Basis,
    normals_mode: NormalsMode,
    warnings: &mut Vec<String>,
) -> Result<BuiltMesh, ImportError> {
    let has_uvs = !obj.uvs.is_empty();
    let has_colors = obj.colors.iter().any(Option::is_some);
    let mut data = MeshData {
        uv0: has_uvs.then(Vec::new),
        colors: has_colors.then(Vec::new),
        ..MeshData::default()
    };
    let mut source_normal: Vec<bool> = Vec::new();
    let mut remap: HashMap<Corner, u32> = HashMap::new();
    let mut buckets: Vec<Vec<u32>> = vec![Vec::new(); obj.materials.len()];
    let mut vertex_of = |corner: Corner, data: &mut MeshData| -> Result<u32, ImportError> {
        if let Some(i) = remap.get(&corner) {
            return Ok(*i);
        }
        let index = u32::try_from(data.positions.len())
            .map_err(|_| ImportError::new("more than 4 billion vertices"))?;
        data.positions
            .push(basis.point(obj.positions[corner.v as usize]));
        let normal = corner
            .n
            .map(|n| basis.direction(obj.normals[n as usize]))
            .filter(|n| *n != [0.0; 3]);
        source_normal.push(normal.is_some());
        data.normals.push(normal.unwrap_or([0.0; 3]));
        if let Some(uvs) = &mut data.uv0 {
            let [u, v] = corner.t.map_or([0.0; 2], |t| obj.uvs[t as usize]);
            uvs.push([u, 1.0 - v]);
        }
        if let Some(colors) = &mut data.colors {
            let [r, g, b] = obj.colors[corner.v as usize].unwrap_or([1.0; 3]);
            colors.push([r, g, b, 1.0]);
        }
        remap.insert(corner, index);
        Ok(index)
    };
    for (material, range) in &obj.faces {
        let corners = &obj.corners[range.clone()];
        let first = vertex_of(corners[0], &mut data)?;
        for pair in corners[1..].windows(2) {
            let b = vertex_of(pair[0], &mut data)?;
            let c = vertex_of(pair[1], &mut data)?;
            buckets[*material].extend([first, b, c]);
        }
    }
    let mut submeshes = Vec::new();
    for (material, bucket) in buckets.into_iter().enumerate() {
        if bucket.is_empty() {
            continue;
        }
        let first_index = u32::try_from(data.indices.len()).unwrap_or(u32::MAX);
        let index_count = u32::try_from(bucket.len()).unwrap_or(u32::MAX);
        data.indices.extend(bucket);
        submeshes.push(ImportedSubmesh {
            material,
            first_index,
            index_count,
        });
    }
    let missing = source_normal.iter().filter(|s| !**s).count();
    if normals_mode == NormalsMode::Generate || missing > 0 {
        let generated = smooth_normals(&data.positions, &data.indices);
        for (i, n) in generated.into_iter().enumerate() {
            if normals_mode == NormalsMode::Generate || !source_normal[i] {
                data.normals[i] = n;
            }
        }
        if normals_mode == NormalsMode::Import {
            warnings.push(format!(
                "{missing} vertices have no normal; smooth normals were generated for them"
            ));
        }
    }
    Ok((data, submeshes))
}

// ---------------------------------------------------------------------------------------------
// MTL

#[derive(Debug, Default, Clone, PartialEq)]
struct MtlMaterial {
    kd: Option<[f32; 3]>,
    ns: Option<f32>,
    d: Option<f32>,
    ke: Option<[f32; 3]>,
    pr: Option<f32>,
    pm: Option<f32>,
    /// Texture statements in file order.
    maps: Vec<(TextureSlot, String)>,
}

impl MtlMaterial {
    fn apply_factors(&self, m: &mut ImportedMaterial) {
        let unit = |v: f32| v.clamp(0.0, 1.0);
        if let Some(kd) = self.kd {
            m.base_color = [unit(kd[0]), unit(kd[1]), unit(kd[2]), 1.0];
        }
        if let Some(d) = self.d {
            m.base_color[3] = unit(d);
            if d < 1.0 {
                m.alpha_mode = AlphaMode::Blend;
            }
        }
        // Blinn-Phong exponent → roughness (the usual Beckmann match).
        m.roughness = self
            .pr
            .or_else(|| self.ns.map(|ns| (2.0 / (ns.max(0.0) + 2.0)).sqrt()))
            .map_or(1.0, unit);
        m.metallic = self.pm.map_or(0.0, unit);
        if let Some(ke) = self.ke {
            m.emissive = ke.map(|v| v.max(0.0));
        }
    }
}

/// The file name of a `map_*` statement, after its options (`-bm 1.0`, `-o u v w`, ...).
/// File names may contain spaces.
fn map_file(rest: &str) -> Option<String> {
    let mut rest = rest.trim();
    while rest.starts_with('-') {
        let (option, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let args = match option {
            "-o" | "-s" | "-t" => 3,
            "-mm" => 2,
            _ => 1,
        };
        rest = after.trim_start();
        for _ in 0..args {
            let (token, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            // `-o`/`-s`/`-t` take one to three numbers.
            if args == 3 && token.parse::<f32>().is_err() {
                break;
            }
            rest = after.trim_start();
        }
    }
    let file = rest.trim();
    (!file.is_empty()).then(|| file.to_owned())
}

fn parse_mtl(text: &str) -> Vec<(String, MtlMaterial)> {
    let mut out: Vec<(String, MtlMaterial)> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('#') {
            continue;
        }
        let (keyword, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        if keyword == "newmtl" {
            out.push((rest.trim().to_owned(), MtlMaterial::default()));
            continue;
        }
        let Some((_, m)) = out.last_mut() else {
            continue;
        };
        let numbers: Vec<f32> = rest
            .split_whitespace()
            .map_while(|t| t.parse().ok())
            .collect();
        let rgb = || match numbers.as_slice() {
            [r, g, b, ..] => Some([*r, *g, *b]),
            [v] => Some([*v; 3]),
            _ => None,
        };
        let map = |slot: TextureSlot, m: &mut MtlMaterial| {
            if let Some(file) = map_file(rest) {
                m.maps.push((slot, file));
            }
        };
        match keyword {
            "Kd" => m.kd = rgb(),
            "Ns" => m.ns = numbers.first().copied(),
            "d" => m.d = numbers.first().copied(),
            "Tr" => m.d = numbers.first().map(|t| 1.0 - t),
            "Ke" => m.ke = rgb(),
            "Pr" => m.pr = numbers.first().copied(),
            "Pm" => m.pm = numbers.first().copied(),
            "map_Kd" => map(TextureSlot::BaseColor, m),
            "map_Ks" => map(TextureSlot::Specular, m),
            "map_Ke" => map(TextureSlot::Emissive, m),
            "map_Pr" => map(TextureSlot::Roughness, m),
            "map_Pm" => map(TextureSlot::Metallic, m),
            "map_ao" | "map_AO" => map(TextureSlot::Occlusion, m),
            "norm" | "map_Kn" => map(TextureSlot::Normal, m),
            "disp" => map(TextureSlot::Height, m),
            // `bump` is a height map by the spec, but exporters write normal maps there.
            "bump" | "map_bump" | "map_Bump" => {
                if let Some(file) = map_file(rest) {
                    let slot = match crate::textures::role_of(&file) {
                        Some((TextureSlot::Normal, _)) => TextureSlot::Normal,
                        _ => TextureSlot::Height,
                    };
                    m.maps.push((slot, file));
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faces_triangulate_and_indices_resolve() {
        let obj = parse_obj(
            "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvn 0 0 1\n\
             usemtl A\nf 1/1/1 2/1/1 3/1/1 4/1/1\nusemtl B\nf -4//1 -3//1 -2//1\nl 1 2\n",
        )
        .expect("parse");
        assert_eq!(obj.materials, ["A", "B"]);
        assert_eq!(obj.faces.len(), 2);
        assert_eq!(obj.skipped_elements, 1);
        assert_eq!(
            obj.corners[4],
            Corner {
                v: 0,
                t: None,
                n: Some(0)
            }
        );
        let basis = Basis::new(Axis::PosY, Axis::NegZ, 1.0).expect("basis");
        let (data, submeshes) =
            build_mesh(&obj, &basis, NormalsMode::Import, &mut Vec::new()).expect("mesh");
        // Quad → 2 triangles, then 1 triangle; corners without uv get their own vertex.
        assert_eq!(data.indices.len(), 9);
        assert_eq!(submeshes.len(), 2);
        assert_eq!(submeshes[1].first_index, 6);
        assert_eq!(data.positions.len(), 7);
        // v flipped: OBJ (0, 0) is the bottom left.
        assert_eq!(data.uv0.as_ref().expect("uvs")[0], [0.0, 1.0]);
        assert!(
            parse_obj("v 0 0 0\nf 1 2 3\n")
                .unwrap_err()
                .contains("line 2")
        );
    }

    #[test]
    fn mtl_maps_keep_spaces_and_skip_options() {
        let mtl = parse_mtl(
            "newmtl Suit\nKd 0.8 0.8 0.8\nNs 256\nd 1\n\
             map_Kd Y:\\Assets\\My Textures\\suit color.png\n\
             map_Bump -bm 0.5 suit_normal.png\nbump -o 0.1 0.2 h.png\nnewmtl Glass\nTr 0.75\n",
        );
        assert_eq!(mtl.len(), 2);
        let suit = &mtl[0].1;
        assert_eq!(
            suit.maps,
            [
                (
                    TextureSlot::BaseColor,
                    "Y:\\Assets\\My Textures\\suit color.png".into()
                ),
                (TextureSlot::Normal, "suit_normal.png".into()),
                (TextureSlot::Height, "h.png".into()),
            ]
        );
        let mut m = ImportedMaterial::named("Suit");
        suit.apply_factors(&mut m);
        assert!((m.roughness - (2.0f32 / 258.0).sqrt()).abs() < 1e-6);
        let mut glass = ImportedMaterial::named("Glass");
        mtl[1].1.apply_factors(&mut glass);
        assert_eq!(glass.alpha_mode, AlphaMode::Blend);
        assert!((glass.base_color[3] - 0.25).abs() < 1e-6);
    }
}
