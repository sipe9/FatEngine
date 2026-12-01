//! Intermediate map format (`*.fmap`, canonical JSON, D-008).

use std::path::Path;

use fe_asset::Guid;
use fe_asset::map::{
    InstanceFieldSettings, LightFieldSettings, MapAsset, MapLight, MapLighting, MapSettings,
    MapSpot, ScenePlacement,
};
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
    /// Sun, sky, exposure and local lights (M6.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lighting: Option<LightingSource>,
}

/// Intermediate map lighting (photometric units); unset fields keep the engine defaults.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LightingSource {
    /// Direction towards the sun (any length but zero).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sun_direction: Option<[f32; 3]>,
    /// Sun illuminance in lux (0 to 200,000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sun_lux: Option<f32>,
    /// Linear RGB tint, each channel in [0, 1].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sun_color: Option<[f32; 3]>,
    /// Uniform sky luminance in nits (0 to 100,000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sky_nits: Option<f32>,
    /// Camera exposure value (-10 to 25).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ev100: Option<f32>,
    /// The sun's angular diameter in degrees, 0 to 20 (soft shadows, M6.6; the real sun's 0.53
    /// when unset, 0: hard).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sun_angle_degrees: Option<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lights: Vec<LightSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light_field: Option<LightFieldSource>,
}

/// A point light (a spot light with `spot`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LightSource {
    pub position: [f32; 3],
    /// Luminous power in lumens (0 to 10,000,000).
    pub lumens: f32,
    /// Linear RGB tint, each channel in [0, 1].
    #[serde(default = "white")]
    pub color: [f32; 3],
    /// Distance where it fades out, in metres (0: unlimited).
    #[serde(default)]
    pub range: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spot: Option<SpotSource>,
    /// Casts shadows (M6.5; a spot light takes one shadow view, a point light six).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shadows: bool,
    /// Radius of the emitting sphere in metres, 0 to 10 (soft shadows, M6.6; 0: hard).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub radius: f32,
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

/// A spot light's cone: half-angles in degrees, `0 <= inner <= outer <= 90`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpotSource {
    pub direction: [f32; 3],
    pub inner_degrees: f32,
    pub outer_degrees: f32,
}

/// A procedural field of point lights.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LightFieldSource {
    /// 1 to 65,536 lights.
    pub count: u32,
    pub seed: u64,
    /// Half the side of the square they are spread over, in metres.
    pub extent: f32,
    /// Height above the ground plane, in metres.
    pub height: f32,
    pub lumens: f32,
    /// Distance where each fades out, in metres (more than 0: a field needs ranges to cull).
    pub range: f32,
}

/// Most lights a light field may hold.
pub const MAX_FIELD_LIGHTS: u32 = 65_536;

fn white() -> [f32; 3] {
    [1.0; 3]
}

