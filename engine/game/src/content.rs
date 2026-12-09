//! Content access per run mode. Both modes hand the game the *cooked* representation:
//! - Packaged: read from the staged content directory through `fe_io::PackagedContent`: `.fpak`
//!   containers mounted by priority, or loose cooked files under a manifest.
//! - Editor-standalone: cooked on the fly from intermediate data by the same processors the
//!   cooker uses (`fe_cook`), so behavior matches packaged builds.
//!
//! [`Content`] is the `fe_io::AssetSource` the game's asset loader reads from (assets by
//! GUID); startup assets (map, shaders, fonts) are also found by name.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use fe_asset::Guid;
use fe_asset::cooked::CookedError;
use fe_asset::font::{self, FontAsset};
use fe_asset::manifest::{AssetKind, ManifestError};
use fe_asset::map::{self, MapAsset};
use fe_asset::shader::{self, ShaderLibrary};
use fe_io::{AssetSource, Cooked, IoError, PackagedContent};

use crate::{DataRoots, RunMode};

/// Content could not be loaded.
#[derive(Debug)]
pub enum ContentError {
    Manifest(ManifestError),
    NotInManifest(String),
    /// Loading assets by GUID (scenes and what they reference) failed.
    Io(IoError),
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    Cooked {
        path: PathBuf,
        error: CookedError,
    },
    /// Editor-standalone content requested from a build without the `editor` feature.
    EditorBuildRequired,
    #[cfg(feature = "editor")]
    Cook(fe_cook::CookError),
}

impl fmt::Display for ContentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContentError::Manifest(e) => write!(f, "{e}"),
            ContentError::NotInManifest(name) => {
                write!(f, "asset '{name}' is not in the packaged content manifest")
            }
            ContentError::Io(e) => write!(f, "{e}"),
            ContentError::Read { path, error } => {
                write!(f, "cannot read {}: {error}", path.display())
            }
            ContentError::Cooked { path, error } => write!(f, "{}: {error}", path.display()),
            ContentError::EditorBuildRequired => {
                write!(f, "editor-standalone content requires an editor build")
            }
            #[cfg(feature = "editor")]
            ContentError::Cook(e) => write!(f, "cook-on-the-fly failed: {e}"),
        }
    }
}

impl std::error::Error for ContentError {}

/// Read access to the game's content.
/// The game's I/O scheduler (container reads, streamed virtual geometry pages): one queue, so
/// priorities order every read. Created on first use.
pub(crate) fn io_scheduler() -> Arc<fe_io::IoScheduler> {
    static SCHEDULER: std::sync::OnceLock<Arc<fe_io::IoScheduler>> = std::sync::OnceLock::new();
    Arc::clone(SCHEDULER.get_or_init(|| Arc::new(fe_io::IoScheduler::best_available())))
}

#[derive(Debug)]
pub enum Content {
    Packaged(PackagedContent),
    #[cfg(feature = "editor")]
    OnTheFly {
        project_dir: PathBuf,
        project: fe_cook::ProjectFile,
        /// Assets derived from sources cooked so far (e.g. textures a material stack bakes), by
        /// GUID: they have no source of their own, so they are kept from their source's cook.
        /// The source is always loaded first, since it is what references them.
        derived: std::sync::Mutex<std::collections::HashMap<Guid, (AssetKind, Vec<u8>)>>,
    },
}

impl Content {
    /// Opens the content for `mode`.
    pub fn open(mode: RunMode, roots: &DataRoots) -> Result<Content, ContentError> {
        match mode {
            RunMode::Packaged => Ok(Content::Packaged(
                PackagedContent::open_with(&roots.content_dir, Some(io_scheduler()))
                    .map_err(ContentError::Io)?,
            )),
            RunMode::EditorStandalone => Self::open_on_the_fly(roots),
        }
    }

    #[cfg(feature = "editor")]
    fn open_on_the_fly(roots: &DataRoots) -> Result<Content, ContentError> {
        let project_dir = roots
            .project_dir
            .clone()
            .ok_or(ContentError::EditorBuildRequired)?;
        let project = fe_cook::ProjectFile::load(&project_dir).map_err(ContentError::Cook)?;
        Ok(Content::OnTheFly {
            project_dir,
            project,
            derived: Default::default(),
        })
    }

