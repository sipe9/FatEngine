//! Where cooked bytes come from. Every source answers one question: the cooked bytes and kind
//! of the asset with a GUID (references between cooked assets are GUIDs).
//!
//! - [`LooseSource`]: a cooked content directory (`manifest.toml` + loose cooked files), what
//!   packaged builds stage until the `.fpak` container (M3.6).
//! - Editor-standalone builds cook on the fly behind the same trait (`fe_game`, with `fe_cook`;
//!   never linked into packaged builds).
//! - Tests implement it in memory.

use std::path::{Path, PathBuf};

use fe_asset::Guid;
use fe_asset::manifest::{AssetKind, ContentManifest, ManifestError};

use crate::IoError;
use crate::sched::{IoPriority, IoScheduler};
use std::sync::Arc;

/// The cooked form of one asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cooked {
    pub kind: AssetKind,
    pub bytes: Vec<u8>,
    /// Where it came from (a file path, or a description), for error messages.
    pub origin: String,
}

/// The CPU half of an asynchronous load (decompression, verification), run on a job.
pub type Finish = Box<dyn FnOnce() -> Result<Cooked, IoError> + Send>;

/// The completion of [`AssetSource::load_async`]: receives the [`Finish`] step.
pub type LoadDone = Box<dyn FnOnce(Finish) + Send>;

/// Where an asset's cooked bytes lie, unmodified, in a file: parts of it can be read in place
/// (streamed virtual geometry pages, [`crate::vgeo_pages`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InPlace {
    pub path: PathBuf,
    /// Byte offset of the cooked bytes in the file, and their length.
    pub offset: u64,
    pub len: u64,
}

/// A provider of cooked assets by GUID. Called from job threads, concurrently.
pub trait AssetSource: Send + Sync {
    /// The cooked bytes of the asset with `guid`.
    fn load(&self, guid: Guid) -> Result<Cooked, IoError>;

    /// Starts loading `guid` and calls `done` once with the step that finishes it. Sources
    /// with an I/O scheduler return at once and call `done` from an I/O thread when the read
    /// completes; the default reads synchronously (the caller is a job).
    fn load_async(&self, guid: Guid, priority: IoPriority, done: LoadDone) {
        let _ = priority;
        let result = self.load(guid);
        done(Box::new(move || result));
    }

    /// Where `guid`'s cooked bytes are stored uncompressed in a file, if they are (not for
    /// compressed container chunks or assets cooked in memory).
    fn in_place(&self, guid: Guid) -> Option<InPlace> {
        let _ = guid;
        None
    }
}

/// A cooked content directory: its manifest maps GUIDs to loose cooked files.
#[derive(Debug, Clone)]
pub struct LooseSource {
    dir: PathBuf,
    manifest: ContentManifest,
}

