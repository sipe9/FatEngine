//! FatEngine cooker.
//!
//! This is a **tool crate**. Editor builds link it for cook-on-the-fly (editor-standalone mode);
//! packaged builds never do (enforced by `fe test firewall`). It reads intermediate assets
//! (canonical JSON, D-008) and produces the cooked formats defined in `fe_asset`.
//!
//! - **Incremental with complete dependency tracking** (D-022): processors read every input
//!   through a [`CookContext`], which records it; the cook database remembers inputs and outputs,
//!   and the next cook recooks only what changed plus its transitive dependents.
//! - **Parallel** (D-023): a planned dependency DAG is executed on worker threads. Work units
//!   ([`CookJob`] → [`JobResult`]) and inputs ([`InputSource`]) are abstracted so multi-process
//!   and multi-machine executors can be added without touching processors.

pub mod bulk;
pub mod db;
mod detmath;
mod error;
pub mod executor;
pub mod font_source;
pub mod hash;
pub mod imported;
pub mod map_source;
pub mod material_bake;
pub mod mesh_cook;
mod output;
pub mod pak;
pub mod processors;
pub mod project;
pub mod registry;
pub mod scene_cook;
pub mod schema;
mod session;
pub mod shader_source;
pub mod texture_cook;
pub mod validate;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use fe_asset::font::{self as font_asset, FontAsset};
use fe_asset::manifest::{self, AssetKind, ContentManifest, ManifestEntry};
use fe_asset::map::{self, MapAsset};
use fe_asset::shader::{self as shader_asset, ShaderLibrary};

pub use db::CookDb;
pub use error::CookError;
pub use font_source::{FONT_SOURCE_EXTENSION, FontProcessor, FontSource};
pub use map_source::MapSource;
pub use mesh_cook::MeshProcessor;
pub use output::LEDGER_FILE;
pub use project::ProjectFile;
pub use scene_cook::{MaterialInstanceProcessor, MaterialProcessor, SceneProcessor};
pub use session::{
    CookContext, CookJob, CookedAsset, DERIVED_SEPARATOR, DerivedAsset, InputSource, JobResult,
    LocalInput, Outcome, Processor, derived_guid, derived_name, execute_job,
};
pub use shader_source::{SHADER_SOURCE_EXTENSION, ShaderProcessor, ShaderSource};
pub use texture_cook::TextureProcessor;

use session::{Session, Sink};

/// Cooker version. Part of the cook DB compatibility check (a new cooker cooks everything).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Intermediate map file extension.
pub const MAP_SOURCE_EXTENSION: &str = "fmap";

/// Logical-name prefix of engine content (shaders now; engine assets later). Engine content is
/// cooked into every project; `Content/Engine` is reserved in projects.
pub const ENGINE_MOUNT: &str = "Engine/";

/// The engine content directory: `FE_ENGINE_CONTENT_DIR` if set (tests, hot reload
/// experiments), otherwise `engine/content` of the engine checkout this crate was built from.
pub fn default_engine_content_dir() -> PathBuf {
    std::env::var_os("FE_ENGINE_CONTENT_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content"),
        PathBuf::from,
    )
}

/// Input path of asset `name`'s intermediate file: `Engine/...` assets come from the engine
/// mount, everything else from the project's `Content/`.
pub(crate) fn source_path(name: &str, extension: &str) -> String {
    if name.starts_with(ENGINE_MOUNT) {
        format!("{name}.{extension}")
    } else {
        format!("Content/{name}.{extension}")
    }
}

/// What to cook and where.
#[derive(Debug, Clone)]
pub struct CookRequest {
    pub project_dir: PathBuf,
    pub out_dir: PathBuf,
    /// Cook database path; see [`db::default_path`].
    pub db_path: PathBuf,
    pub platform: String,
    pub config: String,
    /// Ignore the cook database and cook everything.
    pub force: bool,
    /// Worker threads; 0 = one per available core.
    pub jobs: usize,
    /// Engine content cooked alongside the project ([`default_engine_content_dir`]); `None`
    /// cooks project content only.
    pub engine_content: Option<PathBuf>,
    /// Where jobs run (D-023): the cook's threads or worker processes.
    pub executor: executor::ExecutorKind,
}

