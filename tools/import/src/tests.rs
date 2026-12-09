use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use fe_cook::imported::{
    self, AlphaMode, MaterialSource, MeshSource, NormalGreen, SceneSource, TextureSlot,
    TextureSource, TextureUsage,
};

use super::*;
use crate::settings::Axis;

fn seeded() -> GuidSource {
    GuidSource::Seeded(fe_math::SplitMix64(7))
}

fn png_bytes(width: u32, height: u32, color: png::ColorType) -> Vec<u8> {
    let channels = match color {
        png::ColorType::Grayscale => 1,
        png::ColorType::Rgba => 4,
        _ => 3,
    };
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        let pixels = vec![128u8; (width * height * channels) as usize];
        writer.write_image_data(&pixels).expect("png data");
    }
    out
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, bytes).expect("write");
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    project: PathBuf,
    source: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let project = root.join("Project");
        std::fs::create_dir_all(project.join("Content")).expect("content");
        Fixture {
            source: root.join("Art"),
            _dir: dir,
            root,
            project,
        }
    }

    fn content(&self, rel: &str) -> PathBuf {
        self.project.join("Content").join(rel)
    }

    fn read<T: serde::de::DeserializeOwned>(&self, rel: &str) -> T {
        let text = std::fs::read_to_string(self.content(rel)).expect(rel);
        serde_json::from_str(&text).expect(rel)
    }

    fn request(&self, file: &str, name: &str) -> ImportRequest {
        ImportRequest {
            project_dir: self.project.clone(),
            source: Some(self.source.join(file)),
            name: name.into(),
            ..ImportRequest::default()
        }
    }

    fn registry_problems(&self) -> Vec<String> {
        fe_cook::project_registry(&self.project, None)
            .problems()
            .iter()
            .map(|p| format!("{p:?}"))
            .collect()
    }
}

/// A 100-unit cube as quads with two materials (A, then `material_b`).
fn cube_obj(material_b: &str) -> String {
    let mut obj = String::from("# test cube\nmtllib cube.mtl\no Cube\n");
    for z in [0.0, 100.0] {
        for (x, y) in [(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)] {
            obj.push_str(&format!("v {x} {y} {z}\n"));
        }
    }
    obj.push_str("vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\n");
    obj.push_str("usemtl A\n");
    obj.push_str("f 1/1 4/4 3/3 2/2\nf 5/1 6/2 7/3 8/4\nf 1/1 2/2 6/3 5/4\n");
    obj.push_str(&format!("usemtl {material_b}\n"));
    obj.push_str("f 2/1 3/2 7/3 6/4\nf 3/1 4/2 8/3 7/4\nf 4/1 1/2 5/3 8/4\n");
    obj
}

const CUBE_MTL: &str = "newmtl A\nKd 0.8 0.8 0.8\nNs 256\nmap_Kd textures/a_paint.png\n\
                        newmtl B\nKd 0.5 0.25 0.1\nPr 0.4\nnewmtl C\nKd 0.1 0.2 0.3\n";

fn cube_fixture() -> Fixture {
    let f = Fixture::new();
    write(&f.source.join("cube.obj"), cube_obj("B"));
    write(&f.source.join("cube.mtl"), CUBE_MTL);
    let rgb = png_bytes(4, 4, png::ColorType::Rgb);
    write(&f.source.join("textures/a_paint.png"), &rgb);
    write(&f.source.join("cube_normal.png"), &rgb);
    write(&f.source.join("cube_albedo.png"), &rgb);
    write(&f.source.join("cube_color.png"), &rgb);
    write(
        &f.source.join("B_roughness.png"),
        png_bytes(4, 4, png::ColorType::Grayscale),
    );
    write(&f.source.join("cube_cavity.png"), &rgb);
    f
}

fn material(f: &Fixture, name: &str) -> MaterialSource {
    f.read(&format!("Props/Cube/Materials/{name}.fmat"))
}

fn texture_name(f: &Fixture, m: &MaterialSource, slot: TextureSlot) -> String {
    let guid = m.textures[&slot].texture.guid();
    let registry = fe_cook::project_registry(&f.project, None);
    registry
        .get(guid)
        .expect("texture in registry")
        .name
        .clone()
}

