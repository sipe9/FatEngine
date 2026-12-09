//! End-to-end tests of the imported-content processors (M3.3): mesh, material, texture and
//! scene cooked together with the real processors, decoded with the runtime decoders.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use fe_asset::manifest::AssetKind;
use fe_asset::texture::PixelFormat;
use fe_asset::{AssetRef, Guid};

use super::*;
use crate::bulk::BulkRef;
use crate::hash::ContentHash;
use crate::imported::{
    AlphaMode, ImageContainer, ImageInfo, MATERIAL_FORMAT, MESH_FORMAT, MaterialSource, MeshData,
    MeshSource, SCENE_FORMAT, SCHEMA_VERSION, SceneNode, SceneSource, Submesh, TEXTURE_FORMAT,
    TextureBinding, TextureSettings, TextureSlot, TextureSource, TextureUsage, to_canonical_json,
};
use crate::processors::MapProcessor;

const PROJECT: &str = r#"
[project]
name = "Game"
guid = "00000000-0000-0000-0000-000000000001"
engine_version = "0.1.0"
startup_map = "Maps/Boot"
"#;

fn boot_map() -> String {
    MapSource {
        format: map_source::FORMAT.to_owned(),
        schema_version: map_source::SCHEMA_VERSION,
        guid: Guid::from_u128(2),
        name: "Boot".to_owned(),
        notes: None,
        editor: None,
        settings: map_source::MapSettingsSource {
            clear_color: [0.0, 0.0, 0.0],
            instance_field: None,
            scenes: Vec::new(),
            lighting: None,
        },
    }
    .to_canonical_json()
}

const MESH: u128 = 0x100;
const MATERIAL: u128 = 0x200;
const COLOR: u128 = 0x300;
const NORMAL: u128 = 0x301;
const ROUGH: u128 = 0x302;
const SCENE: u128 = 0x400;

struct Project {
    dir: tempfile::TempDir,
}

fn png(width: u32, height: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let image = image::RgbaImage::from_fn(width, height, |x, y| image::Rgba(f(x, y)));
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .expect("png");
    bytes
}

impl Project {
    fn new() -> Project {
        let project = Project {
            dir: tempfile::tempdir().expect("tempdir"),
        };
        project.write("Game.fproject", PROJECT.as_bytes());
        project.write("Content/Maps/Boot.fmap", boot_map().as_bytes());
        project.texture(
            "Tex/Color",
            COLOR,
            TextureUsage::Color,
            &png(16, 8, |x, y| [(x * 16) as u8, (y * 32) as u8, 200, 255]),
        );
        project.texture(
            "Tex/Normal",
            NORMAL,
            TextureUsage::Normal,
            &png(16, 16, |x, _| {
                [if x % 2 == 0 { 160 } else { 96 }, 128, 240, 255]
            }),
        );
        project.texture(
            "Tex/Rough",
            ROUGH,
            TextureUsage::Linear,
            &png(8, 8, |x, y| {
                let v = ((x + y) * 16) as u8;
                [v, v, v, 255]
            }),
        );
        project.material(&[
            (TextureSlot::BaseColor, COLOR),
            (TextureSlot::Normal, NORMAL),
            (TextureSlot::Roughness, ROUGH),
        ]);
        project.mesh();
        project.scene(MESH);
        project
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("Game")
    }

    fn write(&self, rel: &str, bytes: &[u8]) {
        let path = self.root().join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, bytes).expect("write");
    }

    fn texture(&self, name: &str, guid: u128, usage: TextureUsage, image: &[u8]) {
        self.texture_with(name, guid, TextureSettings::for_usage(usage), image);
    }

    fn texture_with(&self, name: &str, guid: u128, settings: TextureSettings, image: &[u8]) {
        let decoded = image::load_from_memory(image).expect("decode");
        let file = format!("{}.ftex.png", name.rsplit('/').next().expect("name"));
        let source = TextureSource {
            format: TEXTURE_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(guid),
            name: name.rsplit('/').next().expect("name").into(),
            image: ImageInfo {
                container: ImageContainer::Png,
                width: decoded.width(),
                height: decoded.height(),
                channels: 4,
                bits: 8,
            },
            settings,
            bulk: vec![BulkRef {
                file: file.clone(),
                hash: ContentHash::of(image),
            }],
        };
        let dir = name.rsplit_once('/').map_or("", |(d, _)| d);
        self.write(&format!("Content/{dir}/{file}"), image);
        self.write(
            &format!("Content/{name}.ftex"),
            to_canonical_json(&source).as_bytes(),
        );
    }

    fn material(&self, textures: &[(TextureSlot, u128)]) {
        let source = MaterialSource {
            format: MATERIAL_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(MATERIAL),
            name: "Mat".into(),
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            shading: crate::imported::ShadingModel::Standard,
            coat: 0.0,
            coat_roughness: crate::imported::DEFAULT_COAT_ROUGHNESS,
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            textures: textures
                .iter()
                .map(|&(slot, guid)| {
                    (
                        slot,
                        TextureBinding {
                            texture: AssetRef::new(Guid::from_u128(guid)),
                            uv: 0,
                        },
                    )
                })
                .collect::<BTreeMap<_, _>>(),
            layers: Vec::new(),
            bake_size: None,
            bake_virtual: false,
            compose: Default::default(),
        };
        self.write(
            "Content/Mat/Mat.fmat",
            to_canonical_json(&source).as_bytes(),
        );
    }

    fn mesh(&self) {
        let data = MeshData {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 4],
            tangents: None,
            uv0: Some(vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]),
            uv1: None,
            colors: None,
            indices: vec![0, 1, 2, 0, 2, 3],
        };
        let (bytes, streams, index_offset) = data.encode();
        let source = MeshSource {
            format: MESH_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(MESH),
            name: "Quad".into(),
            vertex_count: 4,
            index_count: 6,
            bounds: data.bounds(),
            streams,
            index_offset,
            submeshes: vec![Submesh {
                slot: "Default".into(),
                material: AssetRef::new(Guid::from_u128(MATERIAL)),
                first_index: 0,
                index_count: 6,
            }],
            virtual_geometry: false,
            bulk: vec![BulkRef {
                file: "Quad.fmesh.bulk".into(),
                hash: ContentHash::of(&bytes),
            }],
        };
        self.write("Content/Mesh/Quad.fmesh.bulk", &bytes);
        self.write(
            "Content/Mesh/Quad.fmesh",
            to_canonical_json(&source).as_bytes(),
        );
    }

    /// A root moved +10 X with two children placing `mesh`: one at the root, one scaled 2×
    /// and moved +5 Y.
    fn scene(&self, mesh: u128) {
        let node = |name: &str, parent, t, s, mesh| SceneNode {
            name: name.into(),
            parent,
            translation: t,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: s,
            mesh,
        };
        let mesh_ref = Some(AssetRef::new(Guid::from_u128(mesh)));
        let source = SceneSource {
            format: SCENE_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(SCENE),
            name: "Scene".into(),
            nodes: vec![
                node("Root", None, [10.0, 0.0, 0.0], [1.0; 3], None),
                node("A", Some(0), [0.0; 3], [1.0; 3], mesh_ref),
                node("B", Some(0), [0.0, 5.0, 0.0], [2.0; 3], mesh_ref),
            ],
        };
        self.write(
            "Content/Scene.fscene",
            to_canonical_json(&source).as_bytes(),
        );
    }

    /// `Mat/<name>.fmi`: an instance of `parent` with `edit` applied.
    fn instance(
        &self,
        name: &str,
        guid: u128,
        parent: u128,
        edit: impl FnOnce(&mut crate::imported::MaterialInstanceSource),
    ) {
        let mut source = crate::imported::MaterialInstanceSource::new(
            Guid::from_u128(guid),
            name,
            Guid::from_u128(parent),
        );
        edit(&mut source);
        self.write(
            &format!("Content/Mat/{name}.fmi"),
            to_canonical_json(&source).as_bytes(),
        );
    }

    fn request(&self, out: &str, jobs: usize) -> CookRequest {
        let mut request =
            CookRequest::new(&self.root(), &self.dir.path().join(out), "Win64", "test");
        request.jobs = jobs;
        request
    }

    fn cook_with(
        &self,
        out: &str,
        jobs: usize,
        textures: &TextureProcessor,
    ) -> Result<CookReport, CookError> {
        let ddc = || fe_ddc::Ddc::open(self.dir.path().join("ddc"));
        let materials = MaterialProcessor::with_ddc(ddc());
        let instances = crate::MaterialInstanceProcessor::with_ddc(ddc());
        let processors: [&dyn Processor; 6] = [
            &MapProcessor,
            &MeshProcessor,
            &materials,
            &instances,
            textures,
            &SceneProcessor,
        ];
        cook_project_with(&self.request(out, jobs), &processors)
    }

    fn ddc(&self) -> TextureProcessor {
        TextureProcessor::with_ddc(fe_ddc::Ddc::open(self.dir.path().join("ddc")))
    }

    fn cook(&self, out: &str) -> CookReport {
        self.cook_with(out, 4, &self.ddc()).expect("cook")
    }

    fn output(&self, out: &str, file: &str) -> Vec<u8> {
        fs::read(self.dir.path().join(out).join(file)).expect("cooked file")
    }
}

fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = relative_path(dir, &path).expect("rel");
                files.insert(rel, fs::read(&path).expect("read"));
            }
        }
    }
    files
}

#[test]
fn imported_content_cooks_into_runtime_assets() {
    let project = Project::new();
    let report = project.cook("out");
    let kind = |name: &str| {
        report
            .manifest
            .assets
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.kind)
    };
    assert_eq!(kind("Mesh/Quad"), Some(AssetKind::Mesh));
    assert_eq!(kind("Mat/Mat"), Some(AssetKind::Material));
    assert_eq!(kind("Tex/Color"), Some(AssetKind::Texture));
    assert_eq!(kind("Scene"), Some(AssetKind::Scene));

    let color = fe_asset::texture::decode(&project.output("out", "Tex/Color.ctex")).expect("tex");
    assert_eq!(color.guid, Guid::from_u128(COLOR));
    assert_eq!(color.format, PixelFormat::Bc7Srgb);
    assert_eq!((color.width, color.height, color.mips.len()), (16, 8, 5));
    let normal = fe_asset::texture::decode(&project.output("out", "Tex/Normal.ctex")).expect("tex");
    assert_eq!(normal.format, PixelFormat::Bc5);
    let rough = fe_asset::texture::decode(&project.output("out", "Tex/Rough.ctex")).expect("tex");
    assert_eq!(
        rough.format,
        PixelFormat::Bc4,
        "gray linear data is one channel"
    );

    let mesh = fe_asset::mesh::decode(&project.output("out", "Mesh/Quad.cmesh")).expect("mesh");
    assert!(mesh.tangents.is_some(), "tangents generated from uv0");
    assert_eq!(mesh.submeshes[0].material, Guid::from_u128(MATERIAL));

    let material =
        fe_asset::material::decode(&project.output("out", "Mat/Mat.cmat")).expect("material");
    let slots: Vec<_> = material.textures.iter().map(|t| t.slot).collect();
    use fe_asset::material::TextureSlot as S;
    assert_eq!(
        slots,
        [S::BaseColor, S::Normal, S::Roughness],
        "sorted by slot"
    );

    let scene = fe_asset::scene::decode(&project.output("out", "Scene.cscene")).expect("scene");
    assert_eq!(scene.meshes(), [Guid::from_u128(MESH)]);
    let b = scene.nodes[2].bounds.expect("node B places a mesh");
    assert_eq!((b.min, b.max), ([10.0, 5.0, 0.0], [12.0, 7.0, 0.0]));
    let all = scene.bounds.expect("scene bounds");
    assert_eq!((all.min, all.max), ([10.0, 0.0, 0.0], [12.0, 7.0, 0.0]));
    assert_eq!(scene.nodes[1].world[3], [10.0, 0.0, 0.0, 1.0]);
}

#[test]
fn imported_cooks_are_deterministic_serial_and_parallel() {
    let project = Project::new();
    project
        .cook_with("serial", 1, &project.ddc())
        .expect("serial");
    // A cold cache for the second cook, so both actually encode.
    let cold = TextureProcessor::with_ddc(fe_ddc::Ddc::open(project.dir.path().join("ddc2")));
    project.cook_with("parallel", 8, &cold).expect("parallel");
    assert_eq!(
        tree(&project.dir.path().join("serial")),
        tree(&project.dir.path().join("parallel"))
    );
}

#[test]
fn textures_come_from_the_ddc_when_cooked_again() {
    let project = Project::new();
    let first = project.ddc();
    project.cook_with("a", 4, &first).expect("cook");
    assert_eq!(first.ddc_stats().hits, 0);
    // Another output directory (no cook DB to reuse): the encodes come from the DDC.
    let second = project.ddc();
    project.cook_with("b", 4, &second).expect("cook");
    assert_eq!(second.ddc_stats().hits, 3, "one hit per texture");
    assert_eq!(second.ddc_stats().misses, 0);
    assert_eq!(
        project.output("a", "Tex/Color.ctex"),
        project.output("b", "Tex/Color.ctex")
    );
}

#[test]
fn virtual_textures_cook_with_their_tile_section_and_come_from_the_ddc() {
    let project = Project::new();
    project.texture_with(
        "Tex/Rough",
        ROUGH,
        TextureSettings {
            virtual_texture: true,
            ..TextureSettings::for_usage(TextureUsage::Linear)
        },
        &png(256, 256, |x, y| {
            let v = ((x ^ y) & 0xFF) as u8;
            [v, v, v, 255]
        }),
    );
    let first = project.ddc();
    project.cook_with("a", 4, &first).expect("cook");
    let second = project.ddc();
    project.cook_with("b", 4, &second).expect("cook");
    assert_eq!(
        second.ddc_stats().misses,
        0,
        "the virtual texture comes from the DDC"
    );
    let a = project.output("a", "Tex/Rough.ctex");
    assert_eq!(a, project.output("b", "Tex/Rough.ctex"));
    let texture = fe_asset::texture::decode(&a).expect("decode");
    assert_eq!(texture.format, fe_asset::texture::PixelFormat::Bc4);
    let vt = texture.virtual_texture.as_ref().expect("virtual");
    assert_eq!((vt.tail_level, vt.tiles.len()), (1, 4));
    assert_eq!(
        vt.section.as_ref().map(|s| s.len() as u64),
        Some(vt.tile_section)
    );
}

#[test]
fn incremental_cooks_recook_only_what_an_edit_reaches() {
    let project = Project::new();
    project.cook("out");
    assert!(project.cook("out").cooked.is_empty(), "nothing changed");

    // A scene edit touches the scene only.
    project.scene(MESH);
    let text = fs::read_to_string(project.root().join("Content/Scene.fscene")).expect("scene");
    project.write(
        "Content/Scene.fscene",
        text.replace("10.0", "11.0").as_bytes(),
    );
    assert_eq!(project.cook("out").cooked, ["Scene"]);

    // New pixels recook the texture and the material that checks it, nothing else.
    project.texture(
        "Tex/Rough",
        ROUGH,
        TextureUsage::Linear,
        &png(8, 8, |_, _| [7, 7, 7, 255]),
    );
    assert_eq!(project.cook("out").cooked, ["Mat/Mat", "Tex/Rough"]);
}

