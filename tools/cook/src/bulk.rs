//! Bulk sidecars (asset-pipeline.md: asset model): binary data next to an intermediate file,
//! e.g. `Rock01.fmesh.bulk`. The intermediate records each sidecar's content hash, so a
//! changed, missing or not-yet-downloaded (Git LFS pointer) sidecar is caught with a clear
//! error instead of cooking garbage.

use fe_reflect::Reflect;
use serde::{Deserialize, Serialize};

use crate::hash::ContentHash;

/// A sidecar named in an intermediate file's `bulk` list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct BulkRef {
    /// File name, relative to the intermediate file's directory.
    pub file: String,
    /// BLAKE3 of the file's bytes.
    pub hash: ContentHash,
}

/// Why a sidecar's bytes are not usable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkProblem {
    /// The file is a Git LFS pointer: its content was never downloaded.
    LfsPointer,
    /// The bytes do not match the recorded hash.
    HashMismatch {
        expected: ContentHash,
        found: ContentHash,
    },
}

impl std::fmt::Display for BulkProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BulkProblem::LfsPointer => {
                f.write_str("is a Git LFS pointer, not the data (run `git lfs pull`)")
            }
            BulkProblem::HashMismatch { expected, found } => write!(
                f,
                "does not match its recorded hash (expected {}, found {}); reimport the asset or \
                 restore the file",
                &expected.to_hex()[..12],
                &found.to_hex()[..12]
            ),
        }
    }
}

/// Whether `bytes` look like a Git LFS pointer file.
pub fn is_lfs_pointer(bytes: &[u8]) -> bool {
    bytes.len() < 1024 && bytes.starts_with(b"version https://git-lfs.github.com/spec/")
}

/// Checks sidecar bytes against their reference.
pub fn verify(reference: &BulkRef, bytes: &[u8]) -> Result<(), BulkProblem> {
    if is_lfs_pointer(bytes) {
        return Err(BulkProblem::LfsPointer);
    }
    let found = ContentHash::of(bytes);
    if found != reference.hash {
        return Err(BulkProblem::HashMismatch {
            expected: reference.hash,
            found,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_hashes_and_detects_lfs_pointers() {
        let data = b"vertex data".to_vec();
        let r = BulkRef {
            file: "a.bulk".into(),
            hash: ContentHash::of(&data),
        };
        assert_eq!(verify(&r, &data), Ok(()));
        assert!(matches!(
            verify(&r, b"other"),
            Err(BulkProblem::HashMismatch { .. })
        ));
        let pointer = b"version https://git-lfs.github.com/spec/v1\noid sha256:abc\nsize 11\n";
        assert_eq!(verify(&r, pointer), Err(BulkProblem::LfsPointer));
        assert!(BulkProblem::LfsPointer.to_string().contains("git lfs pull"));
    }
}