#[test]
fn obj_import_writes_assets_the_registry_accepts() {
    let f = cube_fixture();
    let report = import(&f.request("cube.obj", "Props/Cube"), &mut seeded()).expect("import");
    assert_eq!(report.importer, "fe.obj");
    assert!(
        f.registry_problems().is_empty(),
        "{:?}",
        f.registry_problems()
    );
    assert!(
        fe_cook::check_format(&[&f.project.join("Content")], false)
            .expect("format")
            .is_empty()
    );

    // Mesh: 6 quads â†’ 12 triangles in two submeshes, one per material, in first-use order.
    let mesh: MeshSource = f.read("Props/Cube/Meshes/Cube.fmesh");
    mesh.validate().expect("valid mesh");
    assert_eq!(mesh.index_count, 36);
    assert_eq!(
        mesh.submeshes
            .iter()
            .map(|s| (s.slot.as_str(), s.index_count))
            .collect::<Vec<_>>(),
        [("A", 18), ("B", 18)]
    );
    let bulk = std::fs::read(f.content("Props/Cube/Meshes/Cube.fmesh.bulk")).expect("bulk");
    let data = mesh.decode(&bulk).expect("decode");
    // No source normals: smooth normals are generated (and said so).
    assert!(
        data.normals
            .iter()
            .all(|n| (n[0] * n[0] + n[1] * n[1] + n[2] * n[2] - 1.0).abs() < 1e-4)
    );
    assert!(report.warnings.iter().any(|w| w.contains("smooth normals")));
    // Default settings: Y up, scale 1 (the cube is 100 units).
    assert_eq!(mesh.bounds.max, [100.0, 100.0, 100.0]);

    // A: map_Kd from the MTL wins; its Kd placeholder becomes 1; the normal map is
    // discovered (named for no material, so it applies to every material).
    let a = material(&f, "A");
    assert_eq!(
        texture_name(&f, &a, TextureSlot::BaseColor),
        "Props/Cube/Textures/a_paint"
    );
    assert_eq!(
        texture_name(&f, &a, TextureSlot::Normal),
        "Props/Cube/Textures/cube_normal"
    );
    assert_eq!(a.base_color, [1.0; 4]);
    assert!((a.roughness - (2.0f32 / 258.0).sqrt()).abs() < 1e-6);
    // B: `albedo` beats `color`, `B_roughness` is scoped to B, and Pr is replaced by it.
    let b = material(&f, "B");
    assert_eq!(
        texture_name(&f, &b, TextureSlot::BaseColor),
        "Props/Cube/Textures/cube_albedo"
    );
    assert_eq!(
        texture_name(&f, &b, TextureSlot::Roughness),
        "Props/Cube/Textures/B_roughness"
    );
    assert_eq!(b.roughness, 1.0);
    assert!(!a.textures.contains_key(&TextureSlot::Roughness));
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("using cube_albedo.png, not cube_color.png"))
    );
    assert!(report.notes.iter().any(|n| n.contains("cube_cavity.png")));

    // Textures: usage and sRGB follow the slot; the image is the unchanged sidecar.
    let normal: TextureSource = f.read("Props/Cube/Textures/cube_normal.ftex");
    assert_eq!(normal.settings.usage, TextureUsage::Normal);
    assert_eq!(normal.settings.normal_green, Some(NormalGreen::Up));
    assert!(!normal.settings.srgb);
    let paint: TextureSource = f.read("Props/Cube/Textures/a_paint.ftex");
    assert!(paint.settings.srgb);
    assert_eq!((paint.image.width, paint.image.channels), (4, 3));
    let sidecar = std::fs::read(f.content("Props/Cube/Textures/a_paint.ftex.png")).expect("png");
    assert_eq!(
        sidecar,
        std::fs::read(f.source.join("textures/a_paint.png")).expect("src")
    );

    // Scene: one node placing the mesh.
    let scene: SceneSource = f.read("Props/Cube.fscene");
    assert_eq!(scene.nodes.len(), 1);
    assert_eq!(scene.nodes[0].mesh.map(|m| m.guid()), Some(mesh.guid));

    // The record keeps the source (relative), the inputs and every GUID.
    let record = record::ImportRecord::load(&f.content("Props/Cube.fimport")).expect("record");
    assert_eq!(record.source, "../../../Art/cube.obj");
    assert!(record.inputs.contains_key("cube.mtl"));
    assert!(record.inputs.contains_key("textures/a_paint.png"));
    assert_eq!(record.assets["mesh/cube"].guid, mesh.guid);
    assert!(record.is_up_to_date(&f.content("Props")));
}