#[test]
fn materials_reject_textures_that_do_not_suit_the_slot() {
    let project = Project::new();
    project.material(&[(TextureSlot::BaseColor, NORMAL)]);
    let err = project
        .cook_with("out0", 1, &project.ddc())
        .expect_err("a normal map as base color")
        .to_string();
    assert!(err.contains("base_color") && err.contains("usage"), "{err}");

    project.material(&[(TextureSlot::BaseColor, 0xDEAD)]);
    let err = project
        .cook_with("out1", 1, &project.ddc())
        .expect_err("dangling texture")
        .to_string();
    assert!(err.contains("not in the project"), "{err}");

    project.material(&[(TextureSlot::BaseColor, MESH)]);
    let err = project
        .cook_with("out2", 1, &project.ddc())
        .expect_err("a mesh as a texture")
        .to_string();
    assert!(err.contains("is not a texture"), "{err}");
}

#[test]
fn scenes_and_meshes_reject_dangling_references() {
    let project = Project::new();
    project.scene(0xDEAD);
    let err = project
        .cook_with("out", 1, &project.ddc())
        .expect_err("dangling mesh")
        .to_string();
    assert!(
        err.contains("node 'A'") && err.contains("not in the project"),
        "{err}"
    );

    let project = Project::new();
    fs::remove_file(project.root().join("Content/Mat/Mat.fmat")).expect("remove");
    let err = project
        .cook_with("out", 1, &project.ddc())
        .expect_err("dangling material")
        .to_string();
    assert!(err.contains("submesh 'Default'"), "{err}");
}

#[test]
fn a_texture_whose_image_changed_without_reimport_fails() {
    let project = Project::new();
    // Replace the image but keep the recorded hash: the sidecar check catches it.
    project.write(
        "Content/Tex/Color.ftex.png",
        &png(16, 8, |_, _| [1, 2, 3, 255]),
    );
    let err = project
        .cook_with("out", 1, &project.ddc())
        .expect_err("tampered sidecar")
        .to_string();
    assert!(err.contains("recorded hash"), "{err}");
}

#[test]
fn odd_sizes_fall_back_to_rgba8_and_mips_can_be_disabled() {
    let project = Project::new();
    project.texture(
        "Tex/Color",
        COLOR,
        TextureUsage::Color,
        &png(6, 3, |x, _| [(x * 40) as u8, 0, 0, 255]),
    );
    let path = project.root().join("Content/Tex/Normal.ftex");
    let text = fs::read_to_string(&path).expect("ftex");
    fs::write(&path, text.replace("\"mips\": true", "\"mips\": false")).expect("write");
    project.cook("out");
    let color = fe_asset::texture::decode(&project.output("out", "Tex/Color.ctex")).expect("tex");
    assert_eq!(color.format, PixelFormat::Rgba8Srgb);
    assert_eq!(color.mips.len(), 3); // 6x3, 3x1, 1x1
    let normal = fe_asset::texture::decode(&project.output("out", "Tex/Normal.ctex")).expect("tex");
    assert_eq!(normal.mips.len(), 1);
}

#[test]
fn on_the_fly_cooks_by_guid_match_the_project_cook() {
    let project = Project::new();
    project.cook("out");
    for (guid, file, kind) in [
        (SCENE, "Scene.cscene", AssetKind::Scene),
        (MESH, "Mesh/Quad.cmesh", AssetKind::Mesh),
        (MATERIAL, "Mat/Mat.cmat", AssetKind::Material),
        (COLOR, "Tex/Color.ctex", AssetKind::Texture),
    ] {
        let fly =
            cook_asset_on_the_fly(&project.root(), Guid::from_u128(guid)).expect("on the fly");
        assert_eq!(fly.kind, kind);
        assert_eq!(fly.bytes, project.output("out", file), "{file}");
    }
    let err = cook_asset_on_the_fly(&project.root(), Guid::from_u128(0xDEAD)).unwrap_err();
    assert!(matches!(err, CookError::UnresolvedReference(_)), "{err}");
}

#[test]
fn maps_place_scenes_and_reject_anything_else() {
    let project = Project::new();
    let place = |guid: u128| {
        boot_map().replace(
            "\"clear_color\"",
            &format!(
                "\"scenes\": [{{\"scene\": \"{}\", \"scale\": 2.0}}],\n    \"clear_color\"",
                Guid::from_u128(guid)
            ),
        )
    };
    project.write("Content/Maps/Boot.fmap", place(SCENE).as_bytes());
    project.cook("out");
    let map = fe_asset::map::decode(&project.output("out", "Maps/Boot.cmap")).expect("map");
    assert_eq!(map.settings.scenes.len(), 1);
    assert_eq!(map.settings.scenes[0].scene, Guid::from_u128(SCENE));
    assert_eq!(map.settings.scenes[0].scale, 2.0);

    for (guid, expected, out) in [
        (0xDEAD, "not in the project", "dangling"),
        (MESH, "is not a scene", "mesh"),
    ] {
        project.write("Content/Maps/Boot.fmap", place(guid).as_bytes());
        let err = project
            .cook_with(out, 1, &project.ddc())
            .expect_err("bad placement")
            .to_string();
        assert!(err.contains(expected), "{err}");
    }

    // Material overrides (D-031): GUID pairs in the cooked map; a missing material fails.
    const GLOSSY: u128 = 0x6000;
    project.instance("Glossy", GLOSSY, MATERIAL, |i| i.roughness = Some(0.25));
    let overriding = |to: u128| {
        boot_map().replace(
            "\"clear_color\"",
            &format!(
                "\"scenes\": [{{\"scene\": \"{}\", \"materials\": [{{\"from\": \"{}\", \
                 \"to\": \"{}\"}}]}}],\n    \"clear_color\"",
                Guid::from_u128(SCENE),
                Guid::from_u128(MATERIAL),
                Guid::from_u128(to)
            ),
        )
    };
    project.write("Content/Maps/Boot.fmap", overriding(GLOSSY).as_bytes());
    project.cook("out");
    let map = fe_asset::map::decode(&project.output("out", "Maps/Boot.cmap")).expect("map");
    assert_eq!(
        map.settings.scenes[0].materials,
        [(Guid::from_u128(MATERIAL), Guid::from_u128(GLOSSY))]
    );
    project.write("Content/Maps/Boot.fmap", overriding(0xDEAD).as_bytes());
    let err = project
        .cook_with("dangling-material", 1, &project.ddc())
        .expect_err("missing material")
        .to_string();
    assert!(err.contains("not in the project"), "{err}");
}

/// Material instances (D-031) cook to their parent's values with their overrides, recook when
/// the parent changes, and check their own texture overrides like a material does.
/// A material's shading model (D-031): absent from a standard material's file, `unlit` cooks to
/// the unlit model, and an instance takes its parent's.
#[test]
fn materials_cook_their_shading_model() {
    const UNLIT: u128 = 0x6100;
    let project = Project::new();
    project.instance("Flat", UNLIT, MATERIAL, |_| {});
    project.cook("out");
    let cooked = |project: &Project, name: &str| {
        fe_asset::material::decode(&project.output("out", &format!("Mat/{name}.cmat")))
            .expect("cmat")
            .shading
    };
    let path = "Content/Mat/Mat.fmat";
    let text = fs::read_to_string(project.root().join(path)).expect("mat");
    assert!(!text.contains("shading"), "standard is not written: {text}");
    assert_eq!(
        cooked(&project, "Mat"),
        fe_asset::material::ShadingModel::Standard
    );
    project.write(
        path,
        text.replace(
            "\"metallic\"",
            "\"shading\": \"unlit\",
  \"metallic\"",
        )
        .as_bytes(),
    );
    assert_eq!(project.cook("out").cooked, ["Mat/Flat", "Mat/Mat"]);
    for name in ["Mat", "Flat"] {
        assert_eq!(
            cooked(&project, name),
            fe_asset::material::ShadingModel::Unlit,
            "{name}"
        );
    }
}

