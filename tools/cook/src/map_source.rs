//! Intermediate map format (`*.fmap`, canonical JSON, D-008).

use std::path::Path;

use fe_asset::map::{
    InstanceFieldSettings, LightFieldSettings, MapAsset, MapAtmosphere, MapAutoExposure, MapFog,
    MapGi, MapLight, MapLighting, MapSettings, MapSpot, MapTimeOfDay, ScenePlacement,
};
use fe_asset::{AssetRef, Guid};
use fe_reflect::Reflect;
use serde::{Deserialize, Serialize};

use crate::CookError;
use crate::imported::{Material, Scene};

/// `format` header value of map files.
pub const FORMAT: &str = "fe.map";
/// Current intermediate map schema version. 2: placement rotations are Euler degrees (1 had
/// quaternions; [`upgrade`] converts).
pub const SCHEMA_VERSION: u32 = 2;

/// An intermediate map file. Field order is the canonical serialization order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct MapSource {
    pub format: String,
    pub schema_version: u32,
    pub guid: Guid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub settings: MapSettingsSource,
    /// The editor's own state for the map (the Outliner's folders); the cooker ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<MapEditorSource>,
}

/// The editor's state for a map: the Outliner's folders, kept even when empty. The cooker
/// reads it and ignores it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct MapEditorSource {
    /// Folder paths, `/` between levels ("Props/Chairs").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
}

/// The editor's state for a placement or a light, set in the Outliner. The cooker reads it
/// and ignores it: the game has every placement and light, hidden or not.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct EditorEntitySource {
    /// Shown in the Outliner instead of the scene's name or the light's kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The Outliner folder holding it ("Props/Chairs"); none: the map's top level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Not drawn in the editor's viewports.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// Not picked in the editor's viewports.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

/// Intermediate map settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct MapSettingsSource {
    /// Linear RGB, each channel in [0, 1].
    #[reflect(min = 0.0, max = 1.0, widget = "color")]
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
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct LightingSource {
    /// Direction towards the sun (any length but zero).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(widget = "direction", category = "Sun")]
    pub sun_direction: Option<[f32; 3]>,
    /// Sun illuminance in lux (0 to 200,000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 200000.0, unit = "lux", category = "Sun")]
    pub sun_lux: Option<f32>,
    /// Linear RGB tint, each channel in [0, 1].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 1.0, widget = "color", category = "Sun")]
    pub sun_color: Option<[f32; 3]>,
    /// Uniform sky luminance in nits (0 to 100,000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 100000.0, unit = "nits", category = "Sky")]
    pub sky_nits: Option<f32>,
    /// Camera exposure value (-10 to 25).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = -10.0, max = 25.0, unit = "EV", category = "Exposure")]
    pub ev100: Option<f32>,
    /// The sun's angular diameter in degrees, 0 to 20 (soft shadows, M6.6; the real sun's 0.53
    /// when unset, 0: hard).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 20.0, unit = "degrees", category = "Sun")]
    pub sun_angle_degrees: Option<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[reflect(category = "Local lights")]
    pub lights: Vec<LightSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(category = "Local lights")]
    pub light_field: Option<LightFieldSource>,
    /// A physically based atmosphere (M6.7; `{}` for the Earth's): the sky lights the scene
    /// and is drawn behind it, and `sun_lux` is the illuminance outside the atmosphere
    /// (128,000 when unset, about the real sun's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(category = "Sky")]
    pub atmosphere: Option<AtmosphereSource>,
    /// The sun's direction from a time of day (not with `sun_direction`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(category = "Sun")]
    pub time_of_day: Option<TimeOfDaySource>,
    /// Exponential height fog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(category = "Sky")]
    pub fog: Option<FogSource>,
    /// Auto exposure (M6.8; `{}` for the defaults), starting from `ev100`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(category = "Exposure")]
    pub auto_exposure: Option<AutoExposureSource>,
    /// Probe GI (M7; `{}` for the defaults): on for this map unless the command line turns it
    /// off (`--gi off`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(category = "Global illumination")]
    pub gi: Option<GiSource>,
}