    #[cfg(not(feature = "editor"))]
    fn open_on_the_fly(_roots: &DataRoots) -> Result<Content, ContentError> {
        Err(ContentError::EditorBuildRequired)
    }

    /// How content is read: `fpak`, `loose` or `cook-on-the-fly` (logged at startup).
    pub fn describe(&self) -> &'static str {
        match self {
            Content::Packaged(p) => p.describe(),
            #[cfg(feature = "editor")]
            Content::OnTheFly { .. } => "cook-on-the-fly",
        }
    }

    /// Logical name of the startup map.
    pub fn startup_map(&self) -> &str {
        match self {
            Content::Packaged(loose) => &loose.manifest().startup_map,
            #[cfg(feature = "editor")]
            Content::OnTheFly { project, .. } => &project.project.startup_map,
        }
    }

    /// Loads a map by logical name (e.g. `Maps/Boot`).
    pub fn load_map(&self, name: &str) -> Result<MapAsset, ContentError> {
        match self {
            Content::Packaged(loose) => {
                let cooked = read_named(loose, AssetKind::Map, name)?;
                map::decode(&cooked.bytes).map_err(|error| ContentError::Cooked {
                    path: PathBuf::from(cooked.origin),
                    error,
                })
            }
            #[cfg(feature = "editor")]
            Content::OnTheFly { project_dir, .. } => {
                fe_cook::cook_map_on_the_fly(project_dir, name).map_err(ContentError::Cook)
            }
        }
    }

    /// Logical names of every shader library (engine content included), sorted.
    pub fn shader_libraries(&self) -> Result<Vec<String>, ContentError> {
        match self {
            Content::Packaged(loose) => Ok(loose
                .manifest()
                .assets
                .iter()
                .filter(|e| e.kind == AssetKind::Shader)
                .map(|e| e.name.clone())
                .collect()),
            #[cfg(feature = "editor")]
            Content::OnTheFly { project_dir, .. } => {
                let engine = fe_cook::default_engine_content_dir();
                Ok(fe_cook::list_assets(project_dir, Some(&engine))
                    .map_err(ContentError::Cook)?
                    .into_iter()
                    .filter(|(_, kind)| *kind == AssetKind::Shader)
                    .map(|(name, _)| name)
                    .collect())
            }
        }
    }

    /// Loads a shader library by logical name (e.g. `Engine/Shaders/Fill`).
    pub fn load_shader_library(&self, name: &str) -> Result<ShaderLibrary, ContentError> {
        match self {
            Content::Packaged(loose) => {
                let cooked = read_named(loose, AssetKind::Shader, name)?;
                shader::decode(&cooked.bytes).map_err(|error| ContentError::Cooked {
                    path: PathBuf::from(cooked.origin),
                    error,
                })
            }
            #[cfg(feature = "editor")]
            Content::OnTheFly { project_dir, .. } => {
                fe_cook::cook_shader_on_the_fly(project_dir, name).map_err(ContentError::Cook)
            }
        }
    }

    /// Loads a font by logical name (e.g. `Engine/Fonts/Mono`).
    pub fn load_font(&self, name: &str) -> Result<FontAsset, ContentError> {
        match self {
            Content::Packaged(loose) => {
                let cooked = read_named(loose, AssetKind::Font, name)?;
                font::decode(&cooked.bytes).map_err(|error| ContentError::Cooked {
                    path: PathBuf::from(cooked.origin),
                    error,
                })
            }
            #[cfg(feature = "editor")]
            Content::OnTheFly { project_dir, .. } => {
                fe_cook::cook_font_on_the_fly(project_dir, name).map_err(ContentError::Cook)
            }
        }
    }

    /// Directories whose shader sources hot reload watches (editor builds; empty otherwise).
    pub fn shader_source_dirs(&self) -> Vec<PathBuf> {
        match self {
            Content::Packaged(_) => Vec::new(),
            #[cfg(feature = "editor")]
            Content::OnTheFly { project_dir, .. } => vec![
                project_dir.join("Content"),
                fe_cook::default_engine_content_dir(),
            ],
        }
    }
}

