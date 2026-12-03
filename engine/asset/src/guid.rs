//! Stable 128-bit asset/entity identifiers (D-008, networking rule N4/N7).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// A stable identifier. Serialized as a hyphenated lowercase string in text formats.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Guid(uuid::Uuid);

impl Guid {
    /// The all-zero GUID, never assigned to an asset.
    pub const NIL: Guid = Guid(uuid::Uuid::nil());

    pub const fn from_u128(value: u128) -> Guid {
        Guid(uuid::Uuid::from_u128(value))
    }

    /// The 16 bytes, big-endian field order (RFC 9562); byte order is also sort order.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        self.0.as_bytes()
    }

    pub const fn from_bytes(bytes: [u8; 16]) -> Guid {
        Guid(uuid::Uuid::from_bytes(bytes))
    }

    pub const fn is_nil(&self) -> bool {
        self.0.is_nil()
    }

    /// A version-4 (random) GUID from 16 random bytes (the version and variant bits are set).
    pub fn from_random_bytes(bytes: [u8; 16]) -> Guid {
        Guid(uuid::Builder::from_random_bytes(bytes).into_uuid())
    }
}

impl fe_reflect::Reflect for Guid {
    fn reflect() -> fe_reflect::Type {
        fe_reflect::Type::String {
            format: Some("guid"),
        }
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

impl fmt::Debug for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Guid({self})")
    }
}

impl FromStr for Guid {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Guid, uuid::Error> {
        uuid::Uuid::parse_str(s).map(Guid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_round_trip() {
        let text = "9b1f7c52-0a4e-4d61-9a39-2f4b8a0c1d2e";
        let guid: Guid = text.parse().expect("valid");
        assert_eq!(guid.to_string(), text);
        assert!(!guid.is_nil());
        assert!(Guid::NIL.is_nil());
        let random = Guid::from_random_bytes([0; 16]);
        assert!(!random.is_nil());
        assert_eq!(random.to_string().as_bytes()[14], b'4');
    }
}