#[test]
fn reimport_keeps_guids_settings_and_edited_materials() {
    let f = cube_fixture();
    let mut request = f.request("cube.obj", "Props/Cube");
    request.overrides.up = Some(Axis::PosZ);
    request.overrides.forward = Some(Axis::PosY);
    request.overrides.scale = Some(0.01);
    import(&request, &mut seeded()).expect("import");
    let mesh: MeshSource = f.read("Props/Cube/Meshes/Cube.fmesh");
    // Z up in centimetres â†’ Y up in metres; +Y forward â†’ âˆ’Z.
    assert_eq!(mesh.bounds.min, [0.0, 0.0, -1.0]);
    assert_eq!(mesh.bounds.max, [1.0, 1.0, 0.0]);
    let scene: SceneSource = f.read("Props/Cube.fscene");

    // The user edits material A and a texture's settings.
    let mut a = material(&f, "A");
    a.roughness = 0.25;
    write(
        &f.content("Props/Cube/Materials/A.fmat"),
        imported::to_canonical_json(&a),
    );
    let mut paint: TextureSource = f.read("Props/Cube/Textures/a_paint.ftex");
    paint.settings.mips = false;
    write(
        &f.content("Props/Cube/Textures/a_paint.ftex"),
        imported::to_canonical_json(&paint),
    );

    // Nothing changed at the source: nothing to do.
    let results = reimport(&f.project, &[], false, &mut seeded()).expect("reimport");
    assert!(matches!(results[0].1, ReimportOutcome::UpToDate));

    // The source renames material B to C.
    write(&f.source.join("cube.obj"), cube_obj("C"));
    let results = reimport(&f.project, &[], false, &mut GuidSource::Random).expect("reimport");
    let ReimportOutcome::Reimported(report) = &results[0].1 else {
        panic!("expected a reimport, got {:?}", results[0].1);
    };
    assert_eq!(report.kept, ["Props/Cube/Materials/A.fmat"]);
    assert_eq!(report.removed, ["Props/Cube/Materials/B.fmat"]);
    assert!(!f.content("Props/Cube/Materials/B.fmat").exists());
    // GUIDs and settings survive; the edited material and texture settings are kept.
    let again: MeshSource = f.read("Props/Cube/Meshes/Cube.fmesh");
    assert_eq!(again.guid, mesh.guid);
    assert_eq!(again.bounds, mesh.bounds);
    assert_eq!(again.submeshes[0].material.guid(), a.guid);
    let scene_again: SceneSource = f.read("Props/Cube.fscene");
    assert_eq!(scene_again.guid, scene.guid);
    assert_eq!(material(&f, "A").roughness, 0.25);
    let paint_again: TextureSource = f.read("Props/Cube/Textures/a_paint.ftex");
    assert!(!paint_again.settings.mips);
    assert_eq!(paint_again.guid, paint.guid);
    assert_eq!(material(&f, "C").base_color[..3], [1.0, 1.0, 1.0]);
    assert!(
        f.registry_problems().is_empty(),
        "{:?}",
        f.registry_problems()
    );

    // --reset-materials rewrites A from the source.
    let mut reset = f.request("cube.obj", "Props/Cube");
    reset.reset_materials = true;
    import(&reset, &mut GuidSource::Random).expect("reset");
    let reset_a = material(&f, "A");
    assert_eq!(reset_a.guid, a.guid);
    assert!((reset_a.roughness - 0.25).abs() > 0.01);

    // A dry run reports without writing.
    write(&f.source.join("cube.obj"), cube_obj("B"));
    let mut dry = f.request("cube.obj", "Props/Cube");
    dry.dry_run = true;
    let report = import(&dry, &mut GuidSource::Random).expect("dry run");
    assert!(report.written.iter().any(|w| w.ends_with("B.fmat")));
    assert!(!f.content("Props/Cube/Materials/B.fmat").exists());
}

#[test]
fn imports_are_deterministic() {
    let f = cube_fixture();
    import(&f.request("cube.obj", "Props/Cube"), &mut seeded()).expect("first");
    let first = snapshot(&f.project.join("Content"));
    std::fs::remove_dir_all(f.project.join("Content")).expect("clean");
    import(&f.request("cube.obj", "Props/Cube"), &mut seeded()).expect("second");
    assert_eq!(snapshot(&f.project.join("Content")), first);
    // Importing again with the record changes nothing.
    let report = import(
        &f.request("cube.obj", "Props/Cube"),
        &mut GuidSource::Random,
    )
    .expect("again");
    assert!(report.written.is_empty(), "{:?}", report.written);
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let bytes = std::fs::read(&path).expect("read");
                out.insert(path.strip_prefix(dir).expect("rel").to_path_buf(), bytes);
            }
        }
    }
    out
}

/// A triangle mesh under a translated parent node, with an embedded base color image.
fn gltf_json(buffer: serde_json::Value, image: serde_json::Value) -> String {
    serde_json::json!({
        "asset": {"version": "2.0"},
        "extensionsUsed": ["KHR_materials_emissive_strength"],
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [
            {"name": "Root", "translation": [1.0, 2.0, 3.0], "children": [1]},
            {"name": "Leaf", "mesh": 0}
        ],
        "meshes": [{"name": "Tri", "primitives": [{
            "attributes": {"POSITION": 1, "TEXCOORD_0": 2}, "indices": 0, "material": 0
        }]}],
        "materials": [{"name": "Red", "pbrMetallicRoughness": {
            "baseColorFactor": [1.0, 0.0, 0.0, 1.0], "metallicFactor": 0.0,
            "roughnessFactor": 0.5, "baseColorTexture": {"index": 0}
        }, "emissiveFactor": [0.5, 0.25, 0.0],
           "extensions": {"KHR_materials_emissive_strength": {"emissiveStrength": 4.0}}}],
        "textures": [{"source": 0}],
        "images": [image],
        "buffers": [buffer],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": 6},
            {"buffer": 0, "byteOffset": 8, "byteLength": 36},
            {"buffer": 0, "byteOffset": 44, "byteLength": 24}
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5123, "count": 3, "type": "SCALAR"},
            {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3",
             "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0]},
            {"bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC2"}
        ]
    })
    .to_string()
}

fn gltf_buffer() -> Vec<u8> {
    let mut bytes = Vec::new();
    for i in [0u16, 1, 2] {
        bytes.extend(i.to_le_bytes());
    }
    bytes.extend([0, 0]);
    for v in [
        0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0,
    ] {
        bytes.extend(v.to_le_bytes());
    }
    bytes
}

