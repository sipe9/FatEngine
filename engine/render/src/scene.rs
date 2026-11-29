//! The scene the renderer draws (CPU side, backend-neutral): instances of built-in meshes keyed
//! by caller-chosen ids, the camera, and the background. Every change marks its slot dirty;
//! the GPU scene uploads only dirty slots (delta upload), so per-frame CPU cost follows the
//! number of changes, not the number of instances.

use std::collections::HashMap;

use fe_math::{Affine3A, Camera, Quat, Sphere, SplitMix64, Vec3};

use crate::mesh::{BuiltinMesh, MeshId, builtin_meshes};
use crate::types::{GpuInstance, INSTANCE_ALIVE, InstanceUpdate};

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
    free: Vec<u32>,
    /// Dirty slots in the order they changed (deduplicated by `dirty_mark`).
    dirty: Vec<u32>,
    dirty_next: usize,
    dirty_mark: Vec<bool>,
    mesh_bounds: Vec<Sphere>,
    pub camera: Camera,
    /// Linear RGB behind everything.
    pub background: [f32; 3],
    /// Direction towards the light.
    pub light: Vec3,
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
    pub fn new() -> Scene {
        Scene {
            slots: Vec::new(),
            keys: HashMap::new(),
            free: Vec::new(),
            dirty: Vec::new(),
            dirty_next: 0,
            dirty_mark: Vec::new(),
            mesh_bounds: builtin_meshes().iter().map(|m| m.bounds).collect(),
            camera: Camera::default(),
            background: [0.0; 3],
            light: Vec3::new(0.4, 1.0, 0.3).normalize(),
            active: false,
        }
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

    /// The GPU form of slot `index` (zeroed if empty).
    pub fn slot(&self, index: usize) -> &GpuInstance {
        &self.slots[index]
    }

    /// The slot of `key`, if present.
    pub fn slot_of(&self, key: u64) -> Option<u32> {
        self.keys.get(&key).copied()
    }

    fn mark(&mut self, slot: u32) {
        if !self.dirty_mark[slot as usize] {
            self.dirty_mark[slot as usize] = true;
            self.dirty.push(slot);
        }
    }

    /// Adds or replaces the instance `key`. Setting an identical instance changes nothing.
    pub fn set(&mut self, key: u64, desc: &InstanceDesc) {
        self.active = true;
        let bounds = self
            .mesh_bounds
            .get(desc.mesh.0 as usize)
            .copied()
            .unwrap_or_default()
            .transformed(&desc.transform);
        let gpu = GpuInstance {
            transform: rows(&desc.transform),
            color: [desc.color[0], desc.color[1], desc.color[2], 1.0],
            bounds: bounds.to_array(),
            mesh: desc.mesh.0,
            flags: INSTANCE_ALIVE,
            reserved: [0; 2],
        };
        let slot = match self.keys.get(&key) {
            Some(&slot) => {
                if self.slots[slot as usize] == gpu {
                    return;
                }
                slot
            }
            None => {
                let slot = self.free.pop().unwrap_or_else(|| {
                    self.slots.push(GpuInstance::default());
                    self.dirty_mark.push(false);
                    (self.slots.len() - 1) as u32
                });
                self.keys.insert(key, slot);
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
