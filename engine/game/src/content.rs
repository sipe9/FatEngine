//! Content access per run mode. Both modes hand the game the *cooked* representation:
//! - Packaged: read from the staged content directory through `fe_io::PackagedContent`: `.fpak`
//!   containers mounted by priority, or loose cooked files under a manifest.
//! - Editor-standalone: cooked on the fly from intermediate data by the same processors the
//!   cooker uses (`fe_cook`), so behavior matches packaged builds.
//!
//! [`Content`] is the `fe_io::AssetSource` the game's asset loader reads from (assets by
//! GUID); startup assets (map, shaders, fonts) are also found by name.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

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
#[derive(Debug)]
pub enum Content {
    Packaged(PackagedContent),
    #[cfg(feature = "editor")]
    OnTheFly {
        project_dir: PathBuf,
        project: fe_cook::ProjectFile,
    },
}

impl Content {
    /// Opens the content for `mode`.
    pub fn open(mode: RunMode, roots: &DataRoots) -> Result<Content, ContentError> {
        match mode {
            RunMode::Packaged => Ok(Content::Packaged(
                PackagedContent::open_with(
                    &roots.content_dir,
                    Some(Arc::new(fe_io::IoScheduler::best_available())),
                )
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
            Content::OnTheFly { project_dir, .. } => {
                let (kind, bytes) =
                    fe_cook::cook_asset_on_the_fly(project_dir, guid).map_err(|e| match e {
                        fe_cook::CookError::UnresolvedReference(g) => {
                            IoError::NotFound(g.to_string())
                        }
                        other => IoError::Source(format!("cook-on-the-fly failed: {other}")),
                    })?;
                Ok(Cooked {
                    kind,
                    bytes,
                    origin: format!("cook-on-the-fly {guid}"),
                })
            }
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