fn glb(json: &str, bin: &[u8]) -> Vec<u8> {
    let mut json = json.as_bytes().to_vec();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let mut bin = bin.to_vec();
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let total = 12 + 8 + json.len() + 8 + bin.len();
    let mut out = Vec::new();
    out.extend(b"glTF");
    out.extend(2u32.to_le_bytes());
    out.extend(u32::try_from(total).expect("size").to_le_bytes());
    out.extend(u32::try_from(json.len()).expect("size").to_le_bytes());
    out.extend(0x4E4F_534Au32.to_le_bytes());
    out.extend(json);
    out.extend(u32::try_from(bin.len()).expect("size").to_le_bytes());
    out.extend(0x004E_4942u32.to_le_bytes());
    out.extend(bin);
    out
}

fn check_gltf_import(f: &Fixture, name: &str) {
    assert!(
        f.registry_problems().is_empty(),
        "{:?}",
        f.registry_problems()
    );
    let scene: SceneSource = f.read(&format!("{name}.fscene"));
    assert_eq!(
        scene
            .nodes
            .iter()
            .map(|n| (n.name.as_str(), n.parent))
            .collect::<Vec<_>>(),
        [("Root", None), ("Leaf", Some(0))]
    );
    // glTF assets face +Z; the engine's âˆ’Z: rotated 180Â° about Y.
    let t = scene.nodes[0].translation;
    assert!((t[0] + 1.0).abs() < 1e-6 && (t[1] - 2.0).abs() < 1e-6 && (t[2] + 3.0).abs() < 1e-6);
    let mesh: MeshSource = f.read(&format!("{name}/Meshes/Tri.fmesh"));
    let bulk = std::fs::read(f.content(&format!("{name}/Meshes/Tri.fmesh.bulk"))).expect("bulk");
    let data = mesh.decode(&bulk).expect("decode");
    assert_eq!(data.indices, [0, 1, 2]);
    assert!((data.positions[1][0] + 1.0).abs() < 1e-6);
    // Generated normals face the converted front (+Z â†’ âˆ’Z).
    assert!((data.normals[0][2] + 1.0).abs() < 1e-5);
    // glTF texture coordinates are already top-left based: unchanged.
    assert_eq!(data.uv0.as_ref().expect("uv")[2], [0.0, 1.0]);
    let red: MaterialSource = f.read(&format!("{name}/Materials/Red.fmat"));
    assert_eq!(red.base_color, [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(red.roughness, 0.5);
    // KHR_materials_emissive_strength scales the emissive factor.
    assert_eq!(red.emissive, [2.0, 1.0, 0.0]);
    assert_eq!(red.alpha_mode, AlphaMode::Opaque);
    assert_eq!(red.shading, fe_cook::imported::ShadingModel::Standard);
    assert!(red.textures.contains_key(&TextureSlot::BaseColor));
}

#[test]
fn gltf_imports_from_embedded_data_and_glb() {
    let f = Fixture::new();
    let b64 = base64::engine::general_purpose::STANDARD;
    let image = png_bytes(2, 2, png::ColorType::Rgba);
    let buffer = gltf_buffer();
    let json = gltf_json(
        serde_json::json!({"byteLength": buffer.len(),
            "uri": format!("data:application/octet-stream;base64,{}", b64.encode(&buffer))}),
        serde_json::json!({"name": "Swatch",
            "uri": format!("data:image/png;base64,{}", b64.encode(&image))}),
    );
    write(&f.source.join("tri.gltf"), &json);
    let mut guids = seeded();
    let report = import(&f.request("tri.gltf", "Gltf/Tri"), &mut guids).expect("gltf");
    assert_eq!(report.importer, "fe.gltf");
    check_gltf_import(&f, "Gltf/Tri");
    assert!(f.content("Gltf/Tri/Textures/Swatch.ftex.png").is_file());

    // The same content as a binary .glb with the image in a buffer view.
    let mut bin = buffer.clone();
    let image_offset = bin.len();
    bin.extend(&image);
    let mut value: serde_json::Value = serde_json::from_str(&json).expect("json");
    value["buffers"] = serde_json::json!([{"byteLength": bin.len()}]);
    value["bufferViews"].as_array_mut().expect("views").push(
        serde_json::json!({"buffer": 0, "byteOffset": image_offset, "byteLength": image.len()}),
    );
    value["images"] =
        serde_json::json!([{"name": "Swatch", "bufferView": 3, "mimeType": "image/png"}]);
    write(&f.source.join("tri.glb"), glb(&value.to_string(), &bin));
    import(&f.request("tri.glb", "Glb/Tri"), &mut guids).expect("glb");
    check_gltf_import(&f, "Glb/Tri");

    // KHR_materials_unlit makes the material unlit.
    let mut flat: serde_json::Value = serde_json::from_str(&json).expect("json");
    flat["extensionsUsed"]
        .as_array_mut()
        .expect("extensions")
        .push("KHR_materials_unlit".into());
    flat["materials"][0]["extensions"]["KHR_materials_unlit"] = serde_json::json!({});
    write(&f.source.join("flat.gltf"), flat.to_string());
    import(&f.request("flat.gltf", "Gltf/Flat"), &mut guids).expect("unlit gltf");
    let red: MaterialSource = f.read("Gltf/Flat/Materials/Red.fmat");
    assert_eq!(red.shading, fe_cook::imported::ShadingModel::Unlit);

    // An external buffer file that is missing is a clear error.
    let missing = gltf_json(
        serde_json::json!({"byteLength": 68, "uri": "tri%20data.bin"}),
        serde_json::json!({"uri": "swatch.png"}),
    );
    write(&f.source.join("external.gltf"), &missing);
    let error = import(&f.request("external.gltf", "Gltf/External"), &mut seeded()).unwrap_err();
    assert!(
        error.to_string().contains("'tri data.bin' not found"),
        "{error}"
    );
}

#[test]
fn images_import_as_textures_and_names_are_owned() {
    let f = Fixture::new();
    write(
        &f.source.join("rock_normal.png"),
        png_bytes(8, 4, png::ColorType::Rgb),
    );
    write(
        &f.source.join("rock.png"),
        png_bytes(8, 4, png::ColorType::Rgba),
    );
    let mut guids = seeded();
    import(
        &f.request("rock_normal.png", "Textures/RockNormal"),
        &mut guids,
    )
    .expect("image");
    let texture: TextureSource = f.read("Textures/RockNormal.ftex");
    assert_eq!(texture.settings.usage, TextureUsage::Normal);
    assert_eq!((texture.image.width, texture.image.height), (8, 4));
    assert!(f.content("Textures/RockNormal.ftex.png").is_file());
    import(&f.request("rock.png", "Textures/Rock"), &mut guids).expect("color image");
    let rock: TextureSource = f.read("Textures/Rock.ftex");
    assert!(rock.settings.srgb);
    assert!(
        f.registry_problems().is_empty(),
        "{:?}",
        f.registry_problems()
    );

    // Files that exist but belong to no record are never overwritten.
    write(&f.content("Textures/Mine.ftex"), "{}");
    let error = import(&f.request("rock.png", "Textures/Mine"), &mut guids).unwrap_err();
    assert!(
        error.to_string().contains("not from this import"),
        "{error}"
    );
    assert_eq!(
        std::fs::read_to_string(f.content("Textures/Mine.ftex")).expect("kept"),
        "{}"
    );
}

#[test]
fn bad_input_fails_clearly() {
    let f = Fixture::new();
    write(&f.source.join("bad.obj"), "v 0 0 0\nv 1 0 0\nf 1 2 3\n");
    let error = import(&f.request("bad.obj", "Props/Bad"), &mut seeded()).unwrap_err();
    assert!(error.to_string().contains("line 3"), "{error}");
    write(&f.source.join("model.blend"), "");
    let error = import(&f.request("model.blend", "Props/Blend"), &mut seeded()).unwrap_err();
    assert!(
        error.to_string().contains("no importer for '.blend'"),
        "{error}"
    );
    for name in [
        "../Escape",
        "Engine/Shaders/X",
        "Props//X",
        "Props/Bad Name",
    ] {
        let error = import(&f.request("bad.obj", name), &mut seeded()).unwrap_err();
        assert!(
            error.to_string().contains("not a content name"),
            "{name}: {error}"
        );
    }
    let error = import(
        &ImportRequest {
            project_dir: f.project.clone(),
            name: "Props/Nothing".into(),
            ..ImportRequest::default()
        },
        &mut seeded(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("no import record"), "{error}");
    assert!(f.root.join("Art").is_dir());
}

/// A Z-up FBX in centimetres (`UnitScaleFactor` counts centimetres per unit): a 1 cm quad
/// 100 cm up, and a phong material with a diffuse texture whose absolute path does not exist.
const FBX_QUAD: &str = include_str!("../testdata/quad.fbx");

#[test]
fn fbx_imports_with_unit_and_axis_conversion() {
    let f = Fixture::new();
    write(&f.source.join("quad.fbx"), FBX_QUAD);
    write(
        &f.source.join("red_albedo.png"),
        png_bytes(4, 4, png::ColorType::Rgb),
    );
    let report = import(&f.request("quad.fbx", "Fbx/Quad"), &mut seeded()).expect("fbx");
    assert_eq!(report.importer, "fe.fbx");
    assert!(
        f.registry_problems().is_empty(),
        "{:?}",
        f.registry_problems()
    );
    let scene: SceneSource = f.read("Fbx/Quad.fscene");
    let node = scene
        .nodes
        .iter()
        .find(|n| n.mesh.is_some())
        .expect("a mesh node");
    // 100 cm up in a Z-up file: 1 m up in the engine.
    let t = node.translation;
    assert!(
        t[0].abs() < 1e-5 && (t[1] - 1.0).abs() < 1e-5 && t[2].abs() < 1e-5,
        "{t:?}"
    );
    let mesh: MeshSource = f.read("Fbx/Quad/Meshes/Quad.fmesh");
    let bulk = std::fs::read(f.content("Fbx/Quad/Meshes/Quad.fmesh.bulk")).expect("bulk");
    let data = mesh.decode(&bulk).expect("decode");
    assert_eq!(data.indices.len(), 6, "one quad, two triangles");
    // In world space (ufbx may put the axis change on the node): a 1 cm square lying flat
    // (the source's +Z up is the engine's +Y), facing up.
    let q = fe_math::Quat::from_array(node.rotation);
    let world: Vec<fe_math::Vec3> = data
        .positions
        .iter()
        .map(|p| q * (fe_math::Vec3::from_array(*p) * fe_math::Vec3::from_array(node.scale)))
        .collect();
    let lo = world
        .iter()
        .fold(fe_math::Vec3::splat(f32::MAX), |a, b| a.min(*b));
    let hi = world
        .iter()
        .fold(fe_math::Vec3::splat(f32::MIN), |a, b| a.max(*b));
    let size = hi - lo;
    assert!(
        (size.x - 0.01).abs() < 1e-5 && size.y.abs() < 1e-5 && (size.z - 0.01).abs() < 1e-5,
        "{size:?}"
    );
    for n in &data.normals {
        let w = q * fe_math::Vec3::from_array(*n);
        assert!((w.y - 1.0).abs() < 1e-5, "world normal {w:?}");
    }
    // FBX UVs start at the bottom left: flipped.
    let uvs = data.uv0.as_ref().expect("uvs");
    assert!(uvs.contains(&[0.0, 1.0]) && uvs.contains(&[1.0, 0.0]));
    let red: MaterialSource = f.read("Fbx/Quad/Materials/Red.fmat");
    assert!(
        red.textures.contains_key(&TextureSlot::BaseColor),
        "texture found by file name"
    );
    // A damaged file is an error, not a panic.
    write(&f.source.join("bad.fbx"), &FBX_QUAD[..FBX_QUAD.len() / 2]);
    let _ = import(&f.request("bad.fbx", "Fbx/Bad"), &mut seeded());
    write(
        &f.source.join("garbage.fbx"),
        b"Kaydara FBX Binary  \x00\x1a\x00\xff\xff\xff\xff",
    );
    assert!(import(&f.request("garbage.fbx", "Fbx/Garbage"), &mut seeded()).is_err());
}

/// Materials (blend, mask, a missing texture, a `GeomSubset` binding), fan triangulation and
/// a degenerate face, double-sided and left-handed meshes, the default material and the
/// hierarchy, from a Y-up stage in metres.
const USD_SHAPES: &str = r#"#usda 1.0
(
    upAxis = "Y"
    metersPerUnit = 1
)

def Xform "World"
{
    double3 xformOp:translate = (0, 2, 0)
    uniform token[] xformOpOrder = ["xformOp:translate"]

    def Mesh "Shape" (
        prepend apiSchemas = ["MaterialBindingAPI"]
    )
    {
        point3f[] points = [(0, 0, 0), (1, 0, 0), (1, 0, -1), (0, 0, -1), (2, 0, 0)]
        int[] faceVertexCounts = [4, 3, 2]
        int[] faceVertexIndices = [0, 1, 2, 3, 1, 4, 2, 0, 1]
        texCoord2f[] primvars:st = [(0, 0), (1, 0), (1, 1), (0, 1), (0, 0), (1, 0), (1, 1), (0, 0), (0, 0)] (
            interpolation = "faceVarying"
        )
        uniform bool doubleSided = 1
        rel material:binding = </Looks/Red>

        def GeomSubset "cut" (
            prepend apiSchemas = ["MaterialBindingAPI"]
        )
        {
            uniform token elementType = "face"
            uniform token familyName = "materialBind"
            int[] indices = [1]
            rel material:binding = </Looks/Cut>
        }
    }

    def Mesh "Bare"
    {
        point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 0, -1)]
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 2, 1]
        uniform token orientation = "leftHanded"
    }

    def Mesh "Hidden"
    {
        token visibility = "invisible"
        point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 0, -1)]
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
    }
}