impl LightingSource {
    /// Checks the values and converts into the runtime form; the problem otherwise.
    fn to_runtime(&self) -> Result<MapLighting, String> {
        let finite3 = |v: &[f32; 3]| v.iter().all(|x| x.is_finite());
        let unit3 = |v: &[f32; 3]| v.iter().all(|x| x.is_finite() && (0.0..=1.0).contains(x));
        let nonzero = |v: &[f32; 3]| finite3(v) && v.iter().any(|x| *x != 0.0);
        if self.sun_direction.as_ref().is_some_and(|d| !nonzero(d)) {
            return Err("sun_direction must be finite and not zero".into());
        }
        if self
            .sun_lux
            .is_some_and(|v| !(0.0..=200_000.0).contains(&v))
        {
            return Err("sun_lux must be 0 to 200,000".into());
        }
        if self.sun_color.as_ref().is_some_and(|c| !unit3(c)) {
            return Err("sun_color channels must be in [0, 1]".into());
        }
        if self
            .sky_nits
            .is_some_and(|v| !(0.0..=100_000.0).contains(&v))
        {
            return Err("sky_nits must be 0 to 100,000".into());
        }
        if self.ev100.is_some_and(|v| !(-10.0..=25.0).contains(&v)) {
            return Err("ev100 must be -10 to 25".into());
        }
        if self
            .sun_angle_degrees
            .is_some_and(|v| !(0.0..=20.0).contains(&v))
        {
            return Err("sun_angle_degrees must be 0 to 20".into());
        }
        let mut lights = Vec::with_capacity(self.lights.len());
        for (i, l) in self.lights.iter().enumerate() {
            let spot_ok = l.spot.is_none_or(|s| {
                nonzero(&s.direction)
                    && (0.0..=90.0).contains(&s.inner_degrees)
                    && (s.inner_degrees..=90.0).contains(&s.outer_degrees)
            });
            if !finite3(&l.position)
                || !(0.0..=10_000_000.0).contains(&l.lumens)
                || !unit3(&l.color)
                || !(l.range.is_finite() && l.range >= 0.0)
                || !(0.0..=10.0).contains(&l.radius)
                || !spot_ok
            {
                return Err(format!(
                    "lights[{i}]: needs a finite position, 0 to 10,000,000 lumens, color                      channels in [0, 1], a range of 0 or more, a radius of 0 to 10 and a valid cone"
                ));
            }
            lights.push(MapLight {
                position: l.position,
                lumens: l.lumens,
                color: l.color,
                range: l.range,
                spot: l.spot.map(|s| MapSpot {
                    direction: s.direction,
                    inner_degrees: s.inner_degrees,
                    outer_degrees: s.outer_degrees,
                }),
                shadows: l.shadows,
                radius: l.radius,
            });
        }
        let light_field = match self.light_field {
            Some(f) => {
                let ok = (1..=MAX_FIELD_LIGHTS).contains(&f.count)
                    && (f.extent.is_finite() && f.extent > 0.0)
                    && f.height.is_finite()
                    && (0.0..=10_000_000.0).contains(&f.lumens)
                    && (f.range.is_finite() && f.range > 0.0);
                if !ok {
                    return Err(format!(
                        "light_field: count must be 1..={MAX_FIELD_LIGHTS}, extent and range                          more than 0, lumens 0 to 10,000,000"
                    ));
                }
                Some(LightFieldSettings {
                    count: f.count,
                    seed: f.seed,
                    extent: f.extent,
                    height: f.height,
                    lumens: f.lumens,
                    range: f.range,
                })
            }
            None => None,
        };
        Ok(MapLighting {
            sun_direction: self.sun_direction,
            sun_lux: self.sun_lux,
            sun_color: self.sun_color,
            sky_nits: self.sky_nits,
            ev100: self.ev100,
            sun_angle_degrees: self.sun_angle_degrees,
            lights,
            light_field,
        })
    }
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
        let lighting = match &self.settings.lighting {
            Some(l) => l
                .to_runtime()
                .map_err(|e| CookError::invalid(path, format!("settings.lighting.{e}")))?,
            None => MapLighting::default(),
        };
        Ok(MapAsset {
            guid: self.guid,
            name: self.name.clone(),
            settings: MapSettings {
                lighting,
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
                lighting: None,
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
    fn lighting_parses_validates_and_converts() {
        let path = Path::new("Maps/Boot.fmap");
        let text = r#"{
  "format": "fe.map",
  "schema_version": 1,
  "guid": "00000000-0000-0000-0000-000000000005",
  "name": "Boot",
  "settings": {
    "clear_color": [0.0, 0.0, 0.0],
    "lighting": {
      "sun_lux": 0.0,
      "sky_nits": 0.5,
      "ev100": 4.0,
      "lights": [
        { "position": [1.0, 2.0, 3.0], "lumens": 800.0, "range": 6.0 },
        {
          "position": [0.0, 4.0, 0.0],
          "lumens": 1200.0,
          "color": [1.0, 0.5, 0.2],
          "spot": { "direction": [0.0, -1.0, 0.0], "inner_degrees": 20.0, "outer_degrees": 35.0 },
          "shadows": true,
          "radius": 0.2
        }
      ],
      "light_field": { "count": 1000, "seed": 3, "extent": 40.0, "height": 1.0, "lumens": 600.0, "range": 5.0 }
    }
  }
}"#;
        let source = MapSource::parse(text, path).expect("parses");
        let asset = source.to_asset(path).expect("valid");
        let l = &asset.settings.lighting;
        assert_eq!(
            (l.sun_lux, l.sky_nits, l.ev100),
            (Some(0.0), Some(0.5), Some(4.0))
        );
        assert_eq!(l.sun_direction, None, "unset: the engine default");
        assert_eq!(l.lights.len(), 2);
        assert_eq!(l.lights[0].color, [1.0; 3], "white by default");
        assert_eq!(l.lights[1].range, 0.0, "unlimited by default");
        assert_eq!(l.lights[1].spot.expect("spot").outer_degrees, 35.0);
        assert!(
            !l.lights[0].shadows && l.lights[1].shadows,
            "unshadowed by default"
        );
        assert_eq!(
            (l.lights[0].radius, l.lights[1].radius),
            (0.0, 0.2),
            "hard by default"
        );
        assert_eq!(l.sun_angle_degrees, None, "the real sun's by default");
        assert_eq!(l.light_field.expect("field").count, 1000);
        // The canonical form round-trips; maps without lighting stay as they were.
        let canonical = source.to_canonical_json();
        assert_eq!(MapSource::parse(&canonical, path).expect("parses"), source);
        assert!(
            !super::tests::source()
                .to_canonical_json()
                .contains("lighting")
        );
        // Bad values are refused with the field named.
        let refuse = |edit: fn(&mut LightingSource)| {
            let mut bad = source.clone();
            edit(bad.settings.lighting.as_mut().expect("lighting"));
            match bad.to_asset(path) {
                Err(e) => assert!(e.to_string().contains("settings.lighting."), "{e}"),
                Ok(_) => panic!("accepted"),
            }
        };
        refuse(|l| l.sun_direction = Some([0.0; 3]));
        refuse(|l| l.sky_nits = Some(-1.0));
        refuse(|l| l.ev100 = Some(40.0));
        refuse(|l| l.lights[0].lumens = f32::NAN);
        refuse(|l| l.lights[1].spot.as_mut().expect("spot").inner_degrees = 50.0);
        refuse(|l| l.light_field.as_mut().expect("field").range = 0.0);
        refuse(|l| l.light_field.as_mut().expect("field").count = 0);
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let text = source()
            .to_canonical_json()
            .replace("\"name\"", "\"extra\": 1,\n  \"name\"");
        assert!(MapSource::parse(&text, Path::new("Boot.fmap")).is_err());
    }
}
