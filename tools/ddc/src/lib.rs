//! Derived data cache ([asset-pipeline.md](../../../docs/features/asset-pipeline.md)).
//!
//! A content-addressed store for expensive derived data (compiled shaders now; textures and
//! meshes in M3). Keys are 32-byte hashes of *everything* that determines the value, so a hit
//! is always correct and entries never need invalidation.
//!
//! - **Local tier** (this crate, M2.3): files under `<root>/<bucket>/<k0k1>/<key hex>`. Writes
//!   are atomic (temp file + rename), so concurrent cooks and crashes never leave a partial
//!   entry. Each entry stores the BLAKE3 hash of its payload; a corrupt entry is deleted and
//!   reported as a miss.
//! - **Shared tier** (M3.8, [`shared`]): the same entries on a network share or an HTTP server
//!   (`fe-ddc serve`). A local miss asks the shared tier; a shared hit is verified and written
//!   back locally; writes go to the shared tier too when it is writable (CI, warming). A
//!   failing shared tier degrades to misses, never to cook errors.
//!
//! Location: `FE_DDC_DIR` if set, otherwise `%LOCALAPPDATA%/FatEngine/DDC`. Shared tier:
//! `FE_DDC_SHARED` (`http://host:port[/prefix]` or a directory), writable with
//! `FE_DDC_SHARED_WRITE=1`, HTTP token in `FE_DDC_TOKEN`.

pub mod server;
pub mod shared;

pub use shared::SharedTier;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Cache key: a hash of all inputs.
pub type Key = [u8; 32];

/// A derived data cache: the local tier, and optionally a shared one behind it.
#[derive(Debug)]
pub struct Ddc {
    root: PathBuf,
    shared: Option<shared::Shared>,
    hits: AtomicU64,
    shared_hits: AtomicU64,
    misses: AtomicU64,
    shared_errors: AtomicU64,
}

/// Counts since the cache was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DdcStats {
    /// Found locally or in the shared tier.
    pub hits: u64,
    /// Of `hits`: found in the shared tier (and written back locally).
    pub shared_hits: u64,
    pub misses: u64,
    /// Shared-tier requests that failed (treated as misses).
    pub shared_errors: u64,
}