/// Probe GI's placement; unset fields keep the engine's defaults.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct GiSource {
    /// Metres between the finest cascade's probes, 0.05 to 8 (1 when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.05, max = 8.0, unit = "m")]
    pub spacing: Option<f32>,
    /// Probe cascades, each twice as coarse as the one before, 1 to 6 (4 when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 1.0, max = 6.0)]
    pub cascades: Option<u32>,
}

/// Auto exposure; unset fields keep the engine's defaults.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct AutoExposureSource {
    /// The EV100 range the exposure stays in (-10 to 25; -4 and 20 when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = -10.0, max = 25.0, unit = "EV")]
    pub min_ev100: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = -10.0, max = 25.0, unit = "EV")]
    pub max_ev100: Option<f32>,
    /// EV added to the exposure, -10 to 10 (positive: brighter; 0 when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = -10.0, max = 10.0, unit = "EV")]
    pub compensation: Option<f32>,
}

/// The Earth's atmosphere with a few changes; unset fields keep the Earth's.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct AtmosphereSource {
    /// The ground's albedo, each channel in [0, 1] (0.3 when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 1.0, widget = "color")]
    pub ground_albedo: Option<[f32; 3]>,
    /// Altitude of the world's origin above sea level in metres, 0 to 50,000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 50000.0, unit = "m")]
    pub altitude: Option<f32>,
    /// Scales the aerosol (Mie) scattering and absorption, 0 to 20 (1 when unset; more is
    /// hazier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 20.0)]
    pub haze: Option<f32>,
}

/// A time of day: the sun's position for a place, a date and an hour.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct TimeOfDaySource {
    /// Degrees north (negative south), -90 to 90.
    #[reflect(min = -90.0, max = 90.0, unit = "degrees")]
    pub latitude: f32,
    /// Day of the year, 1 to 366.
    #[reflect(min = 1.0, max = 366.0)]
    pub day: f32,
    /// Local solar time in hours, 0 to 24 (12: the sun at its highest).
    #[reflect(min = 0.0, max = 24.0, unit = "h")]
    pub hour: f32,
    /// World heading of north in degrees from -Z towards +X (0: north is -Z, east +X).
    #[serde(default, skip_serializing_if = "is_zero")]
    #[reflect(unit = "degrees")]
    pub north: f32,
}

/// Exponential height fog.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct FogSource {
    /// Extinction per metre at `height` (0 to 1).
    #[reflect(min = 0.0, max = 1.0, unit = "1/m")]
    pub density: f32,
    /// World height in metres where the density is `density`.
    #[serde(default)]
    #[reflect(unit = "m")]
    pub height: f32,
    /// How fast it thins upwards, per metre (0 to 10; 0: uniform).
    #[reflect(min = 0.0, max = 10.0, unit = "1/m")]
    pub falloff: f32,
    /// Linear RGB albedo, each channel in [0, 1].
    #[serde(default = "white")]
    #[reflect(min = 0.0, max = 1.0, widget = "color")]
    pub color: [f32; 3],
    /// Forward scattering towards the sun, -0.99 to 0.99.
    #[serde(default)]
    #[reflect(min = -0.99, max = 0.99)]
    pub anisotropy: f32,
}

/// A point light (a spot light with `spot`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct LightSource {
    #[reflect(unit = "m")]
    pub position: [f32; 3],
    /// Luminous power in lumens (0 to 10,000,000).
    #[reflect(min = 0.0, max = 10000000.0, unit = "lm")]
    pub lumens: f32,
    /// Linear RGB tint, each channel in [0, 1].
    #[serde(default = "white")]
    #[reflect(min = 0.0, max = 1.0, widget = "color")]
    pub color: [f32; 3],
    /// Distance where it fades out, in metres (0: unlimited).
    #[serde(default)]
    #[reflect(min = 0.0, unit = "m")]
    pub range: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spot: Option<SpotSource>,
    /// Casts shadows (M6.5; a spot light takes one shadow view, a point light six).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shadows: bool,
    /// Radius of the emitting sphere in metres, 0 to 10 (soft shadows, M6.6; 0: hard).
    #[serde(default, skip_serializing_if = "is_zero")]
    #[reflect(min = 0.0, max = 10.0, unit = "m")]
    pub radius: f32,
    /// The editor's state (name, folder, hidden, locked); the cooker ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<EditorEntitySource>,
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

