//! The cook database: what was cooked, from which inputs, into which output (D-022).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use fe_asset::Guid;
use fe_asset::manifest::AssetKind;
use serde::{Deserialize, Serialize};

use crate::CookError;
use crate::hash::ContentHash;

pub const FORMAT: &str = "fe.cookdb";
pub const VERSION: u32 = 1;

/// One recorded input of a cooked asset.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Dependency {
    /// A project file, by project-relative path (`/` separators) and content hash.
    File { path: String, hash: ContentHash },
    /// Another asset, by logical name and its cook key (changes when anything it depends on
    /// changes, so invalidation is transitive).
    Asset { name: String, key: ContentHash },
    /// An external tool the processor ran (e.g. the shader compiler), by identity string. A
    /// different installed version recooks the asset.
    Tool { name: String, version: String },
}

/// The cooked output file of an asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputRecord {
    /// Path relative to the output directory, `/` separators.
    pub file: String,
    pub hash: ContentHash,
}

/// Everything needed to decide whether an asset is up to date.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetRecord {
    pub processor: String,
    pub processor_version: u32,
    pub format_version: u32,
    pub guid: Guid,
    pub kind: AssetKind,
    pub key: ContentHash,
    pub output: OutputRecord,
    pub deps: Vec<Dependency>,
    /// Assets generated from the same source (`session::DerivedAsset`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub derived: Vec<DerivedRecord>,
}

/// A derived asset's identity and output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DerivedRecord {
    pub suffix: String,
    pub guid: Guid,
    pub kind: AssetKind,
    pub output: OutputRecord,
}

/// The database for one (output directory, platform, config).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CookDb {
    pub format: String,
    pub version: u32,
    pub cooker_version: String,
    pub platform: String,
    pub config: String,
    pub assets: BTreeMap<String, AssetRecord>,
}

impl CookDb {
    pub fn new(platform: &str, config: &str) -> CookDb {
        CookDb {
            format: FORMAT.to_owned(),
            version: VERSION,
            cooker_version: crate::VERSION.to_owned(),
            platform: platform.to_owned(),
            config: config.to_owned(),
            assets: BTreeMap::new(),
        }
    }

    /// Whether records in `self` may be reused for a cook with these settings.
    pub fn compatible(&self, platform: &str, config: &str) -> bool {
        self.format == FORMAT
            && self.version == VERSION
            && self.cooker_version == crate::VERSION
            && self.platform == platform
            && self.config == config
    }

    /// Loads a database. `Ok(None)` if there is none; `Err` with a reason if it is unreadable.
    pub fn load(path: &Path) -> Result<Option<CookDb>, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| e.to_string())
    }

    pub fn save(&self, path: &Path) -> Result<(), CookError> {
        let mut text = serde_json::to_string_pretty(self).expect("cook db serialization");
        text.push('\n');
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| CookError::io(parent, e))?;
        }
        std::fs::write(path, text).map_err(|e| CookError::io(path, e))
    }
}

/// Default database location: a sibling of the output directory (never inside it, so it is
/// never staged into packaged builds).
pub fn default_path(out_dir: &Path) -> PathBuf {
    let name = out_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "cooked".to_owned());
    out_dir.with_file_name(format!("{name}.cookdb.json"))
}