impl CookRequest {
    /// A request with the default database location, no forcing and one job per core.
    pub fn new(project_dir: &Path, out_dir: &Path, platform: &str, config: &str) -> CookRequest {
        CookRequest {
            project_dir: project_dir.to_path_buf(),
            out_dir: out_dir.to_path_buf(),
            db_path: db::default_path(out_dir),
            platform: platform.to_owned(),
            config: config.to_owned(),
            force: false,
            jobs: 0,
            engine_content: None,
            executor: executor::ExecutorKind::Threads,
        }
    }

    /// Effective number of worker threads.
    pub fn worker_count(&self) -> usize {
        if self.jobs > 0 {
            self.jobs
        } else {
            std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
        }
    }
}

/// Result of a project cook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookReport {
    pub manifest: ContentManifest,
    /// Assets whose processor ran.
    pub cooked: Vec<String>,
    /// Assets reused from the previous cook.
    pub up_to_date: Vec<String>,
    /// Assets present in the previous cook but no longer in the project.
    pub removed: Vec<String>,
    /// Why previous results were not used at all, if they were not.
    pub full_cook_reason: Option<String>,
}

/// Cooks a project with the default processors.
pub fn cook_project(request: &CookRequest) -> Result<CookReport, CookError> {
    cook_project_with(request, &processors::default_processors())
}

/// Cooks a project with an explicit processor set.
pub fn cook_project_with(
    request: &CookRequest,
    processors: &[&dyn Processor],
) -> Result<CookReport, CookError> {
    let project = ProjectFile::load(&request.project_dir)?;
    let content_dir = request.project_dir.join("Content");
    let mut inputs: Vec<&Path> = vec![&content_dir];
    if let Some(engine) = &request.engine_content {
        inputs.push(engine);
    }
    // Nothing is deleted before the cook has succeeded, and then only files a previous cook
    // wrote (output.rs).
    let previous_outputs = output::claim(&request.out_dir, &request.project_dir, &inputs)?;

    let (old, full_cook_reason) = if request.force {
        (None, Some("forced".to_owned()))
    } else {
        match CookDb::load(&request.db_path) {
            Ok(Some(db)) if db.compatible(&request.platform, &request.config) => (Some(db), None),
            Ok(Some(_)) => (
                None,
                Some("cook database is from another cooker or settings".to_owned()),
            ),
            Ok(None) => (None, Some("no cook database".to_owned())),
            Err(e) => (None, Some(format!("cook database unreadable ({e})"))),
        }
    };
    fs::create_dir_all(&request.out_dir).map_err(|e| CookError::io(&request.out_dir, e))?;
    let previous: BTreeSet<String> = old
        .as_ref()
        .map(|db| db.assets.keys().cloned().collect())
        .unwrap_or_default();

    let mut session = Session::new(
        &request.project_dir,
        request.engine_content.as_deref(),
        &request.platform,
        &request.config,
        processors,
        old,
        Sink::Dir(request.out_dir.clone()),
    )?;
    if let executor::ExecutorKind::Processes { exe } = &request.executor {
        session.use_workers(exe);
    }
    let results = session.run(&session.source_names(), request.worker_count())?;
    let records: BTreeMap<String, db::AssetRecord> = results
        .iter()
        .map(|(name, (record, _))| (name.clone(), record.clone()))
        .collect();

    // Manifest from all records (sorted by name), with GUID uniqueness enforced.
    let mut by_guid = BTreeMap::new();
    let mut assets = Vec::new();
    for (name, record) in &records {
        if let Some(first) = by_guid.insert(record.guid, name.clone()) {
            return Err(CookError::DuplicateGuid {
                guid: record.guid,
                first,
                second: name.clone(),
            });
        }
        assets.push(ManifestEntry {
            guid: record.guid,
            kind: record.kind,
            name: name.clone(),
            file: record.output.file.clone(),
        });
        for derived in &record.derived {
            let derived_name = session::derived_name(name, &derived.suffix);
            if let Some(first) = by_guid.insert(derived.guid, derived_name.clone()) {
                return Err(CookError::DuplicateGuid {
                    guid: derived.guid,
                    first,
                    second: derived_name,
                });
            }
            assets.push(ManifestEntry {
                guid: derived.guid,
                kind: derived.kind,
                name: derived_name,
                file: derived.output.file.clone(),
            });
        }
    }
    assets.sort_by(|a, b| a.name.cmp(&b.name));
    let manifest = ContentManifest {
        format_version: manifest::FORMAT_VERSION,
        project: project.project.name.clone(),
        project_guid: project.project.guid,
        platform: request.platform.clone(),
        config: request.config.clone(),
        startup_map: project.project.startup_map.clone(),
        assets,
    };
    if manifest
        .find(AssetKind::Map, &manifest.startup_map)
        .is_none()
    {
        return Err(CookError::MissingStartupMap(manifest.startup_map));
    }
    let manifest_path = request.out_dir.join(manifest::FILE_NAME);
    fs::write(&manifest_path, manifest.to_toml()).map_err(|e| CookError::io(&manifest_path, e))?;

    // Outputs of assets that no longer exist are stale: delete them (only files the cooker wrote),
    // so an incremental cook leaves the same outputs as a clean one.
    let mut expected: BTreeSet<String> = records
        .values()
        .flat_map(|r| {
            std::iter::once(r.output.file.clone())
                .chain(r.derived.iter().map(|d| d.output.file.clone()))
        })
        .collect();
    expected.insert(manifest::FILE_NAME.to_owned());
    output::prune(&request.out_dir, &previous_outputs, &expected)?;
    output::write_ledger(&request.out_dir, &expected)?;

    let mut report = CookReport {
        manifest,
        cooked: Vec::new(),
        up_to_date: Vec::new(),
        removed: previous
            .iter()
            .filter(|n| !records.contains_key(*n))
            .cloned()
            .collect(),
        full_cook_reason,
    };
    for (name, (_, outcome)) in &results {
        match outcome {
            Outcome::Cooked => report.cooked.push(name.clone()),
            Outcome::UpToDate => report.up_to_date.push(name.clone()),
        }
    }

    // Saved last: if anything above failed, the next cook re-checks against the old database.
    let mut db = CookDb::new(&request.platform, &request.config);
    db.assets = records;
    db.save(&request.db_path)?;
    Ok(report)
}