/// A spot light's cone: half-angles in degrees, `0 <= inner <= outer <= 90`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct SpotSource {
    #[reflect(widget = "direction")]
    pub direction: [f32; 3],
    #[reflect(min = 0.0, max = 90.0, unit = "degrees")]
    pub inner_degrees: f32,
    #[reflect(min = 0.0, max = 90.0, unit = "degrees")]
    pub outer_degrees: f32,
}

/// A procedural field of point lights.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct LightFieldSource {
    /// 1 to 65,536 lights.
    #[reflect(min = 1, max = 65536)]
    pub count: u32,
    pub seed: u64,
    /// Half the side of the square they are spread over, in metres.
    #[reflect(unit = "m")]
    pub extent: f32,
    /// Height above the ground plane, in metres.
    #[reflect(unit = "m")]
    pub height: f32,
    #[reflect(min = 0.0, max = 10000000.0, unit = "lm")]
    pub lumens: f32,
    /// Distance where each fades out, in metres (more than 0: a field needs ranges to cull).
    #[reflect(unit = "m")]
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
        let atmosphere = match self.atmosphere {
            Some(a) => {
                let ground_albedo = a.ground_albedo.unwrap_or([0.3; 3]);
                let altitude = a.altitude.unwrap_or(0.0);
                let haze = a.haze.unwrap_or(1.0);
                if !unit3(&ground_albedo)
                    || !(0.0..=50_000.0).contains(&altitude)
                    || !(0.0..=20.0).contains(&haze)
                {
                    return Err(
                        "atmosphere: ground_albedo channels must be in [0, 1], altitude \
                                0 to 50,000 and haze 0 to 20"
                            .into(),
                    );
                }
                Some(MapAtmosphere {
                    ground_albedo,
                    altitude,
                    haze,
                })
            }
            None => None,
        };
        let time_of_day = match self.time_of_day {
            Some(t) => {
                if self.sun_direction.is_some() {
                    return Err("time_of_day: not with sun_direction (it sets the sun's)".into());
                }
                if !(-90.0..=90.0).contains(&t.latitude)
                    || !(1.0..=366.0).contains(&t.day)
                    || !(0.0..=24.0).contains(&t.hour)
                    || !t.north.is_finite()
                {
                    return Err(
                        "time_of_day: latitude must be -90 to 90, day 1 to 366, hour 0 \
                                to 24 and north finite"
                            .into(),
                    );
                }
                Some(MapTimeOfDay {
                    latitude: t.latitude,
                    day: t.day,
                    hour: t.hour,
                    north: t.north,
                })
            }
            None => None,
        };
        let fog = match self.fog {
            Some(f) => {
                if !(0.0..=1.0).contains(&f.density)
                    || !f.height.is_finite()
                    || !(0.0..=10.0).contains(&f.falloff)
                    || !unit3(&f.color)
                    || !(-0.99..=0.99).contains(&f.anisotropy)
                {
                    return Err(
                        "fog: density must be 0 to 1, height finite, falloff 0 to 10, \
                                color channels in [0, 1] and anisotropy -0.99 to 0.99"
                            .into(),
                    );
                }
                Some(MapFog {
                    density: f.density,
                    height: f.height,
                    falloff: f.falloff,
                    color: f.color,
                    anisotropy: f.anisotropy,
                })
            }
            None => None,
        };
        let auto_exposure = match self.auto_exposure {
            Some(a) => {
                let min_ev100 = a.min_ev100.unwrap_or(-4.0);
                let max_ev100 = a.max_ev100.unwrap_or(20.0);
                let compensation = a.compensation.unwrap_or(0.0);
                if !(-10.0..=25.0).contains(&min_ev100)
                    || !(min_ev100..=25.0).contains(&max_ev100)
                    || !(-10.0..=10.0).contains(&compensation)
                {
                    return Err(
                        "auto_exposure: min_ev100 and max_ev100 must be -10 to 25, min \
                                no more than max, and compensation -10 to 10"
                            .into(),
                    );
                }
                Some(MapAutoExposure {
                    min_ev100,
                    max_ev100,
                    compensation,
                })
            }
            None => None,
        };
        let gi = match self.gi {
            Some(g) => {
                let spacing = g.spacing.unwrap_or(1.0);
                let cascades = g.cascades.unwrap_or(4);
                if !(0.05..=8.0).contains(&spacing) || !(1..=6).contains(&cascades) {
                    return Err("gi: spacing must be 0.05 to 8 and cascades 1 to 6".into());
                }
                Some(MapGi { spacing, cascades })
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
            atmosphere,
            time_of_day,
            fog,
            auto_exposure,
            gi,
        })
    }
}

