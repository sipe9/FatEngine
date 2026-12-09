//! Scene assets placed in a map (`MapSettings::scenes`): loaded through the asset loader
//! (`fe_io`) with their meshes, materials and textures, then turned into renderer instances.
//!
//! Every placed scene is requested at once, so the loader reads and decodes all of their
//! assets in parallel on the job system; map load then waits for them (the map's content is
//! complete before its first frame, which replays and golden tests rely on). Content streamed
//! in later uses the same handles without waiting.
//!
//! **Hot reload (M3.9):** [`Placement`] remembers what it added, so changed assets can be
//! swapped into the running scene ([`Placement::reload`]):
//! - a **material** is replaced in place: every mesh using it follows; a composed one (D-031
//!   slice 4) of the same size keeps its stack and changes its program, so the renderer
//!   recomposes only what views show (a live edit);
//! - a **texture** is uploaded again and the materials using it are rebuilt;
//! - a **mesh** is uploaded again and its instances move to the new one;
//! - a **scene** has its instances removed and placed again from its new nodes.
//!
//! **Edits (the editor's viewport):** [`Placement::update`] follows a new version of the
//! map's list of placements in place: a placement keeps its instances and their keys and
//! moves them, and only a placement whose scene changed is placed again. Every scene placed
//! stays loaded, so hiding, removing and restoring placements never loads (or cooks) again.
//!
//! An asset that fails to load keeps its previous version. Replaced meshes and textures stay
//! resident until the map unloads (editing sessions only).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Instant;

use fe_asset::Guid;
use fe_asset::map::{MapAsset, ScenePlacement};
use fe_asset::material::MaterialAsset;
use fe_asset::mesh::MeshAsset;
use fe_asset::scene::SceneAsset;
use fe_asset::texture::TextureAsset;
use fe_io::{AssetLoader, Handle, IoError, LoadableAsset};
use fe_math::{Affine3A, Mat4, Quat, Sphere, Vec3};
use fe_render::mesh::{ComposeProgramData, MaterialData, MaterialId, MeshData, MeshId, TextureId};
use fe_render::scene::{ComposedStack, InstanceDesc, Scene};

/// Instance keys of placed scene nodes start here (procedural fields use `0..count`, games
/// use their own ranges near `u64::MAX`).
pub const PLACED_KEY_BASE: u64 = 1 << 48;

/// What [`Placement::place`] added.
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

/// What one [`Placement::reload`] changed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reloaded {
    pub meshes: usize,
    pub materials: usize,
    pub textures: usize,
    pub scenes: usize,
    /// Assets that failed to load (they keep their previous version), with the error.
    pub failed: Vec<(Guid, String)>,
}

impl Reloaded {
    pub fn is_empty(&self) -> bool {
        self.meshes + self.materials + self.textures + self.scenes == 0 && self.failed.is_empty()
    }
}

/// A dependency's loaded asset. The loader already holds it (a handle is ready only once its
/// dependencies are), so this is a cache hit that returns at once.
fn loaded<T: LoadableAsset>(loader: &AssetLoader, guid: Guid) -> Result<Arc<T>, IoError> {
    let handle: Handle<T> = loader.load(guid);
    handle.wait()
}

