//! The scene the renderer draws (CPU side, backend-neutral): meshes, materials and textures,
//! instances keyed by caller-chosen ids, the camera, and the background.
//!
//! Every change is queued for the GPU scene, which uploads only what changed: dirty instance
//! slots (delta upload), new meshes and textures, and the material table when it changed. So
//! per-frame CPU cost follows the number of changes, not the size of the scene.

use crate::lighting::{LocalLight, Sun};
use std::collections::HashMap;

use fe_math::{Affine3A, Camera, Quat, Sphere, SplitMix64, Vec3};

use fe_asset::texture::TextureAsset;

use crate::mesh::{
    BuiltinMesh, ComposeProgramData, MaterialData, MaterialId, MaterialParam, MeshData, MeshId,
    NewTexture, PageSourceRef, TextureData, TextureId, builtin_meshes,
};
use crate::types::{
    GpuInstance, INSTANCE_ALIVE, INSTANCE_HOVERED, INSTANCE_SELECTED, InstanceUpdate,
};

/// A composed stack ([`Scene::add_composed_stack`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComposedId(pub u64);

/// A composed stack and its layers' virtual textures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComposedStack {
    pub id: ComposedId,
    pub base_color: TextureId,
    /// Occlusion in R, roughness in G, metallic in B (glTF's packing).
    pub orm: TextureId,
    /// A normal map (XY mapped to 0 to 1).
    pub normal: TextureId,
    pub emissive: TextureId,
}

impl ComposedStack {
    /// Its textures in a material's slots (factors stay as the material sets them: white and
    /// one take the composed values as they are).
    pub fn textures(&self) -> Vec<(fe_asset::material::TextureSlot, TextureId)> {
        use fe_asset::material::TextureSlot;
        vec![
            (TextureSlot::BaseColor, self.base_color),
            (TextureSlot::MetallicRoughness, self.orm),
            (TextureSlot::Occlusion, self.orm),
            (TextureSlot::Normal, self.normal),
            (TextureSlot::Emissive, self.emissive),
        ]
    }
}

/// One instance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InstanceDesc {
    pub mesh: MeshId,
    pub transform: Affine3A,
    /// Linear RGB.
    pub color: [f32; 3],
}

/// The renderer's scene.
#[derive(Debug, Clone)]
pub struct Scene {
    /// GPU layout of every slot (empty slots are zeroed).
    slots: Vec<GpuInstance>,
    keys: HashMap<u64, u32>,
    /// The key of each slot (meaningless for free slots).
    slot_keys: Vec<u64>,
    /// Instances with [`INSTANCE_SELECTED`], and with [`INSTANCE_HOVERED`].
    selected: u32,
    hovered: u32,
    free: Vec<u32>,
    /// Dirty slots in the order they changed (deduplicated by `dirty_mark`).
    dirty: Vec<u32>,
    dirty_next: usize,
    dirty_mark: Vec<bool>,
    mesh_bounds: Vec<Sphere>,
    /// Object-space boxes (min, max) of each mesh's vertices (a virtual mesh's proxy).
    mesh_boxes: Vec<(Vec3, Vec3)>,
    /// Live instances per mesh (the GPU scene sizes each draw's visible list by it).
    mesh_instances: Vec<u32>,
    /// Draws (submeshes) per mesh.
    mesh_draws: Vec<u32>,
    /// Triangles of each mesh at full detail (a virtual mesh's source triangles).
    mesh_triangles: Vec<u64>,
    /// Meshes and textures added but not yet taken by the GPU scene.
    new_meshes: Vec<MeshData>,
    new_textures: Vec<NewTexture>,
    texture_count: u32,
    /// Composed stacks' programs set but not yet taken by the GPU scene (the latest of each).
    new_programs: Vec<(u64, ComposeProgramData)>,
    /// Virtual texture stacks made so far (their keys).
    stack_count: u64,
    /// Every material as it renders: an instance's parent with its overrides applied.
    materials: Vec<MaterialData>,
    /// Per material: its parent and overrides if it is an instance (D-031).
    material_instances: Vec<Option<(MaterialId, Vec<MaterialParam>)>>,
    /// Per material: the [`Scene::materials`] version that last changed it, so the GPU scene
    /// rebuilds only those.
    material_stamps: Vec<u64>,
    /// Bumped on every material change (and new material remap).
    materials_version: u64,
    /// Every distinct material remap instances use ([`Scene::set_instance_materials`]), their
    /// `(from, to)` pairs back to back; each list's first pair.
    remap_pairs: Vec<[u32; 2]>,
    remap_lists: HashMap<Vec<[u32; 2]>, u32>,
    pub camera: Camera,
    /// This frame's debug lines ([`crate::debug`]); the game loop empties it before each
    /// `present`.
    pub debug: crate::debug::DebugDraw,
    /// Linear RGB behind everything, as displayed (not exposed), without an atmosphere.
    pub background: [f32; 3],
    /// The directional light (M6.1, [`crate::lighting`]).
    pub sun: Sun,
    /// Uniform sky luminance in nits (lights every surface from the whole hemisphere, without
    /// occlusion until GI), without an atmosphere.
    pub sky: [f32; 3],
    /// A physically based atmosphere (M6.7): the sky behind everything and lighting the scene
    /// (replacing `background` and `sky`), the sun's light through it, aerial perspective. The
    /// sun's illuminance is then what reaches the top of the atmosphere.
    pub atmosphere: Option<crate::atmosphere::Atmosphere>,
    /// Exponential height fog (M6.7), with or without an atmosphere.
    pub fog: Option<crate::atmosphere::HeightFog>,
    /// Auto exposure (M6.8): the renderer measures the scene and adapts its exposure, starting
    /// from `exposure`, which it otherwise uses as it is.
    pub auto_exposure: Option<crate::exposure::AutoExposure>,
    /// A name for the frames being drawn (M6.9; perf reports break GPU timings down by it, e.g.
    /// a scripted camera's shots).
    pub frame_label: Option<&'static str>,
    /// Point and spot lights.
    pub lights: Vec<LocalLight>,
    /// The camera exposure multiplier ([`crate::lighting::exposure_from_ev100`]).
    pub exposure: f32,
    active: bool,
}

