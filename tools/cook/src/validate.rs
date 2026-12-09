//! Content validation (asset-pipeline.md: validation): rules over a project's intermediate
//! assets, run by `fe-cook validate` and `fe lint` (CI), so broken or over-budget content is
//! caught before anyone cooks or ships it.
//!
//! - **Built-in rules** (this module), configured per project in `Validation.toml` (optional;
//!   defaults apply without it): references, texture size and power-of-two dimensions, texture
//!   usage matching the material slot it is bound to, mesh triangle and submesh budgets, asset
//!   names, map material overrides naming materials.
//! - **Project rules in Python:** `fe-cook validate --json` also emits a summary of every asset
//!   (kind, name, sizes, budgets, bindings); `fetools.validation` runs `<project>/Validation/*.py`
//!   over it. Both report the same [`Finding`]s.
//!
//! Findings are errors or warnings; errors fail validation.

use std::collections::BTreeMap;
use std::path::Path;

use fe_asset::Guid;
use serde::{Deserialize, Serialize};

use crate::imported::{
    MATERIAL_FORMAT, MATERIAL_INSTANCE_FORMAT, MESH_FORMAT, MaterialInstanceSource, MaterialSource,
    MeshSource, SCENE_FORMAT, SceneSource, TEXTURE_FORMAT, TextureSlot, TextureSource,
    TextureUsage, parse,
};
use crate::registry::Registry;

/// Settings file in the project directory.
pub const CONFIG_FILE: &str = "Validation.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Warning,
    Error,
}

/// One problem found by a rule.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Finding {
    pub severity: Severity,
    /// Asset logical name (or file path when the asset has none).
    pub asset: String,
    /// Rule id, e.g. `texture.max_size`.
    pub rule: String,
    pub message: String,
}

/// Rule settings (`Validation.toml`). Every field has a default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ValidationConfig {
    /// Largest texture width or height.
    pub texture_max_size: u32,
    /// Warn about textures whose dimensions are not powers of two (mips, block compression).
    pub texture_power_of_two: bool,
    /// Most triangles in one mesh (error above).
    pub mesh_max_triangles: u32,
    /// Most submeshes (draws, material slots) in one mesh.
    pub mesh_max_submeshes: u32,
    /// Names must be ASCII without spaces (portable paths, tooling).
    pub portable_names: bool,
    /// Per asset kind (`texture`, `mesh`, `material`, `scene`, `map`): the asset name's last
    /// part must start with this prefix, e.g. `T_` for textures. Empty: no requirement.
    pub name_prefixes: BTreeMap<String, String>,
    /// Rule ids switched off entirely.
    pub disabled: Vec<String>,
}

impl Default for ValidationConfig {
    fn default() -> Self {
        ValidationConfig {
            texture_max_size: 8192,
            texture_power_of_two: true,
            mesh_max_triangles: 2_000_000,
            mesh_max_submeshes: 64,
            portable_names: true,
            name_prefixes: BTreeMap::new(),
            disabled: Vec::new(),
        }
    }
}

impl ValidationConfig {
    /// `<project>/Validation.toml`, or the defaults if it does not exist.
    pub fn load(project_dir: &Path) -> Result<ValidationConfig, String> {
        let path = project_dir.join(CONFIG_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ValidationConfig::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

/// What the rules (and Python rules) see of one asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetSummary {
    pub guid: Guid,
    /// `texture`, `mesh`, `material`, `scene`, `map`, `shader`, `font`, ...
    pub kind: String,
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srgb: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triangles: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submeshes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nodes: Option<u32>,
    /// Material texture slots → texture asset names.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub textures: BTreeMap<String, String>,
}

/// The validation result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub assets: Vec<AssetSummary>,
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn errors(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == Severity::Error)
            .count()
    }
}

fn kind_of(format: &str) -> String {
    format.strip_prefix("fe.").unwrap_or(format).to_owned()
}

fn usage_name(u: TextureUsage) -> &'static str {
    match u {
        TextureUsage::Color => "color",
        TextureUsage::Normal => "normal",
        TextureUsage::Linear => "linear",
    }
}

/// The usage a texture bound to `slot` must have.
fn expected_usage(slot: TextureSlot) -> TextureUsage {
    slot.usage()
}

