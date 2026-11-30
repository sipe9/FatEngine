//! FatEngine importers (asset-pipeline.md: import).
//!
//! This is a **tool crate**: editor and tool builds only, never packaged builds. An import
//! reads a source file (OBJ + MTL, glTF 2.0, FBX, USD, PNG/JPEG/TGA), converts it into engine
//! conventions (D-016) and writes intermediate assets ([`fe_cook::imported`]) into the
//! project's `Content/`, plus an import record (`.fimport`) that keeps:
//!
//! - **the settings** (axes, scale, texture choices), reused on every reimport;
//! - **the GUID of every asset written**, by a key from the source (mesh, material slot and
//!   texture names), so reimporting keeps every reference to them valid;
//! - **every input file's hash**, so `reimport` knows what changed.
//!
//! Materials belong to the user once written: reimport keeps an existing material file (its
//! slot is remapped by name) unless asked to reset materials. Texture settings are kept too.

mod bindings;
mod fbx;
pub mod geometry;
mod gltf_import;
mod image_import;
pub mod model;
mod obj;
pub mod record;
pub mod settings;
pub mod textures;
pub mod usd;
mod write;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use fe_asset::Guid;
use fe_cook::hash::ContentHash;
use fe_cook::imported::TextureSlot;

use crate::model::{ImportedScene, ImportedTexture};
use crate::record::ImportRecord;
use crate::settings::{ImportSettings, SettingsOverrides};

pub use write::ImportReport;

/// Why an import failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError(String);

impl ImportError {
    pub fn new(message: impl Into<String>) -> ImportError {
        ImportError(message.into())
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ImportError {}

impl From<String> for ImportError {
    fn from(message: String) -> ImportError {
        ImportError(message)
    }
}

/// A source format.
pub trait Importer: Sync {
    /// Stable identifier, e.g. `fe.obj` (kept in the import record).
    fn id(&self) -> &'static str;
    /// Bump when the same source and settings import differently; records of an older
    /// version are reimported by `reimport`.
    fn version(&self) -> u32;
    /// Source file extensions, lower case, without the dot.
    fn extensions(&self) -> &'static [&'static str];
    /// The settings of a first import (the format's conventions).
    fn default_settings(&self) -> ImportSettings;
    /// Reads the source (every read through `reader`, which records it) into a scene in
    /// engine conventions.
    fn import(
        &self,
        reader: &mut SourceReader,
        settings: &ImportSettings,
    ) -> Result<ImportedScene, ImportError>;
}

/// Every importer.
pub fn importers() -> Vec<Box<dyn Importer>> {
    vec![
        Box::new(obj::ObjImporter),
        Box::new(fbx::FbxImporter),
        Box::new(usd::UsdImporter),
        Box::new(gltf_import::GltfImporter),
        Box::new(image_import::ImageImporter),
    ]
}

fn importer_for(path: &Path) -> Result<Box<dyn Importer>, ImportError> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    importers()
        .into_iter()
        .find(|i| i.extensions().contains(&ext.as_str()))
        .ok_or_else(|| {
            let all: Vec<&str> = importers()
                .iter()
                .flat_map(|i| i.extensions())
                .copied()
                .collect();
            ImportError::new(format!(
                "no importer for '.{ext}' files (supported: {})",
                all.join(", ")
            ))
        })
}

fn importer_by_id(id: &str) -> Option<Box<dyn Importer>> {
    importers().into_iter().find(|i| i.id() == id)
}

// ---------------------------------------------------------------------------------------------
// Source access

/// Reads source files relative to the main source file's directory and records each one's
/// hash (the import's inputs).
#[derive(Debug)]
pub struct SourceReader {
    dir: PathBuf,
    main: String,
    inputs: BTreeMap<String, ContentHash>,
}