/// Cook-on-the-fly for editor builds: cooks one asset (and its dependencies) in memory with the
/// same processors and tracking as a project cook, and returns the cooked bytes.
pub fn cook_in_memory(
    project_dir: &Path,
    engine_content: Option<&Path>,
    name: &str,
    platform: &str,
    config: &str,
) -> Result<Vec<u8>, CookError> {
    let processors = processors::default_processors();
    let session = Session::new(
        project_dir,
        engine_content,
        platform,
        config,
        &processors,
        None,
        Sink::Memory(std::sync::Mutex::new(BTreeMap::new())),
    )?;
    let results = session.run(&[name.to_owned()], 1)?;
    let file = &results[name].0.output.file;
    Ok(session.sink.take(file).expect("cooked output present"))
}

/// An asset cooked on the fly, with the assets derived from its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookedOnTheFly {
    pub kind: AssetKind,
    pub bytes: Vec<u8>,
    /// GUID, kind and bytes of each derived asset. Derived assets have no source of their own
    /// to cook from, so callers keep these until they are asked for.
    pub derived: Vec<(fe_asset::Guid, AssetKind, Vec<u8>)>,
}

/// Cook-on-the-fly by GUID (editor builds): the asset with `guid` in the project or the engine
/// content, cooked in memory like [`cook_in_memory`], with its kind and derived assets. Scenes,
/// meshes and materials reference each other by GUID.
pub fn cook_asset_on_the_fly(
    project_dir: &Path,
    guid: fe_asset::Guid,
) -> Result<CookedOnTheFly, CookError> {
    let engine = default_engine_content_dir();
    cook_asset_on_the_fly_with(
        project_dir,
        Some(&engine),
        guid,
        &processors::default_processors(),
    )
}

