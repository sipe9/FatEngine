//! Runtime shader library (cooked form): every entry point × permutation of one shader asset,
//! as signed DXIL. Shipping builds never compile shaders; they load these.

use serde::{Deserialize, Serialize};

use crate::Guid;
use crate::cooked::{self, CookedError, Magic};

/// Cooked shader library file extension.
pub const COOKED_EXTENSION: &str = "cshader";
/// Cooked shader library magic.
pub const MAGIC: Magic = *b"FESHADER";
/// Cooked format version. Bump on any change to [`ShaderLibrary`]'s layout.
pub const COOKED_VERSION: u32 = 1;

/// Pipeline stage of an entry point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShaderStage {
    Compute,
    Amplification,
    Mesh,
    Vertex,
    Pixel,
}

/// One compiled entry point in one permutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaderEntry {
    /// Entry name in the asset (`main`, `vs`, …).
    pub name: String,
    /// HLSL function name.
    pub function: String,
    pub stage: ShaderStage,
    /// Bit `i` set = feature `i` of [`ShaderLibrary::features`] enabled.
    pub permutation: u32,
    /// Signed DXIL container.
    pub bytecode: Vec<u8>,
}

/// A cooked shader asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaderLibrary {
    pub guid: Guid,
    pub name: String,
    /// Compiler identity used to build it (diagnostics).
    pub compiler: String,
    /// Permutation features, in bit order.
    pub features: Vec<String>,
    /// Sorted by (name, permutation).
    pub entries: Vec<ShaderEntry>,
    /// BLAKE3 over the whole library (name, GUID, compiler, features, and every entry's name,
    /// stage, permutation and bytecode): equal digests mean identical libraries. Used for
    /// parity checks.
    pub digest: [u8; 32],
}

impl ShaderLibrary {
    /// The permutation mask for a set of enabled features; `None` if one is unknown.
    pub fn permutation(&self, enabled: &[&str]) -> Option<u32> {
        enabled.iter().try_fold(0u32, |mask, feature| {
            let bit = self.features.iter().position(|f| f == feature)?;
            Some(mask | (1 << bit))
        })
    }

    pub fn entry(&self, name: &str, permutation: u32) -> Option<&ShaderEntry> {
        self.entries
            .iter()
            .find(|e| e.name == name && e.permutation == permutation)
    }

    /// First 8 digest bytes as hex (logs, MCP).
    pub fn short_digest(&self) -> String {
        self.digest[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

pub fn encode(library: &ShaderLibrary) -> Vec<u8> {
    cooked::encode(&MAGIC, COOKED_VERSION, library)
}

pub fn decode(bytes: &[u8]) -> Result<ShaderLibrary, CookedError> {
    cooked::decode(&MAGIC, COOKED_VERSION, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library() -> ShaderLibrary {
        ShaderLibrary {
            guid: Guid::from_u128(9),
            name: "Fill".to_owned(),
            compiler: "dxc".to_owned(),
            features: vec!["A".to_owned(), "B".to_owned()],
            entries: vec![
                ShaderEntry {
                    name: "main".to_owned(),
                    function: "main".to_owned(),
                    stage: ShaderStage::Compute,
                    permutation: 0,
                    bytecode: vec![1, 2, 3],
                },
                ShaderEntry {
                    name: "main".to_owned(),
                    function: "main".to_owned(),
                    stage: ShaderStage::Compute,
                    permutation: 3,
                    bytecode: vec![4],
                },
            ],
            digest: [0xAB; 32],
        }
    }

    #[test]
    fn round_trip_and_lookup() {
        let lib = library();
        assert_eq!(decode(&encode(&lib)), Ok(lib.clone()));
        assert_eq!(lib.permutation(&[]), Some(0));
        assert_eq!(lib.permutation(&["B", "A"]), Some(3));
        assert_eq!(lib.permutation(&["C"]), None);
        assert_eq!(lib.entry("main", 3).map(|e| e.bytecode.len()), Some(1));
        assert!(lib.entry("main", 1).is_none());
        assert_eq!(lib.short_digest(), "abababababababab");
    }
}
