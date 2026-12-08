//! Ray tracing the scene (M7.1, global-illumination.md): a BLAS per mesh and a TLAS of the
//! instances near the camera, for inline ray queries.
//!
//! - **BLAS per mesh:** one geometry per submesh (`GeometryIndex()` is the submesh, the draw
//!   `GpuMesh::first_draw + GeometryIndex()`), opaque unless its material is alpha tested. An
//!   instance with a material remap is `FORCE_NON_OPAQUE` in the TLAS: its hits are tested with
//!   the materials it renders. Virtual geometry meshes use their proxy mesh. A mesh's BLAS is
//!   built once an instance of it is selected for the TLAS, nearest meshes first, at most
//!   [`BUILD_TRIANGLES_PER_FRAME`] triangles a frame.
//! - **Compaction:** every BLAS is built compactable; its compacted size is read back when the
//!   frame slot comes around, and the BLAS is copied into a buffer of that size.
//! - **Memory budget:** BLAS memory (each a placed buffer, counted in 64 KiB granules) stays
//!   within [`DEFAULT_BLAS_BUDGET`] or the set budget: building past it evicts the BLASes unused
//!   for longest (not in this frame's TLAS); when nothing can go, the build waits.
//! - **TLAS:** the live instances nearest the camera (distance to their bounding sphere), at
//!   most the instance budget, ordered by slot; `InstanceID()` is the instance's slot. The
//!   instances are mirrored from the scene's instance updates (bounds and mesh per slot), so a
//!   frame touches only what changed. When every live instance fits, all are in; otherwise
//!   the selection is gathered over [`GATHER_FRAMES`] frames, a share of the slots each frame,
//!   skipping slots well past the last selection's farthest. The TLAS is left alone when nothing
//!   changed, refitted when only transforms changed (at most [`MAX_REFITS`] times in a row),
//!   and built otherwise.
//!
//! The work runs in one graph pass, `rt-build`, with its own barriers for the BLASes; the TLAS
//! is a graph resource (`BufferUse::AccelerationStructureBuild` there,
//! `BufferUse::AccelerationStructure` in passes that trace).

use fe_rhi::{BufferAccess, MemoryKind, Result};
use fe_rhi_d3d12::{
    ACCELERATION_STRUCTURE_ALIGNMENT, BlasTriangles, Buffer, COMPACTED_SIZE_BYTES, Descriptor,
    Device, TlasInstance, UploadRing,
};

use crate::graph::{BufferUse, RenderGraph, ResourceId};
use crate::scene::Scene;
use crate::types::{INSTANCE_ALIVE, InstanceUpdate, SceneVertex};
use fe_gpu_types::GpuType;

/// The default BLAS memory budget.
pub const DEFAULT_BLAS_BUDGET: u64 = 512 << 20;
/// The default TLAS instance budget.
pub const DEFAULT_INSTANCE_BUDGET: u32 = 1 << 16;
/// Triangles of BLAS builds a frame at most (the first build of a frame always runs).
pub const BUILD_TRIANGLES_PER_FRAME: u64 = 2 << 20;
/// BLAS builds a frame at most (their compacted sizes share one readback).
pub const MAX_BUILDS_PER_FRAME: usize = 256;
/// Refits in a row before the TLAS is built again (refits only grow its bounding boxes).
pub const MAX_REFITS: u32 = 60;
/// Acceleration structure buffers are placed resources: memory is counted in these granules.
const ALLOCATION_GRANULE: u64 = 64 << 10;
/// The smallest TLAS (instances).
const MIN_TLAS_CAPACITY: u32 = 64;
/// Frames a selection is gathered over when the live instances exceed the budget.
pub const GATHER_FRAMES: usize = 8;
/// Slots a gathering frame looks at, at least.
const MIN_GATHER_SLOTS: usize = 16 * 1024;
/// The next gathering skips slots farther than the last selection's farthest times this, plus
/// [`GATHER_MARGIN`] metres (the camera moves while it gathers).
const GATHER_SLACK: f32 = 1.5;
const GATHER_MARGIN: f32 = 4.0;
/// No mesh: an empty slot or a dead instance.
const NONE: u32 = u32::MAX;

/// One mesh as the BLAS builds see it: its vertices in the scene's vertex buffer, and per
/// submesh its indices in the index buffer (absolute first index, count; index values are
/// relative to `base_vertex`), its material, and whether it is opaque (M7.2: alpha-tested
/// materials are not, so ray queries test their candidate hits; none decided yet: opaque).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RtMesh {
    pub base_vertex: u32,
    pub vertex_count: u32,
    pub submeshes: Vec<(u32, u32)>,
    pub materials: Vec<u32>,
    pub opaque: Vec<bool>,
}

impl RtMesh {
    fn triangles(&self) -> u64 {
        self.submeshes.iter().map(|s| u64::from(s.1 / 3)).sum()
    }

