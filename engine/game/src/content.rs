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
        /// Assets derived from the sources cooked so far (shared with the asset watch).
        derived: Arc<DerivedCache>,
    },
}

/// Assets derived from sources cooked on the fly (editor builds), such as the textures a
/// material's layer stack bakes. They have no file of their own to cook from, so each cook of
/// a source keeps its derived assets here; the source is loaded first, since it is what
/// references them. The asset watch drops a source's derived bytes when the source (or
/// anything it reads) changes, and the next load of one cooks the source again.
#[cfg(feature = "editor")]
#[derive(Debug, Default)]
pub struct DerivedCache {
    inner: std::sync::Mutex<DerivedEntries>,
}

#[cfg(feature = "editor")]
#[derive(Debug, Default)]
struct DerivedEntries {
    /// Derived GUID → its source's GUID (kept when the bytes are dropped).
    source_of: std::collections::HashMap<Guid, Guid>,
    bytes: std::collections::HashMap<Guid, (AssetKind, Vec<u8>)>,
}

#[cfg(feature = "editor")]
impl DerivedCache {
    fn entries(&self) -> std::sync::MutexGuard<'_, DerivedEntries> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn get(&self, guid: Guid) -> Option<(AssetKind, Vec<u8>)> {
        self.entries().bytes.get(&guid).cloned()
    }

    fn source_of(&self, guid: Guid) -> Option<Guid> {
        self.entries().source_of.get(&guid).copied()
    }

    /// Keeps what a cook of `source` derived, in place of what it derived before.
    fn store(&self, source: Guid, derived: Vec<(Guid, AssetKind, Vec<u8>)>) {
        let mut entries = self.entries();
        let stale: Vec<Guid> = entries
            .source_of
            .iter()
            .filter(|&(_, s)| *s == source)
            .map(|(g, _)| *g)
            .collect();
        for guid in stale {
            entries.bytes.remove(&guid);
        }
        for (guid, kind, bytes) in derived {
            entries.source_of.insert(guid, source);
            entries.bytes.insert(guid, (kind, bytes));
        }
    }

    /// Drops the bytes derived from any of `sources`; their GUIDs, sorted.
    fn invalidate(&self, sources: &[Guid]) -> Vec<Guid> {
        let mut entries = self.entries();
        let mut dropped: Vec<Guid> = entries
            .source_of
            .iter()
            .filter(|&(_, s)| sources.contains(s))
            .map(|(g, _)| *g)
            .collect();
        dropped.sort();
        for guid in &dropped {
            entries.bytes.remove(guid);
        }
        dropped
    }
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
    /// The registry and the derived assets of on-the-fly cooks, dropped when their sources
    /// change.
    #[cfg(feature = "editor")]
    Registry(Box<fe_cook::registry::Registry>, Arc<DerivedCache>),
    Loose(Vec<(Guid, PathBuf, Option<FileStamp>)>),
}