/// A scene asset placed in a map: its GUID and a transform (uniform scale).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct ScenePlacementSource {
    pub scene: AssetRef<Scene>,
    #[serde(default)]
    #[reflect(unit = "m")]
    pub translation: [f32; 3],
    /// Euler angles in degrees `[x, y, z]`, kept as typed (any value: 1200 stays 1200).
    /// Roll about Z first, then pitch about X, then yaw about Y; the cooker converts with
    /// `fe_math::rotation_from_euler_degrees`.
    #[serde(default)]
    #[reflect(unit = "degrees", widget = "euler")]
    pub rotation: [f32; 3],
    #[serde(default = "one")]
    pub scale: f32,
    /// Materials this placement renders in place of its scene's (D-031): every submesh of
    /// `from` in the scene's meshes draws with `to`, a material or material instance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub materials: Vec<MaterialOverrideSource>,
    /// The editor's state (name, folder, hidden, locked); the cooker ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<EditorEntitySource>,
}

/// One of a placement's material overrides: its scene's material `from` renders as `to`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct MaterialOverrideSource {
    pub from: AssetRef<Material>,
    pub to: AssetRef<Material>,
}

fn one() -> f32 {
    1.0
}

/// Brings map JSON of an older schema version up to [`SCHEMA_VERSION`] in place; returns
/// whether it changed anything. Version 1 placement rotations (unit quaternions `[x, y, z, w]`)
/// become Euler degrees (`fe_math::euler_degrees_from_rotation`). A version it does not know
/// is left for [`MapSource::to_asset`] to refuse.
pub fn upgrade(map: &mut serde_json::Value) -> Result<bool, String> {
    use serde_json::Value;
    if map.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Ok(false);
    }
    let scenes = map
        .pointer_mut("/settings/scenes")
        .and_then(Value::as_array_mut);
    for (i, placement) in scenes.into_iter().flatten().enumerate() {
        let Some(rotation) = placement.get_mut("rotation") else {
            continue;
        };
        let q: Vec<f32> = rotation
            .as_array()
            .filter(|q| q.len() == 4)
            .and_then(|q| q.iter().map(|v| v.as_f64().map(|v| v as f32)).collect())
            .ok_or_else(|| {
                format!("settings.scenes[{i}].rotation: a version 1 rotation is [x, y, z, w]")
            })?;
        let q = fe_math::Quat::from_xyzw(q[0], q[1], q[2], q[3]);
        if !q.is_finite() || q.length() < 1e-6 {
            return Err(format!(
                "settings.scenes[{i}].rotation: {q} is not a rotation"
            ));
        }
        *rotation = serde_json::json!(fe_math::euler_degrees_from_rotation(q));
    }
    map["schema_version"] = SCHEMA_VERSION.into();
    Ok(true)
}