/// A file's modification time and length.
type FileStamp = (Option<SystemTime>, u64);

fn stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

/// Finds assets whose cooked form changed while the game runs (hot reload, M3.9).
///
/// - **Editor builds** watch the intermediate files through the cook registry (an edited or
///   reimported `.fmat`, `.fmesh`, `.ftex`, `.fscene`, ...), which reads only files whose
///   time stamp moved.
/// - **Loose packaged content** watches its cooked files: cooking again into the staged
///   directory updates a running game. Only assets already in the manifest are seen.
/// - Containers (`.fpak`) are immutable while mounted: not watched.
#[derive(Debug)]
pub(crate) enum AssetWatch {
    #[cfg(feature = "editor")]
    Registry(Box<fe_cook::registry::Registry>),
    Loose(Vec<(Guid, PathBuf, Option<FileStamp>)>),
}

impl AssetWatch {
    /// Assets changed since the last call (or since the watch started), sorted.
    pub(crate) fn changed(&mut self) -> Vec<Guid> {
        let mut changed = match self {
            #[cfg(feature = "editor")]
            AssetWatch::Registry(registry) => {
                // A save that does not parse drops the asset from the registry, so the fixed
                // file comes back as added: both mean new content for a running game.
                let delta = registry.refresh();
                let mut changed: Vec<Guid> =
                    delta.modified.into_iter().chain(delta.added).collect();
                // A material instance cooks from its parent's file (D-031): an edit of the
                // parent is an edit of each of its instances.
                let instances: Vec<Guid> = changed
                    .iter()
                    .flat_map(|&guid| registry.referencers(guid))
                    .filter(|e| e.format == fe_cook::imported::MATERIAL_INSTANCE_FORMAT)
                    .map(|e| e.guid)
                    .collect();
                changed.extend(instances);
                changed
            }
            AssetWatch::Loose(files) => {
                let mut changed = Vec::new();
                for (guid, path, last) in files.iter_mut() {
                    let now = stamp(path);
                    // A file being rewritten may be missing for a moment: wait for it.
                    if now.is_some() && now != *last {
                        *last = now;
                        changed.push(*guid);
                    }
                }
                changed
            }
        };
        changed.sort();
        changed.dedup();
        changed
    }
}

impl Content {
    /// The hot reload watch for this content, if it can change (see [`AssetWatch`]).
    pub(crate) fn asset_watch(&self) -> Option<AssetWatch> {
        match self {
            Content::Packaged(PackagedContent::Loose(loose)) => Some(AssetWatch::Loose(
                loose
                    .manifest()
                    .assets
                    .iter()
                    .map(|e| {
                        let path = loose.dir().join(&e.file);
                        let now = stamp(&path);
                        (e.guid, path, now)
                    })
                    .collect(),
            )),
            Content::Packaged(PackagedContent::Paks(_)) => None,
            #[cfg(feature = "editor")]
            Content::OnTheFly { project_dir, .. } => {
                Some(AssetWatch::Registry(Box::new(fe_cook::project_registry(
                    project_dir,
                    Some(&fe_cook::default_engine_content_dir()),
                ))))
            }
        }
    }
}

/// A startup asset by name from packaged content, with the content error types.
fn read_named(
    loose: &PackagedContent,
    kind: AssetKind,
    name: &str,
) -> Result<Cooked, ContentError> {
    loose.read_named(kind, name).map_err(|e| match e {
        IoError::NotFound(name) => ContentError::NotInManifest(name),
        IoError::Read { origin, error } => ContentError::Read {
            path: PathBuf::from(origin),
            error: std::io::Error::other(error),
        },
        other => ContentError::Io(other),
    })
}