impl Default for Scene {
    fn default() -> Self {
        Scene::new()
    }
}

/// Row-major 3×4 of an affine transform.
fn rows(t: &Affine3A) -> [[f32; 4]; 3] {
    let (m, p) = (t.matrix3, t.translation);
    [
        [m.x_axis.x, m.y_axis.x, m.z_axis.x, p.x],
        [m.x_axis.y, m.y_axis.y, m.z_axis.y, p.y],
        [m.x_axis.z, m.y_axis.z, m.z_axis.z, p.z],
    ]
}

impl Scene {
    /// An empty scene with the built-in meshes ([`BuiltinMesh`]) and the default material.
    pub fn new() -> Scene {
        let mut scene = Scene {
            slots: Vec::new(),
            keys: HashMap::new(),
            slot_keys: Vec::new(),
            selected: 0,
            hovered: 0,
            free: Vec::new(),
            dirty: Vec::new(),
            dirty_next: 0,
            dirty_mark: Vec::new(),
            mesh_bounds: Vec::new(),
            mesh_boxes: Vec::new(),
            mesh_instances: Vec::new(),
            mesh_draws: Vec::new(),
            mesh_triangles: Vec::new(),
            new_meshes: Vec::new(),
            new_textures: Vec::new(),
            new_programs: Vec::new(),
            texture_count: 0,
            stack_count: 0,
            materials: vec![MaterialData::default_material()],
            material_instances: vec![None],
            material_stamps: vec![1],
            materials_version: 1,
            remap_pairs: Vec::new(),
            remap_lists: HashMap::new(),
            camera: Camera::default(),
            debug: crate::debug::DebugDraw::new(),
            background: [0.0; 3],
            sun: Sun::default(),
            sky: [crate::lighting::default_sky_nits(); 3],
            atmosphere: None,
            fog: None,
            auto_exposure: None,
            frame_label: None,
            lights: Vec::new(),
            exposure: crate::lighting::default_exposure(),
            active: false,
        };
        for mesh in builtin_meshes() {
            scene.add_mesh(mesh);
        }
        scene
    }

