//! Scene assets placed in a map (`MapSettings::scenes`): loaded with their meshes, materials and
//! textures (each once, by GUID) and turned into renderer instances.
//!
//! Loading is synchronous at map load for now; M3.5 moves it onto async handles.

use std::collections::HashMap;

use fe_asset::Guid;
use fe_asset::map::{MapAsset, ScenePlacement};
use fe_math::{Affine3A, Mat4, Quat, Sphere, Vec3};
use fe_render::mesh::{MaterialData, MaterialId, MeshData, MeshId, TextureId};
use fe_render::scene::{InstanceDesc, Scene};

use crate::content::{Content, ContentError};

/// Instance keys of placed scene nodes start here (procedural fields use `0..count`, games
/// use their own ranges near `u64::MAX`).
pub const PLACED_KEY_BASE: u64 = 1 << 48;

/// What [`place_scenes`] added.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Placed {
    pub scenes: usize,
    pub instances: usize,
    pub meshes: usize,
    pub materials: usize,
    pub textures: usize,
    /// World bounds of every placed instance.
    pub bounds: Option<Sphere>,
}

/// GUID → scene id caches, so shared assets load once.
#[derive(Debug, Default)]
struct Loaded {
    meshes: HashMap<Guid, MeshId>,
    materials: HashMap<Guid, MaterialId>,
    textures: HashMap<Guid, TextureId>,
}

impl Loaded {
    fn texture(
        &mut self,
        content: &Content,
        scene: &mut Scene,
        guid: Guid,
    ) -> Result<TextureId, ContentError> {
        if let Some(&id) = self.textures.get(&guid) {
            return Ok(id);
        }
        let id = scene.add_texture(content.load_texture(guid)?);
        self.textures.insert(guid, id);
        Ok(id)
    }

    fn material(
        &mut self,
        content: &Content,
        scene: &mut Scene,
        guid: Guid,
    ) -> Result<MaterialId, ContentError> {
        if let Some(&id) = self.materials.get(&guid) {
            return Ok(id);
        }
        let asset = content.load_material(guid)?;
        let mut textures = HashMap::new();
        for t in &asset.textures {
            textures.insert(t.texture, self.texture(content, scene, t.texture)?);
        }
        let id = scene.add_material(MaterialData::from_asset(&asset, |g| {
            textures.get(&g).copied()
        }));
        self.materials.insert(guid, id);
        Ok(id)
    }

    fn mesh(
        &mut self,
        content: &Content,
        scene: &mut Scene,
        guid: Guid,
    ) -> Result<MeshId, ContentError> {
        if let Some(&id) = self.meshes.get(&guid) {
            return Ok(id);
        }
        let asset = content.load_mesh(guid)?;
        let mut materials = HashMap::new();
        for s in &asset.submeshes {
            if let std::collections::hash_map::Entry::Vacant(slot) = materials.entry(s.material) {
                slot.insert(self.material(content, scene, s.material)?);
            }
        }
        let id = scene.add_mesh(MeshData::from_asset(&asset, |g| materials[&g]));
        self.meshes.insert(guid, id);
        Ok(id)
    }
}

fn placement_transform(p: &ScenePlacement) -> Affine3A {
    Affine3A::from_scale_rotation_translation(
        Vec3::splat(p.scale),
        Quat::from_array(p.rotation).normalize(),
        Vec3::from_array(p.translation),
    )
}

/// Loads every scene `map` places and adds its nodes to `scene` as instances (white tint:
/// materials give the color).
pub fn place_scenes(
    content: &Content,
    map: &MapAsset,
    scene: &mut Scene,
) -> Result<Placed, ContentError> {
    let mut loaded = Loaded::default();
    let mut placed = Placed::default();
    let mut bounds: Option<(Vec3, Vec3)> = None;
    for placement in &map.settings.scenes {
        let asset = content.load_scene(placement.scene)?;
        let root = placement_transform(placement);
        for node in &asset.nodes {
            let Some(mesh_guid) = node.mesh else {
                continue;
            };
            let mesh = loaded.mesh(content, scene, mesh_guid)?;
            let world = Affine3A::from_mat4(Mat4::from_cols_array_2d(&node.world));
            let transform = root * world;
            scene.set(
                PLACED_KEY_BASE + placed.instances as u64,
                &InstanceDesc {
                    mesh,
                    transform,
                    color: [1.0; 3],
                },
            );
            placed.instances += 1;
            if let Some(local) = scene.mesh_bounds(mesh) {
                let s = local.transformed(&transform);
                let (lo, hi) = (
                    s.center - Vec3::splat(s.radius),
                    s.center + Vec3::splat(s.radius),
                );
                bounds = Some(match bounds {
                    Some((a, b)) => (a.min(lo), b.max(hi)),
                    None => (lo, hi),
                });
            }
        }
        placed.scenes += 1;
    }
    placed.meshes = loaded.meshes.len();
    placed.materials = loaded.materials.len();
    placed.textures = loaded.textures.len();
    placed.bounds = bounds.map(|(lo, hi)| Sphere::new((lo + hi) * 0.5, (hi - lo).length() * 0.5));
    Ok(placed)
}