/// GUID → scene id, so shared assets are added to the scene once, and who uses what (hot
/// reload follows these from a changed asset to its users).
#[derive(Debug, Default)]
struct Added {
    meshes: HashMap<Guid, MeshId>,
    materials: HashMap<Guid, MaterialId>,
    textures: HashMap<Guid, TextureId>,
    /// Material → the textures it uses (a composed one: the textures its program reads).
    material_textures: HashMap<Guid, Vec<Guid>>,
    /// Composed materials' stacks and sizes.
    composed: HashMap<Guid, (ComposedStack, u32)>,
    /// Textures composed stacks read, added regular (the kernel reads them whole).
    compose_sources: HashMap<Guid, TextureId>,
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
        self.upload_texture(loader, scene, guid)
    }

    /// Loads texture `guid` and adds it to the scene (again, on reload).
    fn upload_texture(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        guid: Guid,
    ) -> Result<TextureId, IoError> {
        let asset = loaded::<TextureAsset>(loader, guid)?;
        let id = match tile_source(loader, guid, &asset) {
            Some(tiles) => scene.add_virtual_texture((*asset).clone(), tiles),
            None => scene.add_texture((*asset).clone()),
        };
        self.textures.insert(guid, id);
        Ok(id)
    }

    /// Adds `material`'s virtual textures not in the scene yet as stacks (M5.5): those of one
    /// size stream together, one page table and one feedback request per tile for all of them.
    /// A texture already added (shared with another material) keeps its own stack.
    fn add_virtual_stacks(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        material: &MaterialAsset,
    ) -> Result<(), IoError> {
        let mut by_size: std::collections::BTreeMap<u32, Vec<(Guid, Arc<TextureAsset>, _)>> =
            std::collections::BTreeMap::new();
        for t in &material.textures {
            if self.textures.contains_key(&t.texture)
                || by_size.values().flatten().any(|(g, _, _)| *g == t.texture)
            {
                continue;
            }
            let asset = loaded::<TextureAsset>(loader, t.texture)?;
            if let Some(tiles) = tile_source(loader, t.texture, &asset) {
                by_size
                    .entry(asset.width)
                    .or_default()
                    .push((t.texture, asset, tiles));
            }
        }
        for group in by_size.into_values().filter(|g| g.len() > 1) {
            let guids: Vec<Guid> = group.iter().map(|(g, _, _)| *g).collect();
            let ids = scene.add_virtual_stack(
                group
                    .into_iter()
                    .map(|(_, asset, tiles)| ((*asset).clone(), tiles))
                    .collect(),
            );
            for (guid, id) in guids.into_iter().zip(ids) {
                self.textures.insert(guid, id);
            }
        }
        Ok(())
    }

    /// Texture `guid` for composed stacks to read: added regular (a virtual texture added so
    /// gives its mip tail only, which the cooker refuses).
    fn compose_source(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        guid: Guid,
    ) -> Result<TextureId, IoError> {
        if let Some(&id) = self.compose_sources.get(&guid) {
            return Ok(id);
        }
        let asset = loaded::<TextureAsset>(loader, guid)?;
        let id = scene.add_texture((*asset).clone());
        self.compose_sources.insert(guid, id);
        Ok(id)
    }

    /// The scene material of composed material `asset` (`guid`): its stack's textures. A
    /// stack of the same size stays and takes the new program (a live edit).
    fn composed_material(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        guid: Guid,
        asset: &MaterialAsset,
        composed: &fe_asset::material::ComposedStack,
    ) -> Result<MaterialData, IoError> {
        let mut textures = Vec::with_capacity(composed.textures.len());
        for t in &composed.textures {
            textures.push((self.compose_source(loader, scene, t.texture)?, t.read));
        }
        let program = ComposeProgramData {
            words: composed.words.clone(),
            textures,
        };
        let stack = match self.composed.get(&guid) {
            Some(&(stack, size)) if size == composed.size => {
                scene.set_compose_program(stack.id, program);
                stack
            }
            _ => {
                let stack = scene.add_composed_stack(composed.size, program);
                self.composed.insert(guid, (stack, composed.size));
                stack
            }
        };
        self.material_textures
            .insert(guid, composed.textures.iter().map(|t| t.texture).collect());
        let mut data = MaterialData::from_asset(asset, |_| None);
        data.textures = stack.textures();
        Ok(data)
    }

    /// The scene material of asset `guid`, adding its textures as needed.
    fn material_data(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        guid: Guid,
    ) -> Result<MaterialData, IoError> {
        let asset = loaded::<MaterialAsset>(loader, guid)?;
        if let Some(composed) = &asset.composed {
            return self.composed_material(loader, scene, guid, &asset, composed);
        }
        self.add_virtual_stacks(loader, scene, &asset)?;
        let mut textures = HashMap::new();
        for t in &asset.textures {
            textures.insert(t.texture, self.texture(loader, scene, t.texture)?);
        }
        self.material_textures
            .insert(guid, asset.textures.iter().map(|t| t.texture).collect());
        Ok(MaterialData::from_asset(&asset, |g| {
            textures.get(&g).copied()
        }))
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
        let data = self.material_data(loader, scene, guid)?;
        let id = scene.add_material(data);
        self.materials.insert(guid, id);
        Ok(id)
    }

    /// The scene's form of material overrides `(from, to)`: `from` as the meshes added so far
    /// use it (one they do not use changes nothing), `to` added as needed.
    fn remap(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        overrides: &[(Guid, Guid)],
    ) -> Result<Vec<(MaterialId, MaterialId)>, IoError> {
        let mut remap = Vec::new();
        for &(from, to) in overrides {
            if let Some(&from) = self.materials.get(&from) {
                remap.push((from, self.material(loader, scene, to)?));
            }
        }
        Ok(remap)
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
        self.upload_mesh(loader, scene, guid)
    }

    /// Loads mesh `guid` (adding its materials as needed) and adds it to the scene (again, on
    /// reload).
    fn upload_mesh(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        guid: Guid,
    ) -> Result<MeshId, IoError> {
        let asset = loaded::<MeshAsset>(loader, guid)?;
        let mut materials = HashMap::new();
        for s in &asset.submeshes {
            if let std::collections::hash_map::Entry::Vacant(slot) = materials.entry(s.material) {
                slot.insert(self.material(loader, scene, s.material)?);
            }
        }
        let mut data = MeshData::from_asset(&asset, |g| materials[&g]);
        data.page_source = asset
            .virtual_geometry
            .as_ref()
            .and_then(|vgeo| page_source(loader, guid, vgeo));
        let id = scene.add_mesh(data);
        self.meshes.insert(guid, id);
        Ok(id)
    }
}

/// Where a virtual mesh's streamed pages come from (M4.6): read in place from its cooked file
/// through the I/O scheduler when the source stores it uncompressed (packaged builds), from
/// the page section the decoder kept otherwise (meshes cooked on the fly). `None` when every
/// page is inline.
fn page_source(
    loader: &AssetLoader,
    guid: Guid,
    vgeo: &fe_asset::vgeo::VirtualGeometry,
) -> Option<fe_render::mesh::PageSourceRef> {
    use fe_io::vgeo_pages::{FilePages, SectionPages};
    if vgeo.streamed.is_empty() {
        return None;
    }
    let file = loader
        .in_place(guid)
        .and_then(|place| FilePages::open(crate::content::io_scheduler(), &place, vgeo));
    let source: Arc<dyn fe_asset::vgeo::PageSource> = match file {
        Some(file) => Arc::new(file),
        None => Arc::new(SectionPages::new(vgeo)?),
    };
    Some(fe_render::mesh::PageSourceRef(source))
}

/// Where a virtual texture's tiles come from (M5): read in place from its cooked file through
/// the I/O scheduler when the source stores it uncompressed (packaged builds), from the tile
/// section the decoder kept otherwise (textures cooked on the fly). `None` for a regular
/// texture.
fn tile_source(
    loader: &AssetLoader,
    guid: Guid,
    texture: &TextureAsset,
) -> Option<fe_render::mesh::PageSourceRef> {
    use fe_io::vgeo_pages::{FilePages, SectionPages};
    texture.virtual_texture.as_ref()?;
    let file = loader
        .in_place(guid)
        .and_then(|place| FilePages::for_texture(crate::content::io_scheduler(), &place, texture));
    let source: Arc<dyn fe_asset::stream::PageSource> = match file {
        Some(file) => Arc::new(file),
        None => Arc::new(SectionPages::for_texture(texture)?),
    };
    Some(fe_render::mesh::PageSourceRef(source))
}

