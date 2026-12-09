//! Intermediate shader asset (`*.fshader`, canonical JSON, D-008) and its processor.
//!
//! ```json
//! {
//!   "format": "fe.shader",
//!   "schema_version": 1,
//!   "guid": "…",
//!   "name": "Fill",
//!   "source": "Fill.hlsl",
//!   "features": ["FILL_SQUARES"],
//!   "max_permutations": 2,
//!   "entries": [{ "name": "main", "function": "main", "stage": "compute" }]
//! }
//! ```
//! Every entry is compiled in every permutation (each feature defined as 0 or 1). The
//! permutation count must stay within `max_permutations` (shader-pipeline.md: budgets).

use std::collections::BTreeMap;
use std::path::Path;

use fe_asset::Guid;
use fe_asset::manifest::AssetKind;
use fe_asset::shader::{self, ShaderEntry, ShaderLibrary, ShaderStage};
use fe_reflect::Reflect;
use fe_shader::{Dxc, EntryRequest, Stage};
use serde::{Deserialize, Serialize};

use crate::CookError;
use crate::session::{CookContext, CookedAsset, Processor};

pub const FORMAT: &str = "fe.shader";
pub const SCHEMA_VERSION: u32 = 1;
/// Intermediate shader file extension.
pub const SHADER_SOURCE_EXTENSION: &str = "fshader";
/// Hard cap on permutations per asset, whatever the asset's own budget says.
pub const PERMUTATION_HARD_CAP: u32 = 64;
/// DDC bucket for compiled entry points.
const DDC_BUCKET: &str = "shaders-dxil";

/// An intermediate shader asset. Field order is the canonical serialization order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct ShaderSource {
    pub format: String,
    pub schema_version: u32,
    pub guid: Guid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// HLSL file, relative to this asset's directory.
    pub source: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    pub max_permutations: u32,
    pub entries: Vec<EntrySource>,
}

/// One entry point of a shader asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct EntrySource {
    pub name: String,
    pub function: String,
    pub stage: Stage,
}

fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl ShaderSource {
    pub fn parse(text: &str, path: &Path) -> Result<ShaderSource, CookError> {
        serde_json::from_str(text).map_err(|e| CookError::Parse {
            path: path.to_path_buf(),
            error: e.to_string(),
        })
    }

    /// The canonical text form (D-008).
    pub fn to_canonical_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("shader source serialization");
        text.push('\n');
        text
    }

    pub fn permutation_count(&self) -> u32 {
        1u32.checked_shl(self.features.len() as u32)
            .unwrap_or(u32::MAX)
    }

    pub fn validate(&self, path: &Path) -> Result<(), CookError> {
        let fail = |m: String| Err(CookError::invalid(path, m));
        if self.format != FORMAT {
            return fail(format!("format is '{}', expected '{FORMAT}'", self.format));
        }
        if self.schema_version != SCHEMA_VERSION {
            return fail(format!(
                "schema_version {} is not supported (expected {SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.guid.is_nil() {
            return fail("guid must not be nil".to_owned());
        }
        if path.file_stem().map(|s| s.to_string_lossy()).as_deref() != Some(self.name.as_str()) {
            return fail(format!("name '{}' must match the file name", self.name));
        }
        if self.source.is_empty()
            || self.source.contains('\\')
            || self.source.starts_with('/')
            || self.source.split('/').any(|p| p == ".." || p.is_empty())
        {
            return fail(format!(
                "source '{}' must be a relative path inside the asset's directory",
                self.source
            ));
        }
        if self.entries.is_empty() {
            return fail("at least one entry is required".to_owned());
        }
        let mut names = std::collections::BTreeSet::new();
        for e in &self.entries {
            if !names.insert(&e.name) {
                return fail(format!("entry '{}' is listed twice", e.name));
            }
            if !is_identifier(&e.function) {
                return fail(format!(
                    "entry function '{}' is not an identifier",
                    e.function
                ));
            }
        }
        let mut features = std::collections::BTreeSet::new();
        for f in &self.features {
            if !is_identifier(f) || f.chars().any(|c| c.is_ascii_lowercase()) {
                return fail(format!("feature '{f}' must be an UPPER_CASE identifier"));
            }
            if !features.insert(f) {
                return fail(format!("feature '{f}' is listed twice"));
            }
        }
        let count = self.permutation_count();
        if count > self.max_permutations || count > PERMUTATION_HARD_CAP {
            return fail(format!(
                "{} features give {count} permutations, over the budget of {} (hard cap \
                 {PERMUTATION_HARD_CAP})",
                self.features.len(),
                self.max_permutations.min(PERMUTATION_HARD_CAP)
            ));
        }
        Ok(())
    }
}

const fn runtime_stage(stage: Stage) -> ShaderStage {
    match stage {
        Stage::Compute => ShaderStage::Compute,
        Stage::Amplification => ShaderStage::Amplification,
        Stage::Mesh => ShaderStage::Mesh,
        Stage::Vertex => ShaderStage::Vertex,
        Stage::Pixel => ShaderStage::Pixel,
    }
}

/// Intermediate shader (`.fshader` + HLSL) → cooked shader library (`.cshader`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ShaderProcessor;

impl Processor for ShaderProcessor {
    fn id(&self) -> &'static str {
        "fe.shader"
    }

    fn version(&self) -> u32 {
        2 // 2: the library digest covers name, GUID, compiler and features too
    }

    fn format_version(&self) -> u32 {
        shader::COOKED_VERSION
    }

    fn source_extension(&self) -> &'static str {
        SHADER_SOURCE_EXTENSION
    }

    fn cooked_extension(&self) -> &'static str {
        shader::COOKED_EXTENSION
    }

    fn kind(&self) -> AssetKind {
        AssetKind::Shader
    }

    fn tool_version(&self, tool: &str) -> Option<String> {
        (tool == "dxc")
            .then(|| Dxc::shared().ok().map(|d| d.identity().to_owned()))
            .flatten()
    }

    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
        fe_core::profile_scope!("cook shader", name);
        let asset_path = crate::source_path(name, SHADER_SOURCE_EXTENSION);
        let display = ctx.display_path(&asset_path);
        let bytes = ctx.read_source(self, name)?;
        let text =
            String::from_utf8(bytes).map_err(|_| CookError::invalid(&display, "not UTF-8"))?;
        let source = ShaderSource::parse(&text, &display)?;
        source.validate(&display)?;

        let dxc = Dxc::shared().map_err(|e| CookError::invalid(&display, e.to_string()))?;
        ctx.depend_on_tool("dxc", dxc.identity());
        let dir = asset_path.rfind('/').map_or("", |i| &asset_path[..i]);
        let main = if dir.is_empty() {
            source.source.clone()
        } else {
            format!("{dir}/{}", source.source)
        };
        let sources = fe_shader::resolve(&main, |logical| {
            ctx.read_file(logical).map_err(|e| e.to_string())
        })
        .map_err(|e| CookError::invalid(&display, e.to_string()))?;

        let ddc = fe_ddc::Ddc::shared();
        let mut entries_sorted: Vec<&EntrySource> = source.entries.iter().collect();
        entries_sorted.sort_by(|a, b| a.name.cmp(&b.name));
        let mut entries = Vec::new();
        // The digest identifies the whole library: everything the runtime sees, not only the
        // bytecode (a renamed feature with identical bytecode is still a different library).
        let mut digest = blake3::Hasher::new();
        for part in [
            source.name.as_bytes(),
            source.guid.to_string().as_bytes(),
            dxc.identity().as_bytes(),
        ] {
            digest.update(&(part.len() as u64).to_le_bytes());
            digest.update(part);
        }
        for feature in &source.features {
            digest.update(&(feature.len() as u64).to_le_bytes());
            digest.update(feature.as_bytes());
        }
        for entry in entries_sorted {
            for mask in 0..source.permutation_count() {
                let defines: BTreeMap<String, String> = source
                    .features
                    .iter()
                    .enumerate()
                    .map(|(bit, f)| (f.clone(), ((mask >> bit) & 1).to_string()))
                    .collect();
                let request = EntryRequest {
                    entry: entry.function.clone(),
                    stage: entry.stage,
                    defines,
                };
                let key = fe_shader::cache_key(dxc.identity(), &sources, &request);
                let bytecode = match ddc.get(DDC_BUCKET, &key) {
                    Some(cached) => {
                        fe_core::stat_add!("shader.ddc_hits", 1);
                        cached
                    }
                    None => {
                        fe_core::profile_scope!("compile shader entry");
                        let compiled = dxc
                            .compile(&sources, &request)
                            .map_err(|e| CookError::invalid(&display, e.to_string()))?;
                        fe_core::stat_add!("shader.compiles", 1);
                        // A failed cache write only costs a recompile next time.
                        let _ = ddc.put(DDC_BUCKET, &key, &compiled.bytecode);
                        compiled.bytecode
                    }
                };
                for part in [
                    entry.name.as_bytes(),
                    entry.function.as_bytes(),
                    entry.stage.as_str().as_bytes(),
                    &mask.to_le_bytes(),
                    &(bytecode.len() as u64).to_le_bytes(),
                    &bytecode,
                ] {
                    digest.update(part);
                }
                entries.push(ShaderEntry {
                    name: entry.name.clone(),
                    function: entry.function.clone(),
                    stage: runtime_stage(entry.stage),
                    permutation: mask,
                    bytecode,
                });
            }
        }
        let library = ShaderLibrary {
            guid: source.guid,
            name: source.name.clone(),
            compiler: dxc.identity().to_owned(),
            features: source.features.clone(),
            entries,
            digest: *digest.finalize().as_bytes(),
        };
        Ok(CookedAsset {
            guid: library.guid,
            bytes: shader::encode(&library),
            derived: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> ShaderSource {
        ShaderSource {
            format: FORMAT.to_owned(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(5),
            name: "Fill".to_owned(),
            notes: None,
            source: "Fill.hlsl".to_owned(),
            features: vec!["A".to_owned(), "B".to_owned()],
            max_permutations: 4,
            entries: vec![EntrySource {
                name: "main".to_owned(),
                function: "main".to_owned(),
                stage: Stage::Compute,
            }],
        }
    }

    #[test]
    fn validation_rules() {
        let path = Path::new("Content/Shaders/Fill.fshader");
        assert!(valid().validate(path).is_ok());
        type Break = fn(&mut ShaderSource);
        let cases: [(&str, Break); 8] = [
            ("budget", |s| s.max_permutations = 3),
            ("name", |s| s.name = "Other".to_owned()),
            ("source", |s| s.source = "../x.hlsl".to_owned()),
            ("no entries", |s| s.entries.clear()),
            ("dup entry", |s| s.entries.push(s.entries[0].clone())),
            ("feature case", |s| s.features[0] = "a".to_owned()),
            ("dup feature", |s| s.features[1] = "A".to_owned()),
            ("function", |s| s.entries[0].function = "1x".to_owned()),
        ];
        for (what, break_it) in cases {
            let mut s = valid();
            break_it(&mut s);
            assert!(s.validate(path).is_err(), "{what} should be rejected");
        }
        let mut over_cap = valid();
        over_cap.features = (0..7).map(|i| format!("F{i}")).collect();
        over_cap.max_permutations = 1000;
        assert!(over_cap.validate(path).is_err(), "hard cap");
    }

    #[test]
    fn canonical_json_round_trips() {
        let s = valid();
        let text = s.to_canonical_json();
        assert_eq!(ShaderSource::parse(&text, Path::new("x")).unwrap(), s);
        assert!(text.contains("\"stage\": \"compute\""));
    }
}