/// [`cook_asset_on_the_fly`] with an explicit engine content mount and processor set.
pub fn cook_asset_on_the_fly_with(
    project_dir: &Path,
    engine_content: Option<&Path>,
    guid: fe_asset::Guid,
    processors: &[&dyn Processor],
) -> Result<CookedOnTheFly, CookError> {
    let session = Session::new(
        project_dir,
        engine_content,
        "Win64",
        "editor",
        processors,
        None,
        Sink::Memory(std::sync::Mutex::new(BTreeMap::new())),
    )?;
    let name = session
        .name_of(guid)
        .ok_or(CookError::UnresolvedReference(guid))?;
    let results = session.run(std::slice::from_ref(&name), 1)?;
    let record = &results[&name].0;
    let take = |file: &str| session.sink.take(file).expect("cooked output present");
    Ok(CookedOnTheFly {
        kind: record.kind,
        bytes: take(&record.output.file),
        derived: record
            .derived
            .iter()
            .map(|d| (d.guid, d.kind, take(&d.output.file)))
            .collect(),
    })
}

/// Thumbnails of a material's layer stack for the editor (D-031): `document` is the `.fmat`'s
/// value, saved or not, and `file` names it in errors. Its layers' materials and textures are
/// resolved and read as the bake does, from the project and `engine_content`; `size` is the
/// side in texels. Duplicate GUIDs elsewhere in the project do not stop it (a cook refuses
/// them).
pub fn material_previews(
    project_dir: &Path,
    engine_content: Option<&Path>,
    file: &Path,
    document: &serde_json::Value,
    size: u32,
) -> Result<fe_material::Previews, CookError> {
    let source: imported::MaterialSource = serde_json::from_value(document.clone())
        .map_err(|e| CookError::invalid(file, e.to_string()))?;
    let processors = processors::default_processors();
    let session = Session::lenient(project_dir, engine_content, &processors)?;
    let mut ctx = session.context_for_value(document);
    material_bake::previews(&mut ctx, file, &source, size)
}

/// Loads a map for editor-standalone: cooked on the fly, then decoded by the runtime decoder,
/// so the runtime sees exactly what a packaged build would load.
pub fn cook_map_on_the_fly(project_dir: &Path, name: &str) -> Result<MapAsset, CookError> {
    let engine = default_engine_content_dir();
    let bytes = cook_in_memory(project_dir, Some(&engine), name, "Win64", "editor")?;
    map::decode(&bytes).map_err(|e| CookError::invalid(project_dir, e.to_string()))
}

/// Loads a shader library for editor builds: cooked on the fly (compiles go through the DDC,
/// so only changed entry points recompile), then decoded like a packaged build would.
pub fn cook_shader_on_the_fly(project_dir: &Path, name: &str) -> Result<ShaderLibrary, CookError> {
    let engine = default_engine_content_dir();
    let bytes = cook_in_memory(project_dir, Some(&engine), name, "Win64", "editor")?;
    shader_asset::decode(&bytes).map_err(|e| CookError::invalid(project_dir, e.to_string()))
}

/// Loads a font for editor builds: cooked on the fly, then decoded like a packaged build would.
pub fn cook_font_on_the_fly(project_dir: &Path, name: &str) -> Result<FontAsset, CookError> {
    let engine = default_engine_content_dir();
    let bytes = cook_in_memory(project_dir, Some(&engine), name, "Win64", "editor")?;
    font_asset::decode(&bytes).map_err(|e| CookError::invalid(project_dir, e.to_string()))
}

/// Every cookable asset of a project (plus engine content), by logical name, with its kind.
pub fn list_assets(
    project_dir: &Path,
    engine_content: Option<&Path>,
) -> Result<Vec<(String, AssetKind)>, CookError> {
    let processors = processors::default_processors();
    let session = Session::new(
        project_dir,
        engine_content,
        "Win64",
        "editor",
        &processors,
        None,
        Sink::Memory(std::sync::Mutex::new(BTreeMap::new())),
    )?;
    Ok(session.source_kinds())
}