/// A sphere around `spheres`: centred on their bounding box, just large enough to hold each
/// (tighter than the box's own sphere, which a wide flat floor inflates).
pub(crate) fn enclosing(spheres: &[Sphere]) -> Option<Sphere> {
    let first = spheres.first()?;
    let (lo, hi) = spheres.iter().fold(
        (
            first.center - Vec3::splat(first.radius),
            first.center + Vec3::splat(first.radius),
        ),
        |(lo, hi), s| {
            (
                lo.min(s.center - Vec3::splat(s.radius)),
                hi.max(s.center + Vec3::splat(s.radius)),
            )
        },
    );
    let center = (lo + hi) * 0.5;
    let radius = spheres
        .iter()
        .map(|s| s.center.distance(center) + s.radius)
        .fold(0.0, f32::max);
    Some(Sphere::new(center, radius))
}

fn placement_transform(p: &ScenePlacement) -> Affine3A {
    Affine3A::from_scale_rotation_translation(
        Vec3::splat(p.scale),
        Quat::from_array(p.rotation).normalize(),
        Vec3::from_array(p.translation),
    )
}

/// One instance of a placed scene node.
#[derive(Debug, Clone)]
struct PlacedInstance {
    key: u64,
    mesh: Guid,
    /// The node's transform in its scene; `transform` is the placement's root times it.
    local: Affine3A,
    transform: Affine3A,
    /// The node's name and the renderer's mesh, for [`PlacedNode`].
    name: String,
    mesh_id: MeshId,
}

/// A scene node a map placed as an instance (M7.9; `InitContext::placed_nodes`): what a game
/// needs to find it by name and move it (`Scene::set` with `key`, `mesh` and a new transform).
/// Hot reload of its scene places it again under a new key.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedNode {
    /// The node's name in its scene (the glTF node's).
    pub name: String,
    pub key: u64,
    pub mesh: MeshId,
    /// World transform as placed.
    pub transform: Affine3A,
}

/// A scene the map places, and the instances its nodes became.
#[derive(Debug)]
struct PlacedScene {
    guid: Guid,
    root: Affine3A,
    /// The placement's material overrides (`ScenePlacement::materials`), on every instance.
    materials: Vec<(Guid, Guid)>,
    instances: Vec<PlacedInstance>,
}

/// The map's placed scenes: what was added to the renderer scene, kept for hot reload.
#[derive(Debug)]
pub struct Placement {
    map: Guid,
    added: Added,
    scenes: Vec<PlacedScene>,
    /// Every scene placed so far, placed now or not, to place again without a load.
    loaded: HashMap<Guid, Arc<SceneAsset>>,
    next_key: u64,
}

impl Placement {
    /// The instance keys of each placed scene, in the map's order (`settings.scenes`).
    pub fn scene_keys(&self) -> Vec<Vec<u64>> {
        self.scenes
            .iter()
            .map(|s| s.instances.iter().map(|i| i.key).collect())
            .collect()
    }

    /// Every placed node, in placement order.
    pub fn nodes(&self) -> Vec<PlacedNode> {
        self.scenes
            .iter()
            .flat_map(|s| &s.instances)
            .map(|i| PlacedNode {
                name: i.name.clone(),
                key: i.key,
                mesh: i.mesh_id,
                transform: i.transform,
            })
            .collect()
    }

    /// Loads every scene `map` places (in parallel, with everything they reference) and adds
    /// their nodes to `scene` as instances (white tint: materials give the color).
    pub fn place(
        loader: &AssetLoader,
        map: &MapAsset,
        scene: &mut Scene,
    ) -> Result<(Placement, Placed), IoError> {
        // Request everything first: the loads run concurrently.
        let handles: Vec<Handle<SceneAsset>> = map
            .settings
            .scenes
            .iter()
            // The first frame waits on these: critical I/O.
            .map(|p| loader.load_with_priority(p.scene, fe_io::IoPriority::Critical))
            .collect();
        let mut placement = Placement {
            map: map.guid,
            added: Added::default(),
            scenes: Vec::new(),
            loaded: HashMap::new(),
            next_key: PLACED_KEY_BASE,
        };
        let mut placed = Placed::default();
        let mut spheres: Vec<Sphere> = Vec::new();
        for (p, handle) in map.settings.scenes.iter().zip(&handles) {
            let asset = handle.wait()?;
            let mut placed_scene = PlacedScene {
                guid: p.scene,
                root: placement_transform(p),
                materials: p.materials.clone(),
                instances: Vec::new(),
            };
            placement.loaded.insert(p.scene, Arc::clone(&asset));
            placement.instantiate(loader, scene, &mut placed_scene, &asset)?;
            for instance in &placed_scene.instances {
                let mesh = placement.added.meshes[&instance.mesh];
                if let Some(local) = scene.mesh_bounds(mesh) {
                    spheres.push(local.transformed(&instance.transform));
                }
            }
            placed.instances += placed_scene.instances.len();
            placement.scenes.push(placed_scene);
            placed.scenes += 1;
        }
        placed.meshes = placement.added.meshes.len();
        placed.materials = placement.added.materials.len();
        placed.textures = placement.added.textures.len() + placement.added.compose_sources.len();
        placed.bounds = enclosing(&spheres);
        Ok((placement, placed))
    }

