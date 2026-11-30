//! Content access per run mode. Both modes hand the game the *cooked* representation:
//! - Packaged: read from the staged content directory (manifest + cooked files).
//! - Editor-standalone: cooked on the fly from intermediate data by the same processors the
//!   cooker uses (`fe_cook`), so behavior matches packaged builds.

use std::fmt;
use std::path::PathBuf;

use fe_asset::Guid;
use fe_asset::cooked::CookedError;
use fe_asset::font::{self, FontAsset};
use fe_asset::manifest::{AssetKind, ContentManifest, ManifestError};
use fe_asset::map::{self, MapAsset};
use fe_asset::material::{self, MaterialAsset};
use fe_asset::mesh::{self, MeshAsset};
use fe_asset::scene::{self, SceneAsset};
use fe_asset::shader::{self, ShaderLibrary};
use fe_asset::texture::{self, TextureAsset};

use crate::{DataRoots, RunMode};

/// Content could not be loaded.
#[derive(Debug)]
pub enum ContentError {
    Manifest(ManifestError),
    NotInManifest(String),
    /// A GUID reference names an asset of another kind.
    WrongKind {
        guid: Guid,
        expected: AssetKind,
        found: AssetKind,
    },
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
            ContentError::WrongKind {
                guid,
                expected,
                found,
            } => write!(f, "asset {guid} is a {found:?}, expected a {expected:?}"),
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
    Packaged {
        dir: PathBuf,
        manifest: ContentManifest,
    },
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
            RunMode::Packaged => Ok(Content::Packaged {
                dir: roots.content_dir.clone(),
                manifest: ContentManifest::load(&roots.content_dir)
                    .map_err(ContentError::Manifest)?,
            }),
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

    /// Logical name of the startup map.
    pub fn startup_map(&self) -> &str {
        match self {
            Content::Packaged { manifest, .. } => &manifest.startup_map,
            #[cfg(feature = "editor")]
            Content::OnTheFly { project, .. } => &project.project.startup_map,
        }
    }

    /// Loads a map by logical name (e.g. `Maps/Boot`).
    pub fn load_map(&self, name: &str) -> Result<MapAsset, ContentError> {
        match self {
            Content::Packaged { dir, manifest } => {
                let entry = manifest
                    .find(AssetKind::Map, name)
                    .ok_or_else(|| ContentError::NotInManifest(name.to_owned()))?;
                let path = dir.join(&entry.file);
                let bytes = std::fs::read(&path).map_err(|error| ContentError::Read {
                    path: path.clone(),
                    error,
                })?;
                map::decode(&bytes).map_err(|error| ContentError::Cooked { path, error })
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
            Content::Packaged { manifest, .. } => Ok(manifest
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
            Content::Packaged { dir, manifest } => {
                let entry = manifest
                    .find(AssetKind::Shader, name)
                    .ok_or_else(|| ContentError::NotInManifest(name.to_owned()))?;
                let path = dir.join(&entry.file);
                let bytes = std::fs::read(&path).map_err(|error| ContentError::Read {
                    path: path.clone(),
                    error,
                })?;
                shader::decode(&bytes).map_err(|error| ContentError::Cooked { path, error })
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
            Content::Packaged { dir, manifest } => {
                let entry = manifest
                    .find(AssetKind::Font, name)
                    .ok_or_else(|| ContentError::NotInManifest(name.to_owned()))?;
                let path = dir.join(&entry.file);
                let bytes = std::fs::read(&path).map_err(|error| ContentError::Read {
                    path: path.clone(),
                    error,
                })?;
                font::decode(&bytes).map_err(|error| ContentError::Cooked { path, error })
            }
            #[cfg(feature = "editor")]
            Content::OnTheFly { project_dir, .. } => {
                fe_cook::cook_font_on_the_fly(project_dir, name).map_err(ContentError::Cook)
            }
        }
    }

    /// The cooked bytes of the asset with `guid` (references between cooked assets are GUIDs),
    /// checked to be of `kind`, and a path for error messages.
    fn cooked_by_guid(
        &self,
        guid: Guid,
        kind: AssetKind,
    ) -> Result<(Vec<u8>, PathBuf), ContentError> {
        let (found, bytes, path) = match self {
            Content::Packaged { dir, manifest } => {
                let entry = manifest
                    .find_guid(guid)
                    .ok_or_else(|| ContentError::NotInManifest(guid.to_string()))?;
                let path = dir.join(&entry.file);
                let bytes = std::fs::read(&path).map_err(|error| ContentError::Read {
                    path: path.clone(),
                    error,
                })?;
                (entry.kind, bytes, path)
            }
            #[cfg(feature = "editor")]
            Content::OnTheFly { project_dir, .. } => {
                let (found, bytes) = fe_cook::cook_asset_on_the_fly(project_dir, guid)
                    .map_err(ContentError::Cook)?;
                (found, bytes, PathBuf::from(guid.to_string()))
            }
        };
        if found != kind {
            return Err(ContentError::WrongKind {
                guid,
                expected: kind,
                found,
            });
        }
        Ok((bytes, path))
    }

    /// Loads a scene asset by GUID.
    pub fn load_scene(&self, guid: Guid) -> Result<SceneAsset, ContentError> {
        let (bytes, path) = self.cooked_by_guid(guid, AssetKind::Scene)?;
        scene::decode(&bytes).map_err(|error| ContentError::Cooked { path, error })
    }

    /// Loads a mesh asset by GUID.
    pub fn load_mesh(&self, guid: Guid) -> Result<MeshAsset, ContentError> {
        let (bytes, path) = self.cooked_by_guid(guid, AssetKind::Mesh)?;
        mesh::decode(&bytes).map_err(|error| ContentError::Cooked { path, error })
    }

    /// Loads a material asset by GUID.
    pub fn load_material(&self, guid: Guid) -> Result<MaterialAsset, ContentError> {
        let (bytes, path) = self.cooked_by_guid(guid, AssetKind::Material)?;
        material::decode(&bytes).map_err(|error| ContentError::Cooked { path, error })
    }

    /// Loads a texture asset by GUID.
    pub fn load_texture(&self, guid: Guid) -> Result<TextureAsset, ContentError> {
        let (bytes, path) = self.cooked_by_guid(guid, AssetKind::Texture)?;
        texture::decode(&bytes).map_err(|error| ContentError::Cooked { path, error })
    }

    /// Directories whose shader sources hot reload watches (editor builds; empty otherwise).
    pub fn shader_source_dirs(&self) -> Vec<PathBuf> {
        match self {
            Content::Packaged { .. } => Vec::new(),
            #[cfg(feature = "editor")]
            Content::OnTheFly { project_dir, .. } => vec![
                project_dir.join("Content"),
                fe_cook::default_engine_content_dir(),
            ],
        }
    }
}