/// A material's clear coat (D-031): absent from a coat-free material's file (no coat, roughness
/// 0.1), an instance overrides its weight and takes its parent's roughness.
#[test]
fn materials_cook_their_coat() {
    const SHINY: u128 = 0x6200;
    let project = Project::new();
    project.instance("Shiny", SHINY, MATERIAL, |i| i.coat = Some(0.75));
    project.cook("out");
    let cooked = |project: &Project, name: &str| {
        let m = fe_asset::material::decode(&project.output("out", &format!("Mat/{name}.cmat")))
            .expect("cmat");
        (m.coat, m.coat_roughness)
    };
    let path = "Content/Mat/Mat.fmat";
    let text = fs::read_to_string(project.root().join(path)).expect("mat");
    assert!(!text.contains("coat"), "no coat is not written: {text}");
    assert_eq!(cooked(&project, "Mat"), (0.0, 0.1));
    assert_eq!(cooked(&project, "Shiny"), (0.75, 0.1));
    project.write(
        path,
        text.replace(
            "\"metallic\"",
            "\"coat_roughness\": 0.3,
  \"metallic\"",
        )
        .as_bytes(),
    );
    project.cook("out");
    assert_eq!(cooked(&project, "Mat"), (0.0, 0.3));
    assert_eq!(cooked(&project, "Shiny"), (0.75, 0.3));
}

#[test]
fn material_instances_cook_to_their_parent_with_overrides() {
    const GLOSSY: u128 = 0x6000;
    let project = Project::new();
    project.instance("Glossy", GLOSSY, MATERIAL, |i| {
        i.roughness = Some(0.25);
        i.base_color = Some([0.5, 0.25, 0.125, 1.0]);
        i.textures.insert(TextureSlot::Roughness, None);
    });
    let report = project.cook("out");
    let entry = report
        .manifest
        .assets
        .iter()
        .find(|e| e.name == "Mat/Glossy")
        .expect("cooked");
    assert_eq!(entry.kind, AssetKind::Material);
    let cooked = |project: &Project| {
        fe_asset::material::decode(&project.output("out", "Mat/Glossy.cmat")).expect("cmat")
    };
    let m = cooked(&project);
    assert_eq!(
        (m.guid, m.name.as_str()),
        (Guid::from_u128(GLOSSY), "Glossy")
    );
    assert_eq!((m.roughness, m.metallic), (0.25, 0.0));
    assert_eq!(m.base_color, [0.5, 0.25, 0.125, 1.0]);
    let slots: Vec<_> = m.textures.iter().map(|t| (t.slot, t.texture)).collect();
    assert_eq!(
        slots,
        [
            (
                fe_asset::material::TextureSlot::BaseColor,
                Guid::from_u128(COLOR)
            ),
            (
                fe_asset::material::TextureSlot::Normal,
                Guid::from_u128(NORMAL)
            ),
        ],
        "the parent's textures, the roughness map removed"
    );

    // Editing the parent recooks the instance, which takes the new value it does not override.
    let text = fs::read_to_string(project.root().join("Content/Mat/Mat.fmat")).expect("mat");
    project.write(
        "Content/Mat/Mat.fmat",
        text.replace("\"metallic\": 0.0", "\"metallic\": 1.0")
            .as_bytes(),
    );
    assert_eq!(project.cook("out").cooked, ["Mat/Glossy", "Mat/Mat"]);
    assert_eq!(
        (cooked(&project).metallic, cooked(&project).roughness),
        (1.0, 0.25)
    );

    // Its own texture overrides are checked; its parent must be a material.
    project.instance("Glossy", GLOSSY, MATERIAL, |i| {
        i.textures.insert(
            TextureSlot::BaseColor,
            Some(TextureBinding {
                texture: AssetRef::new(Guid::from_u128(NORMAL)),
                uv: 0,
            }),
        );
    });
    let err = project
        .cook_with("out1", 1, &project.ddc())
        .expect_err("usage")
        .to_string();
    assert!(err.contains("base_color") && err.contains("usage"), "{err}");
    project.instance("Glossy", GLOSSY, MATERIAL, |_| {});
    project.instance("Twice", 0x6001, GLOSSY, |_| {});
    let err = project
        .cook_with("out2", 1, &project.ddc())
        .expect_err("parent")
        .to_string();
    assert!(err.contains("is not a material"), "{err}");
    project.instance("Twice", 0x6001, 0xDEAD, |_| {});
    let err = project
        .cook_with("out3", 1, &project.ddc())
        .expect_err("dangling")
        .to_string();
    assert!(err.contains("not in the project"), "{err}");
}

// ---------------------------------------------------------------------------------------------
// Layer stacks (D-031 slice 3b)

const STACK: u128 = 0x7000;

fn binding(guid: u128) -> TextureBinding {
    TextureBinding {
        texture: AssetRef::new(Guid::from_u128(guid)),
        uv: 0,
    }
}

fn fill(base_color: [f32; 4], metallic: f32, roughness: f32) -> crate::imported::LayerSource {
    crate::imported::LayerSource::Fill {
        base_color,
        metallic,
        roughness,
        occlusion: 1.0,
        emissive: [0.0; 3],
        height: 0.0,
    }
}

fn layer(name: &str, source: crate::imported::LayerSource) -> crate::imported::MaterialLayer {
    crate::imported::MaterialLayer {
        name: name.into(),
        source,
        mask: Vec::new(),
        opacity: 1.0,
        blend: crate::imported::LayerBlends::default(),
    }
}

impl Project {
    /// `Mat/Stack.fmat`: a grey-blue base (roughness 1, metallic 0) with `layers`.
    fn stack(
        &self,
        textures: &[(TextureSlot, u128)],
        layers: Vec<crate::imported::MaterialLayer>,
        bake_size: Option<[u32; 2]>,
    ) {
        let source = stack_source(textures, layers, bake_size);
        self.write(
            "Content/Mat/Stack.fmat",
            to_canonical_json(&source).as_bytes(),
        );
    }
}

/// `Mat/Stack`'s source: a blue base under `layers`.
fn stack_source(
    textures: &[(TextureSlot, u128)],
    layers: Vec<crate::imported::MaterialLayer>,
    bake_size: Option<[u32; 2]>,
) -> MaterialSource {
    MaterialSource {
        format: MATERIAL_FORMAT.into(),
        schema_version: SCHEMA_VERSION,
        guid: Guid::from_u128(STACK),
        name: "Stack".into(),
        base_color: [0.2, 0.4, 0.6, 1.0],
        metallic: 0.0,
        roughness: 1.0,
        emissive: [0.0; 3],
        shading: crate::imported::ShadingModel::Standard,
        coat: 0.0,
        coat_roughness: crate::imported::DEFAULT_COAT_ROUGHNESS,
        alpha_mode: AlphaMode::Opaque,
        alpha_cutoff: 0.5,
        double_sided: false,
        textures: textures.iter().map(|&(s, g)| (s, binding(g))).collect(),
        layers,
        bake_size,
        bake_virtual: false,
        compose: Default::default(),
    }
}

/// The cooked texture `file`'s level 0 as RGBA8 (the bakes below are 6 texels across, which
/// is not a multiple of 4, so they are stored uncompressed).
fn texels(project: &Project, file: &str) -> (PixelFormat, Vec<[u8; 4]>) {
    let t = fe_asset::texture::decode(&project.output("out", file)).expect("texture");
    let texels = t.mips[0].as_chunks::<4>().0.to_vec();
    (t.format, texels)
}

