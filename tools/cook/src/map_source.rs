//! Intermediate map format (`*.fmap`, canonical JSON, D-008).

use std::path::Path;

use fe_asset::Guid;
use fe_asset::map::{InstanceFieldSettings, MapAsset, MapSettings, ScenePlacement};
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
    /// Procedural instanced test content (see `fe_asset::map::InstanceFieldSettings`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_field: Option<InstanceFieldSource>,
    /// Scene assets placed in the map.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenes: Vec<ScenePlacementSource>,
}

/// A scene asset placed in a map: its GUID and a transform (uniform scale).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenePlacementSource {
    pub scene: Guid,
    #[serde(default)]
    pub translation: [f32; 3],
    /// Unit quaternion `[x, y, z, w]`.
    #[serde(default = "identity")]
    pub rotation: [f32; 4],
    #[serde(default = "one")]
    pub scale: f32,
}

fn identity() -> [f32; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

fn one() -> f32 {
    1.0
}

/// Intermediate instance field settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceFieldSource {
    /// 1 to 4,000,000 instances.
    pub count: u32,
    pub seed: u64,
    /// Average distance between instances in metres (0.1 to 1,000).
    pub spacing: f32,
}

/// Most instances an instance field may hold.
pub const MAX_FIELD_INSTANCES: u32 = 4_000_000;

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
        if let Some(field) = &self.settings.instance_field
            && (!(1..=MAX_FIELD_INSTANCES).contains(&field.count)
                || !field.spacing.is_finite()
                || !(0.1..=1000.0).contains(&field.spacing))
        {
            return Err(CookError::invalid(
                path,
                format!(
                    "settings.instance_field: count must be 1..={MAX_FIELD_INSTANCES} and \
                     spacing 0.1..=1000"
                ),
            ));
        }
        for (i, p) in self.settings.scenes.iter().enumerate() {
            let length: f32 = p.rotation.iter().map(|v| v * v).sum::<f32>().sqrt();
            let finite = p.translation.iter().all(|v| v.is_finite());
            if p.scene.is_nil()
                || !finite
                || (length - 1.0).abs() > 1e-3
                || !(p.scale.is_finite() && p.scale > 0.0)
            {
                return Err(CookError::invalid(
                    path,
                    format!(
                        "settings.scenes[{i}]: needs a scene GUID, a finite translation, a unit \
                         rotation and a positive scale"
                    ),
                ));
            }
        }
        Ok(MapAsset {
            guid: self.guid,
            name: self.name.clone(),
            settings: MapSettings {
                clear_color: self.settings.clear_color,
                instance_field: self.settings.instance_field.map(|f| InstanceFieldSettings {
                    count: f.count,
                    seed: f.seed,
                    spacing: f.spacing,
                }),
                scenes: self
                    .settings
                    .scenes
                    .iter()
                    .map(|p| ScenePlacement {
                        scene: p.scene,
                        translation: p.translation,
                        rotation: p.rotation,
                        scale: p.scale,
                    })
                    .collect(),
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
                instance_field: None,
                scenes: Vec::new(),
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

        let field = |count, spacing| InstanceFieldSource {
            count,
            seed: 1,
            spacing,
        };
        let mut good = source();
        good.settings.instance_field = Some(field(100_000, 3.0));
        let asset = good.to_asset(path).expect("valid field");
        assert_eq!(
            asset.settings.instance_field.map(|f| f.count),
            Some(100_000)
        );
        let text = good.to_canonical_json();
        assert_eq!(MapSource::parse(&text, path).expect("parses"), good);
        for (count, spacing) in [
            (0, 3.0),
            (MAX_FIELD_INSTANCES + 1, 3.0),
            (10, 0.0),
            (10, f32::NAN),
        ] {
            let mut bad = source();
            bad.settings.instance_field = Some(field(count, spacing));
            assert!(bad.to_asset(path).is_err(), "{count} {spacing}");
        }
    }

    #[test]
    fn scene_placements_default_validate_and_round_trip() {
        let path = Path::new("Maps/Boot.fmap");
        let text = source().to_canonical_json();
        assert!(!text.contains("scenes"), "empty placements are omitted");
        let with = text.replace(
            "\"clear_color\"",
            "\"scenes\": [{\"scene\": \"00000000-0000-0000-0000-000000000009\"}],\n    \"clear_color\"",
        );
        let parsed = MapSource::parse(&with, path).expect("defaults fill the transform");
        let p = parsed.settings.scenes[0];
        assert_eq!(
            (p.translation, p.rotation, p.scale),
            ([0.0; 3], identity(), 1.0)
        );
        let asset = parsed.to_asset(path).expect("valid");
        assert_eq!(asset.settings.scenes[0].scene, Guid::from_u128(9));
        let canonical = parsed.to_canonical_json();
        assert_eq!(
            MapSource::parse(&canonical, path)
                .expect("parses")
                .to_canonical_json(),
            canonical
        );
        for broken in [
            ScenePlacementSource { scale: 0.0, ..p },
            ScenePlacementSource {
                rotation: [0.0; 4],
                ..p
            },
            ScenePlacementSource {
                scene: Guid::NIL,
                ..p
            },
            ScenePlacementSource {
                translation: [f32::NAN, 0.0, 0.0],
                ..p
            },
        ] {
            let mut bad = parsed.clone();
            bad.settings.scenes = vec![broken];
            assert!(bad.to_asset(path).is_err(), "{broken:?}");
        }
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let text = source()
            .to_canonical_json()
            .replace("\"name\"", "\"extra\": 1,\n  \"name\"");
        assert!(MapSource::parse(&text, Path::new("Boot.fmap")).is_err());
    }
}
