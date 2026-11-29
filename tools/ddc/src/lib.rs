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
//! - **Shared / remote tiers** (after M3, D-023): the same keys against a network store.
//!
//! Location: `FE_DDC_DIR` if set, otherwise `%LOCALAPPDATA%/FatEngine/DDC`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Cache key: a hash of all inputs.
pub type Key = [u8; 32];

/// A local derived data cache.
#[derive(Debug)]
pub struct Ddc {
    root: PathBuf,
    hits: AtomicU64,
    misses: AtomicU64,
}

/// Hit/miss counts since the cache was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DdcStats {
    pub hits: u64,
    pub misses: u64,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Ddc {
    pub fn open(root: impl Into<PathBuf>) -> Ddc {
        Ddc {
            root: root.into(),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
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
        SHARED.get_or_init(|| Ddc::open(Ddc::default_root()))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, bucket: &str, key: &Key) -> PathBuf {
        let name = hex(key);
        self.root.join(bucket).join(&name[..2]).join(name)
    }

    /// The value stored under `key`, if present and intact.
    pub fn get(&self, bucket: &str, key: &Key) -> Option<Vec<u8>> {
        let path = self.path(bucket, key);
        let value = std::fs::read(&path).ok().and_then(|data| {
            if data.len() < 32 {
                return None;
            }
            let (digest, payload) = data.split_at(32);
            (blake3::hash(payload).as_bytes() == digest).then(|| payload.to_vec())
        });
        match &value {
            Some(_) => self.hits.fetch_add(1, Ordering::Relaxed),
            None => {
                if path.exists() {
                    // Present but corrupt (truncated, bit rot, foreign file): drop it.
                    let _ = std::fs::remove_file(&path);
                }
                self.misses.fetch_add(1, Ordering::Relaxed)
            }
        };
        value
    }

    /// Stores `value` under `key` atomically. Concurrent writers of the same key are fine: the
    /// values are identical by construction.
    pub fn put(&self, bucket: &str, key: &Key, value: &[u8]) -> io::Result<()> {
        let path = self.path(bucket, key);
        let dir = path.parent().expect("entry has a parent");
        std::fs::create_dir_all(dir)?;
        static UNIQUE: AtomicU64 = AtomicU64::new(0);
        let tmp = dir.join(format!(
            ".{}.{}.{}.tmp",
            hex(&key[..8]),
            std::process::id(),
            UNIQUE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut data = Vec::with_capacity(32 + value.len());
        data.extend_from_slice(blake3::hash(value).as_bytes());
        data.extend_from_slice(value);
        std::fs::write(&tmp, &data)?;
        match std::fs::rename(&tmp, &path) {
            Ok(()) => Ok(()),
            Err(_) if path.exists() => {
                // Another writer won the race with the same content.
                let _ = std::fs::remove_file(&tmp);
                Ok(())
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    pub fn stats(&self) -> DdcStats {
        DdcStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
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
        assert_eq!(ddc.stats(), DdcStats { hits: 1, misses: 2 });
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