    fn geometry<'a>(&self, vertices: &'a Buffer, indices: &'a Buffer) -> Vec<BlasTriangles<'a>> {
        self.submeshes
            .iter()
            .enumerate()
            .filter(|(_, s)| s.1 >= 3)
            .map(|(i, &(first_index, count))| BlasTriangles {
                vertices,
                vertex_offset: u64::from(self.base_vertex) * SceneVertex::SIZE as u64,
                vertex_count: self.vertex_count,
                vertex_stride: SceneVertex::SIZE as u32,
                indices: Some((indices, count - count % 3)),
                index_offset: u64::from(first_index) * 4,
                opaque: self.opaque.get(i).copied().unwrap_or(true),
            })
            .collect()
    }
}

/// Ray tracing statistics (cumulative counts since the scene renderer was made).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RtStats {
    /// Meshes with a BLAS, and the memory they hold (64 KiB granules).
    pub blas_count: u32,
    pub blas_bytes: u64,
    /// Of those, the compacted ones: their size as built and compacted (exact bytes).
    pub compacted_count: u32,
    pub built_bytes: u64,
    pub compacted_bytes: u64,
    /// Meshes the TLAS wants that have no BLAS yet.
    pub waiting: u32,
    /// Instances in the TLAS, and live instances left out by the instance budget.
    pub instances: u32,
    pub over_budget: u32,
    pub builds: u64,
    pub compactions: u64,
    pub evictions: u64,
    /// Builds that waited because the BLAS budget had no room.
    pub starved: u64,
    pub tlas_builds: u64,
    pub tlas_refits: u64,
    pub tlas_skips: u64,
}

/// What this frame does to the TLAS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlasWork {
    /// Nothing changed.
    Keep,
    /// The same instances with the same BLASes; only transforms changed.
    Refit,
    Build,
}

/// The TLAS work: build when there is no TLAS or its instances (or their BLASes) changed,
/// refit when only transforms changed (after `refits` refits in a row, at most
/// [`MAX_REFITS`]), keep otherwise.
pub fn tlas_work(have_tlas: bool, set_changed: bool, moved: bool, refits: u32) -> TlasWork {
    if !have_tlas || set_changed || (moved && refits >= MAX_REFITS) {
        TlasWork::Build
    } else if moved {
        TlasWork::Refit
    } else {
        TlasWork::Keep
    }
}

