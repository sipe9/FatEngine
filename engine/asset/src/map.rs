//! Runtime map asset (cooked form).

use serde::{Deserialize, Serialize};

use crate::Guid;
use crate::cooked::{self, CookedError, Magic};

/// Cooked map file extension.
pub const COOKED_EXTENSION: &str = "cmap";
/// Cooked map magic.
pub const MAGIC: Magic = *b"FEMAP\0\0\0";
/// Cooked map format version. Bump on any change to [`MapAsset`]'s layout.
pub const COOKED_VERSION: u32 = 3;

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
            },
        };
        assert_eq!(decode(&encode(&map)), Ok(map));
    }
}