    /// Adds a mesh; its submeshes' materials must exist ([`Scene::add_material`]). Uploaded
    /// by the GPU scene before the next frame that draws.
    pub fn add_mesh(&mut self, mesh: MeshData) -> MeshId {
        let id = MeshId(self.mesh_bounds.len() as u32);
        self.mesh_bounds.push(mesh.bounds);
        // The vertices' box; a mesh with none (a virtual mesh without a proxy) gets its
        // sphere's.
        let mesh_box = mesh
            .vertices
            .iter()
            .map(|v| Vec3::from_array(v.position))
            .fold(None, |b: Option<(Vec3, Vec3)>, p| {
                Some(b.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))))
            })
            .unwrap_or_else(|| {
                let r = Vec3::splat(mesh.bounds.radius);
                (mesh.bounds.center - r, mesh.bounds.center + r)
            });
        self.mesh_boxes.push(mesh_box);
        self.mesh_instances.push(0);
        self.mesh_draws.push(mesh.submeshes.len() as u32);
        self.mesh_triangles.push(
            mesh.virtual_geometry
                .as_ref()
                .map_or(mesh.indices.len() as u64 / 3, |v| v.source_triangles),
        );
        self.new_meshes.push(mesh);
        id
    }

    /// Adds a material. Texture references must exist ([`Scene::add_texture`]).
    pub fn add_material(&mut self, material: MaterialData) -> MaterialId {
        self.push_material(material, None)
    }

    /// Adds an instance of material `parent` (D-031): it renders as its parent until
    /// [`Scene::set_material_param`] overrides a value, and follows its parent's other changes.
    /// An instance of an instance becomes another instance of the same parent, with the same
    /// overrides. Instances cost a row and a parameter block in the material table: no shader,
    /// pipeline or per-frame work. `None` if `parent` does not exist.
    pub fn add_material_instance(&mut self, parent: MaterialId) -> Option<MaterialId> {
        let material = self.materials.get(parent.0 as usize)?.clone();
        let instance = match &self.material_instances[parent.0 as usize] {
            Some((root, overrides)) => (*root, overrides.clone()),
            None => (parent, Vec::new()),
        };
        Some(self.push_material(material, Some(instance)))
    }

    fn push_material(
        &mut self,
        material: MaterialData,
        instance: Option<(MaterialId, Vec<MaterialParam>)>,
    ) -> MaterialId {
        self.materials_version += 1;
        self.materials.push(material);
        self.material_instances.push(instance);
        self.material_stamps.push(self.materials_version);
        MaterialId((self.materials.len() - 1) as u32)
    }

    /// Replaces material `id` (hot reload): every mesh using it follows, and so do its
    /// instances (their overrides kept). An instance given new data this way stops being an
    /// instance. Texture references must exist. `false` if there is no such material.
    pub fn set_material(&mut self, id: MaterialId, material: MaterialData) -> bool {
        let Some(slot) = self.materials.get_mut(id.0 as usize) else {
            return false;
        };
        *slot = material;
        self.material_instances[id.0 as usize] = None;
        self.material_changed(id);
        true
    }

    /// Sets one parameter of material `id`. On an instance it is an override (replacing an
    /// earlier override of the same parameter); on any other material it changes the material
    /// and every instance that does not override it. `false` if there is no such material.
    pub fn set_material_param(&mut self, id: MaterialId, param: MaterialParam) -> bool {
        let Some(material) = self.materials.get_mut(id.0 as usize) else {
            return false;
        };
        param.apply(material);
        if let Some((_, overrides)) = &mut self.material_instances[id.0 as usize] {
            overrides.retain(|p| !p.same_param(&param));
            overrides.push(param);
            self.materials_version += 1;
            self.material_stamps[id.0 as usize] = self.materials_version;
        } else {
            self.material_changed(id);
        }
        true
    }

    /// The parent of material `id` if it is an instance.
    pub fn material_parent(&self, id: MaterialId) -> Option<MaterialId> {
        self.material_instances
            .get(id.0 as usize)?
            .as_ref()
            .map(|(parent, _)| *parent)
    }

    /// Stamps material `id` and re-applies its instances' overrides on its new values.
    fn material_changed(&mut self, id: MaterialId) {
        self.materials_version += 1;
        let version = self.materials_version;
        self.material_stamps[id.0 as usize] = version;
        let parent = self.materials[id.0 as usize].clone();
        for (i, instance) in self.material_instances.iter().enumerate() {
            if let Some((p, overrides)) = instance
                && *p == id
            {
                let mut material = parent.clone();
                for o in overrides {
                    o.apply(&mut material);
                }
                self.materials[i] = material;
                self.material_stamps[i] = version;
            }
        }
    }

    /// Adds a cooked texture (uploaded with all its mips by the GPU scene). A virtual texture
    /// added this way draws its mip tail only; see [`Scene::add_virtual_texture`].
    pub fn add_texture(&mut self, texture: TextureAsset) -> TextureId {
        self.add_texture_data(TextureData {
            asset: texture,
            tiles: None,
            stack: None,
        })
    }

    /// Adds a virtual texture whose tiles come from `tiles` (M5.2; a regular texture ignores
    /// it).
    pub fn add_virtual_texture(
        &mut self,
        texture: TextureAsset,
        tiles: PageSourceRef,
    ) -> TextureId {
        self.add_texture_data(TextureData {
            asset: texture,
            tiles: Some(tiles),
            stack: None,
        })
    }

    /// Adds virtual textures that stream as one stack (M5.5): those of the same size share one
    /// page table, and feedback asks once per tile for all of them (a material's base color,
    /// normal and roughness, say). Their ids, in order.
    pub fn add_virtual_stack(
        &mut self,
        textures: Vec<(TextureAsset, PageSourceRef)>,
    ) -> Vec<TextureId> {
        self.stack_count += 1;
        let key = self.stack_count;
        textures
            .into_iter()
            .map(|(asset, tiles)| {
                self.add_texture_data(TextureData {
                    asset,
                    tiles: Some(tiles),
                    stack: Some(key),
                })
            })
            .collect()
    }

    /// Adds a composed stack `size` texels across (a power of two): a material layer stack
    /// whose tiles the GPU composes as views need them, from `program` (D-031 slice 4). Use
    /// its textures in a material ([`ComposedStack::textures`]).
    pub fn add_composed_stack(&mut self, size: u32, program: ComposeProgramData) -> ComposedStack {
        self.stack_count += 1;
        let stack = self.stack_count;
        let mut layer = |layer| {
            let id = TextureId(self.texture_count);
            self.texture_count += 1;
            self.new_textures
                .push(NewTexture::Composed { stack, layer, size });
            id
        };
        let textures = ComposedStack {
            id: ComposedId(stack),
            base_color: layer(0),
            orm: layer(1),
            normal: layer(2),
            emissive: layer(3),
        };
        self.set_compose_program(textures.id, program);
        textures
    }

    /// Changes a composed stack's program (a live edit): the GPU recomposes its tail at once
    /// and its tiles as views ask for them, showing the old ones until then.
    pub fn set_compose_program(&mut self, id: ComposedId, program: ComposeProgramData) {
        self.new_programs.retain(|(key, _)| *key != id.0);
        self.new_programs.push((id.0, program));
    }

    /// Composed stacks' programs set since the last call (the GPU scene takes them after
    /// [`Scene::take_new_textures`]).
    pub fn take_compose_programs(&mut self) -> Vec<(u64, ComposeProgramData)> {
        std::mem::take(&mut self.new_programs)
    }

    fn add_texture_data(&mut self, data: TextureData) -> TextureId {
        let id = TextureId(self.texture_count);
        self.texture_count += 1;
        self.new_textures.push(NewTexture::Cooked(data));
        id
    }

    /// Meshes added since the last call, in [`MeshId`] order (the GPU scene uploads them).
    pub fn take_new_meshes(&mut self) -> Vec<MeshData> {
        std::mem::take(&mut self.new_meshes)
    }

    /// Textures added since the last call, in [`TextureId`] order.
    pub fn take_new_textures(&mut self) -> Vec<NewTexture> {
        std::mem::take(&mut self.new_textures)
    }

    /// Every material, in [`MaterialId`] order, and a version that changes with them.
    pub fn materials(&self) -> (&[MaterialData], u64) {
        (&self.materials, self.materials_version)
    }

    /// Per material, in [`MaterialId`] order: the [`Scene::materials`] version that last
    /// changed it.
    pub fn material_stamps(&self) -> &[u64] {
        &self.material_stamps
    }

    /// Every material remap's `(from, to)` pairs, back to back (an instance's
    /// [`GpuInstance::materials`] indexes them); they change with the [`Scene::materials`]
    /// version.
    pub fn material_remaps(&self) -> &[[u32; 2]] {
        &self.remap_pairs
    }

    /// Instance `key` renders its mesh's submeshes of each pair's first material with the
    /// second instead (D-031: a placement's material overrides); an empty list renders the
    /// mesh's own. Setting the instance again keeps its remap. `false` if there is no such
    /// instance.
    ///
    /// Remaps are shared by every instance with the same pairs and kept for the scene's
    /// lifetime (they are a few bytes each).
    ///
    /// # Panics
    /// If a material was not added to this scene.
    pub fn set_instance_materials(&mut self, key: u64, remap: &[(MaterialId, MaterialId)]) -> bool {
        let Some(&slot) = self.keys.get(&key) else {
            return false;
        };
        let mut pairs: Vec<[u32; 2]> = Vec::with_capacity(remap.len());
        for &(from, to) in remap {
            assert!(
                (from.0 as usize) < self.materials.len() && (to.0 as usize) < self.materials.len(),
                "remap of unknown material {from:?} -> {to:?}"
            );
            // The last pair for a material wins.
            pairs.retain(|p| p[0] != from.0);
            if from != to {
                pairs.push([from.0, to.0]);
            }
        }
        pairs.sort_unstable();
        let (first, count) = if pairs.is_empty() {
            (0, 0)
        } else {
            let count = pairs.len() as u32;
            let first = match self.remap_lists.get(&pairs) {
                Some(&first) => first,
                None => {
                    let first = self.remap_pairs.len() as u32;
                    self.remap_pairs.extend_from_slice(&pairs);
                    self.remap_lists.insert(pairs, first);
                    self.materials_version += 1;
                    first
                }
            };
            (first, count)
        };
        let gpu = &mut self.slots[slot as usize];
        if (gpu.materials, gpu.material_count) != (first, count) {
            gpu.materials = first;
            gpu.material_count = count;
            self.mark(slot);
        }
        true
    }

    /// Instance `key`'s material remap, as [`Scene::set_instance_materials`] stored it (sorted,
    /// without pairs that change nothing); empty without one or without the instance.
    pub fn instance_materials(&self, key: u64) -> Vec<(MaterialId, MaterialId)> {
        let Some(gpu) = self.keys.get(&key).map(|&slot| &self.slots[slot as usize]) else {
            return Vec::new();
        };
        let first = gpu.materials as usize;
        self.remap_pairs[first..first + gpu.material_count as usize]
            .iter()
            .map(|p| (MaterialId(p[0]), MaterialId(p[1])))
            .collect()
    }

    /// Live instances of each mesh, in [`MeshId`] order.
    pub fn mesh_instances(&self) -> &[u32] {
        &self.mesh_instances
    }

    /// Bounds of mesh `mesh` (object space).
    pub fn mesh_bounds(&self, mesh: MeshId) -> Option<Sphere> {
        self.mesh_bounds.get(mesh.0 as usize).copied()
    }

    /// The box (min, max) of mesh `mesh`'s vertices in object space; for a virtual mesh, its
    /// proxy's.
    pub fn mesh_box(&self, mesh: MeshId) -> Option<(Vec3, Vec3)> {
        self.mesh_boxes.get(mesh.0 as usize).copied()
    }

    /// Triangles of each mesh at full detail (a virtual mesh's source triangles), in
    /// [`MeshId`] order.
    pub fn mesh_triangles(&self) -> &[u64] {
        &self.mesh_triangles
    }

    /// Draws (submeshes) of each mesh, in [`MeshId`] order.
    pub fn mesh_draws(&self) -> &[u32] {
        &self.mesh_draws
    }

    /// Whether the frame renders the 3D scene (set by the first instance or by
    /// [`Scene::activate`]); otherwise only the 2D overlay is drawn.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Renders the scene (background and camera) even while it has no instances.
    pub fn activate(&mut self) {
        self.active = true;
    }

    /// Live instances.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Slots in use or freed (the GPU buffer must hold this many).
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    pub fn mesh_count(&self) -> usize {
        self.mesh_bounds.len()
    }

    pub fn material_count(&self) -> usize {
        self.materials.len()
    }

    pub fn texture_count(&self) -> usize {
        self.texture_count as usize
    }

    /// The GPU form of slot `index` (zeroed if empty).
    pub fn slot(&self, index: usize) -> &GpuInstance {
        &self.slots[index]
    }

    /// The slot of `key`, if present.
    pub fn slot_of(&self, key: u64) -> Option<u32> {
        self.keys.get(&key).copied()
    }

    /// The key of the instance in `slot`, if the slot holds one.
    pub fn key_at(&self, slot: u32) -> Option<u64> {
        let gpu = self.slots.get(slot as usize)?;
        (gpu.flags & INSTANCE_ALIVE != 0).then(|| self.slot_keys[slot as usize])
    }

    /// Marks instance `key` selected or not (tools outline selected instances); `false` if
    /// there is no such instance. Setting the instance again keeps the mark.
    pub fn set_selected(&mut self, key: u64, selected: bool) -> bool {
        self.set_mark(key, INSTANCE_SELECTED, selected)
    }

    /// Marks instance `key` hovered or not (under a tool's cursor); as
    /// [`Scene::set_selected`].
    pub fn set_hovered(&mut self, key: u64, hovered: bool) -> bool {
        self.set_mark(key, INSTANCE_HOVERED, hovered)
    }

    fn set_mark(&mut self, key: u64, flag: u32, on: bool) -> bool {
        let Some(&slot) = self.keys.get(&key) else {
            return false;
        };
        let flags = &mut self.slots[slot as usize].flags;
        if (*flags & flag != 0) != on {
            *flags ^= flag;
            let count = if flag == INSTANCE_SELECTED {
                &mut self.selected
            } else {
                &mut self.hovered
            };
            if on {
                *count += 1;
            } else {
                *count -= 1;
            }
            self.mark(slot);
        }
        true
    }

    /// Whether instance `key` is selected.
    pub fn is_selected(&self, key: u64) -> bool {
        self.keys
            .get(&key)
            .is_some_and(|&slot| self.slots[slot as usize].flags & INSTANCE_SELECTED != 0)
    }

    /// Instances marked selected.
    pub fn selected_count(&self) -> u32 {
        self.selected
    }

    /// Instances marked hovered.
    pub fn hovered_count(&self) -> u32 {
        self.hovered
    }

    fn mark(&mut self, slot: u32) {
        if !self.dirty_mark[slot as usize] {
            self.dirty_mark[slot as usize] = true;
            self.dirty.push(slot);
        }
    }

    /// Adds or replaces the instance `key`. Setting an identical instance changes nothing.
    ///
    /// # Panics
    /// If `desc.mesh` was not added to this scene.
    pub fn set(&mut self, key: u64, desc: &InstanceDesc) {
        assert!(
            (desc.mesh.0 as usize) < self.mesh_bounds.len(),
            "instance of unknown mesh {:?}",
            desc.mesh
        );
        self.active = true;
        let bounds = self
            .mesh_bounds
            .get(desc.mesh.0 as usize)
            .copied()
            .unwrap_or_default()
            .transformed(&desc.transform);
        let (selected, materials, material_count) =
            self.keys.get(&key).map_or((0, 0, 0), |&slot| {
                let old = &self.slots[slot as usize];
                (
                    old.flags & (INSTANCE_SELECTED | INSTANCE_HOVERED),
                    old.materials,
                    old.material_count,
                )
            });
        let gpu = GpuInstance {
            transform: rows(&desc.transform),
            color: [desc.color[0], desc.color[1], desc.color[2], 1.0],
            bounds: bounds.to_array(),
            mesh: desc.mesh.0,
            flags: INSTANCE_ALIVE | selected,
            materials,
            material_count,
        };
        let slot = match self.keys.get(&key) {
            Some(&slot) => {
                let old = &self.slots[slot as usize];
                if *old == gpu {
                    return;
                }
                let old_mesh = old.mesh as usize;
                self.mesh_instances[old_mesh] -= 1;
                self.mesh_instances[desc.mesh.0 as usize] += 1;
                slot
            }
            None => {
                self.mesh_instances[desc.mesh.0 as usize] += 1;
                let slot = self.free.pop().unwrap_or_else(|| {
                    self.slots.push(GpuInstance::default());
                    self.slot_keys.push(0);
                    self.dirty_mark.push(false);
                    (self.slots.len() - 1) as u32
                });
                self.keys.insert(key, slot);
                self.slot_keys[slot as usize] = key;
                slot
            }
        };
        self.slots[slot as usize] = gpu;
        self.mark(slot);
    }

    /// Removes the instance `key`; `false` if there was none. Its slot is reused later.
    pub fn remove(&mut self, key: u64) -> bool {
        let Some(slot) = self.keys.remove(&key) else {
            return false;
        };
        let old = &self.slots[slot as usize];
        self.mesh_instances[old.mesh as usize] -= 1;
        if old.flags & INSTANCE_SELECTED != 0 {
            self.selected -= 1;
        }
        if old.flags & INSTANCE_HOVERED != 0 {
            self.hovered -= 1;
        }
        self.slots[slot as usize] = GpuInstance::default();
        self.free.push(slot);
        self.mark(slot);
        true
    }

    /// Changes not yet taken by [`Scene::take_updates`].
    pub fn pending_updates(&self) -> usize {
        self.dirty.len() - self.dirty_next
    }

    /// Appends up to `max` pending changes, oldest first, to `out` (the GPU scene uploads
    /// them). The rest stay pending.
    pub fn take_updates(&mut self, max: usize, out: &mut Vec<InstanceUpdate>) {
        let end = (self.dirty_next + max).min(self.dirty.len());
        for &slot in &self.dirty[self.dirty_next..end] {
            self.dirty_mark[slot as usize] = false;
            out.push(InstanceUpdate::new(slot, &self.slots[slot as usize]));
        }
        self.dirty_next = end;
        if self.dirty_next == self.dirty.len() {
            self.dirty.clear();
            self.dirty_next = 0;
        }
    }

    /// Marks every slot dirty (the GPU copy was lost, e.g. its buffer grew).
    pub fn mark_all_dirty(&mut self) {
        for slot in 0..self.slots.len() as u32 {
            self.mark(slot);
        }
    }
}

