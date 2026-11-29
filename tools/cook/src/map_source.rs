//! Intermediate map format (`*.fmap`, canonical JSON, D-008).

use std::path::Path;

use fe_asset::Guid;
use fe_asset::map::{MapAsset, MapSettings};
use serde::{Deserialize, Serialize};

use crate::CookError;

/// `format` header value of map files.
pub const FORMAT: &str = "fe.map";
/// Current intermediate map schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// An intermediate map file. Field order is the canonical serialization order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapSource {
    pub format: String,
    pub schema_version: u32,
    pub guid: Guid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub settings: MapSettingsSource,
}

/// Intermediate map settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapSettingsSource {
    /// Linear RGB, each channel in [0, 1].
    pub clear_color: [f32; 3],
}

impl MapSource {
    /// Reads and parses a map file.
    pub fn load(path: &Path) -> Result<MapSource, CookError> {
        let text = std::fs::read_to_string(path).map_err(|e| CookError::io(path, e))?;
        MapSource::parse(&text, path)
    }

    /// Parses map text (`path` is used for error messages).
    pub fn parse(text: &str, path: &Path) -> Result<MapSource, CookError> {
        serde_json::from_str(text).map_err(|e| CookError::Parse {
            path: path.to_path_buf(),
            error: e.to_string(),
        })
    }

    /// The canonical text form (D-008): 2-space indent, schema field order, trailing newline.
    pub fn to_canonical_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("map serialization");
        text.push('\n');
        text
    }

    /// Validates and converts into the runtime asset.
    pub fn to_asset(&self, path: &Path) -> Result<MapAsset, CookError> {
        if self.format != FORMAT {
            return Err(CookError::invalid(
                path,
                format!("format is '{}', expected '{FORMAT}'", self.format),
            ));
        }
        if self.schema_version != SCHEMA_VERSION {
            return Err(CookError::invalid(
                path,
                format!(
                    "schema_version {} is not supported (expected {SCHEMA_VERSION})",
                    self.schema_version
                ),
            ));
        }
        if self.guid.is_nil() {
            return Err(CookError::invalid(path, "guid must not be nil"));
        }
        let stem = path.file_stem().map(|s| s.to_string_lossy());
        if stem.as_deref() != Some(self.name.as_str()) {
            return Err(CookError::invalid(
                path,
                format!("name '{}' must match the file name", self.name),
            ));
        }
        if !self
            .settings
            .clear_color
            .iter()
            .all(|c| c.is_finite() && (0.0..=1.0).contains(c))
        {
            return Err(CookError::invalid(
                path,
                "settings.clear_color channels must be in [0, 1]",
            ));
        }
        Ok(MapAsset {
            guid: self.guid,
            name: self.name.clone(),
            settings: MapSettings {
                clear_color: self.settings.clear_color,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> MapSource {
        MapSource {
            format: FORMAT.to_owned(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(5),
            name: "Boot".to_owned(),
            notes: None,
            settings: MapSettingsSource {
                clear_color: [0.05, 0.07, 0.1],
            },
        }
    }

    #[test]
    fn canonical_round_trip_is_byte_identical() {
        let text = source().to_canonical_json();
        let parsed = MapSource::parse(&text, Path::new("Boot.fmap")).expect("parses");
        assert_eq!(parsed.to_canonical_json(), text);
        assert!(text.contains("\"clear_color\": [\n      0.05,"));
        assert!(!text.contains("notes"));
    }

    #[test]
    fn validation() {
        let path = Path::new("Maps/Boot.fmap");
        assert!(source().to_asset(path).is_ok());

        let mut bad = source();
        bad.format = "fe.other".to_owned();
        assert!(bad.to_asset(path).is_err());

        let mut bad = source();
        bad.settings.clear_color = [1.5, 0.0, 0.0];
        assert!(bad.to_asset(path).is_err());

        let mut bad = source();
        bad.name = "Other".to_owned();
        assert!(bad.to_asset(path).is_err());

        let mut bad = source();
        bad.guid = Guid::NIL;
        assert!(bad.to_asset(path).is_err());
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let text = source()
            .to_canonical_json()
            .replace("\"name\"", "\"extra\": 1,\n  \"name\"");
        assert!(MapSource::parse(&text, Path::new("Boot.fmap")).is_err());
    }
}