def Scope "Looks"
{
    def Material "Red"
    {
        token outputs:surface.connect = </Looks/Red/Surface.outputs:surface>

        def Shader "Surface"
        {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor = (1, 0, 0)
            float inputs:opacity = 0.5
            normal3f inputs:normal.connect = </Looks/Red/NormalMap.outputs:rgb>
            token outputs:surface
        }

        def Shader "NormalMap"
        {
            uniform token info:id = "UsdUVTexture"
            asset inputs:file = @textures/red_normal.png@
            float3 outputs:rgb
        }
    }

    def Material "Cut"
    {
        token outputs:surface.connect = </Looks/Cut/Surface.outputs:surface>

        def Shader "Surface"
        {
            uniform token info:id = "UsdPreviewSurface"
            float inputs:opacityThreshold = 0.3
            color3f inputs:diffuseColor.connect = </Looks/Cut/Albedo.outputs:rgb>
            token outputs:surface
        }

        def Shader "Albedo"
        {
            uniform token info:id = "UsdUVTexture"
            asset inputs:file = @missing.png@
            float3 outputs:rgb
        }
    }
}
"#;

#[test]
fn usd_reads_materials_subsets_and_topology() {
    let f = Fixture::new();
    write(&f.source.join("shapes.usda"), USD_SHAPES);
    write(
        &f.source.join("textures/red_normal.png"),
        png_bytes(4, 4, png::ColorType::Rgb),
    );
    let mut reader = SourceReader::new(&f.source.join("shapes.usda")).expect("reader");
    let scene = usd::UsdImporter
        .import(&mut reader, &usd::UsdImporter.default_settings())
        .expect("usd");
    let warned = |s: &str| scene.warnings.iter().any(|w| w.contains(s));
    assert!(warned("'missing.png' not found"), "{:?}", scene.warnings);
    assert!(warned("1 faces with fewer than 3"), "{:?}", scene.warnings);
    let names: Vec<&str> = scene.materials.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(
        names,
        ["Red", "Cut", "Default"],
        "Bare has no binding: Default"
    );
    let red = &scene.materials[0];
    assert_eq!(red.alpha_mode, AlphaMode::Blend);
    assert_eq!(red.base_color, [1.0, 0.0, 0.0, 0.5]);
    assert!(red.double_sided && red.textures.contains_key(&TextureSlot::Normal));
    let cut = &scene.materials[1];
    assert_eq!(cut.alpha_mode, AlphaMode::Mask);
    assert!((cut.alpha_cutoff - 0.3).abs() < 1e-6);
    assert!(cut.double_sided, "used by a double-sided mesh");

    assert_eq!(scene.meshes.len(), 2, "the invisible mesh is skipped");
    let shape = &scene.meshes[0];
    // The quad fans into two triangles, the triangle is one, the 2-gon is dropped; the
    // subset gives the triangle its own material.
    assert_eq!(shape.data.indices.len(), 9);
    let materials: Vec<usize> = shape.submeshes.iter().map(|s| s.material).collect();
    assert_eq!(materials, [0, 1]);
    assert!(
        shape.data.normals.iter().all(|n| (n[1] - 1.0).abs() < 1e-5),
        "generated, up"
    );
    let uvs = shape.data.uv0.as_ref().expect("uvs");
    assert!(
        uvs.contains(&[0.0, 1.0]) && uvs.contains(&[1.0, 0.0]),
        "flipped"
    );
    // Left-handed winding is rewound: the generated normal faces up.
    let bare = &scene.meshes[1];
    assert!(
        bare.data.normals.iter().all(|n| (n[1] - 1.0).abs() < 1e-5),
        "{:?}",
        bare.data.normals
    );
    assert_eq!(bare.submeshes[0].material, 2);

    let nodes: Vec<(&str, Option<usize>)> = scene
        .nodes
        .iter()
        .map(|n| (n.name.as_str(), n.parent))
        .collect();
    assert_eq!(
        nodes,
        [("World", None), ("Shape", Some(0)), ("Bare", Some(0))]
    );
    assert!((scene.nodes[0].translation[1] - 2.0).abs() < 1e-6);

    // Damaged files are errors, never panics.
    for bad in [
        &USD_SHAPES[..USD_SHAPES.len() / 2],
        "#usda 1.0\n( this is not usd",
        "\0\0garbage",
    ] {
        write(&f.source.join("bad.usda"), bad);
        let mut reader = SourceReader::new(&f.source.join("bad.usda")).expect("reader");
        let _ = usd::UsdImporter.import(&mut reader, &usd::UsdImporter.default_settings());
    }
    write(
        &f.source.join("garbage.usdc"),
        b"PXR-USDC\xff\xff\xff\xff\xff\xff\xff\xff",
    );
    let mut reader = SourceReader::new(&f.source.join("garbage.usdc")).expect("reader");
    assert!(
        usd::UsdImporter
            .import(&mut reader, &usd::UsdImporter.default_settings())
            .is_err()
    );
}