    /// Follows `scenes`, a new version of the map's placements (an editor's edit), by index:
    /// a placement of the same scene moves its instances in place (their keys stay), one of
    /// another scene is placed again (a scene placed before is not loaded again), and
    /// placements past the new end are removed. On an error, the placements before it are
    /// up to date and the rest as they were; the next update tries again.
    pub fn update(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        scenes: &[ScenePlacement],
    ) -> Result<(), IoError> {
        for gone in self.scenes.drain(scenes.len().min(self.scenes.len())..) {
            for instance in gone.instances {
                scene.remove(instance.key);
            }
        }
        for (i, p) in scenes.iter().enumerate() {
            let root = placement_transform(p);
            if let Some(placed) = self.scenes.get_mut(i)
                && placed.guid == p.scene
            {
                if placed.materials != p.materials {
                    let remap = self.added.remap(loader, scene, &p.materials)?;
                    let placed = &mut self.scenes[i];
                    for instance in &placed.instances {
                        scene.set_instance_materials(instance.key, &remap);
                    }
                    placed.materials = p.materials.clone();
                }
                let placed = &mut self.scenes[i];
                if placed.root != root {
                    placed.root = root;
                    for instance in &mut placed.instances {
                        instance.transform = root * instance.local;
                        scene.set(
                            instance.key,
                            &InstanceDesc {
                                mesh: instance.mesh_id,
                                transform: instance.transform,
                                color: [1.0; 3],
                            },
                        );
                    }
                }
                continue;
            }
            let asset = match self.loaded.get(&p.scene) {
                Some(asset) => Arc::clone(asset),
                None => {
                    let asset = loader
                        .load_with_priority::<SceneAsset>(p.scene, fe_io::IoPriority::Critical)
                        .wait()?;
                    self.loaded.insert(p.scene, Arc::clone(&asset));
                    asset
                }
            };
            let mut placed = PlacedScene {
                guid: p.scene,
                root,
                materials: p.materials.clone(),
                instances: Vec::new(),
            };
            if let Err(e) = self.instantiate(loader, scene, &mut placed, &asset) {
                for instance in placed.instances {
                    scene.remove(instance.key);
                }
                return Err(e);
            }
            if let Some(old) = self.scenes.get_mut(i) {
                for instance in std::mem::replace(old, placed).instances {
                    scene.remove(instance.key);
                }
            } else {
                self.scenes.push(placed);
            }
        }
        Ok(())
    }

    /// Placed scene `index`'s box in its own frame: the placement's transform, and the box
    /// (min, max) around its instances' meshes in the scene's space (`None`: no such
    /// placement, or it has no instances). The box turns and scales with the placement.
    pub fn placed_box(&self, index: usize, scene: &Scene) -> Option<(Affine3A, Vec3, Vec3)> {
        let placed = self.scenes.get(index)?;
        let mut bounds: Option<(Vec3, Vec3)> = None;
        for instance in &placed.instances {
            let Some((lo, hi)) = scene.mesh_box(instance.mesh_id) else {
                continue;
            };
            for i in 0..8 {
                let corner = Vec3::new(
                    if i & 1 == 0 { lo.x } else { hi.x },
                    if i & 2 == 0 { lo.y } else { hi.y },
                    if i & 4 == 0 { lo.z } else { hi.z },
                );
                let p = instance.local.transform_point3(corner);
                bounds = Some(bounds.map_or((p, p), |(a, b)| (a.min(p), b.max(p))));
            }
        }
        bounds.map(|(lo, hi)| (placed.root, lo, hi))
    }

    /// World bounds of every placed instance (`None`: nothing placed).
    pub fn bounds(&self, scene: &Scene) -> Option<Sphere> {
        let spheres: Vec<Sphere> = self
            .scenes
            .iter()
            .flat_map(|s| &s.instances)
            .filter_map(|i| Some(scene.mesh_bounds(i.mesh_id)?.transformed(&i.transform)))
            .collect();
        enclosing(&spheres)
    }

    /// Adds an instance for every node of `asset` that has a mesh, with the placement's
    /// material overrides.
    fn instantiate(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        placed: &mut PlacedScene,
        asset: &SceneAsset,
    ) -> Result<(), IoError> {
        for node in &asset.nodes {
            let Some(mesh_guid) = node.mesh else {
                continue;
            };
            let mesh = self.added.mesh(loader, scene, mesh_guid)?;
            let local = Affine3A::from_mat4(Mat4::from_cols_array_2d(&node.world));
            let transform = placed.root * local;
            let key = self.next_key;
            self.next_key += 1;
            scene.set(
                key,
                &InstanceDesc {
                    mesh,
                    transform,
                    color: [1.0; 3],
                },
            );
            placed.instances.push(PlacedInstance {
                key,
                mesh: mesh_guid,
                local,
                transform,
                name: node.name.clone(),
                mesh_id: mesh,
            });
        }
        let remap = self.added.remap(loader, scene, &placed.materials)?;
        if !remap.is_empty() {
            for instance in &placed.instances {
                scene.set_instance_materials(instance.key, &remap);
            }
        }
        Ok(())
    }

    /// Whether `guid` is something this placement uses (or its map).
    pub fn uses(&self, guid: Guid) -> bool {
        guid == self.map
            || self.added.meshes.contains_key(&guid)
            || self.added.materials.contains_key(&guid)
            || self.added.textures.contains_key(&guid)
            || self.added.compose_sources.contains_key(&guid)
            || self.scenes.iter().any(|s| s.guid == guid)
    }