/// A layer stack cooks to a material that samples its baked textures with identity factors,
/// the textures being derived assets of the material holding the stack's values.
#[test]
fn stack_materials_bake_their_layers_into_derived_textures() {
    let project = Project::new();
    let mut red = layer("Red", fill([1.0, 0.0, 0.0, 1.0], 1.0, 0.2));
    red.opacity = 0.5;
    project.stack(&[], vec![red], Some([6, 6]));
    let report = project.cook("out");
    let derived = |suffix: &str| {
        report
            .manifest
            .assets
            .iter()
            .find(|e| e.name == format!("Mat/Stack~{suffix}"))
            .cloned()
    };
    let parent = Guid::from_u128(STACK);
    for suffix in ["base_color", "orm"] {
        let entry = derived(suffix).unwrap_or_else(|| panic!("{suffix} baked"));
        assert_eq!(entry.guid, derived_guid(parent, suffix));
        assert_eq!(entry.kind, AssetKind::Texture);
    }
    assert!(derived("normal").is_none(), "no normal map in the stack");
    assert!(derived("emissive").is_none(), "nothing emits");

    let m = fe_asset::material::decode(&project.output("out", "Mat/Stack.cmat")).expect("cmat");
    use fe_asset::material::TextureSlot as S;
    let slots: Vec<_> = m.textures.iter().map(|t| (t.slot, t.texture)).collect();
    assert_eq!(
        slots,
        [
            (S::BaseColor, derived_guid(parent, "base_color")),
            (S::MetallicRoughness, derived_guid(parent, "orm")),
        ]
    );
    assert_eq!(
        (m.base_color, m.metallic, m.roughness),
        ([1.0; 4], 1.0, 1.0)
    );
    assert_eq!(m.emissive, [0.0; 3]);

    // Half red over the base: linear (0.6, 0.2, 0.3), stored sRGB; roughness and metallic
    // halfway between the base's and the layer's.
    use crate::detmath::{linear_to_srgb8, unorm8};
    let (format, base) = texels(&project, "Mat/Stack~base_color.ctex");
    assert_eq!(format, PixelFormat::Rgba8Srgb);
    assert_eq!(base.len(), 36);
    let expected = [
        linear_to_srgb8(0.6),
        linear_to_srgb8(0.2),
        linear_to_srgb8(0.3),
        255,
    ];
    assert!(base.iter().all(|t| *t == expected), "{:?}", base[0]);
    let (format, orm) = texels(&project, "Mat/Stack~orm.ctex");
    assert_eq!(format, PixelFormat::Rgba8);
    assert_eq!(orm[0], [255, unorm8(0.6), unorm8(0.5), 255]);

    // Nothing changed: nothing recooks; the incremental output matches a clean cook.
    assert!(project.cook("out").cooked.is_empty());
    project.cook("clean");
    assert_eq!(
        tree(&project.dir.path().join("out")),
        tree(&project.dir.path().join("clean"))
    );
}

/// Textures in a stack (a tiled texture set, a mask) are inputs of the material: editing one
/// recooks it. Normal maps, occlusion and emission add their baked textures.
#[test]
fn stack_bakes_read_their_textures_and_add_the_channels_they_use() {
    use crate::imported::{LayerMask, LayerSource, MaskChannel, MaskCombine, UvTransform};
    let project = Project::new();
    let mut tiles = layer(
        "Tiles",
        LayerSource::TextureSet {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 0.5,
            emissive: [0.0; 3],
            height_scale: 1.0,
            hex: None,
            textures: [
                (TextureSlot::BaseColor, binding(COLOR)),
                (TextureSlot::Normal, binding(NORMAL)),
            ]
            .into_iter()
            .collect(),
            transform: UvTransform {
                scale: [2.0, 2.0],
                offset: [0.0, 0.0],
            },
        },
    );
    tiles.mask.push(LayerMask::Texture {
        texture: AssetRef::new(Guid::from_u128(ROUGH)),
        channel: MaskChannel::R,
        invert: false,
        range: [0.0, 1.0],
        transform: UvTransform::default(),
        combine: MaskCombine::Multiply,
    });
    // Emission and occlusion only: the other channels pass through.
    let mut glow = layer(
        "Glow",
        LayerSource::Fill {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            occlusion: 0.5,
            emissive: [2.0, 1.0, 0.0],
            height: 0.0,
        },
    );
    glow.blend.base_color = crate::imported::BlendMode::PassThrough;
    glow.blend.metallic = crate::imported::BlendMode::PassThrough;
    glow.blend.roughness = crate::imported::BlendMode::PassThrough;
    glow.blend.normal = crate::imported::NormalBlendMode::PassThrough;
    project.stack(&[], vec![tiles, glow], None);
    let report = project.cook("out");
    let names: Vec<&str> = report
        .manifest
        .assets
        .iter()
        .map(|e| e.name.as_str())
        .filter(|n| n.starts_with("Mat/Stack~"))
        .collect();
    assert_eq!(
        names,
        [
            "Mat/Stack~base_color",
            "Mat/Stack~emissive",
            "Mat/Stack~normal",
            "Mat/Stack~orm"
        ]
    );
    // Default size: the 16×16 normal map tiled twice.
    let base = fe_asset::texture::decode(&project.output("out", "Mat/Stack~base_color.ctex"))
        .expect("texture");
    assert_eq!((base.width, base.height), (32, 32));
    let normal =
        fe_asset::texture::decode(&project.output("out", "Mat/Stack~normal.ctex")).expect("n");
    assert_eq!(normal.format, PixelFormat::Bc5);
    assert!(
        normal.roughness.is_some(),
        "normal maps get their roughness companion"
    );
    let m = fe_asset::material::decode(&project.output("out", "Mat/Stack.cmat")).expect("cmat");
    assert_eq!(m.emissive, [2.0; 3], "the peak emission is the factor");
    use fe_asset::material::TextureSlot as S;
    let slots: Vec<_> = m.textures.iter().map(|t| t.slot).collect();
    assert_eq!(
        slots,
        [
            S::BaseColor,
            S::Normal,
            S::MetallicRoughness,
            S::Occlusion,
            S::Emissive
        ]
    );
    assert_eq!(
        m.textures[2].texture, m.textures[3].texture,
        "occlusion reads the orm texture"
    );

    // A new image for the tiled texture recooks the stack.
    let before = project.output("out", "Mat/Stack~base_color.ctex");
    project.texture(
        "Tex/Color",
        COLOR,
        TextureUsage::Color,
        &png(16, 8, |x, _| [255, (x * 16) as u8, 0, 255]),
    );
    let report = project.cook("out");
    assert!(
        report.cooked.contains(&"Mat/Stack".to_owned()),
        "{:?}",
        report.cooked
    );
    assert!(
        before != project.output("out", "Mat/Stack~base_color.ctex"),
        "rebaked"
    );
    // And so does a new image for the mask.
    let before = project.output("out", "Mat/Stack~base_color.ctex");
    project.texture(
        "Tex/Rough",
        ROUGH,
        TextureUsage::Linear,
        &png(8, 8, |_, _| [255, 255, 255, 255]),
    );
    let report = project.cook("out");
    assert!(
        report.cooked.contains(&"Mat/Stack".to_owned()),
        "{:?}",
        report.cooked
    );
    assert!(
        before != project.output("out", "Mat/Stack~base_color.ctex"),
        "rebaked"
    );
}

/// An instance of a stack material bakes the stack with its overrides into textures of its
/// own.
#[test]
fn stack_material_instances_bake_their_own_textures() {
    const WARM: u128 = 0x7100;
    let project = Project::new();
    let mut red = layer("Red", fill([1.0, 0.0, 0.0, 1.0], 1.0, 0.2));
    red.opacity = 0.5;
    project.stack(&[], vec![red], Some([6, 6]));
    project.instance("Warm", WARM, STACK, |i| {
        i.base_color = Some([1.0, 1.0, 0.0, 1.0]);
    });
    let report = project.cook("out");
    let m = fe_asset::material::decode(&project.output("out", "Mat/Warm.cmat")).expect("cmat");
    assert_eq!(
        m.textures[0].texture,
        derived_guid(Guid::from_u128(WARM), "base_color")
    );
    assert!(
        report
            .manifest
            .assets
            .iter()
            .any(|e| e.name == "Mat/Warm~base_color")
    );
    // Half red over yellow: (1, 0.5, 0).
    use crate::detmath::linear_to_srgb8;
    let (_, base) = texels(&project, "Mat/Warm~base_color.ctex");
    assert_eq!(base[0], [255, linear_to_srgb8(0.5), 0, 255]);
}

