//! Framing for cooked binary assets: magic + format version + payload.
//!
//! The payload encoding (postcard) is a placeholder until the zero-copy cooked layouts of
//! docs/features/runtime-io-and-packaging.md. The framing lets the runtime reject stale or
//! foreign data with a clear error instead of misreading it.

use std::fmt;

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Magic bytes identifying a cooked asset type.
pub type Magic = [u8; 8];

const HEADER_LEN: usize = 8 + 4;

/// A cooked asset could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CookedError {
    Truncated,
    BadMagic { expected: Magic, found: Magic },
    VersionMismatch { expected: u32, found: u32 },
    Payload(String),
}

impl fmt::Display for CookedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CookedError::Truncated => write!(f, "cooked data truncated"),
            CookedError::BadMagic { expected, found } => write!(
                f,
                "not a cooked {} asset (magic {:?})",
                String::from_utf8_lossy(expected).trim_end_matches('\0'),
                String::from_utf8_lossy(found)
            ),
            CookedError::VersionMismatch { expected, found } => write!(
                f,
                "cooked format version {found}, runtime expects {expected} (re-cook content)"
            ),
            CookedError::Payload(e) => write!(f, "invalid cooked payload: {e}"),
        }
    }
}

impl std::error::Error for CookedError {}

/// Encodes `value` with a header. Deterministic: equal values give equal bytes.
pub fn encode<T: Serialize>(magic: &Magic, version: u32, value: &T) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + 64);
    out.extend_from_slice(magic);
    out.extend_from_slice(&version.to_le_bytes());
    // Serializing plain data structures into a Vec cannot fail.
    let payload = postcard::to_stdvec(value).expect("cooked payload serialization");
    out.extend_from_slice(&payload);
    out
}

/// Decodes data produced by [`encode`] with the same magic and version.
pub fn decode<T: DeserializeOwned>(
    magic: &Magic,
    version: u32,
    bytes: &[u8],
) -> Result<T, CookedError> {
    if bytes.len() < HEADER_LEN {
        return Err(CookedError::Truncated);
    }
    let (found_magic, rest) = bytes.split_at(8);
    if found_magic != magic {
        let mut found = [0u8; 8];
        found.copy_from_slice(found_magic);
        return Err(CookedError::BadMagic {
            expected: *magic,
            found,
        });
    }
    let (version_bytes, payload) = rest.split_at(4);
    let found_version = u32::from_le_bytes([
        version_bytes[0],
        version_bytes[1],
        version_bytes[2],
        version_bytes[3],
    ]);
    if found_version != version {
        return Err(CookedError::VersionMismatch {
            expected: version,
            found: found_version,
        });
    }
    postcard::from_bytes(payload).map_err(|e| CookedError::Payload(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAGIC: Magic = *b"FETEST\0\0";

    #[test]
    fn round_trip_and_determinism() {
        let value = (42u32, String::from("x"), [1.0f32, 0.5]);
        let a = encode(&MAGIC, 3, &value);
        assert_eq!(a, encode(&MAGIC, 3, &value));
        let back: (u32, String, [f32; 2]) = decode(&MAGIC, 3, &a).expect("decodes");
        assert_eq!(back, value);
    }

    #[test]
    fn rejects_bad_header() {
        let bytes = encode(&MAGIC, 3, &1u8);
        assert_eq!(
            decode::<u8>(&MAGIC, 3, &bytes[..4]),
            Err(CookedError::Truncated)
        );
        assert!(matches!(
            decode::<u8>(b"OTHER\0\0\0", 3, &bytes),
            Err(CookedError::BadMagic { .. })
        ));
        assert_eq!(
            decode::<u8>(&MAGIC, 4, &bytes),
            Err(CookedError::VersionMismatch {
                expected: 4,
                found: 3
            })
        );
    }
}