/// A `.usdz` package: the layer and its texture both come from inside it.
#[test]
fn usd_reads_textures_inside_usdz_packages() {
    let f = Fixture::new();
    let layer = r#"#usda 1.0
def Mesh "Tri" (
    prepend apiSchemas = ["MaterialBindingAPI"]
)
{
    point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 0, -1)]
    int[] faceVertexCounts = [3]
    int[] faceVertexIndices = [0, 1, 2]
    rel material:binding = </Paint>
}

def Material "Paint"
{
    token outputs:surface.connect = </Paint/Surface.outputs:surface>

    def Shader "Surface"
    {
        uniform token info:id = "UsdPreviewSurface"
        color3f inputs:diffuseColor.connect = </Paint/Albedo.outputs:rgb>
        token outputs:surface
    }

    def Shader "Albedo"
    {
        uniform token info:id = "UsdUVTexture"
        asset inputs:file = @tex/albedo.png@
        float3 outputs:rgb
    }
}
"#;
    std::fs::create_dir_all(&f.source).expect("dir");
    let mut package =
        openusd::usdz::ArchiveWriter::create(f.source.join("pkg.usdz")).expect("usdz");
    package
        .add_layer("scene.usda", layer.as_bytes())
        .expect("layer");
    package
        .add_layer("tex/albedo.png", &png_bytes(4, 4, png::ColorType::Rgb))
        .expect("texture");
    package.finish().expect("finish");
    let report = import(&f.request("pkg.usdz", "Usd/Pkg"), &mut seeded()).expect("usdz import");
    assert_eq!(report.importer, "fe.usd");
    assert!(
        f.registry_problems().is_empty(),
        "{:?}",
        f.registry_problems()
    );
    let paint: MaterialSource = f.read("Usd/Pkg/Materials/Paint.fmat");
    assert!(
        paint.textures.contains_key(&TextureSlot::BaseColor),
        "{:?}",
        report.warnings
    );
}