#[test]
fn stacks_reject_what_they_cannot_bake() {
    use crate::imported::{LayerMask, MaskChannel, MaskCombine, UvTransform};
    let cook_err = |project: &Project| project.cook_with("out", 1, &project.ddc()).unwrap_err();
    // A colour texture as a mask.
    let project = Project::new();
    let mut masked = layer("Masked", fill([1.0; 4], 0.0, 1.0));
    masked.mask.push(LayerMask::Texture {
        texture: AssetRef::new(Guid::from_u128(COLOR)),
        channel: MaskChannel::G,
        invert: false,
        range: [0.0, 1.0],
        transform: UvTransform::default(),
        combine: MaskCombine::Multiply,
    });
    project.stack(&[], vec![masked], None);
    let err = cook_err(&project);
    assert!(err.to_string().contains("its use needs Linear"), "{err}");
    // Texture coordinate set 1.
    let project = Project::new();
    project.stack(
        &[(TextureSlot::BaseColor, COLOR)],
        vec![layer("A", fill([1.0; 4], 0.0, 1.0))],
        None,
    );
    let path = project.root().join("Content/Mat/Stack.fmat");
    let text = fs::read_to_string(&path).expect("stack");
    project.write(
        "Content/Mat/Stack.fmat",
        text.replace("\"uv\": 0", "\"uv\": 1").as_bytes(),
    );
    let err = cook_err(&project);
    assert!(err.to_string().contains("coordinate set 0"), "{err}");
    // A backwards mask range.
    let project = Project::new();
    let mut backwards = layer("B", fill([1.0; 4], 0.0, 1.0));
    backwards.mask.push(LayerMask::Texture {
        texture: AssetRef::new(Guid::from_u128(ROUGH)),
        channel: MaskChannel::R,
        invert: false,
        range: [0.8, 0.2],
        transform: UvTransform::default(),
        combine: MaskCombine::Multiply,
    });
    project.stack(&[], vec![backwards], None);
    let err = cook_err(&project);
    assert!(err.to_string().contains("run backwards"), "{err}");
    // Noise out of range, a flat height blend, a specular texture.
    let bad = [
        (
            LayerMask::Noise {
                kind: crate::imported::NoiseType::Value,
                period: [4, 0],
                octaves: 1,
                gain: 0.5,
                seed: 0,
                invert: false,
                range: [0.0, 1.0],
                combine: MaskCombine::Multiply,
            },
            "noise period",
        ),
        (
            LayerMask::Noise {
                kind: crate::imported::NoiseType::Value,
                period: [4, 4],
                octaves: 9,
                gain: 0.5,
                seed: 0,
                invert: false,
                range: [0.0, 1.0],
                combine: MaskCombine::Multiply,
            },
            "noise octaves",
        ),
        (
            LayerMask::HeightBlend {
                contrast: 0.0,
                offset: 0.0,
                combine: MaskCombine::Multiply,
            },
            "contrast",
        ),
    ];
    for (mask, expected) in bad {
        let project = Project::new();
        let mut l = layer("Bad", fill([1.0; 4], 0.0, 1.0));
        l.mask.push(mask);
        project.stack(&[], vec![l], None);
        let err = cook_err(&project);
        assert!(err.to_string().contains(expected), "{err}");
    }
    let project = Project::new();
    project.stack(
        &[(TextureSlot::Specular, COLOR)],
        vec![layer("A", fill([1.0; 4], 0.0, 1.0))],
        None,
    );
    let err = cook_err(&project);
    assert!(err.to_string().contains("not baked"), "{err}");
}

/// A height blend shows a layer where it stands above the material's height map; noise masks
/// vary over the texture.
#[test]
fn stacks_bake_height_blends_and_noise() {
    use crate::detmath::linear_to_srgb8;
    use crate::imported::{LayerMask, LayerSource, MaskCombine, NoiseType};
    const HEIGHT: u128 = 0x7200;
    let project = Project::new();
    // Low (0.2) on the left half, high (0.8) on the right, at the bake's resolution.
    project.texture(
        "Tex/Height",
        HEIGHT,
        TextureUsage::Linear,
        &png(6, 6, |x, _| {
            let v = if x < 3 { 51 } else { 204 };
            [v, v, v, 255]
        }),
    );
    let mut moss = layer("Moss", fill([0.0, 1.0, 0.0, 1.0], 0.0, 1.0));
    if let LayerSource::Fill { height, .. } = &mut moss.source {
        *height = 0.5;
    }
    moss.mask.push(LayerMask::HeightBlend {
        contrast: 1000.0,
        offset: 0.0,
        combine: MaskCombine::Multiply,
    });
    project.stack(&[(TextureSlot::Height, HEIGHT)], vec![moss], Some([6, 6]));
    project.cook("out");
    let (_, base) = texels(&project, "Mat/Stack~base_color.ctex");
    let below = [
        linear_to_srgb8(0.2),
        linear_to_srgb8(0.4),
        linear_to_srgb8(0.6),
        255,
    ];
    for (i, t) in base.iter().enumerate() {
        let expected = if i % 6 < 3 { [0, 255, 0, 255] } else { below };
        assert_eq!(*t, expected, "texel {i}");
    }

    // Cellular noise over red: some texels red, some the base, the same on a clean cook.
    let mut spots = layer("Spots", fill([1.0, 0.0, 0.0, 1.0], 0.0, 1.0));
    spots.mask.push(LayerMask::Noise {
        kind: NoiseType::Cellular,
        period: [2, 2],
        octaves: 1,
        gain: 0.5,
        seed: 3,
        invert: true,
        range: [0.4, 0.6],
        combine: MaskCombine::Multiply,
    });
    project.stack(&[], vec![spots], Some([6, 6]));
    project.cook("out");
    let (_, base) = texels(&project, "Mat/Stack~base_color.ctex");
    assert!(base.contains(&[255, 0, 0, 255]), "{base:?}");
    assert!(base.contains(&below), "{base:?}");
    project.cook("clean");
    assert_eq!(
        project.output("out", "Mat/Stack~base_color.ctex"),
        project.output("clean", "Mat/Stack~base_color.ctex")
    );
}