/// A procedural field of instances (maps' `instance_field`; until scene assets exist): `count`
/// instances of the built-in meshes, `spacing` metres apart on average, placed from `seed`
/// identically on every machine. Keys are `0..count`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InstanceField {
    pub count: u32,
    pub seed: u64,
    pub spacing: f32,
}

impl InstanceField {
    /// Side length of the square the field covers (constant density).
    pub fn extent(&self) -> f32 {
        self.spacing * (self.count as f32).sqrt()
    }

    /// Instance `i` of the field.
    pub fn instance(&self, i: u32) -> InstanceDesc {
        let mut rng = SplitMix64(self.seed ^ (u64::from(i).wrapping_mul(0x9E37_79B9_7F4A_7C15)));
        let half = self.extent() * 0.5;
        let position = Vec3::new(
            rng.range(-half, half),
            rng.range(0.0, self.spacing * 4.0),
            rng.range(-half, half),
        );
        let scale = rng.range(0.4, 1.6) * self.spacing * 0.35;
        let rotation = Quat::from_euler(
            fe_math::glam::EulerRot::YXZ,
            rng.range(0.0, std::f32::consts::TAU),
            rng.range(-0.5, 0.5),
            0.0,
        );
        let mesh = BuiltinMesh::ALL[rng.below(BuiltinMesh::ALL.len() as u32) as usize].id();
        let hue = rng.next_f32();
        InstanceDesc {
            mesh,
            transform: Affine3A::from_scale_rotation_translation(
                Vec3::splat(scale),
                rotation,
                position,
            ),
            color: pastel(hue),
        }
    }

