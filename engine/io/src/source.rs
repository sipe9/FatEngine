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

/// The cooked form of one asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cooked {
    pub kind: AssetKind,
    pub bytes: Vec<u8>,
    /// Where it came from (a file path, or a description), for error messages.
    pub origin: String,
}

/// A provider of cooked assets by GUID. Called from job threads, concurrently.
pub trait AssetSource: Send + Sync {
    /// The cooked bytes of the asset with `guid`.
    fn load(&self, guid: Guid) -> Result<Cooked, IoError>;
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