/// A Z-up, centimetre `.usda` with its materials in a sublayer: converted to Y up and metres,
/// and the sublayer and texture are import inputs.
#[test]
fn usd_imports_z_up_centimetres_with_sublayers() {
    let f = Fixture::new();
    write(
        &f.source.join("quad.usda"),
        include_str!("../testdata/quad.usda"),
    );
    write(
        &f.source.join("quad_materials.usda"),
        include_str!("../testdata/quad_materials.usda"),
    );
    write(
        &f.source.join("textures/red_normal.png"),
        png_bytes(4, 4, png::ColorType::Rgb),
    );
    let report = import(&f.request("quad.usda", "Usd/Quad"), &mut seeded()).expect("usd import");
    assert_eq!(report.importer, "fe.usd");
    assert!(
        f.registry_problems().is_empty(),
        "{:?}",
        f.registry_problems()
    );
    let scene: SceneSource = f.read("Usd/Quad.fscene");
    let node = scene
        .nodes
        .iter()
        .find(|n| n.mesh.is_some())
        .expect("a mesh node");
    let root = &scene.nodes[node.parent.expect("parent") as usize];
    // 100 cm up in a Z-up stage: 1 m up.
    let t = root.translation;
    assert!(
        t[0].abs() < 1e-5 && (t[1] - 1.0).abs() < 1e-5 && t[2].abs() < 1e-5,
        "{t:?}"
    );
    let mesh: MeshSource = f.read("Usd/Quad/Meshes/Quad.fmesh");
    let bulk = std::fs::read(f.content("Usd/Quad/Meshes/Quad.fmesh.bulk")).expect("bulk");
    let data = mesh.decode(&bulk).expect("decode");
    assert_eq!(data.indices.len(), 6);
    let q = fe_math::Quat::from_array(node.rotation);
    let world: Vec<fe_math::Vec3> = data
        .positions
        .iter()
        .map(|p| q * (fe_math::Vec3::from_array(*p) * fe_math::Vec3::from_array(node.scale)))
        .collect();
    let lo = world
        .iter()
        .fold(fe_math::Vec3::splat(f32::MAX), |a, b| a.min(*b));
    let hi = world
        .iter()
        .fold(fe_math::Vec3::splat(f32::MIN), |a, b| a.max(*b));
    let size = hi - lo;
    assert!(
        (size.x - 1.0).abs() < 1e-5 && size.y.abs() < 1e-5 && (size.z - 1.0).abs() < 1e-5,
        "a 1 m square lying flat: {size:?}"
    );
    for n in &data.normals {
        assert!(
            ((q * fe_math::Vec3::from_array(*n)).y - 1.0).abs() < 1e-5,
            "facing up"
        );
    }
    let red: MaterialSource = f.read("Usd/Quad/Materials/Red.fmat");
    assert!(red.textures.contains_key(&TextureSlot::Normal));
    // The sublayer is an input: editing it makes the record stale.
    let record = record::ImportRecord::load(&f.content("Usd/Quad.fimport")).expect("record");
    let inputs: Vec<&str> = record.inputs.keys().map(String::as_str).collect();
    assert!(
        inputs.contains(&"quad.usda") && inputs.contains(&"quad_materials.usda"),
        "{inputs:?}"
    );
    assert!(inputs.contains(&"textures/red_normal.png"));
    // A broken stage is a clear error.
    write(
        &f.source.join("broken.usda"),
        "#usda 1.0\n( this is not usd",
    );
    assert!(import(&f.request("broken.usda", "Usd/Broken"), &mut seeded()).is_err());
}

