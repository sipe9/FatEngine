//! Runtime map asset (cooked form).

use serde::{Deserialize, Serialize};

use crate::Guid;
use crate::cooked::{self, CookedError, Magic};

/// Cooked map file extension.
pub const COOKED_EXTENSION: &str = "cmap";
/// Cooked map magic.
pub const MAGIC: Magic = *b"FEMAP\0\0\0";
/// Cooked map format version. Bump on any change to [`MapAsset`]'s layout.
pub const COOKED_VERSION: u32 = 6;

/// A map as the runtime sees it, identical in every run mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapAsset {
    pub guid: Guid,
    pub name: String,
    pub settings: MapSettings,
}

/// Per-map settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapSettings {
    /// Linear RGB clear/background color, each channel in [0, 1].
    pub clear_color: [f32; 3],
    /// A procedural field of instanced built-in meshes (3D test scenes such as
    /// `Instances100k`).
    pub instance_field: Option<InstanceFieldSettings>,
    /// Scene assets placed in the map (imported content), in order.
    pub scenes: Vec<ScenePlacement>,
    /// Sun, sky, exposure and local lights (M6.3); defaults where unset.
    pub lighting: MapLighting,
}

/// A map's lighting (photometric units, `fe_render::lighting`): `None` keeps the engine's
/// default.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MapLighting {
    /// Direction towards the sun.
    pub sun_direction: Option<[f32; 3]>,
    /// Sun illuminance in lux.
    pub sun_lux: Option<f32>,
    /// Linear RGB tint of the sun.
    pub sun_color: Option<[f32; 3]>,
    /// Uniform sky luminance in nits.
    pub sky_nits: Option<f32>,
    /// Camera exposure value.
    pub ev100: Option<f32>,
    /// The sun's angular diameter in degrees (M6.6; the real sun's when unset).
    pub sun_angle_degrees: Option<f32>,
    /// Point and spot lights.
    pub lights: Vec<MapLight>,
    /// A procedural field of point lights (many-light test scenes).
    pub light_field: Option<LightFieldSettings>,
}

/// A point light, or a spot light with `spot`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MapLight {
    pub position: [f32; 3],
    pub lumens: f32,
    /// Linear RGB tint.
    pub color: [f32; 3],
    /// Distance where it fades out (0: unlimited).
    pub range: f32,
    pub spot: Option<MapSpot>,
    /// Casts shadows (M6.5).
    pub shadows: bool,
    /// Radius of the emitting sphere in metres: penumbra size (M6.6).
    pub radius: f32,
}

/// A spot light's cone.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MapSpot {
    /// Where it points.
    pub direction: [f32; 3],
    /// Half-angles in degrees: full inside `inner`, fading out to `outer`.
    pub inner_degrees: f32,
    pub outer_degrees: f32,
}

/// `count` point lights placed from `seed` over a square `2 · extent` metres across, `height`
/// metres up, each of `lumens` with `range` (`fe_render::lighting::LightField`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LightFieldSettings {
    pub count: u32,
    pub seed: u64,
    pub extent: f32,
    pub height: f32,
    pub lumens: f32,
    pub range: f32,
}

/// A scene asset (`fe_asset::scene`) placed in a map.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScenePlacement {
    pub scene: Guid,
    pub translation: [f32; 3],
    /// Unit quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// Uniform scale (the renderer transforms normals by the linear part).
    pub scale: f32,
}

/// A procedural instance field: `count` instances placed from `seed`, `spacing` metres apart
/// on average (`fe_render::scene::InstanceField`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InstanceFieldSettings {
    pub count: u32,
    pub seed: u64,
    pub spacing: f32,
}

/// Encodes a map into its cooked form.
pub fn encode(map: &MapAsset) -> Vec<u8> {
    cooked::encode(&MAGIC, COOKED_VERSION, map)
}

/// Decodes a cooked map.
pub fn decode(bytes: &[u8]) -> Result<MapAsset, CookedError> {
    cooked::decode(&MAGIC, COOKED_VERSION, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooked_round_trip() {
        let map = MapAsset {
            guid: Guid::from_u128(7),
            name: "Boot".to_owned(),
            settings: MapSettings {
                clear_color: [0.1, 0.2, 0.3],
                instance_field: Some(InstanceFieldSettings {
                    count: 1000,
                    seed: 3,
                    spacing: 2.5,
                }),
                scenes: vec![ScenePlacement {
                    scene: Guid::from_u128(9),
                    translation: [1.0, 2.0, 3.0],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: 2.0,
                }],
                lighting: MapLighting {
                    sun_lux: Some(50_000.0),
                    lights: vec![MapLight {
                        position: [1.0, 2.0, 3.0],
                        lumens: 800.0,
                        color: [1.0, 0.5, 0.25],
                        range: 6.0,
                        spot: Some(MapSpot {
                            direction: [0.0, -1.0, 0.0],
                            inner_degrees: 20.0,
                            outer_degrees: 30.0,
                        }),
                        shadows: true,
                        radius: 0.1,
                    }],
                    light_field: Some(LightFieldSettings {
                        count: 100,
                        seed: 5,
                        extent: 20.0,
                        height: 1.0,
                        lumens: 400.0,
                        range: 4.0,
                    }),
                    ..MapLighting::default()
                },
            },
        };
        assert_eq!(decode(&encode(&map)), Ok(map));
    }
}