    /// Adds the whole field to `scene`.
    pub fn populate(&self, scene: &mut Scene) {
        for i in 0..self.count {
            scene.set(u64::from(i), &self.instance(i));
        }
    }
}

/// A soft linear-RGB color from a hue in `[0, 1)`.
fn pastel(hue: f32) -> [f32; 3] {
    let channel = |offset: f32| {
        let x = ((hue + offset) * std::f32::consts::TAU).cos() * 0.5 + 0.5;
        0.15 + 0.65 * x * x
    };
    [channel(0.0), channel(1.0 / 3.0), channel(2.0 / 3.0)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn material_instances_override_their_parent_and_follow_the_rest() {
        use fe_asset::material::TextureSlot;
        let mut scene = Scene::new();
        let mut grey = MaterialData::default_material();
        grey.base_color = [0.5, 0.5, 0.5, 1.0];
        let parent = scene.add_material(grey.clone());
        let a = scene.add_material_instance(parent).unwrap();
        assert_eq!(scene.material_parent(a), Some(parent));
        assert_eq!(scene.material_parent(parent), None);
        assert_eq!(
            scene.materials().0[a.0 as usize],
            grey,
            "renders as its parent"
        );
        assert!(scene.add_material_instance(MaterialId(99)).is_none());

        // An override changes the instance and stamps only it.
        let before = scene.materials().1;
        assert!(scene.set_material_param(a, MaterialParam::Roughness(0.25)));
        assert!(scene.set_material_param(a, MaterialParam::Roughness(0.3)));
        let stamps = scene.material_stamps();
        assert!(stamps[a.0 as usize] > before);
        assert!(
            stamps[parent.0 as usize] <= before,
            "the parent did not change"
        );
        assert_eq!(scene.materials().0[a.0 as usize].roughness, 0.3);

        // The parent's other values reach the instance; its override stays.
        assert!(scene.set_material_param(parent, MaterialParam::Metallic(1.0)));
        assert!(scene.set_material_param(parent, MaterialParam::Roughness(0.9)));
        let m = &scene.materials().0[a.0 as usize];
        assert_eq!((m.metallic, m.roughness), (1.0, 0.3));

        // An instance of an instance is another instance of the parent, overrides copied.
        let b = scene.add_material_instance(a).unwrap();
        assert_eq!(scene.material_parent(b), Some(parent));
        assert_eq!(scene.materials().0[b.0 as usize].roughness, 0.3);

        // Hot reload of the parent: instances follow with their overrides.
        let mut reloaded = grey.clone();
        reloaded.base_color = [0.1, 0.2, 0.3, 1.0];
        assert!(scene.set_material(parent, reloaded));
        let m = &scene.materials().0[b.0 as usize];
        assert_eq!(
            (m.base_color, m.roughness, m.metallic),
            ([0.1, 0.2, 0.3, 1.0], 0.3, 0.0)
        );

        // Texture overrides set or clear one slot.
        let t = TextureId(4);
        assert!(scene.set_material_param(b, MaterialParam::Texture(TextureSlot::Normal, Some(t))));
        assert_eq!(
            scene.materials().0[b.0 as usize].textures,
            [(TextureSlot::Normal, t)]
        );
        assert!(scene.set_material_param(b, MaterialParam::Texture(TextureSlot::Normal, None)));
        assert!(scene.materials().0[b.0 as usize].textures.is_empty());

        // New data for an instance makes it a plain material.
        assert!(scene.set_material(a, grey));
        assert_eq!(scene.material_parent(a), None);
        assert!(!scene.set_material_param(MaterialId(99), MaterialParam::Metallic(0.0)));
    }

    fn desc(x: f32) -> InstanceDesc {
        InstanceDesc {
            mesh: BuiltinMesh::Cube.id(),
            transform: Affine3A::from_translation(Vec3::new(x, 0.0, 0.0)),
            color: [1.0, 0.5, 0.25],
        }
    }

    fn drain(scene: &mut Scene) -> Vec<InstanceUpdate> {
        let mut out = Vec::new();
        scene.take_updates(usize::MAX, &mut out);
        out
    }

    #[test]
    fn instance_material_remaps_are_shared_kept_and_uploaded() {
        let mut scene = Scene::new();
        let red = scene.add_material(MaterialData::default_material());
        let blue = scene.add_material(MaterialData::default_material());
        let d = MaterialId::DEFAULT;
        scene.set(1, &desc(0.0));
        scene.set(2, &desc(1.0));
        drain(&mut scene);
        assert!(
            !scene.set_instance_materials(9, &[(d, red)]),
            "no such instance"
        );

        let version = scene.materials().1;
        assert!(scene.set_instance_materials(1, &[(d, red), (blue, blue)]));
        assert_eq!(
            scene.instance_materials(1),
            [(d, red)],
            "pairs that change nothing are dropped"
        );
        assert_eq!(scene.material_remaps(), [[d.0, red.0]]);
        assert!(
            scene.materials().1 > version,
            "the table gets the new remap"
        );
        let updates = drain(&mut scene);
        assert_eq!(updates.len(), 1);
        assert_eq!((updates[0].materials, updates[0].material_count), (0, 1));

        // The same pairs share the remap; the last pair for a material wins.
        let version = scene.materials().1;
        assert!(scene.set_instance_materials(2, &[(d, blue), (d, red)]));
        assert_eq!(scene.material_remaps().len(), 1);
        assert_eq!(scene.materials().1, version);
        assert_eq!(scene.slot(1).materials, scene.slot(0).materials);

        // Setting the instance again keeps its remap; setting the same remap is free.
        drain(&mut scene);
        scene.set(1, &desc(5.0));
        assert_eq!(scene.instance_materials(1), [(d, red)]);
        drain(&mut scene);
        assert!(scene.set_instance_materials(1, &[(d, red)]));
        assert_eq!(scene.pending_updates(), 0);

        // An empty remap renders the mesh's own materials; a removed instance has none.
        assert!(scene.set_instance_materials(1, &[]));
        assert!(scene.instance_materials(1).is_empty());
        assert_eq!(scene.slot(0).material_count, 0);
        scene.remove(2);
        assert!(scene.instance_materials(2).is_empty());
    }

    #[test]
    fn changes_are_tracked_once_and_identical_sets_are_free() {
        let mut scene = Scene::new();
        assert!(!scene.is_active());
        scene.set(10, &desc(1.0));
        scene.set(20, &desc(2.0));
        scene.set(10, &desc(3.0));
        assert!(scene.is_active());
        let updates = drain(&mut scene);
        assert_eq!(updates.iter().map(|u| u.index).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(
            updates[0].transform[0][3], 3.0,
            "the latest value is uploaded"
        );
        assert_eq!(updates[0].flags, INSTANCE_ALIVE);
        scene.set(10, &desc(3.0));
        assert_eq!(
            scene.pending_updates(),
            0,
            "an identical set is not a change"
        );
    }

    #[test]
    fn removed_slots_are_cleared_and_reused() {
        let mut scene = Scene::new();
        for k in 0..4 {
            scene.set(k, &desc(k as f32));
        }
        drain(&mut scene);
        assert!(scene.remove(1));
        assert!(!scene.remove(1));
        let updates = drain(&mut scene);
        assert_eq!(updates.len(), 1);
        assert_eq!((updates[0].index, updates[0].flags), (1, 0));
        scene.set(99, &desc(9.0));
        assert_eq!(scene.slot_of(99), Some(1), "the freed slot is reused");
        assert_eq!(scene.slot_count(), 4);
        assert_eq!(scene.len(), 4);
    }

    #[test]
    fn selection_marks_survive_sets_and_slots_know_their_keys() {
        let mut scene = Scene::new();
        scene.set(7, &desc(1.0));
        scene.set(9, &desc(2.0));
        drain(&mut scene);
        assert_eq!(scene.key_at(scene.slot_of(9).unwrap()), Some(9));
        assert_eq!(scene.key_at(100), None);
        assert!(scene.set_selected(9, true));
        assert!(!scene.set_selected(42, true), "no such instance");
        assert_eq!(scene.selected_count(), 1);
        let updates = drain(&mut scene);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].flags, INSTANCE_ALIVE | INSTANCE_SELECTED);
        // Selecting again changes nothing; moving it keeps the mark.
        scene.set_selected(9, true);
        assert_eq!(scene.pending_updates(), 0);
        scene.set(9, &desc(5.0));
        assert!(scene.is_selected(9));
        assert_eq!(
            drain(&mut scene)[0].flags,
            INSTANCE_ALIVE | INSTANCE_SELECTED
        );
        // Removing it drops the mark with it; its slot is free.
        let slot = scene.slot_of(9).unwrap();
        scene.remove(9);
        assert_eq!(scene.selected_count(), 0);
        assert_eq!(scene.key_at(slot), None);
        scene.set(11, &desc(3.0));
        assert!(!scene.is_selected(11), "a reused slot starts unselected");
        assert_eq!(scene.key_at(slot), Some(11));
        // Hovering is a mark of its own, counted apart and kept by sets too.
        scene.set_selected(11, true);
        scene.set_hovered(11, true);
        scene.set(11, &desc(4.0));
        assert_eq!((scene.selected_count(), scene.hovered_count()), (1, 1));
        let flags = drain(&mut scene).last().unwrap().flags;
        assert_eq!(flags, INSTANCE_ALIVE | INSTANCE_SELECTED | INSTANCE_HOVERED);
        scene.set_hovered(11, false);
        assert_eq!((scene.selected_count(), scene.hovered_count()), (1, 0));
        scene.set_hovered(11, true);
        scene.remove(11);
        assert_eq!((scene.selected_count(), scene.hovered_count()), (0, 0));
    }

    #[test]
    fn updates_can_be_taken_in_batches() {
        let mut scene = Scene::new();
        for k in 0..10 {
            scene.set(k, &desc(k as f32));
        }
        let mut out = Vec::new();
        scene.take_updates(4, &mut out);
        assert_eq!(scene.pending_updates(), 6);
        // A slot changed again while pending is uploaded once, with its newest value.
        scene.set(7, &desc(70.0));
        scene.take_updates(100, &mut out);
        assert_eq!(
            out.iter().map(|u| u.index).collect::<Vec<_>>(),
            (0..10).collect::<Vec<_>>()
        );
        assert_eq!(out[7].transform[0][3], 70.0);
        scene.mark_all_dirty();
        assert_eq!(scene.pending_updates(), 10);
    }

    #[test]
    fn meshes_materials_and_textures_are_queued_and_counted() {
        let mut scene = Scene::new();
        assert_eq!(scene.take_new_meshes().len(), 3, "built-ins first");
        assert!(scene.take_new_meshes().is_empty());
        assert_eq!(scene.mesh_draws(), [1, 1, 1]);
        let (_, v0) = scene.materials();
        let material = scene.add_material(MaterialData::default_material());
        assert_eq!(material, MaterialId(1));
        assert!(
            scene.materials().1 > v0,
            "material changes bump the version"
        );
        let v1 = scene.materials().1;
        let mut red = MaterialData::default_material();
        red.base_color = [1.0, 0.0, 0.0, 1.0];
        assert!(scene.set_material(material, red.clone()));
        assert_eq!(scene.materials().0[1], red);
        assert!(scene.materials().1 > v1, "replacing bumps the version too");
        assert!(!scene.set_material(MaterialId(9), red));
        let mut quad = builtin_meshes().remove(0);
        quad.submeshes.push(quad.submeshes[0]);
        let corners = quad.vertices.iter().fold(
            (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
            |(lo, hi), v| {
                let p = Vec3::from_array(v.position);
                (lo.min(p), hi.max(p))
            },
        );
        let mesh = scene.add_mesh(quad);
        assert_eq!(mesh, MeshId(3));
        assert_eq!(scene.mesh_box(mesh), Some(corners), "the vertices' box");
        // No vertices (a virtual mesh without a proxy): its sphere's box.
        let empty = scene.add_mesh(MeshData {
            name: "empty".into(),
            vertices: Vec::new(),
            indices: Vec::new(),
            submeshes: Vec::new(),
            bounds: Sphere::new(Vec3::new(1.0, 2.0, 3.0), 0.5),
            virtual_geometry: None,
            page_source: None,
        });
        assert_eq!(
            scene.mesh_box(empty),
            Some((Vec3::new(0.5, 1.5, 2.5), Vec3::new(1.5, 2.5, 3.5)))
        );
        assert_eq!(scene.mesh_box(MeshId(99)), None);
        assert_eq!(scene.mesh_draws(), [1, 1, 1, 2, 0]);
        assert_eq!(scene.take_new_meshes().len(), 2);
        // Instance counts per mesh follow set, re-set to another mesh and remove.
        scene.set(1, &InstanceDesc { mesh, ..desc(0.0) });
        scene.set(2, &InstanceDesc { mesh, ..desc(1.0) });
        scene.set(3, &desc(2.0));
        assert_eq!(scene.mesh_instances(), [1, 0, 0, 2, 0]);
        scene.set(2, &desc(1.0));
        assert_eq!(scene.mesh_instances(), [2, 0, 0, 1, 0]);
        scene.remove(1);
        assert_eq!(scene.mesh_instances(), [2, 0, 0, 0, 0]);
    }

    #[test]
    #[should_panic(expected = "unknown mesh")]
    fn instances_of_unknown_meshes_are_rejected() {
        Scene::new().set(
            1,
            &InstanceDesc {
                mesh: MeshId(99),
                ..desc(0.0)
            },
        );
    }

    #[test]
    fn bounds_follow_the_transform() {
        let mut scene = Scene::new();
        let t = Affine3A::from_scale_rotation_translation(
            Vec3::splat(2.0),
            Quat::IDENTITY,
            Vec3::new(5.0, 1.0, 0.0),
        );
        scene.set(
            1,
            &InstanceDesc {
                mesh: BuiltinMesh::Cube.id(),
                transform: t,
                color: [1.0; 3],
            },
        );
        let b = scene.slot(0).bounds;
        assert_eq!(&b[..3], &[5.0, 1.0, 0.0]);
        assert!(
            (b[3] - 3f32.sqrt()).abs() < 1e-5,
            "half diagonal of a 2 m cube"
        );
    }

    #[test]
    fn instance_fields_are_deterministic_and_keep_their_density() {
        let field = InstanceField {
            count: 10_000,
            seed: 7,
            spacing: 3.0,
        };
        let mut a = Scene::new();
        let mut b = Scene::new();
        field.populate(&mut a);
        field.populate(&mut b);
        assert_eq!(a.len(), 10_000);
        assert!((0..a.slot_count()).all(|i| a.slot(i) == b.slot(i)));
        let half = field.extent() * 0.5;
        let mut meshes = [0; 3];
        for i in 0..a.slot_count() {
            let s = a.slot(i);
            assert!(s.bounds[0].abs() <= half && s.bounds[2].abs() <= half);
            meshes[s.mesh as usize] += 1;
        }
        assert!(meshes.iter().all(|&n| n > 3_000), "{meshes:?}");
        // The first instances do not depend on the count.
        let small = InstanceField {
            count: 1_000,
            ..field
        };
        assert_eq!(small.instance(5).mesh, field.instance(5).mesh);
    }
}