struct Checker<'c> {
    config: &'c ValidationConfig,
    findings: Vec<Finding>,
}

impl Checker<'_> {
    fn report(&mut self, severity: Severity, asset: &str, rule: &str, message: String) {
        if self.config.disabled.iter().any(|d| d == rule) {
            return;
        }
        self.findings.push(Finding {
            severity,
            asset: asset.to_owned(),
            rule: rule.to_owned(),
            message,
        });
    }
}

/// Runs every built-in rule over the registry's assets.
pub fn validate(registry: &Registry, config: &ValidationConfig) -> Report {
    let mut checker = Checker {
        config,
        findings: Vec::new(),
    };
    for problem in registry.problems() {
        checker.report(
            Severity::Error,
            "(registry)",
            "references",
            problem.to_string(),
        );
    }
    let mut assets: Vec<AssetSummary> = Vec::new();
    let mut textures: BTreeMap<Guid, TextureSource> = BTreeMap::new();
    let mut materials: Vec<(String, MaterialSource)> = Vec::new();
    let mut maps: Vec<(String, crate::map_source::MapSource)> = Vec::new();
    let mut formats: BTreeMap<Guid, String> = BTreeMap::new();
    for entry in registry.entries() {
        formats.insert(entry.guid, entry.format.clone());
        let mut summary = AssetSummary {
            guid: entry.guid,
            kind: kind_of(&entry.format),
            name: entry.name.clone(),
            path: entry.path.display().to_string(),
            width: None,
            height: None,
            usage: None,
            srgb: None,
            triangles: None,
            submeshes: None,
            nodes: None,
            textures: BTreeMap::new(),
        };
        let text = std::fs::read_to_string(&entry.path).unwrap_or_default();
        match entry.format.as_str() {
            TEXTURE_FORMAT => {
                if let Ok(t) = parse::<TextureSource>(&text, &entry.path) {
                    summary.width = Some(t.image.width);
                    summary.height = Some(t.image.height);
                    summary.usage = Some(usage_name(t.settings.usage).to_owned());
                    summary.srgb = Some(t.settings.srgb);
                    textures.insert(entry.guid, t);
                }
            }
            MESH_FORMAT => {
                if let Ok(m) = parse::<MeshSource>(&text, &entry.path) {
                    summary.triangles = Some(m.index_count / 3);
                    summary.submeshes = Some(m.submeshes.len() as u32);
                }
            }
            MATERIAL_FORMAT => {
                if let Ok(m) = parse::<MaterialSource>(&text, &entry.path) {
                    materials.push((entry.name.clone(), m));
                }
            }
            MATERIAL_INSTANCE_FORMAT => {
                // Its own texture overrides (the parent's are checked on the parent).
                if let Ok(i) = parse::<MaterialInstanceSource>(&text, &entry.path) {
                    let mut m = MaterialSource {
                        format: MATERIAL_FORMAT.into(),
                        schema_version: i.schema_version,
                        guid: i.guid,
                        name: i.name.clone(),
                        base_color: [1.0; 4],
                        metallic: 0.0,
                        roughness: 1.0,
                        emissive: [0.0; 3],
                        shading: crate::imported::ShadingModel::Standard,
                        coat: 0.0,
                        coat_roughness: crate::imported::DEFAULT_COAT_ROUGHNESS,
                        alpha_mode: crate::imported::AlphaMode::Opaque,
                        alpha_cutoff: 0.5,
                        double_sided: false,
                        textures: BTreeMap::new(),
                        layers: Vec::new(),
                        bake_size: None,
                        bake_virtual: false,
                    };
                    m = i.apply(&m);
                    materials.push((entry.name.clone(), m));
                }
            }
            SCENE_FORMAT => {
                if let Ok(s) = parse::<SceneSource>(&text, &entry.path) {
                    summary.nodes = Some(s.nodes.len() as u32);
                }
            }
            crate::map_source::FORMAT => {
                if let Ok(m) = crate::map_source::MapSource::parse(&text, &entry.path) {
                    maps.push((entry.name.clone(), m));
                }
            }
            _ => {}
        }
        assets.push(summary);
    }
    let name_of: BTreeMap<Guid, String> = assets.iter().map(|a| (a.guid, a.name.clone())).collect();
    for (name, material) in &materials {
        if let Some(summary) = assets.iter_mut().find(|a| &a.name == name) {
            summary.textures = material
                .textures
                .iter()
                .map(|(slot, b)| {
                    let target = name_of
                        .get(&b.texture.guid())
                        .cloned()
                        .unwrap_or_else(|| b.texture.guid().to_string());
                    (slot.name().to_owned(), target)
                })
                .collect();
        }
    }
    for a in &assets {
        check_asset(&mut checker, a);
    }
    // Cross-asset: a texture's usage matches every slot it is bound to.
    for (name, material) in &materials {
        for (slot, binding) in &material.textures {
            let Some(texture) = textures.get(&binding.texture.guid()) else {
                continue;
            };
            let want = expected_usage(*slot);
            if texture.settings.usage != want {
                checker.report(
                    Severity::Error,
                    name,
                    "texture.usage",
                    format!(
                        "slot {} uses {} ({} data), which must be {} data",
                        slot.name(),
                        name_of
                            .get(&binding.texture.guid())
                            .map_or("?", String::as_str),
                        usage_name(texture.settings.usage),
                        usage_name(want)
                    ),
                );
            }
        }
    }
    // Cross-asset: a map's material overrides name materials (a missing one is a reference
    // problem above).
    for (name, map) in &maps {
        for (i, placement) in map.settings.scenes.iter().enumerate() {
            for m in &placement.materials {
                for guid in [m.from.guid(), m.to.guid()] {
                    let Some(format) = formats.get(&guid) else {
                        continue;
                    };
                    if format != MATERIAL_FORMAT && format != MATERIAL_INSTANCE_FORMAT {
                        checker.report(
                            Severity::Error,
                            name,
                            "map.material_override",
                            format!(
                                "settings.scenes[{i}] overrides with {}, a {}, not a material",
                                name_of.get(&guid).map_or("?", String::as_str),
                                kind_of(format)
                            ),
                        );
                    }
                }
            }
        }
    }
    let mut findings = checker.findings;
    findings.sort();
    Report { assets, findings }
}