/// Resolves `.` and `..` without touching the file system.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `to` relative to directory `from` with `/` separators, or `to` itself (absolute) when they
/// share nothing below the file system root (another drive, or unrelated trees).
pub(crate) fn relative_path(from: &Path, to: &Path) -> String {
    let from: Vec<Component<'_>> = from.components().collect();
    let to_parts: Vec<Component<'_>> = to.components().collect();
    let same_root = |a: &Component<'_>, b: &Component<'_>| {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    };
    let common = from
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| same_root(a, b))
        .count();
    let root_len = from
        .iter()
        .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        .count();
    if common <= root_len {
        return to.to_string_lossy().replace('\\', "/");
    }
    let mut parts: Vec<String> = vec!["..".to_owned(); from.len() - common];
    parts.extend(
        to_parts[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    parts.join("/")
}

impl SourceReader {
    /// A reader for the source file `path` (absolute).
    pub fn new(path: &Path) -> Result<SourceReader, ImportError> {
        let path = normalize(path);
        let dir = path
            .parent()
            .ok_or_else(|| ImportError::new("source has no directory"))?
            .to_path_buf();
        let main = path
            .file_name()
            .ok_or_else(|| ImportError::new("source has no file name"))?
            .to_string_lossy()
            .into_owned();
        Ok(SourceReader {
            dir,
            main,
            inputs: BTreeMap::new(),
        })
    }

    /// The main source file's key (its file name).
    pub fn main(&self) -> &str {
        &self.main
    }

    fn path_of(&self, key: &str) -> PathBuf {
        normalize(&self.dir.join(key))
    }

    /// Reads the file with `key` (from [`SourceReader::resolve`], or the main file).
    pub fn read(&mut self, key: &str) -> Result<Vec<u8>, ImportError> {
        let path = self.path_of(key);
        let bytes = std::fs::read(&path)
            .map_err(|e| ImportError::new(format!("{}: {e}", path.display())))?;
        self.inputs.insert(key.to_owned(), ContentHash::of(&bytes));
        Ok(bytes)
    }

    /// The key of the file a source names: `raw` (`\` or `/` separated, absolute or relative
    /// to `base`, a directory key), or if that does not exist, its file name in `base` or in
    /// the main file's directory. `None` if none exists.
    pub fn resolve(&self, raw: &str, base: &str) -> Option<String> {
        let raw = raw.trim().replace('\\', "/");
        let in_base = |file: &str| {
            if base.is_empty() {
                self.path_of(file)
            } else {
                self.path_of(&format!("{base}/{file}"))
            }
        };
        let named = Path::new(&raw);
        let mut candidates = vec![if named.is_absolute() {
            normalize(named)
        } else {
            in_base(&raw)
        }];
        if let Some(file) = raw.rsplit('/').next() {
            candidates.push(in_base(file));
            candidates.push(self.path_of(file));
        }
        candidates
            .into_iter()
            .find(|p| p.is_file())
            .map(|p| relative_path(&self.dir, &p))
    }

    /// File names in the main file's directory, sorted.
    pub fn list_dir(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

/// Textures of one import, each source image loaded once.
#[derive(Debug, Default)]
pub(crate) struct TextureTable {
    by_origin: HashMap<String, usize>,
}

impl TextureTable {
    /// The texture of file `key`, loaded on first use for `slot`.
    pub(crate) fn load_file(
        &mut self,
        scene: &mut ImportedScene,
        reader: &mut SourceReader,
        key: &str,
        slot: TextureSlot,
    ) -> Result<usize, ImportError> {
        if let Some(index) = self.existing(scene, key, slot) {
            return Ok(index);
        }
        let bytes = reader.read(key)?;
        let file = key.rsplit('/').next().unwrap_or(key);
        let name = file.rsplit_once('.').map_or(file, |(s, _)| s).to_owned();
        self.add(scene, key, &name, bytes, slot)
    }

    /// An image embedded in the source (`origin` identifies it, e.g. `#image3`).
    pub(crate) fn add_embedded(
        &mut self,
        scene: &mut ImportedScene,
        origin: &str,
        name: &str,
        bytes: Vec<u8>,
        slot: TextureSlot,
    ) -> Result<usize, ImportError> {
        if let Some(index) = self.existing(scene, origin, slot) {
            return Ok(index);
        }
        self.add(scene, origin, name, bytes, slot)
    }

    fn existing(
        &self,
        scene: &mut ImportedScene,
        origin: &str,
        slot: TextureSlot,
    ) -> Option<usize> {
        let index = *self.by_origin.get(origin)?;
        let texture = &scene.textures[index];
        if texture.usage != slot.usage() {
            let warning = format!(
                "{} is used as {:?} and {:?} data; imported as {:?}",
                texture.origin,
                texture.usage,
                slot.usage(),
                texture.usage
            );
            scene.warnings.push(warning);
        }
        Some(index)
    }

    fn add(
        &mut self,
        scene: &mut ImportedScene,
        origin: &str,
        name: &str,
        bytes: Vec<u8>,
        slot: TextureSlot,
    ) -> Result<usize, ImportError> {
        let info = textures::probe(&bytes, origin)
            .map_err(|e| ImportError::new(format!("{origin}: {e}")))?;
        let index = scene.textures.len();
        scene.textures.push(ImportedTexture {
            name: name.to_owned(),
            origin: origin.to_owned(),
            bytes,
            info,
            usage: slot.usage(),
        });
        self.by_origin.insert(origin.to_owned(), index);
        Ok(index)
    }
}

// ---------------------------------------------------------------------------------------------
// GUIDs

/// Where new GUIDs come from.
#[derive(Debug, Clone)]
pub enum GuidSource {
    /// The operating system's random source (normal use).
    Random,
    /// A deterministic sequence (tests).
    Seeded(fe_math::SplitMix64),
}

impl GuidSource {
    pub fn new_guid(&mut self) -> Result<Guid, ImportError> {
        let mut bytes = [0u8; 16];
        match self {
            GuidSource::Random => getrandom::fill(&mut bytes)
                .map_err(|e| ImportError::new(format!("no random source for GUIDs: {e}")))?,
            GuidSource::Seeded(rng) => {
                bytes[..8].copy_from_slice(&rng.next_u64().to_le_bytes());
                bytes[8..].copy_from_slice(&rng.next_u64().to_le_bytes());
            }
        }
        Ok(Guid::from_random_bytes(bytes))
    }
}

// ---------------------------------------------------------------------------------------------
// Import and reimport

/// One import.
#[derive(Debug, Clone, Default)]
pub struct ImportRequest {
    /// The game project (its `Content/` receives the assets).
    pub project_dir: PathBuf,
    /// The source file; `None` reimports from the record's source.
    pub source: Option<PathBuf>,
    /// Logical name, e.g. `Imported/Helmet`: the record is `Content/<name>.fimport`, the main
    /// asset `Content/<name>.<ext>`, the others under `Content/<name>/`.
    pub name: String,
    pub overrides: SettingsOverrides,
    /// Rewrite material files from the source instead of keeping the existing ones.
    pub reset_materials: bool,
    /// Report what would be written without writing.
    pub dry_run: bool,
}

fn check_name(name: &str) -> Result<(), ImportError> {
    let bad = name.is_empty()
        || name.starts_with(fe_cook::ENGINE_MOUNT)
        || name.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || !part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        });
    if bad {
        return Err(ImportError::new(format!(
            "'{name}' is not a content name (letters, digits, _ - . and / between parts; not \
             under Engine/)"
        )));
    }
    Ok(())
}

/// Imports (or reimports) a source file into the project.
pub fn import(
    request: &ImportRequest,
    guids: &mut GuidSource,
) -> Result<ImportReport, ImportError> {
    check_name(&request.name)?;
    let project_dir = std::path::absolute(&request.project_dir)
        .map_err(|e| ImportError::new(format!("{}: {e}", request.project_dir.display())))?;
    let content_dir = normalize(&project_dir).join("Content");
    let record_path = content_dir.join(format!("{}.{}", request.name, record::EXTENSION));
    let old = if record_path.is_file() {
        Some(ImportRecord::load(&record_path)?)
    } else {
        None
    };
    let record_dir = record_path.parent().unwrap_or(&content_dir).to_path_buf();
    let source = match (&request.source, &old) {
        (Some(source), _) => normalize(
            &std::path::absolute(source)
                .map_err(|e| ImportError::new(format!("{}: {e}", source.display())))?,
        ),
        (None, Some(old)) => old.source_path(&record_dir),
        (None, None) => {
            return Err(ImportError::new(format!(
                "'{}' has no import record; give the source file",
                request.name
            )));
        }
    };
    if !source.is_file() {
        return Err(ImportError::new(format!(
            "source {} not found",
            source.display()
        )));
    }
    let importer = importer_for(&source)?;
    let mut settings = match &old {
        Some(old) if old.importer == importer.id() => old.settings.clone(),
        _ => importer.default_settings(),
    };
    request.overrides.apply(&mut settings);

    let mut reader = SourceReader::new(&source)?;
    let scene = importer.import(&mut reader, &settings)?;
    let new_record = ImportRecord::new(
        relative_path(&record_dir, &source),
        importer.as_ref(),
        settings,
        reader.inputs,
    );
    write::write(
        &write::Target {
            content_dir: &content_dir,
            name: &request.name,
            reset_materials: request.reset_materials,
            dry_run: request.dry_run,
        },
        scene,
        old.as_ref(),
        new_record,
        guids,
    )
}

/// What [`reimport`] did with a record.
#[derive(Debug)]
pub enum ReimportOutcome {
    /// The source, its inputs and the importer are unchanged.
    UpToDate,
    Reimported(Box<ImportReport>),
    Failed(ImportError),
}

/// Reimports every record under the project's `Content/` (or only `names`) whose inputs or
/// importer changed; `force` reimports them all.
pub fn reimport(
    project_dir: &Path,
    names: &[String],
    force: bool,
    guids: &mut GuidSource,
) -> Result<Vec<(String, ReimportOutcome)>, ImportError> {
    let content_dir = project_dir.join("Content");
    let records = record::find(&content_dir)?;
    for name in names {
        if !records.iter().any(|(n, _)| n == name) {
            return Err(ImportError::new(format!("no import record named '{name}'")));
        }
    }
    let mut out = Vec::new();
    for (name, path) in records {
        if !names.is_empty() && !names.contains(&name) {
            continue;
        }
        let outcome = match ImportRecord::load(&path) {
            Err(e) => ReimportOutcome::Failed(e),
            Ok(record) if !force && record.is_up_to_date(path.parent().unwrap_or(&content_dir)) => {
                ReimportOutcome::UpToDate
            }
            Ok(_) => {
                let request = ImportRequest {
                    project_dir: project_dir.to_path_buf(),
                    name: name.clone(),
                    ..ImportRequest::default()
                };
                match import(&request, guids) {
                    Ok(report) => ReimportOutcome::Reimported(Box::new(report)),
                    Err(e) => ReimportOutcome::Failed(e),
                }
            }
        };
        out.push((name, outcome));
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