/// The asset registry of a project: its `Content/` and, if given, the engine content mount,
/// for every intermediate type the default processors handle and every imported format.
pub fn project_registry(project_dir: &Path, engine_content: Option<&Path>) -> registry::Registry {
    let mut mounts = vec![registry::Mount {
        prefix: String::new(),
        dir: project_dir.join("Content"),
    }];
    if let Some(engine) = engine_content {
        mounts.push(registry::Mount {
            prefix: ENGINE_MOUNT.to_owned(),
            dir: engine.to_path_buf(),
        });
    }
    let processors = processors::default_processors();
    let mut extensions: Vec<&str> = processors.iter().map(|p| p.source_extension()).collect();
    for extension in imported::EXTENSIONS {
        if !extensions.contains(&extension) {
            extensions.push(extension);
        }
    }
    registry::Registry::scan(mounts, &extensions)
}

/// Validates a project's content with its `Validation.toml` (or the default rules).
pub fn validate_project(
    project_dir: &Path,
    engine_content: Option<&Path>,
) -> Result<validate::Report, String> {
    let config = validate::ValidationConfig::load(project_dir)?;
    Ok(validate::validate(
        &project_registry(project_dir, engine_content),
        &config,
    ))
}

/// Intermediate files under `dirs` that are not in canonical form (D-008). With `fix`,
/// rewrites them.
pub fn check_format(dirs: &[&Path], fix: bool) -> Result<Vec<PathBuf>, CookError> {
    let mut non_canonical = Vec::new();
    for dir in dirs {
        let maps = find_sources(dir, MAP_SOURCE_EXTENSION)?
            .into_iter()
            .map(|p| (p, true));
        let shaders = find_sources(dir, SHADER_SOURCE_EXTENSION)?
            .into_iter()
            .map(|p| (p, false));
        let fonts = find_sources(dir, FONT_SOURCE_EXTENSION)?
            .into_iter()
            .map(|p| (p, false));
        for (path, is_map) in maps.chain(shaders).chain(fonts) {
            let text = fs::read_to_string(&path).map_err(|e| CookError::io(&path, e))?;
            let canonical = if is_map {
                MapSource::parse(&text, &path)?.to_canonical_json()
            } else if path.extension().is_some_and(|e| e == FONT_SOURCE_EXTENSION) {
                FontSource::parse(&text, &path)?.to_canonical_json()
            } else {
                ShaderSource::parse(&text, &path)?.to_canonical_json()
            };
            check_canonical(&path, &text, &canonical, fix, &mut non_canonical)?;
        }
        for extension in imported::EXTENSIONS {
            for path in find_sources(dir, extension)? {
                let text = fs::read_to_string(&path).map_err(|e| CookError::io(&path, e))?;
                let canonical = imported::canonicalize(extension, &text, &path)?;
                check_canonical(&path, &text, &canonical, fix, &mut non_canonical)?;
            }
        }
    }
    Ok(non_canonical)
}

fn check_canonical(
    path: &Path,
    text: &str,
    canonical: &str,
    fix: bool,
    non_canonical: &mut Vec<PathBuf>,
) -> Result<(), CookError> {
    if text != canonical {
        if fix {
            fs::write(path, canonical).map_err(|e| CookError::io(path, e))?;
        }
        non_canonical.push(path.to_path_buf());
    }
    Ok(())
}

/// All files with `extension` under `dir`, sorted for deterministic cooking.
pub(crate) fn find_sources(dir: &Path, extension: &str) -> Result<Vec<PathBuf>, CookError> {
    let mut found = Vec::new();
    if !dir.is_dir() {
        return Ok(found);
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in fs::read_dir(&current).map_err(|e| CookError::io(&current, e))? {
            let path = entry.map_err(|e| CookError::io(&current, e))?.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == extension) {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// `root`-relative path of `path` with `/` separators.
fn relative_path(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

/// `Content/Maps/Boot.fmap` -> `Maps/Boot`.
pub(crate) fn logical_name(content_dir: &Path, path: &Path) -> Result<String, CookError> {
    relative_path(content_dir, &path.with_extension(""))
        .ok_or_else(|| CookError::invalid(path, "outside the content directory"))
}

#[cfg(test)]
mod imported_tests;
#[cfg(test)]
mod pak_tests;
#[cfg(test)]
mod tests;