impl AssetWatch {
    /// Assets changed since the last call (or since the watch started), sorted.
    pub(crate) fn changed(&mut self) -> Vec<Guid> {
        let mut changed = match self {
            #[cfg(feature = "editor")]
            AssetWatch::Registry(registry, derived) => {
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
                // Derived assets change with their source, and with what it reads (a layer
                // stack's textures; an instance's parent and what that reads).
                let mut sources = changed.clone();
                let readers: Vec<Guid> = changed
                    .iter()
                    .flat_map(|&guid| registry.referencers(guid))
                    .map(|e| e.guid)
                    .collect();
                for reader in readers {
                    sources.push(reader);
                    sources.extend(
                        registry
                            .referencers(reader)
                            .into_iter()
                            .filter(|e| e.format == fe_cook::imported::MATERIAL_INSTANCE_FORMAT)
                            .map(|e| e.guid),
                    );
                }
                changed.extend(derived.invalidate(&sources));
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
            Content::OnTheFly {
                project_dir,
                derived,
                ..
            } => Some(AssetWatch::Registry(
                Box::new(fe_cook::project_registry(
                    project_dir,
                    Some(&fe_cook::default_engine_content_dir()),
                )),
                Arc::clone(derived),
            )),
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
                let derived_cooked = |kind, bytes| Cooked {
                    kind,
                    bytes,
                    origin: format!("cook-on-the-fly {guid} (derived)"),
                };
                if let Some((kind, bytes)) = derived.get(guid) {
                    return Ok(derived_cooked(kind, bytes));
                }
                let cook = |guid| {
                    let fly =
                        fe_cook::cook_asset_on_the_fly(project_dir, guid).map_err(|e| match e {
                            fe_cook::CookError::UnresolvedReference(g) => {
                                IoError::NotFound(g.to_string())
                            }
                            other => IoError::Source(format!("cook-on-the-fly failed: {other}")),
                        })?;
                    derived.store(guid, fly.derived);
                    Ok::<_, IoError>((fly.kind, fly.bytes))
                };
                // A derived asset whose bytes were dropped (its source changed): cook the
                // source again.
                if let Some(source) = derived.source_of(guid) {
                    cook(source)?;
                    return derived
                        .get(guid)
                        .map(|(kind, bytes)| derived_cooked(kind, bytes))
                        .ok_or_else(|| IoError::NotFound(guid.to_string()));
                }
                let (kind, bytes) = cook(guid)?;
                Ok(Cooked {
                    kind,
                    bytes,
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
        let mut watch = AssetWatch::Registry(
            Box::new(fe_cook::project_registry(dir.path(), None)),
            Arc::default(),
        );
        assert!(watch.changed().is_empty());
        std::fs::write(content.join("Rock.fmat"), material("0.25")).unwrap();
        assert_eq!(watch.changed(), [parent, instance]);
    }

    /// A material's layer stack bakes into derived textures, which have no file to cook
    /// from: they come from the material's cook, and an edit of the material reports them and
    /// makes the next load bake again.
    #[cfg(feature = "editor")]
    #[test]
    fn derived_textures_follow_their_material() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("Game");
        let content = root.join("Content");
        std::fs::create_dir_all(&content).unwrap();
        std::fs::write(
            root.join("Game.fproject"),
            "[project]\nname = \"Game\"\nguid = \"00000000-0000-0000-0000-000000000001\"\n\
             engine_version = \"0.1.0\"\nstartup_map = \"Maps/Boot\"\n",
        )
        .unwrap();
        let material = Guid::from_u128(0x20);
        let stack = |red: &str| {
            format!(
                r#"{{"format": "fe.material", "schema_version": 1, "guid": "{material}", "name": "Painted",
                "base_color": [0.5, 0.5, 0.5, 1.0], "metallic": 0.0, "roughness": 1.0, "emissive": [0.0, 0.0, 0.0],
                "alpha_mode": "opaque", "alpha_cutoff": 0.5, "double_sided": false, "textures": {{}},
                "layers": [{{"name": "Paint", "source": {{"type": "fill", "base_color": [{red}, 0.0, 0.0, 1.0], "metallic": 0.0, "roughness": 0.5}}}}],
                "bake_size": [4, 4]}}"#
            )
        };
        std::fs::write(content.join("Painted.fmat"), stack("1.0")).unwrap();
        let derived = Arc::new(DerivedCache::default());
        let on_the_fly = Content::OnTheFly {
            project_dir: root.clone(),
            project: fe_cook::ProjectFile::load(&root).unwrap(),
            derived: Arc::clone(&derived),
        };
        let mut watch = AssetWatch::Registry(
            Box::new(fe_cook::project_registry(&root, None)),
            Arc::clone(&derived),
        );
        let base_color = fe_cook::derived_guid(material, "base_color");
        assert!(
            matches!(on_the_fly.load(base_color), Err(IoError::NotFound(_))),
            "unknown until its material is cooked"
        );
        assert_eq!(on_the_fly.load(material).unwrap().kind, AssetKind::Material);
        let first = on_the_fly.load(base_color).unwrap();
        assert_eq!(first.kind, AssetKind::Texture);
        assert!(watch.changed().is_empty());

        std::fs::write(content.join("Painted.fmat"), stack("0.25")).unwrap();
        let changed = watch.changed();
        assert!(changed.contains(&material), "{changed:?}");
        assert!(changed.contains(&base_color), "{changed:?}");
        // Textures reload before materials: the derived texture bakes again by itself.
        let second = on_the_fly.load(base_color).unwrap();
        assert!(second.bytes != first.bytes, "baked again");
    }

    /// A stack baked into virtual textures cooks on the fly with its tiles in the texture's
    /// own bytes, where an editor build streams them from.
    #[test]
    fn virtual_bakes_carry_their_tiles_on_the_fly() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("Game");
        let content = root.join("Content");
        std::fs::create_dir_all(&content).unwrap();
        std::fs::write(
            root.join("Game.fproject"),
            "[project]\nname = \"Game\"\nguid = \"00000000-0000-0000-0000-000000000001\"\n\
             engine_version = \"0.1.0\"\nstartup_map = \"Maps/Boot\"\n",
        )
        .unwrap();
        let material = Guid::from_u128(0x20);
        std::fs::write(
            content.join("Painted.fmat"),
            format!(
                r#"{{"format": "fe.material", "schema_version": 1, "guid": "{material}", "name": "Painted",
                "base_color": [0.5, 0.5, 0.5, 1.0], "metallic": 0.0, "roughness": 1.0, "emissive": [0.0, 0.0, 0.0],
                "alpha_mode": "opaque", "alpha_cutoff": 0.5, "double_sided": false, "textures": {{}},
                "layers": [{{"name": "Spots", "source": {{"type": "fill", "base_color": [1.0, 0.0, 0.0, 1.0], "metallic": 0.0, "roughness": 0.5}},
                             "mask": [{{"type": "noise", "kind": "cellular", "period": [8, 8]}}]}}],
                "bake_size": [256, 256], "bake_virtual": true}}"#
            ),
        )
        .unwrap();
        let on_the_fly = Content::OnTheFly {
            project_dir: root.clone(),
            project: fe_cook::ProjectFile::load(&root).unwrap(),
            derived: Arc::new(DerivedCache::default()),
        };
        assert_eq!(on_the_fly.load(material).unwrap().kind, AssetKind::Material);
        let loaded = on_the_fly
            .load(fe_cook::derived_guid(material, "base_color"))
            .unwrap();
        let texture = fe_asset::texture::decode(&loaded.bytes).unwrap();
        assert!(texture.virtual_texture.is_some());
        assert!(
            fe_io::vgeo_pages::SectionPages::for_texture(&texture).is_some(),
            "its tiles come with it"
        );
    }
}