/// Noise and height-blend masks written with only their type take documented defaults.
#[test]
fn noise_and_height_blend_masks_default_their_fields() {
    use crate::imported::{LayerMask, MaskCombine, NoiseType};
    let noise: LayerMask = serde_json::from_str(r#"{"type": "noise"}"#).expect("noise");
    assert_eq!(
        noise,
        LayerMask::Noise {
            kind: NoiseType::Gradient,
            period: [4, 4],
            octaves: 1,
            gain: 0.5,
            seed: 0,
            invert: false,
            range: [0.0, 1.0],
            combine: MaskCombine::Multiply,
        }
    );
    let written: serde_json::Value =
        serde_json::from_str(&to_canonical_json(&noise)).expect("json");
    assert_eq!(
        written,
        serde_json::json!({"type": "noise", "period": [4, 4]}),
        "defaults are left out"
    );
    let height: LayerMask = serde_json::from_str(r#"{"type": "height_blend"}"#).expect("height");
    assert_eq!(
        height,
        LayerMask::HeightBlend {
            contrast: 8.0,
            offset: 0.0,
            combine: MaskCombine::Multiply,
        }
    );
}

impl Project {
    /// Rewrites `Mat/Stack.fmat` through `edit`.
    fn edit_stack(&self, edit: impl FnOnce(&mut MaterialSource)) {
        let path = self.root().join("Content/Mat/Stack.fmat");
        let mut source: MaterialSource =
            serde_json::from_str(&fs::read_to_string(&path).expect("stack")).expect("parse");
        edit(&mut source);
        self.write(
            "Content/Mat/Stack.fmat",
            to_canonical_json(&source).as_bytes(),
        );
    }
}

/// `bake_virtual` bakes virtual textures, by default at the largest side the stack reads
/// rounded up to a size a virtual texture can have; sizes it cannot have are refused.
#[test]
fn stacks_bake_virtual_textures_when_asked() {
    use crate::imported::{LayerSource, UvTransform};
    let cook_err = |project: &Project| project.cook_with("out", 1, &project.ddc()).unwrap_err();
    let project = Project::new();
    let tiles = layer(
        "Tiles",
        LayerSource::TextureSet {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 0.5,
            emissive: [0.0; 3],
            height_scale: 1.0,
            hex: None,
            textures: [(TextureSlot::Normal, binding(NORMAL))]
                .into_iter()
                .collect(),
            transform: UvTransform {
                scale: [2.0, 2.0],
                offset: [0.0, 0.0],
            },
        },
    );
    project.stack(&[], vec![tiles], None);
    project.edit_stack(|m| m.bake_virtual = true);
    let report = project.cook("out");
    for suffix in ["base_color", "orm", "normal"] {
        let t =
            fe_asset::texture::decode(&project.output("out", &format!("Mat/Stack~{suffix}.ctex")))
                .expect("texture");
        assert_eq!(
            (t.width, t.height),
            (256, 256),
            "{suffix}: 32 (16 tiled twice) rounds up to the smallest virtual size"
        );
        assert!(t.virtual_texture.is_some(), "{suffix} is virtual");
    }
    assert!(
        report
            .manifest
            .assets
            .iter()
            .any(|e| e.name == "Mat/Stack~normal")
    );

    // Sizes a virtual texture cannot have, and a virtual bake without layers.
    project.edit_stack(|m| m.bake_size = Some([300, 300]));
    let err = cook_err(&project);
    assert!(
        err.to_string().contains("a virtual bake must be square"),
        "{err}"
    );
    project.edit_stack(|m| m.bake_size = Some([256, 512]));
    let err = cook_err(&project);
    assert!(
        err.to_string().contains("a virtual bake must be square"),
        "{err}"
    );
    project.edit_stack(|m| {
        m.bake_size = None;
        m.layers.clear();
    });
    let err = cook_err(&project);
    assert!(err.to_string().contains("materials with layers"), "{err}");
}

/// A hex-tiled texture set bakes differently from plain tiling, the same on every cook; bad
/// settings are refused and `"hex": {}` takes the defaults.
#[test]
fn stacks_bake_hex_tiled_texture_sets() {
    use crate::imported::{HexTiling, LayerSource, UvTransform};
    let cook_err = |project: &Project| project.cook_with("out", 1, &project.ddc()).unwrap_err();
    let set = |hex: Option<HexTiling>| {
        layer(
            "Tiles",
            LayerSource::TextureSet {
                base_color: [1.0; 4],
                metallic: 0.0,
                roughness: 0.5,
                emissive: [0.0; 3],
                height_scale: 1.0,
                hex,
                textures: [(TextureSlot::BaseColor, binding(COLOR))]
                    .into_iter()
                    .collect(),
                transform: UvTransform {
                    scale: [3.0, 3.0],
                    offset: [0.0, 0.0],
                },
            },
        )
    };
    let hex = HexTiling {
        cells: [4, 4],
        sharpness: 4,
        rotate: true,
        seed: 0,
    };
    let project = Project::new();
    project.texture(
        "Tex/Color",
        COLOR,
        TextureUsage::Color,
        &png(8, 8, |x, y| [(x * 32) as u8, (y * 32) as u8, 64, 255]),
    );
    project.stack(&[], vec![set(None)], Some([6, 6]));
    project.cook("out");
    let plain = texels(&project, "Mat/Stack~base_color.ctex").1;
    project.stack(&[], vec![set(Some(hex))], Some([6, 6]));
    project.cook("out");
    let hexed = texels(&project, "Mat/Stack~base_color.ctex").1;
    assert_ne!(plain, hexed);
    project.cook("clean");
    assert_eq!(
        project.output("out", "Mat/Stack~base_color.ctex"),
        project.output("clean", "Mat/Stack~base_color.ctex")
    );
    for (bad, expected) in [
        (
            HexTiling {
                cells: [0, 4],
                ..hex
            },
            "cells",
        ),
        (
            HexTiling {
                sharpness: 17,
                ..hex
            },
            "sharpness",
        ),
    ] {
        project.stack(&[], vec![set(Some(bad))], Some([6, 6]));
        let err = cook_err(&project);
        assert!(err.to_string().contains(expected), "{err}");
    }
    let defaults: HexTiling = serde_json::from_str("{}").expect("hex");
    assert_eq!(defaults, hex);
}

/// A layer can take another material's values and textures (a library preset): it bakes as
/// the equivalent texture set would, the material is a tracked input, an instance can stand
/// in for it, and materials with layers, the material itself and non-materials are refused.
#[test]
fn stack_layers_take_other_materials_as_sources() {
    use crate::imported::{LayerSource, UvTransform};
    let cook_err = |project: &Project| project.cook_with("out", 1, &project.ddc()).unwrap_err();
    let tiling = UvTransform {
        scale: [2.0, 2.0],
        offset: [0.0, 0.0],
    };
    let from = |material: u128| {
        let mut l = layer(
            "Used",
            LayerSource::Material {
                material: AssetRef::new(Guid::from_u128(material)),
                transform: tiling,
                hex: None,
            },
        );
        l.opacity = 0.75;
        l
    };
    let baked = |project: &Project| {
        ["base_color", "orm", "normal"]
            .map(|s| project.output("out", &format!("Mat/Stack~{s}.ctex")))
    };
    let project = Project::new();
    project.stack(&[], vec![from(MATERIAL)], Some([6, 6]));
    project.cook("out");
    let used = baked(&project);
    // `Mat/Mat` is white, roughness 1, with colour, normal and roughness textures.
    let mut same = layer(
        "Used",
        LayerSource::TextureSet {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            height_scale: 1.0,
            hex: None,
            textures: [
                (TextureSlot::BaseColor, binding(COLOR)),
                (TextureSlot::Normal, binding(NORMAL)),
                (TextureSlot::Roughness, binding(ROUGH)),
            ]
            .into_iter()
            .collect(),
            transform: tiling,
        },
    );
    same.opacity = 0.75;
    project.stack(&[], vec![same], Some([6, 6]));
    project.cook("out");
    assert_eq!(used, baked(&project), "the same bake as the texture set");

    // Editing the material rebakes the stack.
    project.stack(&[], vec![from(MATERIAL)], Some([6, 6]));
    project.cook("out");
    project.material(&[(TextureSlot::BaseColor, COLOR)]);
    let report = project.cook("out");
    assert!(
        report.cooked.contains(&"Mat/Stack".to_owned()),
        "{:?}",
        report.cooked
    );
    assert_ne!(
        used[1],
        project.output("out", "Mat/Stack~orm.ctex"),
        "without its roughness texture"
    );

    // An instance of it stands in, with its overrides.
    const SMOOTH: u128 = 0x7300;
    project.instance("Smooth", SMOOTH, MATERIAL, |i| i.roughness = Some(0.2));
    project.stack(&[], vec![from(SMOOTH)], Some([6, 6]));
    project.cook("out");
    let (_, orm) = texels(&project, "Mat/Stack~orm.ctex");
    // Roughness 0.25 × 1 (the base) + 0.75 × 0.2.
    assert_eq!(orm[0][1], crate::detmath::unorm8(0.25 + 0.75 * 0.2));

    // Refused: a material with layers, the material itself, a texture.
    project.stack(&[], vec![layer("A", fill([0.5; 4], 0.0, 1.0))], None);
    let stack =
        std::fs::read_to_string(project.root().join("Content/Mat/Stack.fmat")).expect("stack");
    project.write(
        "Content/Mat/Mat.fmat",
        stack
            .replace(
                &Guid::from_u128(STACK).to_string(),
                &Guid::from_u128(MATERIAL).to_string(),
            )
            .replace("\"Stack\"", "\"Mat\"")
            .as_bytes(),
    );
    project.stack(&[], vec![from(MATERIAL)], None);
    let err = cook_err(&project);
    assert!(err.to_string().contains("has layers of its own"), "{err}");
    project.stack(&[], vec![from(STACK)], None);
    let err = cook_err(&project);
    assert!(err.to_string().contains("its own layer's source"), "{err}");
    project.material(&[]);
    project.stack(&[], vec![from(COLOR)], None);
    let err = cook_err(&project);
    assert!(err.to_string().contains("is not a material"), "{err}");
}

/// An instance of a stack material whose stack reads textures bakes them: the instance
/// resolves its parent's references.
#[test]
fn instances_of_textured_stacks_bake() {
    use crate::imported::{LayerSource, UvTransform};
    const WARM: u128 = 0x7400;
    let project = Project::new();
    let tiles = layer(
        "Tiles",
        LayerSource::TextureSet {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 0.5,
            emissive: [0.0; 3],
            height_scale: 1.0,
            hex: None,
            textures: [(TextureSlot::BaseColor, binding(COLOR))]
                .into_iter()
                .collect(),
            transform: UvTransform::default(),
        },
    );
    project.stack(&[], vec![tiles], Some([6, 6]));
    project.instance("Warm", WARM, STACK, |i| i.roughness = Some(0.3));
    let report = project.cook("out");
    assert!(
        report
            .manifest
            .assets
            .iter()
            .any(|e| e.name == "Mat/Warm~base_color"),
        "{:?}",
        report.cooked
    );
}

#[test]
fn editor_previews_resolve_an_unsaved_stack_as_the_bake_does() {
    use crate::imported::{LayerSource, UvTransform};
    let project = Project::new();
    let tiling = UvTransform {
        scale: [2.0, 2.0],
        offset: [0.0, 0.0],
    };
    let used = layer(
        "Used",
        LayerSource::Material {
            material: AssetRef::new(Guid::from_u128(MATERIAL)),
            transform: tiling,
            hex: None,
        },
    );
    // Never written: an editor document with unsaved changes.
    let file = project.root().join("Content/Mat/Stack.fmat");
    let previews = |layers| {
        let value = serde_json::to_value(stack_source(&[], layers, None)).expect("json");
        crate::material_previews(&project.root(), None, &file, &value, 8)
    };
    let from_material = previews(vec![used.clone()]).expect("previews");
    assert_eq!(from_material.layers.len(), 1);
    assert!(
        from_material
            .base
            .texels
            .iter()
            .all(|&t| t == [0.2, 0.4, 0.6, 1.0])
    );
    // The same as the texture set the bake resolves it to (`Mat/Mat`'s textures, tiled).
    let set = layer(
        "Used",
        LayerSource::TextureSet {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            height_scale: 1.0,
            hex: None,
            textures: [
                (TextureSlot::BaseColor, binding(COLOR)),
                (TextureSlot::Normal, binding(NORMAL)),
                (TextureSlot::Roughness, binding(ROUGH)),
            ]
            .into_iter()
            .collect(),
            transform: tiling,
        },
    );
    assert_eq!(from_material, previews(vec![set]).expect("previews"));
    // The colour texture shows through: not one colour.
    let after = &from_material.layers[0].after.texels;
    assert!(after.iter().any(|t| t != &after[0]));
    // A duplicate GUID elsewhere, which stops a cook, does not stop the thumbnails.
    project.write("Content/Maps/Copy.fmap", boot_map().as_bytes());
    assert!(previews(vec![used.clone()]).is_ok());
    // A reference to no asset is the bake's error.
    let mut missing = used;
    missing.source = LayerSource::Material {
        material: AssetRef::new(Guid::from_u128(0xdead)),
        transform: tiling,
        hex: None,
    };
    let e = previews(vec![missing]).unwrap_err().to_string();
    assert!(e.contains("is not in the project"), "{e}");
}

/// `compose: composed` cooks the stack's compose program in place of baked textures: no
/// derived assets, identity factors, and the textures the program reads with how the kernel
/// reads them back. Sizes must be square powers of two, sources must not be virtual.
#[test]
fn composed_stacks_cook_their_program_instead_of_textures() {
    use crate::imported::{ComposeMode, LayerSource, UvTransform};
    use fe_asset::material::{ComposeRead, ComposeTexture};
    let cook_err = |project: &Project| project.cook_with("out", 1, &project.ddc()).unwrap_err();
    let project = Project::new();
    let tiles = layer(
        "Tiles",
        LayerSource::TextureSet {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 0.5,
            emissive: [0.0; 3],
            height_scale: 1.0,
            hex: None,
            textures: [
                (TextureSlot::BaseColor, binding(COLOR)),
                (TextureSlot::Normal, binding(NORMAL)),
                (TextureSlot::Roughness, binding(ROUGH)),
            ]
            .into_iter()
            .collect(),
            transform: UvTransform {
                scale: [2.0, 2.0],
                offset: [0.0, 0.0],
            },
        },
    );
    project.stack(&[], vec![tiles], None);
    project.edit_stack(|m| m.compose = ComposeMode::Composed);
    let report = project.cook("out");
    let cooked =
        fe_asset::material::decode(&project.output("out", "Mat/Stack.cmat")).expect("material");
    assert!(cooked.textures.is_empty());
    assert_eq!(
        (
            cooked.base_color,
            cooked.metallic,
            cooked.roughness,
            cooked.emissive
        ),
        ([1.0; 4], 1.0, 1.0, [1.0; 3])
    );
    let composed = cooked.composed.expect("composed");
    assert_eq!(composed.size, 256, "32 (16 tiled twice) rounds up to 256");
    assert_eq!(composed.words[0], fe_material::program::VERSION);
    assert_eq!(composed.words[3], 3, "three texture slots");
    let mut textures = composed.textures.clone();
    textures.sort_by_key(|t| t.texture);
    let read = |guid: u128, read| ComposeTexture {
        texture: Guid::from_u128(guid),
        read,
    };
    let mut expected = vec![
        read(COLOR, ComposeRead::Rgba),
        read(NORMAL, ComposeRead::NormalMap),
        read(ROUGH, ComposeRead::Gray),
    ];
    expected.sort_by_key(|t| t.texture);
    assert_eq!(textures, expected);
    assert!(
        !report
            .manifest
            .assets
            .iter()
            .any(|e| e.name.starts_with("Mat/Stack~")),
        "nothing is baked"
    );

    project.edit_stack(|m| m.bake_size = Some([512, 512]));
    project.cook("out");
    let cooked =
        fe_asset::material::decode(&project.output("out", "Mat/Stack.cmat")).expect("material");
    assert_eq!(cooked.composed.expect("composed").size, 512);
    project.edit_stack(|m| m.bake_size = Some([512, 256]));
    let err = cook_err(&project);
    assert!(
        err.to_string().contains("square and a power of two"),
        "{err}"
    );
    project.edit_stack(|m| {
        m.bake_size = None;
        m.bake_virtual = true;
    });
    let err = cook_err(&project);
    assert!(err.to_string().contains("not composed ones"), "{err}");
    project.edit_stack(|m| m.bake_virtual = false);
    // A virtual source: the kernel would see its tail only.
    project.texture_with(
        "Tex/Color",
        COLOR,
        TextureSettings {
            virtual_texture: true,
            ..TextureSettings::for_usage(TextureUsage::Color)
        },
        &png(256, 256, |x, y| [x as u8, y as u8, 100, 255]),
    );
    let err = cook_err(&project);
    assert!(err.to_string().contains("which is virtual"), "{err}");
    // Cooked (the default when cooking) bakes as before.
    project.edit_stack(|m| m.compose = ComposeMode::Cooked);
    project.cook("out");
    let cooked =
        fe_asset::material::decode(&project.output("out", "Mat/Stack.cmat")).expect("material");
    assert!(cooked.composed.is_none() && !cooked.textures.is_empty());
    project.edit_stack(|m| m.layers.clear());
    let err = cook_err(&project);
    assert!(
        err.to_string()
            .contains("compose is for materials with layers"),
        "{err}"
    );
}
