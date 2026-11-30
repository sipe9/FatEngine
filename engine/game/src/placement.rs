//! Scene assets placed in a map (`MapSettings::scenes`): loaded through the asset loader
//! (`fe_io`) with their meshes, materials and textures, then turned into renderer instances.
//!
//! Every placed scene is requested at once, so the loader reads and decodes all of their
//! assets in parallel on the job system; map load then waits for them (the map's content is
//! complete before its first frame, which replays and golden tests rely on). Content streamed
//! in later uses the same handles without waiting.

use std::collections::HashMap;
use std::sync::Arc;

use fe_asset::Guid;
use fe_asset::map::{MapAsset, ScenePlacement};
use fe_asset::material::MaterialAsset;
use fe_asset::mesh::MeshAsset;
use fe_asset::scene::SceneAsset;
use fe_asset::texture::TextureAsset;
use fe_io::{AssetLoader, Handle, IoError, LoadableAsset};
use fe_math::{Affine3A, Mat4, Quat, Sphere, Vec3};
use fe_render::mesh::{MaterialData, MaterialId, MeshData, MeshId, TextureId};
use fe_render::scene::{InstanceDesc, Scene};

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

/// A dependency's loaded asset. The loader already holds it (a handle is ready only once its
/// dependencies are), so this is a cache hit that returns at once.
fn loaded<T: LoadableAsset>(loader: &AssetLoader, guid: Guid) -> Result<Arc<T>, IoError> {
    let handle: Handle<T> = loader.load(guid);
    handle.wait()
}

/// GUID → scene id, so shared assets are added to the scene once.
#[derive(Debug, Default)]
struct Added {
    meshes: HashMap<Guid, MeshId>,
    materials: HashMap<Guid, MaterialId>,
    textures: HashMap<Guid, TextureId>,
}

impl Added {
    fn texture(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        guid: Guid,
    ) -> Result<TextureId, IoError> {
        if let Some(&id) = self.textures.get(&guid) {
            return Ok(id);
        }
        let asset = loaded::<TextureAsset>(loader, guid)?;
        let id = scene.add_texture((*asset).clone());
        self.textures.insert(guid, id);
        Ok(id)
    }

    fn material(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        guid: Guid,
    ) -> Result<MaterialId, IoError> {
        if let Some(&id) = self.materials.get(&guid) {
            return Ok(id);
        }
        let asset = loaded::<MaterialAsset>(loader, guid)?;
        let mut textures = HashMap::new();
        for t in &asset.textures {
            textures.insert(t.texture, self.texture(loader, scene, t.texture)?);
        }
        let id = scene.add_material(MaterialData::from_asset(&asset, |g| {
            textures.get(&g).copied()
        }));
        self.materials.insert(guid, id);
        Ok(id)
    }

    fn mesh(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        guid: Guid,
    ) -> Result<MeshId, IoError> {
        if let Some(&id) = self.meshes.get(&guid) {
            return Ok(id);
        }
        let asset = loaded::<MeshAsset>(loader, guid)?;
        let mut materials = HashMap::new();
        for s in &asset.submeshes {
            if let std::collections::hash_map::Entry::Vacant(slot) = materials.entry(s.material) {
                slot.insert(self.material(loader, scene, s.material)?);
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

/// Loads every scene `map` places (in parallel, with everything they reference) and adds their
/// nodes to `scene` as instances (white tint: materials give the color).
pub fn place_scenes(
    loader: &AssetLoader,
    map: &MapAsset,
    scene: &mut Scene,
) -> Result<Placed, IoError> {
    // Request everything first: the loads run concurrently.
    let handles: Vec<Handle<SceneAsset>> = map
        .settings
        .scenes
        .iter()
        // The first frame waits on these: critical I/O.
        .map(|p| loader.load_with_priority(p.scene, fe_io::IoPriority::Critical))
        .collect();
    let mut added = Added::default();
    let mut placed = Placed::default();
    let mut bounds: Option<(Vec3, Vec3)> = None;
    for (placement, handle) in map.settings.scenes.iter().zip(&handles) {
        let asset = handle.wait()?;
        let root = placement_transform(placement);
        for node in &asset.nodes {
            let Some(mesh_guid) = node.mesh else {
                continue;
            };
            let mesh = added.mesh(loader, scene, mesh_guid)?;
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
    placed.meshes = added.meshes.len();
    placed.materials = added.materials.len();
    placed.textures = added.textures.len();
    placed.bounds = bounds.map(|(lo, hi)| Sphere::new((lo + hi) * 0.5, (hi - lo).length() * 0.5));
    Ok(placed)
}