fn check_asset(c: &mut Checker<'_>, a: &AssetSummary) {
    let cfg = c.config;
    if cfg.portable_names && !a.name.chars().all(|ch| ch.is_ascii() && ch != ' ') {
        c.report(
            Severity::Warning,
            &a.name,
            "naming.portable",
            "name has spaces or non-ASCII characters".into(),
        );
    }
    if let Some(prefix) = cfg.name_prefixes.get(&a.kind).filter(|p| !p.is_empty()) {
        let leaf = a.name.rsplit('/').next().unwrap_or(&a.name);
        if !leaf.starts_with(prefix.as_str()) {
            c.report(
                Severity::Warning,
                &a.name,
                "naming.prefix",
                format!("{} names start with '{prefix}'", a.kind),
            );
        }
    }
    if let (Some(w), Some(h)) = (a.width, a.height) {
        if w > cfg.texture_max_size || h > cfg.texture_max_size {
            c.report(
                Severity::Error,
                &a.name,
                "texture.max_size",
                format!("{w}x{h} exceeds the {} limit", cfg.texture_max_size),
            );
        }
        if cfg.texture_power_of_two && !(w.is_power_of_two() && h.is_power_of_two()) {
            c.report(
                Severity::Warning,
                &a.name,
                "texture.power_of_two",
                format!("{w}x{h} is not a power of two"),
            );
        }
    }
    if let Some(t) = a.triangles
        && t > cfg.mesh_max_triangles
    {
        c.report(
            Severity::Error,
            &a.name,
            "mesh.max_triangles",
            format!("{t} triangles exceed the {} budget", cfg.mesh_max_triangles),
        );
    }
    if let Some(s) = a.submeshes
        && s > cfg.mesh_max_submeshes
    {
        c.report(
            Severity::Error,
            &a.name,
            "mesh.max_submeshes",
            format!("{s} submeshes exceed the {} budget", cfg.mesh_max_submeshes),
        );
    }
}

#[cfg(test)]
#[path = "validate_tests.rs"]
mod tests;
