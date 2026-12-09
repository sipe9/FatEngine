//! Validation rules: each with content that passes and content that fails.

use std::collections::BTreeMap;
use std::path::Path;

use fe_asset::{AssetRef, Guid};

use crate::bulk::BulkRef;
use crate::hash::ContentHash;
use crate::imported::{
    self, AlphaMode, Attribute, Bounds, ImageContainer, ImageInfo, MATERIAL_FORMAT, MESH_FORMAT,
    MaterialSource, MeshSource, SCHEMA_VERSION, Stream, Submesh, TEXTURE_FORMAT, TextureBinding,
    TextureSettings, TextureSlot, TextureSource, TextureUsage,
};
use crate::validate::{Severity, ValidationConfig, validate};

struct Project {
    dir: tempfile::TempDir,
    next: u128,
}

type Found = Vec<(Severity, String, String)>;

impl Project {
    fn new() -> Project {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("Content")).unwrap();
        Project { dir, next: 1 }
    }

    fn guid(&mut self) -> Guid {
        self.next += 1;
        Guid::from_u128(0xABC0_0000 + self.next)
    }

    fn write(&self, rel: &str, text: &str, sidecar: Option<(&str, &[u8])>) {
        let path = self.dir.path().join("Content").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        if let Some((file, bytes)) = sidecar {
            std::fs::write(path.with_file_name(file), bytes).unwrap();
        }
    }

    fn texture(&mut self, name: &str, w: u32, h: u32, usage: TextureUsage) -> Guid {
        let guid = self.guid();
        let leaf = name.rsplit('/').next().unwrap().to_owned();
        let image = b"png".to_vec();
        let sidecar = format!("{leaf}.ftex.png");
        let t = TextureSource {
            format: TEXTURE_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid,
            name: leaf.clone(),
            image: ImageInfo {
                container: ImageContainer::Png,
                width: w,
                height: h,
                channels: 4,
                bits: 8,
            },
            settings: TextureSettings::for_usage(usage),
            bulk: vec![BulkRef {
                file: sidecar.clone(),
                hash: ContentHash::of(&image),
            }],
        };
        self.write(
            &format!("{name}.ftex"),
            &imported::to_canonical_json(&t),
            Some((&sidecar, &image)),
        );
        guid
    }

    fn material(&mut self, name: &str, textures: &[(TextureSlot, Guid)]) -> Guid {
        self.material_with(name, textures, |_| {})
    }

    fn material_with(
        &mut self,
        name: &str,
        textures: &[(TextureSlot, Guid)],
        edit: impl FnOnce(&mut MaterialSource),
    ) -> Guid {
        let guid = self.guid();
        let m = MaterialSource {
            format: MATERIAL_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid,
            name: name.into(),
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
                .map(|(slot, g)| {
                    (
                        *slot,
                        TextureBinding {
                            texture: AssetRef::new(*g),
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
        let mut m = m;
        edit(&mut m);
        self.write(
            &format!("{name}.fmat"),
            &imported::to_canonical_json(&m),
            None,
        );
        guid
    }

    fn mesh(&mut self, name: &str, triangles: u32, submeshes: u32, material: Guid) {
        let guid = self.guid();
        let leaf = name.rsplit('/').next().unwrap().to_owned();
        let bulk = vec![0u8; 16];
        let sidecar = format!("{leaf}.fmesh.bulk");
        let per = triangles / submeshes * 3;
        let m = MeshSource {
            format: MESH_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid,
            name: leaf,
            vertex_count: 3,
            index_count: triangles * 3,
            bounds: Bounds {
                min: [0.0; 3],
                max: [1.0; 3],
            },
            streams: vec![
                Stream {
                    attribute: Attribute::Position,
                    offset: 0,
                },
                Stream {
                    attribute: Attribute::Normal,
                    offset: 0,
                },
            ],
            index_offset: 0,
            submeshes: (0..submeshes)
                .map(|i| Submesh {
                    slot: format!("S{i}"),
                    material: AssetRef::new(material),
                    first_index: i * per,
                    index_count: per,
                })
                .collect(),
            virtual_geometry: false,
            bulk: vec![BulkRef {
                file: sidecar.clone(),
                hash: ContentHash::of(&bulk),
            }],
        };
        self.write(
            &format!("{name}.fmesh"),
            &imported::to_canonical_json(&m),
            Some((&sidecar, &bulk)),
        );
    }

    fn check(&self, config: &ValidationConfig) -> Found {
        let registry = crate::project_registry(self.dir.path(), None);
        validate(&registry, config)
            .findings
            .into_iter()
            .map(|f| (f.severity, f.asset, f.rule))
            .collect()
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn has(findings: &Found, asset: &str, rule: &str) -> bool {
    findings.iter().any(|(_, a, r)| a == asset && r == rule)
}

#[test]
fn clean_content_has_no_findings() {
    let mut p = Project::new();
    let albedo = p.texture("Props/Rock_albedo", 2048, 2048, TextureUsage::Color);
    let normal = p.texture("Props/Rock_normal", 2048, 2048, TextureUsage::Normal);
    let mat = p.material(
        "Props/Rock",
        &[
            (TextureSlot::BaseColor, albedo),
            (TextureSlot::Normal, normal),
        ],
    );
    p.mesh("Props/RockMesh", 1200, 2, mat);
    assert_eq!(p.check(&ValidationConfig::default()), Found::new());
}

#[test]
fn texture_size_and_power_of_two() {
    let mut p = Project::new();
    p.texture("Big", 16_384, 16_384, TextureUsage::Color);
    p.texture("Odd", 1000, 512, TextureUsage::Color);
    p.texture("Fine", 4096, 1024, TextureUsage::Color);
    let f = p.check(&ValidationConfig::default());
    assert!(has(&f, "Big", "texture.max_size"));
    assert!(has(&f, "Odd", "texture.power_of_two"));
    assert!(!has(&f, "Odd", "texture.max_size"));
    assert!(!has(&f, "Fine", "texture.power_of_two"));
    assert!(
        f.iter()
            .any(|(s, a, _)| a == "Big" && *s == Severity::Error)
    );
    assert!(
        f.iter()
            .all(|(s, a, r)| a != "Odd" || (*s == Severity::Warning && r == "texture.power_of_two"))
    );
}

#[test]
fn textures_must_suit_the_slot_they_are_bound_to() {
    let mut p = Project::new();
    let normal = p.texture("N", 512, 512, TextureUsage::Normal);
    let color = p.texture("C", 512, 512, TextureUsage::Color);
    p.material(
        "Wrong",
        &[
            (TextureSlot::BaseColor, normal),
            (TextureSlot::Normal, color),
        ],
    );
    p.material(
        "Right",
        &[
            (TextureSlot::BaseColor, color),
            (TextureSlot::Normal, normal),
        ],
    );
    let f = p.check(&ValidationConfig::default());
    let wrong = f
        .iter()
        .filter(|(_, a, r)| a == "Wrong" && r == "texture.usage")
        .count();
    assert_eq!(wrong, 2);
    assert!(!has(&f, "Right", "texture.usage"));
}

#[test]
fn mesh_budgets() {
    let mut p = Project::new();
    let mat = p.material("M", &[]);
    p.mesh("Heavy", 3000, 3, mat);
    p.mesh("Light", 300, 1, mat);
    let config = ValidationConfig {
        mesh_max_triangles: 1000,
        mesh_max_submeshes: 2,
        ..ValidationConfig::default()
    };
    let f = p.check(&config);
    assert!(has(&f, "Heavy", "mesh.max_triangles"));
    assert!(has(&f, "Heavy", "mesh.max_submeshes"));
    assert!(!has(&f, "Light", "mesh.max_triangles"));
    assert!(!has(&f, "Light", "mesh.max_submeshes"));
}

#[test]
fn naming_rules_and_disabling() {
    let mut p = Project::new();
    p.texture("Props/Big Rock", 256, 256, TextureUsage::Color);
    p.texture("Props/T_Stone", 256, 256, TextureUsage::Color);
    let mut config = ValidationConfig::default();
    config.name_prefixes.insert("texture".into(), "T_".into());
    let f = p.check(&config);
    assert!(has(&f, "Props/Big Rock", "naming.portable"));
    assert!(has(&f, "Props/Big Rock", "naming.prefix"));
    assert!(!has(&f, "Props/T_Stone", "naming.prefix"));
    config.disabled = vec!["naming.portable".into(), "naming.prefix".into()];
    assert_eq!(p.check(&config), Found::new());
}

#[test]
fn broken_references_are_errors() {
    let mut p = Project::new();
    let missing = Guid::from_u128(0xDEAD);
    p.material("Dangling", &[(TextureSlot::BaseColor, missing)]);
    let f = p.check(&ValidationConfig::default());
    assert!(
        f.iter()
            .any(|(s, _, r)| r == "references" && *s == Severity::Error),
        "{f:?}"
    );
}

/// A map's material overrides (D-031) must name materials.
#[test]
fn map_material_overrides_name_materials() {
    let mut p = Project::new();
    let texture = p.texture("Props/T_Rock", 64, 64, TextureUsage::Color);
    let rock = p.material("Props/Rock", &[(TextureSlot::BaseColor, texture)]);
    let moss = p.material("Props/Moss", &[]);
    let scene = p.guid();
    let map = |p: &mut Project, name: &str, to: Guid| {
        let guid = p.guid();
        p.write(
            &format!("Maps/{name}.fmap"),
            &format!(
                r#"{{
  "format": "fe.map",
  "schema_version": 2,
  "guid": "{guid}",
  "name": "{name}",
  "settings": {{
    "clear_color": [0.0, 0.0, 0.0],
    "scenes": [
      {{ "scene": "{scene}", "materials": [{{ "from": "{rock}", "to": "{to}" }}] }}
    ]
  }}
}}"#
            ),
            None,
        );
    };
    map(&mut p, "Good", moss);
    map(&mut p, "Bad", texture);
    let f = p.check(&ValidationConfig::default());
    assert!(has(&f, "Maps/Bad", "map.material_override"), "{f:?}");
    assert!(!has(&f, "Maps/Good", "map.material_override"), "{f:?}");
}

#[test]
fn config_file_is_optional_and_strict() {
    let p = Project::new();
    assert_eq!(
        ValidationConfig::load(p.path()).unwrap(),
        ValidationConfig::default()
    );
    std::fs::write(
        p.path().join("Validation.toml"),
        "texture_max_size = 2048\ndisabled = [\"texture.power_of_two\"]\n",
    )
    .unwrap();
    let c = ValidationConfig::load(p.path()).unwrap();
    assert_eq!((c.texture_max_size, c.disabled.len()), (2048, 1));
    std::fs::write(
        p.path().join("Validation.toml"),
        "texture_max_sise = 2048\n",
    )
    .unwrap();
    assert!(
        ValidationConfig::load(p.path()).is_err(),
        "typos are errors"
    );
}

/// Base colours outside the measured ranges warn, where no texture multiplies them: a white
/// or a pitch-black dielectric, a dark metal, a layer's fill; partly metallic values and
/// textured ones are not checked.
#[test]
fn base_colours_outside_physical_ranges_warn() {
    use crate::imported::{LayerSource, MaterialLayer};
    let mut p = Project::new();
    let texture = p.texture("T", 64, 64, TextureUsage::Color);
    let colour = |c: f32| [c, c, c, 1.0];
    p.material_with("White", &[], |m| m.base_color = colour(0.95));
    p.material_with("Black", &[], |m| m.base_color = colour(0.005));
    p.material_with("Charcoal", &[], |m| m.base_color = colour(0.02));
    p.material_with("Textured", &[(TextureSlot::BaseColor, texture)], |m| {
        m.base_color = colour(1.0)
    });
    p.material_with("DarkMetal", &[], |m| {
        m.base_color = colour(0.1);
        m.metallic = 1.0;
    });
    p.material_with("Gold", &[], |m| {
        m.base_color = [1.0, 0.773, 0.307, 1.0];
        m.metallic = 1.0;
    });
    p.material_with("Blend", &[], |m| {
        m.base_color = colour(0.1);
        m.metallic = 0.5;
    });
    p.material_with("Layered", &[], |m| {
        m.base_color = colour(0.5);
        m.layers.push(MaterialLayer {
            name: "Paint".into(),
            source: LayerSource::Fill {
                base_color: colour(1.0),
                metallic: 0.0,
                roughness: 0.5,
                occlusion: 1.0,
                emissive: [0.0; 3],
                height: 0.0,
            },
            mask: Vec::new(),
            opacity: 1.0,
            blend: Default::default(),
        });
    });
    let f = p.check(&ValidationConfig::default());
    for warned in ["White", "Black", "DarkMetal", "Layered"] {
        assert!(has(&f, warned, "material.albedo"), "{warned}: {f:?}");
    }
    for clean in ["Charcoal", "Textured", "Gold", "Blend"] {
        assert!(!has(&f, clean, "material.albedo"), "{clean}: {f:?}");
    }
    assert!(
        f.contains(&(
            Severity::Warning,
            "Layered".to_owned(),
            "material.albedo".to_owned()
        )),
        "a warning: {f:?}"
    );
    let registry = crate::project_registry(p.path(), None);
    let report = validate(&registry, &ValidationConfig::default());
    let layered = report
        .findings
        .iter()
        .find(|x| x.asset == "Layered")
        .expect("layered");
    assert!(layered.message.starts_with("layer 'Paint'"), "{layered:?}");
    // The range is configurable.
    let wide = ValidationConfig {
        albedo_range: [0.0, 1.0],
        ..ValidationConfig::default()
    };
    assert!(!has(&p.check(&wide), "White", "material.albedo"));
}

/// The engine's material library is calibrated: every preset passes the albedo rule.
#[test]
fn the_engine_library_is_in_physical_ranges() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../engine/content/Materials/Library");
    let mut count = 0;
    for entry in std::fs::read_dir(&dir).expect("library") {
        let path = entry.expect("entry").path();
        let text = std::fs::read_to_string(&path).expect("preset");
        let m: MaterialSource = imported::parse(&text, &path).expect("parse");
        m.validate().expect("valid");
        assert!(m.textures.is_empty() && m.layers.is_empty(), "{}", m.name);
        assert!(
            m.metallic == 0.0 || m.metallic == 1.0,
            "{}: presets are dielectrics or metals",
            m.name
        );
        assert_eq!(
            super::albedo_problem(&ValidationConfig::default(), m.base_color, m.metallic),
            None,
            "{}",
            m.name
        );
        count += 1;
    }
    assert!(count >= 14, "{count} presets");
}
