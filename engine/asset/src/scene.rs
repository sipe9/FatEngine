//! Runtime scene (cooked form): a node hierarchy placing meshes, with world transforms and
//! world bounds resolved at cook time so loading a scene does no hierarchy math.

use serde::{Deserialize, Serialize};

use crate::Guid;
use crate::cooked::{self, CookedError, Magic};
use crate::mesh::Aabb;

/// Cooked scene file extension.
pub const COOKED_EXTENSION: &str = "cscene";
/// Cooked scene magic.
pub const MAGIC: Magic = *b"FESCENE\0";
/// Cooked format version. Bump on any change to [`SceneAsset`]'s layout.
pub const COOKED_VERSION: u32 = 1;

/// A node; parents come before their children.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneNode {
    pub name: String,
    pub parent: Option<u32>,
    /// Local transform relative to the parent.
    pub translation: [f32; 3],
    /// Unit quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    /// Scene-space transform, column-major (`world[column][row]`), translation in column 3.
    pub world: [[f32; 4]; 4],
    pub mesh: Option<Guid>,
    /// Scene-space bounds of the placed mesh (`None` without a mesh).
    pub bounds: Option<Aabb>,
}

/// A cooked scene.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneAsset {
    pub guid: Guid,
    pub name: String,
    pub nodes: Vec<SceneNode>,
    /// Union of every node's bounds (`None` if no node places a mesh).
    pub bounds: Option<Aabb>,
}

impl SceneAsset {
    /// The distinct meshes the scene places, in first-use order.
    pub fn meshes(&self) -> Vec<Guid> {
        let mut out: Vec<Guid> = Vec::new();
        for guid in self.nodes.iter().filter_map(|n| n.mesh) {
            if !out.contains(&guid) {
                out.push(guid);
            }
        }
        out
    }
}

pub fn encode(scene: &SceneAsset) -> Vec<u8> {
    cooked::encode(&MAGIC, COOKED_VERSION, scene)
}

pub fn decode(bytes: &[u8]) -> Result<SceneAsset, CookedError> {
    cooked::decode(&MAGIC, COOKED_VERSION, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_mesh_list() {
        let node = |name: &str, parent, mesh| SceneNode {
            name: name.into(),
            parent,
            translation: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            world: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
            mesh,
            bounds: None,
        };
        let scene = SceneAsset {
            guid: Guid::from_u128(1),
            name: "S".into(),
            nodes: vec![
                node("Root", None, None),
                node("A", Some(0), Some(Guid::from_u128(5))),
                node("B", Some(0), Some(Guid::from_u128(5))),
                node("C", Some(1), Some(Guid::from_u128(6))),
            ],
            bounds: None,
        };
        assert_eq!(decode(&encode(&scene)), Ok(scene.clone()));
        assert_eq!(scene.meshes(), vec![Guid::from_u128(5), Guid::from_u128(6)]);
    }
}