impl LooseSource {
    /// Opens `dir` and loads its manifest.
    pub fn open(dir: &Path) -> Result<LooseSource, ManifestError> {
        Ok(LooseSource {
            dir: dir.to_path_buf(),
            manifest: ContentManifest::load(dir)?,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn manifest(&self) -> &ContentManifest {
        &self.manifest
    }

    /// Reads the cooked file of the asset `name` of `kind` (startup assets are found by name).
    pub fn read_named(&self, kind: AssetKind, name: &str) -> Result<Cooked, IoError> {
        let entry = self
            .manifest
            .find(kind, name)
            .ok_or_else(|| IoError::NotFound(name.to_owned()))?;
        self.read_file(entry.kind, &entry.file)
    }

    fn read_file(&self, kind: AssetKind, file: &str) -> Result<Cooked, IoError> {
        let path = self.dir.join(file);
        let bytes = std::fs::read(&path).map_err(|e| IoError::Read {
            origin: path.display().to_string(),
            error: e.to_string(),
        })?;
        fe_core::stat_add!("io.bytes_read", bytes.len() as i64);
        Ok(Cooked {
            kind,
            bytes,
            origin: path.display().to_string(),
        })
    }
}

impl AssetSource for LooseSource {
    fn load(&self, guid: Guid) -> Result<Cooked, IoError> {
        let entry = self
            .manifest
            .find_guid(guid)
            .ok_or_else(|| IoError::NotFound(guid.to_string()))?;
        self.read_file(entry.kind, &entry.file)
    }

    fn in_place(&self, guid: Guid) -> Option<InPlace> {
        let path = self.dir.join(&self.manifest.find_guid(guid)?.file);
        let len = std::fs::metadata(&path).ok()?.len();
        Some(InPlace {
            path,
            offset: 0,
            len,
        })
    }
}

#[cfg(test)]
mod tests {
    use fe_asset::manifest::{FORMAT_VERSION, ManifestEntry};

    use super::*;

    #[test]
    fn loose_files_are_found_by_guid_and_name() {
        let dir = tempfile::tempdir().expect("dir");
        let manifest = ContentManifest {
            format_version: FORMAT_VERSION,
            project: "Game".into(),
            project_guid: Guid::from_u128(1),
            platform: "Win64".into(),
            config: "test".into(),
            startup_map: "Maps/Boot".into(),
            assets: vec![ManifestEntry {
                guid: Guid::from_u128(7),
                kind: AssetKind::Texture,
                name: "Tex/A".into(),
                file: "Tex/A.ctex".into(),
            }],
        };
        std::fs::create_dir_all(dir.path().join("Tex")).expect("dirs");
        std::fs::write(
            dir.path().join(fe_asset::manifest::FILE_NAME),
            manifest.to_toml(),
        )
        .expect("manifest");
        std::fs::write(dir.path().join("Tex/A.ctex"), b"cooked").expect("file");
        let source = LooseSource::open(dir.path()).expect("open");
        let cooked = source.load(Guid::from_u128(7)).expect("by guid");
        assert_eq!(
            (cooked.kind, cooked.bytes.as_slice()),
            (AssetKind::Texture, &b"cooked"[..])
        );
        assert!(cooked.origin.ends_with("A.ctex"));
        let named = source
            .read_named(AssetKind::Texture, "Tex/A")
            .expect("by name");
        assert_eq!(named.bytes, b"cooked");
        assert!(matches!(
            source.load(Guid::from_u128(8)),
            Err(IoError::NotFound(_))
        ));
        std::fs::remove_file(dir.path().join("Tex/A.ctex")).expect("remove");
        assert!(matches!(
            source.load(Guid::from_u128(7)),
            Err(IoError::Read { .. })
        ));
    }
}

/// The content of a packaged build: `.fpak` containers if the directory has any, otherwise loose
/// cooked files (development staging, debugging).
#[derive(Debug)]
pub enum PackagedContent {
    Paks(crate::pak::PakSource),
    Loose(LooseSource),
}

impl PackagedContent {
    /// Opens a packaged content directory.
    pub fn open(dir: &Path) -> Result<PackagedContent, IoError> {
        PackagedContent::open_with(dir, None)
    }

    /// Opens a packaged content directory; container reads go through `scheduler` if given.
    pub fn open_with(
        dir: &Path,
        scheduler: Option<Arc<IoScheduler>>,
    ) -> Result<PackagedContent, IoError> {
        let has_paks = std::fs::read_dir(dir)
            .map_err(|e| IoError::Read {
                origin: dir.display().to_string(),
                error: e.to_string(),
            })?
            .filter_map(Result::ok)
            .any(|e| {
                e.path()
                    .extension()
                    .is_some_and(|x| x == crate::pak::EXTENSION)
            });
        if has_paks {
            let mut paks = crate::pak::PakSource::mount_dir(dir)?;
            if let Some(scheduler) = scheduler {
                paks.use_scheduler(scheduler)?;
            }
            return Ok(PackagedContent::Paks(paks));
        }
        LooseSource::open(dir)
            .map(PackagedContent::Loose)
            .map_err(|e| IoError::Source(e.to_string()))
    }

    pub fn manifest(&self) -> &ContentManifest {
        match self {
            PackagedContent::Paks(p) => p.manifest(),
            PackagedContent::Loose(l) => l.manifest(),
        }
    }

    /// Reads the asset `name` of `kind` (startup assets).
    pub fn read_named(&self, kind: AssetKind, name: &str) -> Result<Cooked, IoError> {
        match self {
            PackagedContent::Paks(p) => p.read_named(kind, name),
            PackagedContent::Loose(l) => l.read_named(kind, name),
        }
    }

    /// `"fpak"` or `"loose"` (logged at startup).
    pub fn describe(&self) -> &'static str {
        match self {
            PackagedContent::Paks(_) => "fpak",
            PackagedContent::Loose(_) => "loose",
        }
    }
}

impl AssetSource for PackagedContent {
    fn load(&self, guid: Guid) -> Result<Cooked, IoError> {
        match self {
            PackagedContent::Paks(p) => p.load(guid),
            PackagedContent::Loose(l) => l.load(guid),
        }
    }

    fn load_async(&self, guid: Guid, priority: IoPriority, done: LoadDone) {
        match self {
            PackagedContent::Paks(p) => p.load_async(guid, priority, done),
            PackagedContent::Loose(l) => l.load_async(guid, priority, done),
        }
    }

    fn in_place(&self, guid: Guid) -> Option<InPlace> {
        match self {
            PackagedContent::Paks(p) => p.in_place(guid),
            PackagedContent::Loose(l) => l.in_place(guid),
        }
    }
}