/// Writes `data` to `path` atomically (temp file + rename); a concurrent writer of the same
/// content winning the race is fine.
pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("entry has no parent"))?;
    std::fs::create_dir_all(dir)?;
    static UNIQUE: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(
        ".{}.{}.{}.tmp",
        &name[..name.len().min(16)],
        std::process::id(),
        UNIQUE.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&tmp, data)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) if path.exists() => {
            let _ = std::fs::remove_file(&tmp);
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// The payload of an entry (32-byte digest + payload), if intact.
pub(crate) fn verified(data: &[u8]) -> Option<&[u8]> {
    if data.len() < 32 {
        return None;
    }
    let (digest, payload) = data.split_at(32);
    (blake3::hash(payload).as_bytes() == digest).then_some(payload)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Ddc {
    /// A local-only cache at `root`.
    pub fn open(root: impl Into<PathBuf>) -> Ddc {
        Ddc {
            root: root.into(),
            shared: None,
            hits: AtomicU64::new(0),
            shared_hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            shared_errors: AtomicU64::new(0),
        }
    }

    /// A cache at `root` backed by a shared tier (written to only if `writable`).
    pub fn with_shared(root: impl Into<PathBuf>, tier: SharedTier, writable: bool) -> Ddc {
        Ddc {
            shared: Some(shared::Shared::new(tier, writable)),
            ..Ddc::open(root)
        }
    }

    /// The cache the environment describes: [`Ddc::default_root`] plus `FE_DDC_SHARED`.
    pub fn from_env() -> Ddc {
        let root = Ddc::default_root();
        match std::env::var("FE_DDC_SHARED")
            .ok()
            .filter(|s| !s.is_empty())
        {
            Some(spec) => match SharedTier::parse(&spec, std::env::var("FE_DDC_TOKEN").ok()) {
                Ok(tier) => {
                    let writable = std::env::var("FE_DDC_SHARED_WRITE").is_ok_and(|v| v == "1");
                    Ddc::with_shared(root, tier, writable)
                }
                Err(e) => {
                    eprintln!("warning: FE_DDC_SHARED ignored: {e}");
                    Ddc::open(root)
                }
            },
            None => Ddc::open(root),
        }
    }

    /// The shared tier, if any.
    pub fn shared_tier(&self) -> Option<&SharedTier> {
        self.shared.as_ref().map(|s| &s.tier)
    }

    /// `FE_DDC_DIR`, otherwise `%LOCALAPPDATA%/FatEngine/DDC` (temp dir as a last resort).
    pub fn default_root() -> PathBuf {
        if let Some(dir) = std::env::var_os("FE_DDC_DIR") {
            return PathBuf::from(dir);
        }
        std::env::var_os("LOCALAPPDATA")
            .map_or_else(std::env::temp_dir, PathBuf::from)
            .join("FatEngine")
            .join("DDC")
    }

    /// The process-wide cache at [`Ddc::default_root`].
    pub fn shared() -> &'static Ddc {
        static SHARED: std::sync::OnceLock<Ddc> = std::sync::OnceLock::new();
        SHARED.get_or_init(Ddc::from_env)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, bucket: &str, key: &Key) -> PathBuf {
        let name = hex(key);
        self.root.join(bucket).join(&name[..2]).join(name)
    }

    /// The value stored under `key`, if present and intact (locally, else in the shared tier,
    /// which then fills the local tier).
    pub fn get(&self, bucket: &str, key: &Key) -> Option<Vec<u8>> {
        let path = self.path(bucket, key);
        let local = std::fs::read(&path).ok();
        if let Some(payload) = local.as_deref().and_then(verified) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Some(payload.to_vec());
        }
        if local.is_some() {
            // Present but corrupt (truncated, bit rot, foreign file): drop it.
            let _ = std::fs::remove_file(&path);
        }
        if let Some(shared) = &self.shared {
            let rel = shared::entry_path(bucket, &hex(key));
            match shared.get(&rel) {
                Ok(Some(data)) => {
                    if let Some(payload) = verified(&data) {
                        let _ = atomic_write(&path, &data);
                        self.hits.fetch_add(1, Ordering::Relaxed);
                        self.shared_hits.fetch_add(1, Ordering::Relaxed);
                        return Some(payload.to_vec());
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    self.shared_errors.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    /// Stores `value` under `key` atomically. Concurrent writers of the same key are fine: the
    /// values are identical by construction.
    /// Also stored in the shared tier when it is writable (its failures are counted, not
    /// returned).
    pub fn put(&self, bucket: &str, key: &Key, value: &[u8]) -> io::Result<()> {
        let mut data = Vec::with_capacity(32 + value.len());
        data.extend_from_slice(blake3::hash(value).as_bytes());
        data.extend_from_slice(value);
        atomic_write(&self.path(bucket, key), &data)?;
        if let Some(shared) = &self.shared
            && shared.writable
            && shared
                .put(&shared::entry_path(bucket, &hex(key)), &data)
                .is_err()
        {
            self.shared_errors.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn stats(&self) -> DdcStats {
        DdcStats {
            hits: self.hits.load(Ordering::Relaxed),
            shared_hits: self.shared_hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            shared_errors: self.shared_errors.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> Key {
        [n; 32]
    }

    #[test]
    fn stores_and_returns_values_by_bucket_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let ddc = Ddc::open(dir.path());
        assert_eq!(ddc.get("shaders", &key(1)), None);
        ddc.put("shaders", &key(1), b"dxil").unwrap();
        assert_eq!(ddc.get("shaders", &key(1)).as_deref(), Some(&b"dxil"[..]));
        assert_eq!(ddc.get("textures", &key(1)), None, "buckets are separate");
        ddc.put("shaders", &key(1), b"dxil").unwrap(); // idempotent
        assert_eq!(
            ddc.stats(),
            DdcStats {
                hits: 1,
                misses: 2,
                ..DdcStats::default()
            }
        );
        let empty = Ddc::open(dir.path());
        empty.put("b", &key(2), b"").unwrap();
        assert_eq!(empty.get("b", &key(2)).as_deref(), Some(&b""[..]));
    }

    #[test]
    fn corrupt_entries_are_misses_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let ddc = Ddc::open(dir.path());
        ddc.put("s", &key(3), b"payload").unwrap();
        let path = ddc.path("s", &key(3));
        let mut data = std::fs::read(&path).unwrap();
        *data.last_mut().unwrap() ^= 0xFF;
        std::fs::write(&path, &data).unwrap();
        assert_eq!(ddc.get("s", &key(3)), None);
        assert!(!path.exists(), "corrupt entry not removed");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"short").unwrap();
        assert_eq!(ddc.get("s", &key(3)), None);
    }

    #[test]
    fn concurrent_writers_of_one_key_agree() {
        let dir = tempfile::tempdir().unwrap();
        let ddc = Ddc::open(dir.path());
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| ddc.put("s", &key(4), b"same").unwrap());
            }
        });
        assert_eq!(ddc.get("s", &key(4)).as_deref(), Some(&b"same"[..]));
        let leftovers = std::fs::read_dir(ddc.path("s", &key(4)).parent().unwrap())
            .unwrap()
            .count();
        assert_eq!(leftovers, 1, "temp files left behind");
    }
}

#[cfg(test)]
mod shared_tests;