/// `--virtual-geometry on` marks the meshes, the setting is kept on reimport, and the
/// project cooks them into cluster DAGs with proxy streams.
#[test]
fn virtual_geometry_is_an_import_setting_the_cook_honours() {
    let f = cube_fixture();
    let mut request = f.request("cube.obj", "Props/Cube");
    request.overrides.virtual_geometry = Some(true);
    import(&request, &mut seeded()).expect("import");
    let mesh: MeshSource = f.read("Props/Cube/Meshes/Cube.fmesh");
    assert!(mesh.virtual_geometry);
    // Reimport without the option keeps it.
    let again = ImportRequest {
        source: None,
        ..f.request("cube.obj", "Props/Cube")
    };
    import(&again, &mut seeded()).expect("reimport");
    let mesh: MeshSource = f.read("Props/Cube/Meshes/Cube.fmesh");
    assert!(mesh.virtual_geometry, "kept on reimport");
    let record = record::ImportRecord::load(&f.content("Props/Cube.fimport")).expect("record");
    assert!(record.settings.virtual_geometry);
    // The cooked mesh carries the DAG.
    let (kind, bytes) =
        fe_cook::cook_asset_on_the_fly(&f.project, mesh.guid).expect("cook on the fly");
    assert_eq!(kind, fe_asset::manifest::AssetKind::Mesh);
    let cooked = fe_asset::mesh::decode(&bytes).expect("decode");
    let vgeo = cooked.virtual_geometry.expect("virtual geometry");
    assert_eq!(vgeo.source_triangles, 12, "the cube");
    // Turning it off again cooks a regular mesh.
    let mut off = f.request("cube.obj", "Props/Cube");
    off.overrides.virtual_geometry = Some(false);
    import(&off, &mut seeded()).expect("off");
    let mesh: MeshSource = f.read("Props/Cube/Meshes/Cube.fmesh");
    assert!(!mesh.virtual_geometry);
}