fn distance(bounds: [f32; 4], camera: [f32; 3]) -> f32 {
    let d = [
        bounds[0] - camera[0],
        bounds[1] - camera[1],
        bounds[2] - camera[2],
    ];
    ((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() - bounds[3]).max(0.0)
}

/// Chooses the instances near the camera from a mirror of the scene's instances.
#[derive(Debug)]
pub struct Selector {
    /// Per slot: bounding sphere, and mesh ([`NONE`]: not alive).
    bounds: Vec<[f32; 4]>,
    mesh: Vec<u32>,
    live: u32,
    /// Live instances came or went since the last selection of every live instance.
    membership: bool,
    /// The selection, by slot, and the live instances it leaves out.
    selected: Vec<u32>,
    left_out: u32,
    /// Gathering the next selection: the next slot to look at, the candidates so far
    /// (distance, slot), the distance past which slots are skipped.
    cursor: usize,
    candidates: Vec<(f32, u32)>,
    cut: f32,
}

impl Default for Selector {
    fn default() -> Selector {
        Selector {
            bounds: Vec::new(),
            mesh: Vec::new(),
            live: 0,
            membership: true,
            selected: Vec::new(),
            left_out: 0,
            cursor: 0,
            candidates: Vec::new(),
            cut: f32::INFINITY,
        }
    }
}

impl Selector {
    /// Forgets every slot (the mirror is filled again).
    pub fn clear(&mut self) {
        *self = Selector::default();
    }

    /// Slot `slot`'s bounding sphere and mesh (`None`: not alive); returns its previous mesh.
    pub fn set(&mut self, slot: u32, bounds: [f32; 4], mesh: Option<u32>) -> Option<u32> {
        let i = slot as usize;
        if i >= self.mesh.len() {
            self.bounds.resize(i + 1, [0.0; 4]);
            self.mesh.resize(i + 1, NONE);
        }
        let mesh = mesh.unwrap_or(NONE);
        let old = std::mem::replace(&mut self.mesh[i], mesh);
        self.bounds[i] = bounds;
        if (old == NONE) != (mesh == NONE) {
            self.live = if mesh == NONE {
                self.live - 1
            } else {
                self.live + 1
            };
            self.membership = true;
        }
        (old != NONE).then_some(old)
    }

    /// Slot `slot`'s mesh, if alive.
    pub fn mesh(&self, slot: u32) -> Option<u32> {
        self.mesh.get(slot as usize).copied().filter(|&m| m != NONE)
    }

    pub fn bounds(&self, slot: u32) -> [f32; 4] {
        self.bounds[slot as usize]
    }

    /// The selection, by slot (slots in it may have died since; see [`Selector::mesh`]).
    pub fn selected(&self) -> &[u32] {
        &self.selected
    }

    /// Live instances the budget leaves out.
    pub fn left_out(&self) -> u32 {
        self.left_out
    }

    /// One frame of selecting at most `budget` instances near `camera`; true if the selection
    /// changed.
    pub fn update(&mut self, camera: [f32; 3], budget: u32) -> bool {
        let slots = self.mesh.len();
        if self.live <= budget {
            // Every live instance.
            self.cursor = 0;
            self.candidates.clear();
            self.cut = f32::INFINITY;
            self.left_out = 0;
            if !std::mem::replace(&mut self.membership, false) {
                return false;
            }
            self.selected = (0..slots as u32)
                .filter(|&s| self.mesh[s as usize] != NONE)
                .collect();
            return true;
        }
        // Gather: a share of the slots each frame (all at once for the first selection).
        self.membership = true;
        let chunk = if self.selected.is_empty() && self.cursor == 0 {
            slots
        } else {
            slots.div_ceil(GATHER_FRAMES).max(MIN_GATHER_SLOTS)
        };
        let end = (self.cursor + chunk).min(slots);
        for s in self.cursor..end {
            if self.mesh[s] == NONE {
                continue;
            }
            let d = distance(self.bounds[s], camera);
            if d <= self.cut {
                self.candidates.push((d, s as u32));
            }
        }
        self.cursor = end;
        if end < slots {
            return false;
        }
        let budget = budget as usize;
        let mut candidates = std::mem::take(&mut self.candidates);
        self.cut = if candidates.len() > budget && budget > 0 {
            candidates
                .select_nth_unstable_by(budget - 1, |a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let farthest = candidates[budget - 1].0;
            candidates.truncate(budget);
            farthest * GATHER_SLACK + GATHER_MARGIN
        } else {
            candidates.truncate(budget);
            // The cut may have left out some that fit: look at every slot next time.
            f32::INFINITY
        };
        let mut selected: Vec<u32> = candidates.drain(..).map(|(_, s)| s).collect();
        self.candidates = candidates;
        selected.sort_unstable();
        self.cursor = 0;
        self.left_out = self.live - selected.len() as u32;
        let changed = selected != self.selected;
        self.selected = selected;
        changed
    }
}

/// The mesh to evict for room, of `(has a BLAS, last frame used)` per mesh: the one with a BLAS
/// unused for longest, not used in `frame`.
fn eviction_victim(meshes: impl Iterator<Item = (bool, u32)>, frame: u32) -> Option<usize> {
    meshes
        .enumerate()
        .filter(|(_, (resident, last_used))| *resident && *last_used != frame)
        .min_by_key(|(i, (_, last_used))| (*last_used, *i))
        .map(|(i, _)| i)
}

fn granules(bytes: u64) -> u64 {
    bytes.div_ceil(ALLOCATION_GRANULE) * ALLOCATION_GRANULE
}

#[derive(Debug, Default)]
struct MeshBlas {
    buffer: Option<Buffer>,
    /// Exact size of the buffer's acceleration structure, and its size as built.
    size: u64,
    built_size: u64,
    compacted: bool,
    /// Bumped by every build and eviction: a compacted size read back for an older generation
    /// is stale.
    generation: u32,
    /// The last frame the TLAS wanted this mesh.
    last_used: u32,
    /// Distance of this frame's nearest instance (build order).
    nearest: f32,
}

#[derive(Debug)]
struct Tlas {
    result: Buffer,
    scratch: Buffer,
    srv: Descriptor,
    capacity: u32,
}

#[derive(Debug, Clone, Copy)]
struct Build {
    mesh: u32,
    scratch_offset: u64,
}

/// This frame's work for the `rt-build` pass.
#[derive(Debug, Default)]
struct Plan {
    /// Compaction copies: the BLAS as built (dropped next frame) into the mesh's new buffer.
    copies: Vec<(Buffer, u32)>,
    builds: Vec<Build>,
    /// The readback the builds' compacted sizes go to.
    readback: usize,
    tlas: Option<(TlasWork, u64, u32)>,
}

/// The scene's acceleration structures.
#[derive(Debug)]
pub struct RtScene {
    blas_budget: u64,
    instance_budget: u32,
    frame: u32,
    blas: Vec<MeshBlas>,
    used_bytes: u64,
    scratch: Option<Buffer>,
    postbuild: Option<Buffer>,
    postbuild_state: BufferAccess,
    /// Per frame slot: the readback of compacted sizes, and the builds they belong to (mesh,
    /// generation).
    readbacks: Vec<(Buffer, Vec<(u32, u32)>)>,
    tlas: Option<Tlas>,
    tlas_state: BufferAccess,
    /// The scene's instances as their updates said (filled from the scene when ray tracing
    /// starts), and the selection.
    selector: Selector,
    mirrored: bool,
    /// The instances the TLAS holds (after this frame's work), and per slot its index in them
    /// ([`NONE`]: not in the TLAS).
    instances: Vec<TlasInstance>,
    tlas_slot: Vec<u32>,
    refits: u32,
    ring: Option<UploadRing>,
    plan: Plan,
    stats: RtStats,
    /// A BLAS was dropped outside a build (`invalidate`): build the TLAS.
    dirty: bool,
}

impl RtScene {
    pub fn new(device: &Device, frames_in_flight: usize) -> Result<RtScene> {
        let readbacks = (0..frames_in_flight.max(1))
            .map(|_| {
                Ok((
                    device.create_buffer(
                        MAX_BUILDS_PER_FRAME as u64 * COMPACTED_SIZE_BYTES,
                        MemoryKind::Readback,
                        "fe.rt.compacted_sizes",
                    )?,
                    Vec::new(),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(RtScene {
            blas_budget: DEFAULT_BLAS_BUDGET,
            instance_budget: DEFAULT_INSTANCE_BUDGET,
            frame: 0,
            blas: Vec::new(),
            used_bytes: 0,
            scratch: None,
            postbuild: None,
            postbuild_state: BufferAccess::None,
            readbacks,
            tlas: None,
            tlas_state: BufferAccess::None,
            selector: Selector::default(),
            mirrored: false,
            instances: Vec::new(),
            tlas_slot: Vec::new(),
            refits: 0,
            ring: None,
            plan: Plan::default(),
            stats: RtStats::default(),
            dirty: false,
        })
    }

    pub fn set_blas_budget(&mut self, bytes: u64) {
        self.blas_budget = bytes;
    }

    pub fn set_instance_budget(&mut self, instances: u32) {
        // InstanceID() has 24 bits.
        self.instance_budget = instances.min(1 << 24);
    }

    pub fn stats(&self) -> RtStats {
        self.stats
    }

    /// Drops mesh `mesh`'s BLAS (its geometry flags changed): built again when wanted, and the
    /// TLAS built at the next `prepare` (which no longer finds the old BLAS).
    pub(crate) fn invalidate(&mut self, mesh: u32) {
        if let Some(m) = self.blas.get_mut(mesh as usize)
            && let Some(buffer) = m.buffer.take()
        {
            drop(buffer);
            self.used_bytes -= granules(m.size);
            m.generation = m.generation.wrapping_add(1);
            m.compacted = false;
            self.dirty = true;
        }
    }

    /// A frame without ray tracing: instance updates go unseen, so the mirror is filled from
    /// the scene again when ray tracing comes back.
    pub fn pause(&mut self) {
        self.mirrored = false;
    }

    /// The TLAS view and its instance count, once a TLAS exists.
    pub fn tlas_view(&self) -> Option<(u32, u32)> {
        self.tlas
            .as_ref()
            .map(|t| (t.srv.index(), self.instances.len() as u32))
    }

    /// Plans this frame: reads back compacted sizes (frame `slot`'s builds), selects the
    /// instances, decides the BLAS builds and the TLAS work, and uploads the instances.
    /// `meshes` are every mesh of the scene, `vertices` and `indices` its geometry buffers;
    /// `updates` this frame's instance updates.
    #[allow(clippy::too_many_arguments, reason = "the frame's inputs")]
    pub(crate) fn prepare(
        &mut self,
        device: &Device,
        scene: &Scene,
        updates: &[InstanceUpdate],
        meshes: &[RtMesh],
        vertices: &Buffer,
        indices: &Buffer,
        slot: usize,
    ) -> Result<()> {
        fe_core::profile_scope!("rt prepare");
        self.frame = self.frame.wrapping_add(1).max(1);
        let frame = self.frame;
        self.blas.resize_with(meshes.len(), MeshBlas::default);
        // Last frame's compaction sources: its command list is submitted, so they retire once
        // the GPU is done with it.
        let plan = std::mem::take(&mut self.plan);
        drop(plan);

        // Compaction: this slot's builds have finished on the GPU.
        let readback = slot % self.readbacks.len();
        let entries = std::mem::take(&mut self.readbacks[readback].1);
        if !entries.is_empty() {
            let sizes: Vec<u64> = self.readbacks[readback].0.readback()
                [..entries.len() * COMPACTED_SIZE_BYTES as usize]
                .as_chunks::<8>()
                .0
                .iter()
                .map(|b| u64::from_le_bytes(*b))
                .collect();
            for (&(mesh, generation), &compacted) in entries.iter().zip(&sizes) {
                let m = &mut self.blas[mesh as usize];
                if m.generation != generation || m.compacted || m.buffer.is_none() {
                    continue;
                }
                m.compacted = true;
                // Copied even when no smaller (WARP): one path, and the size checked.
                if compacted == 0 || compacted > m.size {
                    tracing::warn!(
                        mesh,
                        compacted,
                        built = m.size,
                        "BLAS compacted size out of range"
                    );
                    continue;
                }
                let dest = device.create_acceleration_structure_buffer(
                    compacted,
                    &format!("fe.rt.blas{mesh}"),
                )?;
                let source = m.buffer.replace(dest).expect("checked");
                self.used_bytes = self.used_bytes - granules(m.size) + granules(compacted);
                m.size = compacted;
                self.plan.copies.push((source, mesh));
                self.stats.compactions += 1;
            }
        }

        // The mirror: every slot when ray tracing starts, then the updates. A moved instance
        // in the TLAS refits it; one that died or changed mesh builds it.
        let mesh_count = meshes.len() as u32;
        let mut set_changed = false;
        let mut moved = false;
        if !self.mirrored {
            self.selector.clear();
            for s in 0..scene.slot_count() {
                let i = scene.slot(s);
                let mesh = (i.flags & INSTANCE_ALIVE != 0).then_some(i.mesh);
                self.selector.set(s as u32, i.bounds, mesh);
            }
            self.mirrored = true;
            set_changed = true;
        } else {
            for u in updates {
                let mesh = (u.flags & INSTANCE_ALIVE != 0).then_some(u.mesh);
                let old = self.selector.set(u.index, u.bounds, mesh);
                match self.tlas_slot.get(u.index as usize) {
                    Some(&t) if t != NONE => {
                        if old == mesh
                            && self.instances[t as usize].non_opaque == (u.material_count > 0)
                        {
                            self.instances[t as usize].transform = u.transform;
                            moved = true;
                        } else {
                            set_changed = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        let camera = scene.camera.position;
        let camera = [camera.x, camera.y, camera.z];
        set_changed |= self.selector.update(camera, self.instance_budget);
        for m in &mut self.blas {
            m.nearest = f32::INFINITY;
        }
        for &slot in self.selector.selected() {
            let Some(mesh) = self.selector.mesh(slot).filter(|&m| m < mesh_count) else {
                continue;
            };
            let m = &mut self.blas[mesh as usize];
            m.last_used = frame;
            m.nearest = m.nearest.min(distance(self.selector.bounds(slot), camera));
        }

        // BLAS builds, nearest first, within the frame's triangles and the memory budget.
        let mut wanted: Vec<u32> = (0..mesh_count)
            .filter(|&i| {
                let m = &self.blas[i as usize];
                m.last_used == frame && m.buffer.is_none() && meshes[i as usize].triangles() > 0
            })
            .collect();
        wanted.sort_by(|a, b| {
            self.blas[*a as usize]
                .nearest
                .total_cmp(&self.blas[*b as usize].nearest)
                .then(a.cmp(b))
        });
        let mut triangles = 0u64;
        let mut scratch_bytes = 0u64;
        let mut entries = Vec::new();
        let mut evicted = false;
        for &mesh in &wanted {
            let rt_mesh = &meshes[mesh as usize];
            let mesh_triangles = rt_mesh.triangles();
            if !self.plan.builds.is_empty()
                && (triangles + mesh_triangles > BUILD_TRIANGLES_PER_FRAME
                    || self.plan.builds.len() == MAX_BUILDS_PER_FRAME)
            {
                break;
            }
            let sizes = device.blas_sizes(&rt_mesh.geometry(vertices, indices))?;
            let need = granules(sizes.result);
            while self.used_bytes + need > self.blas_budget {
                let resident = self.blas.iter().map(|m| (m.buffer.is_some(), m.last_used));
                let Some(victim) = eviction_victim(resident, frame) else {
                    break;
                };
                let m = &mut self.blas[victim];
                self.used_bytes -= granules(m.size);
                m.buffer = None;
                m.generation = m.generation.wrapping_add(1);
                m.compacted = false;
                evicted = true;
                self.stats.evictions += 1;
            }
            if self.used_bytes + need > self.blas_budget {
                self.stats.starved += 1;
                break;
            }
            let buffer = device
                .create_acceleration_structure_buffer(sizes.result, &format!("fe.rt.blas{mesh}"))?;
            let m = &mut self.blas[mesh as usize];
            m.buffer = Some(buffer);
            m.size = sizes.result;
            m.built_size = sizes.result;
            m.compacted = false;
            m.generation = m.generation.wrapping_add(1);
            self.used_bytes += need;
            entries.push((mesh, m.generation));
            self.plan.builds.push(Build {
                mesh,
                scratch_offset: scratch_bytes,
            });
            scratch_bytes += sizes
                .scratch
                .next_multiple_of(ACCELERATION_STRUCTURE_ALIGNMENT);
            triangles += mesh_triangles;
            self.stats.builds += 1;
        }
        self.plan.readback = readback;
        self.readbacks[readback].1 = entries;
        if scratch_bytes > self.scratch.as_ref().map_or(0, |b| b.size()) {
            // The old scratch buffer retires itself after the GPU is done with it.
            self.scratch = Some(device.create_buffer(
                scratch_bytes.next_power_of_two(),
                MemoryKind::Gpu,
                "fe.rt.blas_scratch",
            )?);
        }
        if !self.plan.builds.is_empty() && self.postbuild.is_none() {
            self.postbuild = Some(device.create_buffer(
                MAX_BUILDS_PER_FRAME as u64 * COMPACTED_SIZE_BYTES,
                MemoryKind::Gpu,
                "fe.rt.postbuild",
            )?);
            self.postbuild_state = BufferAccess::None;
        }

        // The TLAS: the selected instances whose mesh has a BLAS. A changed BLAS may sit at a
        // freed one's address: refits and keeping need the same BLASes, so any BLAS change
        // builds.
        set_changed |= evicted
            || std::mem::take(&mut self.dirty)
            || !self.plan.builds.is_empty()
            || !self.plan.copies.is_empty();
        if set_changed {
            for instance in &self.instances {
                self.tlas_slot[instance.id as usize] = NONE;
            }
            self.tlas_slot.resize(scene.slot_count(), NONE);
            self.instances.clear();
            for &slot in self.selector.selected() {
                let Some(mesh) = self.selector.mesh(slot).filter(|&m| m < mesh_count) else {
                    continue;
                };
                let Some(blas) = self.blas[mesh as usize].buffer.as_ref() else {
                    continue;
                };
                self.tlas_slot[slot as usize] = self.instances.len() as u32;
                let instance = scene.slot(slot as usize);
                self.instances.push(TlasInstance {
                    transform: instance.transform,
                    id: slot,
                    mask: 0xFF,
                    // A material remap may make an opaque submesh alpha tested: every hit is
                    // tested with the material the instance renders.
                    non_opaque: instance.material_count > 0,
                    blas: blas.gpu_address(),
                });
            }
        }
        let mut work = tlas_work(self.tlas.is_some(), set_changed, moved, self.refits);
        let count = self.instances.len() as u32;
        if self.tlas.as_ref().is_none_or(|t| t.capacity < count) {
            let capacity = count.max(MIN_TLAS_CAPACITY).next_power_of_two();
            let sizes = device.tlas_sizes(capacity)?;
            let result = device.create_acceleration_structure_buffer(sizes.result, "fe.rt.tlas")?;
            self.tlas = Some(Tlas {
                srv: device.create_acceleration_structure_srv(&result)?,
                result,
                scratch: device.create_buffer(
                    sizes.scratch.max(256),
                    MemoryKind::Gpu,
                    "fe.rt.tlas_scratch",
                )?,
                capacity,
            });
            self.tlas_state = BufferAccess::None;
            work = TlasWork::Build;
        }
        self.plan.tlas = match work {
            TlasWork::Keep => {
                self.stats.tlas_skips += 1;
                None
            }
            TlasWork::Refit | TlasWork::Build => {
                let bytes = (self.instances.len() * TlasInstance::SIZE) as u64;
                let address = if self.instances.is_empty() {
                    0
                } else {
                    self.ensure_ring(device, bytes)?;
                    let ring = self.ring.as_mut().expect("made above");
                    let upload = ring.alloc(device, bytes, 16)?;
                    for (out, instance) in upload
                        .bytes
                        .as_chunks_mut::<{ TlasInstance::SIZE }>()
                        .0
                        .iter_mut()
                        .zip(&self.instances)
                    {
                        *out = instance.to_bytes();
                    }
                    upload.gpu_address
                };
                if work == TlasWork::Refit {
                    self.refits += 1;
                    self.stats.tlas_refits += 1;
                } else {
                    self.refits = 0;
                    self.stats.tlas_builds += 1;
                }
                Some((work, address, count))
            }
        };
        let over_budget = self.selector.left_out();

        let resident = self.blas.iter().filter(|m| m.buffer.is_some());
        self.stats.blas_count = resident.clone().count() as u32;
        self.stats.compacted_count = resident.clone().filter(|m| m.compacted).count() as u32;
        self.stats.built_bytes = resident
            .clone()
            .filter(|m| m.compacted)
            .map(|m| m.built_size)
            .sum();
        self.stats.compacted_bytes = resident.filter(|m| m.compacted).map(|m| m.size).sum();
        self.stats.blas_bytes = self.used_bytes;
        self.stats.waiting = (0..mesh_count as usize)
            .filter(|&i| {
                let m = &self.blas[i];
                m.last_used == frame && m.buffer.is_none() && meshes[i].triangles() > 0
            })
            .count() as u32;
        self.stats.instances = count;
        self.stats.over_budget = over_budget;
        if !self.plan.copies.is_empty() {
            tracing::info!(
                blases = self.stats.blas_count,
                compacted = self.stats.compacted_count,
                built_kib = self.stats.built_bytes / 1024,
                compacted_kib = self.stats.compacted_bytes / 1024,
                allocated_kib = self.stats.blas_bytes / 1024,
                instances = count,
                over_budget,
                "ray tracing: BLASes compacted"
            );
        }
        fe_core::stat_set!("render.rt.blas_count", i64::from(self.stats.blas_count));
        fe_core::stat_set!("render.rt.blas_bytes", self.stats.blas_bytes as i64);
        fe_core::stat_set!("render.rt.instances", i64::from(count));
        fe_core::stat_set!("render.rt.blas_builds", self.plan.builds.len() as i64);
        Ok(())
    }

    /// The instance upload ring, big enough for `bytes` a frame over every frame in flight.
    fn ensure_ring(&mut self, device: &Device, bytes: u64) -> Result<()> {
        let wanted = (bytes * 4).next_power_of_two().max(1 << 20);
        if self.ring.as_ref().is_none_or(|r| r.capacity() < wanted) {
            // The old ring retires itself after the GPU is done with it.
            self.ring = Some(UploadRing::new(device, wanted, "fe.rt.instances")?);
        }
        Ok(())
    }

    /// The command list that used this frame's uploads ends with `fence` (graphics queue).
    pub fn submitted(&mut self, fence: u64) {
        if let Some(ring) = &mut self.ring {
            ring.submitted(fe_rhi::QueueKind::Graphics, fence);
        }
    }

    /// Adds the `rt-build` pass (compactions, BLAS builds, compacted size readback, TLAS work)
    /// and returns the TLAS, in `BufferAccess::AccelerationStructureRead` after it.
    pub(crate) fn add_pass<'a>(
        &'a mut self,
        graph: &mut RenderGraph<'a>,
        meshes: &'a [RtMesh],
        vertices: &'a Buffer,
        indices: &'a Buffer,
    ) -> Option<ResourceId> {
        let tlas_state = std::mem::replace(
            &mut self.tlas_state,
            BufferAccess::AccelerationStructureRead,
        );
        let postbuild_from = if self.plan.builds.is_empty() {
            self.postbuild_state
        } else {
            std::mem::replace(&mut self.postbuild_state, BufferAccess::CopySource)
        };
        let this: &'a RtScene = self;
        let tlas = this.tlas.as_ref()?;
        let tlas_id = graph.import_buffer(
            "tlas",
            &tlas.result,
            tlas_state,
            BufferAccess::AccelerationStructureRead,
        );
        let plan = &this.plan;
        if plan.copies.is_empty() && plan.builds.is_empty() && plan.tlas.is_none() {
            return Some(tlas_id);
        }
        let mut pass = graph.add_pass("rt-build").side_effect();
        if plan.tlas.is_some() {
            pass = pass.buffer(tlas_id, BufferUse::AccelerationStructureBuild);
        }
        pass.execute(move |ctx| {
            let cmd = &mut *ctx.cmd;
            let plan = &this.plan;
            let blas = |mesh: u32| this.blas[mesh as usize].buffer.as_ref().expect("planned");
            for (source, mesh) in &plan.copies {
                cmd.compact_acceleration_structure(blas(*mesh), source);
            }
            if !plan.builds.is_empty() {
                let scratch = this.scratch.as_ref().expect("sized in prepare");
                // Earlier frames' builds used the same scratch memory.
                cmd.buffer_barrier(
                    scratch,
                    BufferAccess::AccelerationStructureScratch,
                    BufferAccess::AccelerationStructureScratch,
                );
                for build in &plan.builds {
                    let geometry = meshes[build.mesh as usize].geometry(vertices, indices);
                    cmd.build_blas_at(&geometry, scratch, build.scratch_offset, blas(build.mesh));
                }
            }
            for mesh in plan
                .copies
                .iter()
                .map(|c| c.1)
                .chain(plan.builds.iter().map(|b| b.mesh))
            {
                cmd.buffer_barrier(
                    blas(mesh),
                    BufferAccess::AccelerationStructureWrite,
                    BufferAccess::AccelerationStructureRead,
                );
            }
            if !plan.builds.is_empty() {
                let postbuild = this.postbuild.as_ref().expect("made in prepare");
                cmd.buffer_barrier(
                    postbuild,
                    postbuild_from,
                    BufferAccess::AccelerationStructurePostbuild,
                );
                let built: Vec<&Buffer> = plan.builds.iter().map(|b| blas(b.mesh)).collect();
                cmd.write_compacted_sizes(&built, postbuild, 0);
                cmd.buffer_barrier(
                    postbuild,
                    BufferAccess::AccelerationStructurePostbuild,
                    BufferAccess::CopySource,
                );
                cmd.copy_buffer_region(
                    &this.readbacks[plan.readback].0,
                    0,
                    postbuild,
                    0,
                    built.len() as u64 * COMPACTED_SIZE_BYTES,
                );
            }
            match plan.tlas {
                Some((TlasWork::Refit, address, count)) => {
                    cmd.update_tlas(address, count, &tlas.scratch, ctx.res.buffer(tlas_id));
                }
                Some((_, address, count)) => {
                    cmd.build_tlas(address, count, &tlas.scratch, ctx.res.buffer(tlas_id));
                }
                None => {}
            }
            Ok(())
        });
        Some(tlas_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(position: [f32; 3], radius: f32) -> [f32; 4] {
        [position[0], position[1], position[2], radius]
    }

    #[test]
    fn every_live_instance_is_selected_while_they_fit() {
        let mut s = Selector::default();
        s.set(0, at([10.0, 0.0, 0.0], 1.0), Some(0));
        s.set(1, at([3.0, 0.0, 0.0], 1.0), Some(0));
        s.set(2, at([1.0, 0.0, 0.0], 0.5), None);
        s.set(3, at([0.0, 0.0, 50.0], 45.0), Some(1));
        assert!(s.update([0.0; 3], 3));
        assert_eq!((s.selected(), s.left_out()), (&[0, 1, 3][..], 0));
        // Nothing came or went: the same selection, wherever the camera is.
        assert!(!s.update([100.0, 0.0, 0.0], 3));
        // One dies, another comes.
        assert_eq!(s.set(1, at([3.0, 0.0, 0.0], 1.0), None), Some(0));
        s.set(2, at([1.0, 0.0, 0.0], 0.5), Some(2));
        assert!(s.update([0.0; 3], 3));
        assert_eq!(s.selected(), &[0, 2, 3]);
    }

    #[test]
    fn past_the_budget_the_nearest_are_gathered_over_frames() {
        // A row of instances one metre apart along x, every tenth one dead.
        let mut s = Selector::default();
        let count = 100_000u32;
        for i in 0..count {
            let alive = !i.is_multiple_of(10);
            s.set(i, at([i as f32, 0.0, 0.0], 0.25), alive.then_some(i % 3));
        }
        let live = count - count / 10;
        // The first selection takes one frame: the 1,000 nearest of x = 0.
        assert!(s.update([0.0; 3], 1000));
        let first = s.selected().to_vec();
        assert_eq!((first.len(), s.left_out()), (1000, live - 1000));
        assert!(first.iter().all(|&i| !i.is_multiple_of(10)));
        assert_eq!(*first.last().expect("some"), 1111);
        // The camera moves to x = 50,000: the next selection is gathered over the frames.
        let camera = [50_000.0, 0.0, 0.0];
        let mut frames = 1;
        while !s.update(camera, 1000) {
            frames += 1;
            assert!(
                frames <= GATHER_FRAMES,
                "gathered within {GATHER_FRAMES} frames"
            );
        }
        // The cut (1.5 times the last farthest, plus a margin) is a distance from the camera:
        // the nearest are still in it.
        let near = s.selected().to_vec();
        assert_eq!(near.len(), 1000);
        let farthest = near
            .iter()
            .map(|&i| (i as f32 - 50_000.0).abs())
            .fold(0.0, f32::max);
        assert!(
            farthest < 560.0,
            "the nearest 1,000 live instances: {farthest}"
        );
        assert!(near.iter().all(|&i| !i.is_multiple_of(10)));
        // Standing still: gathered again, the same selection.
        for _ in 0..GATHER_FRAMES {
            assert!(!s.update(camera, 1000));
        }
        assert_eq!(s.selected(), &near[..]);
    }

    #[test]
    fn the_tlas_is_kept_refitted_or_built() {
        assert_eq!(tlas_work(false, false, false, 0), TlasWork::Build);
        assert_eq!(tlas_work(true, false, false, 0), TlasWork::Keep);
        assert_eq!(tlas_work(true, false, true, 0), TlasWork::Refit);
        assert_eq!(tlas_work(true, false, true, MAX_REFITS), TlasWork::Build);
        assert_eq!(tlas_work(true, true, false, 0), TlasWork::Build);
    }

    #[test]
    fn eviction_takes_the_blas_unused_longest_but_not_this_frames() {
        let meshes = [(true, 7), (false, 1), (true, 3), (true, 9), (true, 3)];
        // Mesh 1 has no BLAS; 2 and 4 tie: the first goes.
        assert_eq!(eviction_victim(meshes.into_iter(), 9), Some(2));
        assert_eq!(
            eviction_victim([(true, 9), (false, 1)].into_iter(), 9),
            None
        );
    }
}