impl AssetSource for Content {
    fn load(&self, guid: Guid) -> Result<Cooked, IoError> {
        match self {
            Content::Packaged(loose) => loose.load(guid),
            #[cfg(feature = "editor")]
            Content::OnTheFly {
                project_dir,
                derived,
                ..
            } => {
                let cached = derived
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&guid)
                    .cloned();
                if let Some((kind, bytes)) = cached {
                    return Ok(Cooked {
                        kind,
                        bytes,
                        origin: format!("cook-on-the-fly {guid} (derived)"),
                    });
                }
                let fly =
                    fe_cook::cook_asset_on_the_fly(project_dir, guid).map_err(|e| match e {
                        fe_cook::CookError::UnresolvedReference(g) => {
                            IoError::NotFound(g.to_string())
                        }
                        other => IoError::Source(format!("cook-on-the-fly failed: {other}")),
                    })?;
                derived
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(fly.derived.into_iter().map(|(g, k, b)| (g, (k, b))));
                Ok(Cooked {
                    kind: fly.kind,
                    bytes: fly.bytes,
                    origin: format!("cook-on-the-fly {guid}"),
                })
            }
        }
    }

    fn in_place(&self, guid: Guid) -> Option<fe_io::InPlace> {
        match self {
            Content::Packaged(p) => p.in_place(guid),
            // Cooked in memory: pages stream from the decoded page section.
            #[cfg(feature = "editor")]
            Content::OnTheFly { .. } => None,
        }
    }

    fn load_async(&self, guid: Guid, priority: fe_io::IoPriority, done: fe_io::LoadDone) {
        match self {
            Content::Packaged(p) => p.load_async(guid, priority, done),
            #[cfg(feature = "editor")]
            Content::OnTheFly { .. } => {
                let result = self.load(guid);
                done(Box::new(move || result));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loose_watch_reports_rewritten_files_once() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.cmat"), dir.path().join("b.cmat"));
        std::fs::write(&a, "1").unwrap();
        std::fs::write(&b, "1").unwrap();
        let (ga, gb) = (Guid::from_u128(1), Guid::from_u128(2));
        let mut watch =
            AssetWatch::Loose(vec![(ga, a.clone(), stamp(&a)), (gb, b.clone(), stamp(&b))]);
        assert!(watch.changed().is_empty());
        std::fs::write(&b, "22").unwrap();
        assert_eq!(watch.changed(), [gb]);
        assert!(watch.changed().is_empty(), "reported once");
        // Missing for a moment (being rewritten): reported when it is back.
        std::fs::remove_file(&a).unwrap();
        assert!(watch.changed().is_empty());
        std::fs::write(&a, "333").unwrap();
        assert_eq!(watch.changed(), [ga]);
    }

    /// A material instance cooks from its parent's file (D-031), so editing the parent reports
    /// the instance too, and only instances of it.
    #[cfg(feature = "editor")]
    #[test]
    fn an_edited_material_reports_its_instances() {
        let dir = tempfile::tempdir().unwrap();
        let content = dir.path().join("Content");
        std::fs::create_dir_all(&content).unwrap();
        let (parent, instance, other) = (
            Guid::from_u128(0x10),
            Guid::from_u128(0x11),
            Guid::from_u128(0x12),
        );
        let material = |roughness: &str| {
            format!(
                r#"{{"format": "fe.material", "schema_version": 1, "guid": "{parent}", "name": "Rock", "roughness": {roughness}}}"#
            )
        };
        std::fs::write(content.join("Rock.fmat"), material("1.0")).unwrap();
        std::fs::write(
            content.join("Mossy.fmi"),
            format!(
                r#"{{"format": "fe.material_instance", "schema_version": 1, "guid": "{instance}", "name": "Mossy", "parent": "{parent}"}}"#
            ),
        )
        .unwrap();
        std::fs::write(
            content.join("Sand.fmat"),
            format!(r#"{{"format": "fe.material", "schema_version": 1, "guid": "{other}", "name": "Sand"}}"#),
        )
        .unwrap();
        let mut watch = AssetWatch::Registry(Box::new(fe_cook::project_registry(dir.path(), None)));
        assert!(watch.changed().is_empty());
        std::fs::write(content.join("Rock.fmat"), material("0.25")).unwrap();
        assert_eq!(watch.changed(), [parent, instance]);
    }
}
