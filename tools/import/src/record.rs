//! Import records (`.fimport`, canonical JSON): what was imported from where, with which
//! settings, and the GUID of every asset written. Not an asset itself (no GUID header).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use fe_asset::Guid;
use fe_cook::hash::ContentHash;
use serde::{Deserialize, Serialize};

use crate::settings::ImportSettings;
use crate::{ImportError, Importer, importer_by_id, normalize};

/// Import record file extension.
pub const EXTENSION: &str = "fimport";
/// `format` of import records.
pub const FORMAT: &str = "fe.import";
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportRecord {
    pub format: String,
    pub schema_version: u32,
    /// The source file, relative to this record's directory (`/` separators), or absolute
    /// when it is on another drive.
    pub source: String,
    pub importer: String,
    pub importer_version: u32,
    pub settings: ImportSettings,
    /// Every file the import read, relative to the source's directory, and its hash.
    pub inputs: BTreeMap<String, ContentHash>,
    /// What the import wrote, by a key from the source (`scene`, `mesh/<name>`,
    /// `material/<slot>`, `texture/<name>`).
    pub assets: BTreeMap<String, RecordAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordAsset {
    pub guid: Guid,
    /// The asset's files (intermediate, then sidecars), relative to `Content/`.
    pub files: Vec<String>,
}

impl ImportRecord {
    pub(crate) fn new(
        source: String,
        importer: &dyn Importer,
        settings: ImportSettings,
        inputs: BTreeMap<String, ContentHash>,
    ) -> ImportRecord {
        ImportRecord {
            format: FORMAT.to_owned(),
            schema_version: SCHEMA_VERSION,
            source,
            importer: importer.id().to_owned(),
            importer_version: importer.version(),
            settings,
            inputs,
            assets: BTreeMap::new(),
        }
    }

    pub fn load(path: &Path) -> Result<ImportRecord, ImportError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ImportError::new(format!("{}: {e}", path.display())))?;
        let record: ImportRecord = serde_json::from_str(&text)
            .map_err(|e| ImportError::new(format!("{}: {e}", path.display())))?;
        if record.format != FORMAT || record.schema_version != SCHEMA_VERSION {
            return Err(ImportError::new(format!(
                "{}: not a version {SCHEMA_VERSION} import record",
                path.display()
            )));
        }
        Ok(record)
    }

    pub fn to_canonical_json(&self) -> String {
        fe_cook::imported::to_canonical_json(self)
    }

    /// The source file's path; `record_dir` is the directory of this record.
    pub fn source_path(&self, record_dir: &Path) -> PathBuf {
        normalize(&record_dir.join(&self.source))
    }

    /// Whether reimporting would read the same inputs with the same importer.
    pub fn is_up_to_date(&self, record_dir: &Path) -> bool {
        let current = importer_by_id(&self.importer).map(|i| i.version());
        if current != Some(self.importer_version) {
            return false;
        }
        let source = self.source_path(record_dir);
        let Some(dir) = source.parent() else {
            return false;
        };
        self.inputs.iter().all(|(key, hash)| {
            std::fs::read(normalize(&dir.join(key))).is_ok_and(|b| ContentHash::of(&b) == *hash)
        })
    }
}

/// Every record under `content_dir`, as (logical name, path), sorted.
pub fn find(content_dir: &Path) -> Result<Vec<(String, PathBuf)>, ImportError> {
    let mut found = Vec::new();
    let mut stack = vec![content_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == EXTENSION) {
                let rel = path
                    .strip_prefix(content_dir)
                    .map_err(|_| ImportError::new("record outside Content"))?
                    .with_extension("");
                let name: Vec<String> = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                found.push((name.join("/"), path));
            }
        }
    }
    found.sort();
    Ok(found)
}