/// Intermediate instance field settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct InstanceFieldSource {
    /// 1 to 4,000,000 instances.
    #[reflect(min = 1, max = 4000000)]
    pub count: u32,
    pub seed: u64,
    /// Average distance between instances in metres (0.1 to 1,000).
    #[reflect(min = 0.1, max = 1000.0, unit = "m")]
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

    /// Parses map text (`path` is used for error messages), upgrading an older schema version.
    pub fn parse(text: &str, path: &Path) -> Result<MapSource, CookError> {
        let error = |error: String| CookError::Parse {
            path: path.to_path_buf(),
            error,
        };
        let mut value: serde_json::Value =
            serde_json::from_str(text).map_err(|e| error(e.to_string()))?;
        upgrade(&mut value).map_err(error)?;
        serde_json::from_value(value).map_err(|e| error(e.to_string()))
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
            let finite = p
                .translation
                .iter()
                .chain(&p.rotation)
                .all(|v| v.is_finite());
            if p.scene.guid().is_nil() || !finite || !(p.scale.is_finite() && p.scale > 0.0) {
                return Err(CookError::invalid(
                    path,
                    format!(
                        "settings.scenes[{i}]: needs a scene GUID, a finite translation and \
                         rotation, and a positive scale"
                    ),
                ));
            }
            for (j, m) in p.materials.iter().enumerate() {
                if m.from.guid().is_nil() || m.to.guid().is_nil() {
                    return Err(CookError::invalid(
                        path,
                        format!("settings.scenes[{i}].materials[{j}]: needs both materials"),
                    ));
                }
                if p.materials[..j].iter().any(|o| o.from == m.from) {
                    return Err(CookError::invalid(
                        path,
                        format!(
                            "settings.scenes[{i}].materials[{j}]: material {} is overridden \
                             twice",
                            m.from.guid()
                        ),
                    ));
                }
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
                        scene: p.scene.guid(),
                        translation: p.translation,
                        rotation: fe_math::rotation_from_euler_degrees(p.rotation).to_array(),
                        scale: p.scale,
                        materials: p
                            .materials
                            .iter()
                            .map(|m| (m.from.guid(), m.to.guid()))
                            .collect(),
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
            editor: None,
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
        let p = parsed.settings.scenes[0].clone();
        assert_eq!(
            (p.translation, p.rotation, p.scale),
            ([0.0; 3], [0.0; 3], 1.0)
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
            ScenePlacementSource {
                scale: 0.0,
                ..p.clone()
            },
            ScenePlacementSource {
                rotation: [0.0, f32::INFINITY, 0.0],
                ..p.clone()
            },
            ScenePlacementSource {
                scene: AssetRef::new(Guid::NIL),
                ..p.clone()
            },
            ScenePlacementSource {
                translation: [f32::NAN, 0.0, 0.0],
                ..p.clone()
            },
            ScenePlacementSource {
                materials: vec![MaterialOverrideSource {
                    from: AssetRef::new(Guid::from_u128(3)),
                    to: AssetRef::new(Guid::NIL),
                }],
                ..p.clone()
            },
            ScenePlacementSource {
                materials: vec![override_of(3, 4), override_of(3, 5)],
                ..p.clone()
            },
        ] {
            let mut bad = parsed.clone();
            bad.settings.scenes = vec![broken.clone()];
            assert!(bad.to_asset(path).is_err(), "{broken:?}");
        }
    }

    fn override_of(from: u128, to: u128) -> MaterialOverrideSource {
        MaterialOverrideSource {
            from: AssetRef::new(Guid::from_u128(from)),
            to: AssetRef::new(Guid::from_u128(to)),
        }
    }

    #[test]
    fn placement_material_overrides_cook_to_guid_pairs() {
        let path = Path::new("Maps/Boot.fmap");
        let mut map = source();
        map.settings.scenes = vec![ScenePlacementSource {
            scene: AssetRef::new(Guid::from_u128(9)),
            translation: [0.0; 3],
            rotation: [0.0; 3],
            scale: 1.0,
            materials: vec![override_of(3, 4), override_of(5, 4)],
            editor: None,
        }];
        let text = map.to_canonical_json();
        assert!(text.contains("\"materials\""), "{text}");
        assert_eq!(MapSource::parse(&text, path).expect("parses"), map);
        let asset = map.to_asset(path).expect("valid");
        let g = Guid::from_u128;
        assert_eq!(
            asset.settings.scenes[0].materials,
            [(g(3), g(4)), (g(5), g(4))]
        );
        // Without overrides the field is left out.
        map.settings.scenes[0].materials.clear();
        assert!(!map.to_canonical_json().contains("materials"));
    }

    #[test]
    fn placement_degrees_are_kept_as_typed_and_cook_through_fe_math() {
        let path = Path::new("Maps/Boot.fmap");
        let mut map = source();
        let degrees = [[0.0, 1200.0, 0.0], [-90.0, 0.0, 0.0], [12.5, -33.0, 400.0]];
        map.settings.scenes = degrees
            .iter()
            .map(|&rotation| ScenePlacementSource {
                scene: AssetRef::new(Guid::from_u128(9)),
                translation: [0.0; 3],
                rotation,
                scale: 1.0,
                materials: Vec::new(),
                editor: None,
            })
            .collect();
        let text = map.to_canonical_json();
        assert!(
            text.contains("1200.0"),
            "kept as typed, not wrapped:\n{text}"
        );
        let parsed = MapSource::parse(&text, path).expect("parses");
        assert_eq!(parsed, map);
        let asset = parsed.to_asset(path).expect("valid");
        for (placement, d) in asset.settings.scenes.iter().zip(degrees) {
            assert_eq!(
                placement.rotation,
                fe_math::rotation_from_euler_degrees(d).to_array(),
                "{d:?}"
            );
        }
        // 1200 is a third of a turn past three whole turns: the same quaternion as 120.
        assert_eq!(
            asset.settings.scenes[0].rotation,
            fe_math::rotation_from_euler_degrees([0.0, 120.0, 0.0]).to_array()
        );
    }

    #[test]
    fn version_1_quaternions_upgrade_to_degrees() {
        let path = Path::new("Maps/Boot.fmap");
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let v1 = format!(
            r#"{{
  "format": "fe.map",
  "schema_version": 1,
  "guid": "00000000-0000-0000-0000-000000000005",
  "name": "Boot",
  "settings": {{
    "clear_color": [0.0, 0.0, 0.0],
    "scenes": [
      {{ "scene": "00000000-0000-0000-0000-000000000009", "rotation": [0.0, 0.0, 0.0, 1.0] }},
      {{ "scene": "00000000-0000-0000-0000-000000000009", "rotation": [0.0, {half}, 0.0, {half}] }},
      {{ "scene": "00000000-0000-0000-0000-000000000009" }}
    ]
  }}
}}"#
        );
        let map = MapSource::parse(&v1, path).expect("upgrades");
        assert_eq!(map.schema_version, SCHEMA_VERSION);
        let rotations: Vec<_> = map.settings.scenes.iter().map(|p| p.rotation).collect();
        assert_eq!(rotations, [[0.0; 3], [0.0, 90.0, 0.0], [0.0; 3]]);
        // The cooked rotation is the one version 1 stored.
        let asset = map.to_asset(path).expect("valid");
        let cooked = fe_math::Quat::from_array(asset.settings.scenes[1].rotation);
        assert!(cooked.dot(fe_math::Quat::from_xyzw(0.0, half, 0.0, half)) > 1.0 - 1e-6);
        // The current version is left alone; a broken version 1 rotation is refused.
        let mut current: serde_json::Value =
            serde_json::from_str(&map.to_canonical_json()).expect("json");
        assert_eq!(upgrade(&mut current), Ok(false));
        let broken = v1.replace("[0.0, 0.0, 0.0, 1.0]", "[0.0, 0.0, 1.0]");
        let e = MapSource::parse(&broken, path).expect_err("refused");
        assert!(e.to_string().contains("settings.scenes[0].rotation"), "{e}");
    }

    #[test]
    fn lighting_parses_validates_and_converts() {
        let path = Path::new("Maps/Boot.fmap");
        let text = r#"{
  "format": "fe.map",
  "schema_version": 2,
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
    fn sky_settings_parse_validate_and_convert() {
        let path = Path::new("Maps/Sky.fmap");
        let text = r#"{
  "format": "fe.map",
  "schema_version": 2,
  "guid": "00000000-0000-0000-0000-000000000006",
  "name": "Sky",
  "settings": {
    "clear_color": [0.0, 0.0, 0.0],
    "lighting": {
      "atmosphere": { "haze": 2.0 },
      "time_of_day": { "latitude": 60.0, "day": 172, "hour": 15.5 },
      "fog": { "density": 0.01, "falloff": 0.1 },
      "auto_exposure": { "compensation": 0.5 },
      "gi": { "spacing": 0.25 }
    }
  }
}"#;
        let source = MapSource::parse(text, path).expect("parses");
        let asset = source.to_asset(path).expect("valid");
        let l = &asset.settings.lighting;
        let a = l.atmosphere.expect("atmosphere");
        assert_eq!(
            (a.ground_albedo, a.altitude, a.haze),
            ([0.3; 3], 0.0, 2.0),
            "the Earth's where unset"
        );
        let t = l.time_of_day.expect("time of day");
        assert_eq!(
            (t.latitude, t.day, t.hour, t.north),
            (60.0, 172.0, 15.5, 0.0)
        );
        let f = l.fog.expect("fog");
        assert_eq!(
            (f.density, f.height, f.falloff, f.color, f.anisotropy),
            (0.01, 0.0, 0.1, [1.0; 3], 0.0)
        );
        // `{}` is the Earth's atmosphere.
        let earth = MapSource::parse(&text.replace(r#"{ "haze": 2.0 }"#, "{}"), path)
            .expect("parses")
            .to_asset(path)
            .expect("valid");
        assert_eq!(
            earth.settings.lighting.atmosphere.expect("atmosphere").haze,
            1.0
        );
        let canonical = source.to_canonical_json();
        assert_eq!(MapSource::parse(&canonical, path).expect("parses"), source);
        let refuse = |edit: fn(&mut LightingSource)| {
            let mut bad = source.clone();
            edit(bad.settings.lighting.as_mut().expect("lighting"));
            match bad.to_asset(path) {
                Err(e) => assert!(e.to_string().contains("settings.lighting."), "{e}"),
                Ok(_) => panic!("accepted"),
            }
        };
        refuse(|l| l.sun_direction = Some([0.0, 1.0, 0.0]));
        refuse(|l| l.time_of_day.as_mut().expect("time").hour = 25.0);
        refuse(|l| l.time_of_day.as_mut().expect("time").latitude = 91.0);
        refuse(|l| l.atmosphere.as_mut().expect("atmosphere").haze = Some(-1.0));
        refuse(|l| l.atmosphere.as_mut().expect("atmosphere").ground_albedo = Some([2.0; 3]));
        refuse(|l| l.fog.as_mut().expect("fog").density = 2.0);
        refuse(|l| l.fog.as_mut().expect("fog").anisotropy = 1.0);
        let a = l.auto_exposure.expect("auto exposure");
        assert_eq!(
            (a.min_ev100, a.max_ev100, a.compensation),
            (-4.0, 20.0, 0.5),
            "defaults where unset"
        );
        refuse(|l| {
            l.auto_exposure = Some(AutoExposureSource {
                min_ev100: Some(10.0),
                max_ev100: Some(5.0),
                compensation: None,
            });
        });
        let g = l.gi.expect("gi");
        assert_eq!((g.spacing, g.cascades), (0.25, 4), "defaults where unset");
        refuse(|l| l.gi.as_mut().expect("gi").spacing = Some(0.0));
        refuse(|l| l.gi.as_mut().expect("gi").cascades = Some(7));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let text = source()
            .to_canonical_json()
            .replace("\"name\"", "\"extra\": 1,\n  \"name\"");
        assert!(MapSource::parse(&text, Path::new("Boot.fmap")).is_err());
    }
}