    /// Swaps the `changed` assets this placement uses into `scene` (see the module docs).
    /// Assets it does not use are ignored.
    pub fn reload(
        &mut self,
        loader: &AssetLoader,
        scene: &mut Scene,
        changed: &[Guid],
    ) -> Reloaded {
        let mut out = Reloaded::default();
        // A changed scene kept loaded but not placed now loads again when placed.
        for guid in changed {
            if !self.scenes.iter().any(|s| s.guid == *guid) {
                self.loaded.remove(guid);
            }
        }
        let changed: Vec<Guid> = changed.iter().copied().filter(|&g| self.uses(g)).collect();
        if changed.is_empty() {
            return out;
        }
        let started = Instant::now();
        for &guid in &changed {
            loader.evict(guid);
        }
        if changed.contains(&self.map) {
            tracing::warn!(map = %self.map, "the map changed: restart to apply its settings");
        }

        // Textures first: the materials using them are rebuilt below.
        let mut materials: BTreeSet<Guid> = BTreeSet::new();
        for &guid in &changed {
            let regular = self.added.textures.contains_key(&guid);
            // A composed stack's source is added again when its materials are rebuilt.
            let composed = self.added.compose_sources.remove(&guid).is_some();
            if !regular && !composed {
                continue;
            }
            let uploaded = if regular {
                self.added.upload_texture(loader, scene, guid).map(|_| ())
            } else {
                Ok(())
            };
            match uploaded {
                Ok(()) => {
                    out.textures += 1;
                    materials.extend(
                        self.added
                            .material_textures
                            .iter()
                            .filter(|(_, textures)| textures.contains(&guid))
                            .map(|(m, _)| *m),
                    );
                }
                Err(e) => out.failed.push((guid, e.to_string())),
            }
        }
        materials.extend(
            changed
                .iter()
                .filter(|g| self.added.materials.contains_key(g)),
        );
        for guid in materials {
            let id = self.added.materials[&guid];
            match self.added.material_data(loader, scene, guid) {
                Ok(data) => {
                    scene.set_material(id, data);
                    if changed.contains(&guid) {
                        out.materials += 1;
                    }
                }
                Err(e) => out.failed.push((guid, e.to_string())),
            }
        }

        // Meshes: upload again, then move their instances.
        for &guid in &changed {
            if !self.added.meshes.contains_key(&guid) {
                continue;
            }
            match self.added.upload_mesh(loader, scene, guid) {
                Ok(mesh) => {
                    out.meshes += 1;
                    for instance in self.scenes.iter_mut().flat_map(|s| &mut s.instances) {
                        if instance.mesh == guid {
                            instance.mesh_id = mesh;
                            scene.set(
                                instance.key,
                                &InstanceDesc {
                                    mesh,
                                    transform: instance.transform,
                                    color: [1.0; 3],
                                },
                            );
                        }
                    }
                }
                Err(e) => out.failed.push((guid, e.to_string())),
            }
        }

        // Scenes: place their nodes again.
        let mut scenes = std::mem::take(&mut self.scenes);
        for placed in scenes.iter_mut().filter(|s| changed.contains(&s.guid)) {
            let asset = match loaded::<SceneAsset>(loader, placed.guid) {
                Ok(asset) => asset,
                Err(e) => {
                    out.failed.push((placed.guid, e.to_string()));
                    continue;
                }
            };
            let before = std::mem::take(&mut placed.instances);
            match self.instantiate(loader, scene, placed, &asset) {
                Ok(()) => {
                    for instance in before {
                        scene.remove(instance.key);
                    }
                    self.loaded.insert(placed.guid, asset);
                    out.scenes += 1;
                }
                Err(e) => {
                    // Keep the previous nodes.
                    for instance in std::mem::replace(&mut placed.instances, before) {
                        scene.remove(instance.key);
                    }
                    out.failed.push((placed.guid, e.to_string()));
                }
            }
        }
        self.scenes = scenes;

        for (guid, error) in &out.failed {
            tracing::error!(asset = %guid, "hot reload failed, keeping the previous version: {error}");
        }
        if !out.is_empty() {
            fe_core::stat_add!("assets.reloads", 1);
            // Smoke tests wait for this line.
            tracing::info!(
                meshes = out.meshes,
                materials = out.materials,
                textures = out.textures,
                scenes = out.scenes,
                failed = out.failed.len(),
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "assets reloaded"
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use fe_asset::manifest::AssetKind;
    use fe_asset::map::MapSettings;
    use fe_asset::material::{AlphaMode, MaterialTexture, TextureSlot};
    use fe_asset::mesh::{Aabb, Indices, MeshSubmesh};
    use fe_asset::scene::SceneNode;
    use fe_asset::texture::PixelFormat;
    use fe_io::{AssetSource, Cooked};

    use super::*;

    /// Cooked assets in memory that a test can replace (a new cook).
    #[derive(Default)]
    struct Source(Mutex<HashMap<Guid, (AssetKind, Vec<u8>)>>);

    impl Source {
        fn put(&self, guid: Guid, kind: AssetKind, bytes: Vec<u8>) {
            self.0.lock().unwrap().insert(guid, (kind, bytes));
        }
    }

    impl AssetSource for Source {
        fn load(&self, guid: Guid) -> Result<Cooked, IoError> {
            let (kind, bytes) = self
                .0
                .lock()
                .unwrap()
                .get(&guid)
                .cloned()
                .ok_or_else(|| IoError::NotFound(guid.to_string()))?;
            Ok(Cooked {
                kind,
                bytes,
                origin: guid.to_string(),
            })
        }
    }

    fn g(n: u128) -> Guid {
        Guid::from_u128(n)
    }

    const SCENE: u128 = 1;
    const MESH: u128 = 10;
    const MATERIAL: u128 = 20;
    const TEXTURE: u128 = 30;

    fn texture(source: &Source, pixel: u8) {
        let t = TextureAsset {
            guid: g(TEXTURE),
            name: "t".into(),
            format: PixelFormat::Rgba8,
            width: 1,
            height: 1,
            mips: vec![vec![pixel; 4]],
            virtual_texture: None,
            roughness: None,
        };
        source.put(
            g(TEXTURE),
            AssetKind::Texture,
            fe_asset::texture::encode(&t),
        );
    }

    fn material(source: &Source, base_color: [f32; 4]) {
        material_as(source, MATERIAL, base_color);
    }

    fn material_as(source: &Source, guid: u128, base_color: [f32; 4]) {
        let m = MaterialAsset {
            guid: g(guid),
            name: "m".into(),
            base_color,
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            shading: fe_asset::material::ShadingModel::Standard,
            coat: 0.0,
            coat_roughness: 0.1,
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            composed: None,
            textures: vec![MaterialTexture {
                slot: TextureSlot::BaseColor,
                texture: g(TEXTURE),
                uv: 0,
            }],
        };
        source.put(g(guid), AssetKind::Material, fe_asset::material::encode(&m));
    }

    fn mesh(source: &Source, size: f32) {
        let positions = vec![[0.0, 0.0, 0.0], [size, 0.0, 0.0], [0.0, size, 0.0]];
        let bounds = Aabb::of(positions.iter().copied()).unwrap();
        let m = MeshAsset {
            guid: g(MESH),
            name: "mesh".into(),
            bounds,
            vertex_count: 3,
            positions,
            normals: vec![[0.0, 0.0, 1.0]; 3],
            tangents: None,
            uv0: None,
            uv1: None,
            colors: None,
            indices: Indices::U16(vec![0, 1, 2]),
            submeshes: vec![MeshSubmesh {
                slot: "s".into(),
                material: g(MATERIAL),
                first_index: 0,
                index_count: 3,
                bounds,
            }],
            virtual_geometry: None,
        };
        source.put(g(MESH), AssetKind::Mesh, fe_asset::mesh::encode(&m));
    }

    fn scene_asset(source: &Source, nodes: usize) {
        let node = |i: usize| SceneNode {
            name: format!("n{i}"),
            parent: None,
            translation: [i as f32, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            world: Mat4::from_translation(Vec3::new(i as f32, 0.0, 0.0)).to_cols_array_2d(),
            mesh: Some(g(MESH)),
            bounds: None,
        };
        let s = SceneAsset {
            guid: g(SCENE),
            name: "scene".into(),
            nodes: (0..nodes).map(node).collect(),
            bounds: None,
        };
        source.put(g(SCENE), AssetKind::Scene, fe_asset::scene::encode(&s));
    }

    fn mesh_of(scene: &Scene, key: u64) -> u32 {
        let slot = scene.slot_of(key).expect("instance");
        scene.slot(slot as usize).mesh
    }

    #[test]
    fn edited_placements_move_in_place_and_change_scene_by_index() {
        let source = Arc::new(Source::default());
        texture(&source, 10);
        material(&source, [1.0; 4]);
        mesh(&source, 1.0);
        scene_asset(&source, 2);
        let jobs = Arc::new(fe_core::jobs::JobSystem::new(2));
        let loader = AssetLoader::new(Arc::clone(&source) as Arc<dyn AssetSource>, jobs);
        let at = |scene: u128, x: f32, scale: f32| ScenePlacement {
            scene: g(scene),
            translation: [x, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale,
            materials: Vec::new(),
        };
        let map = MapAsset {
            guid: g(100),
            name: "map".into(),
            settings: MapSettings {
                clear_color: [0.0; 3],
                instance_field: None,
                scenes: vec![at(SCENE, 0.0, 1.0)],
                lighting: Default::default(),
            },
        };
        let mut scene = Scene::new();
        let (mut placement, _) = Placement::place(&loader, &map, &mut scene).expect("place");
        let keys = placement.scene_keys();
        let x_of = |scene: &Scene, key: u64| {
            let slot = scene.slot_of(key).expect("instance");
            scene.slot(slot as usize).transform[0][3]
        };

        // Moved and scaled: the same instances, the nodes' offsets scaled too.
        placement
            .update(&loader, &mut scene, &[at(SCENE, 5.0, 2.0)])
            .expect("move");
        assert_eq!(placement.scene_keys(), keys);
        assert_eq!(x_of(&scene, keys[0][0]), 5.0);
        assert_eq!(x_of(&scene, keys[0][1]), 7.0);
        assert_eq!(scene.len(), 2);

        // A mesh reloaded, then a move keeps the new mesh.
        mesh(&source, 2.0);
        placement.reload(&loader, &mut scene, &[g(MESH)]);
        let reloaded = mesh_of(&scene, keys[0][0]);
        placement
            .update(&loader, &mut scene, &[at(SCENE, 1.0, 1.0)])
            .expect("move");
        assert_eq!(mesh_of(&scene, keys[0][0]), reloaded);

        // A second placement of the same scene, then gone again.
        placement
            .update(
                &loader,
                &mut scene,
                &[at(SCENE, 1.0, 1.0), at(SCENE, 9.0, 1.0)],
            )
            .expect("add");
        assert_eq!(scene.len(), 4);
        let second = placement.scene_keys()[1].clone();
        assert_eq!(x_of(&scene, second[0]), 9.0);
        placement
            .update(&loader, &mut scene, &[at(SCENE, 1.0, 1.0)])
            .expect("remove");
        assert_eq!(scene.len(), 2);
        assert!(scene.slot_of(second[0]).is_none());

        // Removed, then restored: placed again from the scene kept loaded, even when the
        // loader can no longer give it.
        placement.update(&loader, &mut scene, &[]).expect("empty");
        assert_eq!(scene.len(), 0);
        loader.evict(g(SCENE));
        source.0.lock().unwrap().remove(&g(SCENE));
        placement
            .update(&loader, &mut scene, &[at(SCENE, 1.0, 1.0)])
            .expect("restore");
        assert_eq!(scene.len(), 2);
        let keys = placement.scene_keys();

        // A scene that does not load: an error, and the scene as it was.
        assert!(
            placement
                .update(
                    &loader,
                    &mut scene,
                    &[at(SCENE, 1.0, 1.0), at(999, 0.0, 1.0)]
                )
                .is_err()
        );
        assert_eq!(scene.len(), 2);
        assert_eq!(placement.scene_keys(), keys);
    }

    /// A placement's material overrides (D-031) remap every instance it places, follow edits
    /// of the placement, and survive its scene's reload.
    #[test]
    fn placements_override_materials_on_every_instance() {
        const OTHER: u128 = 21;
        let source = Arc::new(Source::default());
        texture(&source, 10);
        material(&source, [1.0; 4]);
        material_as(&source, OTHER, [1.0, 0.0, 0.0, 1.0]);
        mesh(&source, 1.0);
        scene_asset(&source, 2);
        let jobs = Arc::new(fe_core::jobs::JobSystem::new(2));
        let loader = AssetLoader::new(Arc::clone(&source) as Arc<dyn AssetSource>, jobs);
        let at = |materials: Vec<(Guid, Guid)>| ScenePlacement {
            scene: g(SCENE),
            translation: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: 1.0,
            materials,
        };
        let overridden = vec![(g(MATERIAL), g(OTHER))];
        let map = MapAsset {
            guid: g(100),
            name: "map".into(),
            settings: MapSettings {
                clear_color: [0.0; 3],
                instance_field: None,
                scenes: vec![at(overridden.clone())],
                lighting: Default::default(),
            },
        };
        let mut scene = Scene::new();
        let (mut placement, placed) = Placement::place(&loader, &map, &mut scene).expect("place");
        assert_eq!(placed.materials, 2, "the override's material is added");
        let own = placement.added.materials[&g(MATERIAL)];
        let other = placement.added.materials[&g(OTHER)];
        let keys = placement.scene_keys();
        let remaps = |scene: &Scene, keys: &[u64]| -> Vec<Vec<(MaterialId, MaterialId)>> {
            keys.iter().map(|&k| scene.instance_materials(k)).collect()
        };
        assert_eq!(remaps(&scene, &keys[0]), vec![vec![(own, other)]; 2]);
        assert!(
            placement.uses(g(OTHER)),
            "hot reload follows the override's material"
        );

        // Edited away and back: the same instances.
        placement
            .update(&loader, &mut scene, &[at(Vec::new())])
            .expect("no overrides");
        assert_eq!(placement.scene_keys(), keys);
        assert_eq!(remaps(&scene, &keys[0]), vec![Vec::new(); 2]);
        placement
            .update(&loader, &mut scene, &[at(overridden.clone())])
            .expect("overrides");
        assert_eq!(remaps(&scene, &keys[0]), vec![vec![(own, other)]; 2]);

        // The scene reloaded with another node: its new instances are overridden too.
        scene_asset(&source, 3);
        placement.reload(&loader, &mut scene, &[g(SCENE)]);
        let keys = placement.scene_keys();
        assert_eq!(remaps(&scene, &keys[0]), vec![vec![(own, other)]; 3]);

        // An override of a material the scene does not use changes nothing (its replacement
        // is not even loaded); a replacement that does not load is an error.
        placement
            .update(&loader, &mut scene, &[at(vec![(g(999), g(998))])])
            .expect("unused");
        assert_eq!(remaps(&scene, &keys[0]), vec![Vec::new(); 3]);
        assert!(
            placement
                .update(&loader, &mut scene, &[at(vec![(g(MATERIAL), g(998))])])
                .is_err()
        );
    }

    #[test]
    fn enclosing_spheres_hold_every_sphere_and_no_more() {
        assert!(enclosing(&[]).is_none());
        let floor = Sphere::new(Vec3::new(0.0, -0.1, 0.0), 5.0);
        let prop = Sphere::new(Vec3::new(1.6, 1.5, 0.0), 0.7);
        let s = enclosing(&[floor, prop]).expect("bounds");
        for inner in [floor, prop] {
            assert!(inner.center.distance(s.center) + inner.radius <= s.radius + 1e-5);
        }
        // The bounding box's sphere would be ~8.7; this is barely larger than the floor's.
        assert!(s.radius < 5.5, "{}", s.radius);
    }

    #[test]
    fn changed_assets_are_swapped_into_the_scene() {
        let source = Arc::new(Source::default());
        texture(&source, 10);
        material(&source, [1.0; 4]);
        mesh(&source, 1.0);
        scene_asset(&source, 2);
        let jobs = Arc::new(fe_core::jobs::JobSystem::new(2));
        let loader = AssetLoader::new(Arc::clone(&source) as Arc<dyn AssetSource>, jobs);
        let map = MapAsset {
            guid: g(100),
            name: "map".into(),
            settings: MapSettings {
                clear_color: [0.0; 3],
                instance_field: None,
                scenes: vec![ScenePlacement {
                    scene: g(SCENE),
                    translation: [0.0; 3],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    materials: Vec::new(),
                }],
                lighting: Default::default(),
            },
        };
        let mut scene = Scene::new();
        let (mut placement, placed) = Placement::place(&loader, &map, &mut scene).expect("place");
        assert_eq!(
            (
                placed.instances,
                placed.meshes,
                placed.materials,
                placed.textures
            ),
            (2, 1, 1, 1)
        );
        let textures = scene.texture_count();
        let material_id = placement.added.materials[&g(MATERIAL)];
        let first_mesh = mesh_of(&scene, PLACED_KEY_BASE);

        // Unrelated GUIDs are ignored.
        assert!(placement.reload(&loader, &mut scene, &[g(999)]).is_empty());

        // A material edit replaces it in place.
        material(&source, [1.0, 0.0, 0.0, 1.0]);
        let r = placement.reload(&loader, &mut scene, &[g(MATERIAL)]);
        assert_eq!((r.materials, r.meshes, r.textures), (1, 0, 0));
        assert_eq!(
            scene.materials().0[material_id.0 as usize].base_color,
            [1.0, 0.0, 0.0, 1.0]
        );
        assert_eq!(
            mesh_of(&scene, PLACED_KEY_BASE),
            first_mesh,
            "meshes untouched"
        );

        // A texture edit uploads it again and points its material at the new one.
        texture(&source, 200);
        let r = placement.reload(&loader, &mut scene, &[g(TEXTURE)]);
        assert_eq!(
            (r.textures, r.materials),
            (1, 0),
            "the material itself did not change"
        );
        assert_eq!(scene.texture_count(), textures + 1);
        let new_texture = placement.added.textures[&g(TEXTURE)];
        let material = &scene.materials().0[material_id.0 as usize];
        assert!(material.textures.iter().any(|(_, t)| *t == new_texture));

        // A mesh edit uploads it again and moves both instances.
        mesh(&source, 2.0);
        let r = placement.reload(&loader, &mut scene, &[g(MESH)]);
        assert_eq!(r.meshes, 1);
        let second_mesh = mesh_of(&scene, PLACED_KEY_BASE);
        assert_ne!(second_mesh, first_mesh);
        assert_eq!(mesh_of(&scene, PLACED_KEY_BASE + 1), second_mesh);
        assert!(
            scene
                .mesh_bounds(MeshId(second_mesh))
                .expect("bounds")
                .radius
                > 1.0
        );

        // A scene edit places its nodes again: three now, the old instances gone.
        scene_asset(&source, 3);
        let before = scene.len();
        let r = placement.reload(&loader, &mut scene, &[g(SCENE)]);
        assert_eq!(r.scenes, 1);
        assert_eq!(scene.len(), before + 1);
        assert!(
            scene.slot_of(PLACED_KEY_BASE).is_none(),
            "old instances removed"
        );

        // A broken asset keeps its previous version.
        source.put(g(MATERIAL), AssetKind::Material, b"garbage".to_vec());
        let r = placement.reload(&loader, &mut scene, &[g(MATERIAL)]);
        assert_eq!(r.failed.len(), 1);
        assert_eq!(
            scene.materials().0[material_id.0 as usize].base_color,
            [1.0, 0.0, 0.0, 1.0]
        );
    }

    /// A material whose stack composes at runtime: `size` texels across, program `words`,
    /// reading [`TEXTURE`].
    fn composed_material(source: &Source, size: u32, words: Vec<u32>) {
        use fe_asset::material::{ComposeRead, ComposeTexture, ComposedStack};
        let m = MaterialAsset {
            guid: g(MATERIAL),
            name: "m".into(),
            base_color: [1.0; 4],
            metallic: 1.0,
            roughness: 1.0,
            emissive: [1.0; 3],
            shading: fe_asset::material::ShadingModel::Standard,
            coat: 0.0,
            coat_roughness: 0.1,
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            composed: Some(ComposedStack {
                size,
                words,
                textures: vec![ComposeTexture {
                    texture: g(TEXTURE),
                    read: ComposeRead::Rgba,
                }],
            }),
            textures: Vec::new(),
        };
        source.put(
            g(MATERIAL),
            AssetKind::Material,
            fe_asset::material::encode(&m),
        );
    }

    #[test]
    fn composed_materials_add_stacks_and_edits_change_their_programs() {
        use fe_asset::material::ComposeRead;
        let source = Arc::new(Source::default());
        texture(&source, 10);
        composed_material(&source, 512, vec![3, 0, 0, 1]);
        mesh(&source, 1.0);
        scene_asset(&source, 1);
        let jobs = Arc::new(fe_core::jobs::JobSystem::new(2));
        let loader = AssetLoader::new(Arc::clone(&source) as Arc<dyn AssetSource>, jobs);
        let map = MapAsset {
            guid: g(100),
            name: "map".into(),
            settings: MapSettings {
                clear_color: [0.0; 3],
                instance_field: None,
                scenes: vec![ScenePlacement {
                    scene: g(SCENE),
                    translation: [0.0; 3],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    materials: Vec::new(),
                }],
                lighting: Default::default(),
            },
        };
        let mut scene = Scene::new();
        let (mut placement, placed) = Placement::place(&loader, &map, &mut scene).expect("place");
        assert_eq!((placed.materials, placed.textures), (1, 1));
        // The source (regular) and the stack's four layers.
        assert_eq!(scene.texture_count(), 5);
        let source_id = placement.added.compose_sources[&g(TEXTURE)];
        let programs = scene.take_compose_programs();
        assert_eq!(programs.len(), 1);
        let (stack, program) = &programs[0];
        assert_eq!(program.words, [3, 0, 0, 1]);
        assert_eq!(program.textures, [(source_id, ComposeRead::Rgba)]);
        let material_id = placement.added.materials[&g(MATERIAL)];
        let material = scene.materials().0[material_id.0 as usize].clone();
        assert_eq!(
            material.textures.len(),
            5,
            "the stack's layers in its slots"
        );
        assert!(material.textures.iter().all(|(_, t)| t.0 >= 1));

        // An edit of the same size changes the program in place: same stack, same textures.
        composed_material(&source, 512, vec![3, 0, 0, 1, 7]);
        let r = placement.reload(&loader, &mut scene, &[g(MATERIAL)]);
        assert_eq!(r.materials, 1);
        assert_eq!(scene.texture_count(), 5);
        let programs = scene.take_compose_programs();
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0].0, *stack);
        assert_eq!(programs[0].1.words, [3, 0, 0, 1, 7]);
        assert_eq!(
            scene.materials().0[material_id.0 as usize].textures,
            material.textures
        );

        // A source texture edit adds it again; the stack reads the new one.
        texture(&source, 200);
        let r = placement.reload(&loader, &mut scene, &[g(TEXTURE)]);
        assert_eq!(r.textures, 1);
        assert_eq!(scene.texture_count(), 6);
        let programs = scene.take_compose_programs();
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0].1.textures[0].0, TextureId(5));

        // Another size makes another stack.
        composed_material(&source, 1024, vec![3, 0, 0, 1]);
        placement.reload(&loader, &mut scene, &[g(MATERIAL)]);
        assert_eq!(scene.texture_count(), 10);
        let programs = scene.take_compose_programs();
        assert_ne!(programs[0].0, *stack);
        assert_ne!(
            scene.materials().0[material_id.0 as usize].textures,
            material.textures
        );
    }
}
