//! `fe_vgeo_build`: the offline half of virtual geometry (virtual-geometry.md, M4 item 1).
//!
//! Turns a triangle mesh into a **DAG of cluster groups** with a monotonic error metric, so a
//! renderer can pick a crack-free level of detail per cluster with a purely local test:
//! draw a cluster if `error(cluster) ≤ τ < error(parent)` (see [`select`]).
//!
//! 1. **Clusterize** the mesh into clusters of ≤ 128 triangles (meshoptimizer's meshlet
//!    builder).
//! 2. **Group** neighbouring clusters (meshoptimizer's cluster partitioner, which favours
//!    clusters sharing vertices: METIS-style, fewer boundary edges).
//! 3. **Simplify** each group to ~50% with the vertices it shares with other groups **locked**,
//!    so neighbouring groups at different levels still meet exactly; re-split the result into
//!    clusters. Repeat on the new clusters until nothing simplifies further.
//! 4. **Error metric:** a group's error is the simplifier's error plus the largest error of
//!    its members (a bound on the deviation from the original surface), and its sphere
//!    encloses its members' spheres. Errors therefore never decrease towards the root and
//!    projected errors are monotonic: LOD selection needs no global information.
//!
//! Group boundaries and locks work on **position-welded** vertices, so texture seams
//! (duplicated vertices) neither stop simplification nor open cracks. Clusters keep indices
//! into the source vertex buffer: attributes come along unchanged.
//!
//! **Materials:** every triangle has a material (a submesh), and every cluster holds one
//! material. A group simplifies as a whole (materials do not constrain the geometry, so cuts
//! stay crack-free), then each simplified triangle takes the material of the nearest source
//! triangle of the group that shares a vertex with it. Level 0 keeps every material exactly;
//! coarser levels move borders by at most their simplification error. (Locking material
//! borders instead collapses each material to its own flat cap at the coarsest levels.)
//!
//! This is a tool crate (cooker side): never in packaged builds.

pub mod cook;
pub mod select;
pub mod validate;

use std::time::Instant;

use meshopt::clusterize::{PositionDataAdapter, RadiusDataAdapter};
use meshopt::{SimplifyOptions, VertexDataAdapter};

/// Build settings (`virtual-geometry.md`: cluster size is a cooker setting).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BuildSettings {
    /// Most triangles per cluster (multiple of 4, ≤ 512).
    pub max_triangles: usize,
    /// Most vertices per cluster (≤ 256).
    pub max_vertices: usize,
    /// Clusters per group the partitioner aims for.
    pub group_size: usize,
    /// Fraction of a group's triangles the simplifier aims to keep.
    pub reduction: f32,
    /// A group whose simplified triangle count is above this fraction of its input is "stuck":
    /// its clusters carry over to the next level unchanged.
    pub min_reduction: f32,
}

impl Default for BuildSettings {
    fn default() -> Self {
        BuildSettings {
            max_triangles: 128,
            max_vertices: 128,
            group_size: 8,
            reduction: 0.5,
            min_reduction: 0.85,
        }
    }
}

/// A sphere and the geometric error of the geometry it bounds (world units). Projected to the
/// screen it gives the error in pixels; [`LodBounds::ROOT`] never passes a test.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LodBounds {
    pub center: [f32; 3],
    pub radius: f32,
    pub error: f32,
}

impl LodBounds {
    /// The "parent" of root clusters: infinitely coarse.
    pub const ROOT: LodBounds = LodBounds {
        center: [0.0; 3],
        radius: 0.0,
        error: f32::INFINITY,
    };
}

/// A cluster of triangles.
#[derive(Debug, Clone, PartialEq)]
pub struct Cluster {
    /// Triangle list, indices into the source vertex buffer.
    pub indices: Vec<u32>,
    /// Number of vertices the cluster uses (≤ `max_vertices`).
    pub vertex_count: u32,
    /// DAG level: 0 is the source mesh, higher is coarser.
    pub level: u32,
    /// Tight bounding sphere (culling).
    pub bounds: LodBounds,
    /// This cluster's LOD sphere and error: zero error for source clusters, the error of the
    /// group simplification that produced it otherwise.
    pub lod: LodBounds,
    /// The LOD sphere and error of the group this cluster was simplified in
    /// ([`LodBounds::ROOT`] for root clusters).
    pub parent_lod: LodBounds,
    /// The group this cluster is a member of (simplified in), if any.
    pub group: Option<u32>,
    /// The group whose simplification produced this cluster (`None` at level 0).
    pub source_group: Option<u32>,
    /// The material (submesh) of every triangle in the cluster.
    pub material: u32,
}

/// A group of neighbouring clusters simplified together.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub level: u32,
    /// Member clusters (simplified together).
    pub members: Vec<u32>,
    /// Clusters produced by the simplification.
    pub children: Vec<u32>,
    pub lod: LodBounds,
}

/// Statistics of one DAG level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LevelStats {
    pub level: u32,
    pub clusters: usize,
    pub triangles: usize,
    pub groups: usize,
    pub stuck_groups: usize,
    /// Largest LOD error of the level's clusters.
    pub max_error: f32,
}

/// The cluster DAG of a mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterDag {
    pub clusters: Vec<Cluster>,
    pub groups: Vec<Group>,
    pub levels: Vec<LevelStats>,
    pub seconds: f64,
}

impl ClusterDag {
    pub fn roots(&self) -> impl Iterator<Item = &Cluster> {
        self.clusters.iter().filter(|c| c.group.is_none())
    }

    pub fn root_triangles(&self) -> usize {
        self.roots().map(|c| c.indices.len() / 3).sum()
    }
}

/// Why a mesh cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildError(pub String);

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BuildError {}

/// `remap[v]`: the first vertex with exactly `v`'s position (`-0.0` and `0.0` are equal).
pub fn position_remap(positions: &[[f32; 3]]) -> Vec<u32> {
    let mut first = std::collections::HashMap::with_capacity(positions.len());
    positions
        .iter()
        .enumerate()
        .map(|(i, p)| {
            *first
                .entry(p.map(|v| (v + 0.0).to_bits()))
                .or_insert(i as u32)
        })
        .collect()
}

fn adapter(positions: &[[f32; 3]]) -> VertexDataAdapter<'_> {
    let bytes = meshopt::utilities::typed_to_bytes(positions);
    VertexDataAdapter::new(bytes, 12, 0).expect("tightly packed positions")
}

fn sphere_of_points(positions: &[[f32; 3]], indices: &[u32]) -> LodBounds {
    let points: Vec<[f32; 3]> = indices.iter().map(|i| positions[*i as usize]).collect();
    let s = meshopt::compute_sphere_bounds(
        PositionDataAdapter {
            data: meshopt::utilities::typed_to_bytes(&points),
            position_count: points.len(),
            position_stride: 12,
            position_offset: 0,
        },
        None,
    );
    LodBounds {
        center: s.center,
        radius: s.radius,
        error: 0.0,
    }
}

/// A sphere enclosing spheres.
fn sphere_of_spheres(spheres: &[LodBounds]) -> ([f32; 3], f32) {
    let data: Vec<[f32; 4]> = spheres
        .iter()
        .map(|s| [s.center[0], s.center[1], s.center[2], s.radius])
        .collect();
    let bytes = meshopt::utilities::typed_to_bytes(&data);
    let s = meshopt::compute_sphere_bounds(
        PositionDataAdapter {
            data: bytes,
            position_count: data.len(),
            position_stride: 16,
            position_offset: 0,
        },
        Some(RadiusDataAdapter {
            data: bytes,
            radius_count: data.len(),
            radius_stride: 16,
            radius_offset: 12,
        }),
    );
    (s.center, s.radius)
}

/// Splits a triangle list into one list per material, in material order.
fn by_material(indices: &[u32], materials: &[u32]) -> Vec<(u32, Vec<u32>)> {
    let mut lists: std::collections::BTreeMap<u32, Vec<u32>> = std::collections::BTreeMap::new();
    for (t, tri) in indices.as_chunks::<3>().0.iter().enumerate() {
        lists
            .entry(materials[t])
            .or_default()
            .extend_from_slice(tri);
    }
    lists.into_iter().collect()
}

fn clusterize(
    positions: &[[f32; 3]],
    indices: &[u32],
    settings: &BuildSettings,
) -> Vec<(Vec<u32>, u32)> {
    let meshlets = meshopt::build_meshlets(
        indices,
        &adapter(positions),
        settings.max_vertices,
        settings.max_triangles,
        0.0,
    );
    meshlets
        .iter()
        .map(|m| {
            let tris = m
                .triangles
                .iter()
                .map(|t| m.vertices[*t as usize])
                .collect();
            (tris, m.vertices.len() as u32)
        })
        .collect()
}

fn check_input(
    positions: &[[f32; 3]],
    indices: &[u32],
    materials: &[u32],
    settings: &BuildSettings,
) -> Result<(), BuildError> {
    if indices.is_empty() || !indices.len().is_multiple_of(3) {
        return Err(BuildError("the mesh needs a triangle list".into()));
    }
    if materials.len() != indices.len() / 3 {
        return Err(BuildError(format!(
            "{} triangle materials for {} triangles",
            materials.len(),
            indices.len() / 3
        )));
    }
    if let Some(bad) = indices.iter().find(|i| **i as usize >= positions.len()) {
        return Err(BuildError(format!(
            "index {bad} is out of range ({} vertices)",
            positions.len()
        )));
    }
    if positions.iter().flatten().any(|v| !v.is_finite()) {
        return Err(BuildError("vertex positions must be finite".into()));
    }
    if !settings.max_triangles.is_multiple_of(4)
        || !(4..=512).contains(&settings.max_triangles)
        || !(3..=256).contains(&settings.max_vertices)
        || settings.group_size < 2
    {
        return Err(BuildError(format!("unsupported settings: {settings:?}")));
    }
    Ok(())
}

/// Splits simplified triangles by material: each takes the material of the nearest (by
/// centroid) member triangle sharing a welded vertex with it.
fn assign_materials(
    positions: &[[f32; 3]],
    remap: &[u32],
    clusters: &[Cluster],
    members: &[u32],
    simplified: &[u32],
) -> Vec<(u32, Vec<u32>)> {
    let centroid = |t: &[u32]| {
        let mut c = [0.0f32; 3];
        for i in t {
            for (k, v) in positions[*i as usize].iter().enumerate() {
                c[k] += v / 3.0;
            }
        }
        c
    };
    let mut source: Vec<([f32; 3], u32)> = Vec::new();
    let mut touching: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    for c in members {
        let cluster = &clusters[*c as usize];
        for t in cluster.indices.as_chunks::<3>().0 {
            let id = source.len() as u32;
            source.push((centroid(t), cluster.material));
            for i in t {
                touching.entry(remap[*i as usize]).or_default().push(id);
            }
        }
    }
    let single = source.iter().all(|(_, m)| *m == source[0].1);
    let mut lists: std::collections::BTreeMap<u32, Vec<u32>> = std::collections::BTreeMap::new();
    for t in simplified.as_chunks::<3>().0 {
        let material = if single {
            source[0].1
        } else {
            let c = centroid(t);
            let d2 = |s: &([f32; 3], u32)| {
                (0..3)
                    .map(|k| (s.0[k] - c[k]) * (s.0[k] - c[k]))
                    .sum::<f32>()
            };
            let near = t
                .iter()
                .filter_map(|i| touching.get(&remap[*i as usize]))
                .flatten()
                .map(|id| &source[*id as usize])
                .min_by(|a, b| d2(a).total_cmp(&d2(b)));
            near.or_else(|| source.iter().min_by(|a, b| d2(a).total_cmp(&d2(b))))
                .map_or(0, |s| s.1)
        };
        lists.entry(material).or_default().extend_from_slice(t);
    }
    lists.into_iter().collect()
}

/// Builds the cluster DAG of a triangle mesh with a single material.
pub fn build(
    positions: &[[f32; 3]],
    indices: &[u32],
    settings: &BuildSettings,
) -> Result<ClusterDag, BuildError> {
    build_with_materials(positions, indices, &vec![0; indices.len() / 3], settings)
}

/// Builds the cluster DAG of a triangle mesh; `materials[t]` is triangle `t`'s material.
pub fn build_with_materials(
    positions: &[[f32; 3]],
    indices: &[u32],
    materials: &[u32],
    settings: &BuildSettings,
) -> Result<ClusterDag, BuildError> {
    check_input(positions, indices, materials, settings)?;
    let start = Instant::now();
    let remap = position_remap(positions);
    let vertices = adapter(positions);
    let mut clusters: Vec<Cluster> = Vec::new();
    for (material, list) in by_material(indices, materials) {
        for (tris, vertex_count) in clusterize(positions, &list, settings) {
            let bounds = sphere_of_points(positions, &tris);
            clusters.push(Cluster {
                indices: tris,
                vertex_count,
                level: 0,
                bounds,
                lod: bounds,
                parent_lod: LodBounds::ROOT,
                group: None,
                source_group: None,
                material,
            });
        }
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut levels = Vec::new();
    // Clusters still to be simplified (the current level's cut).
    let mut pending: Vec<u32> = (0..clusters.len() as u32).collect();
    let mut level = 0u32;
    loop {
        let level_triangles: usize = pending
            .iter()
            .map(|c| clusters[*c as usize].indices.len() / 3)
            .sum();
        let max_error = pending
            .iter()
            .map(|c| clusters[*c as usize].lod.error)
            .fold(0.0f32, f32::max);
        if pending.len() <= 1 {
            levels.push(LevelStats {
                level,
                clusters: pending.len(),
                triangles: level_triangles,
                groups: 0,
                stuck_groups: 0,
                max_error,
            });
            break;
        }

        // Group neighbouring clusters (adjacency through welded positions).
        let mut cluster_indices = Vec::new();
        let mut counts = Vec::new();
        for c in &pending {
            let tris = &clusters[*c as usize].indices;
            cluster_indices.extend(tris.iter().map(|i| remap[*i as usize]));
            counts.push(tris.len() as u32);
        }
        let mut partition = vec![0u32; pending.len()];
        // Once the rest fits in one group, group it all: a single group locks nothing, so the
        // coarsest levels keep simplifying instead of stalling on each other's locks.
        let group_count = if pending.len() <= settings.group_size {
            1
        } else {
            meshopt::partition_clusters(
                &mut partition,
                &cluster_indices,
                &counts,
                positions.len(),
                settings.group_size,
            )
        };
        let mut level_groups: Vec<Vec<u32>> = vec![Vec::new(); group_count];
        for (k, g) in partition.iter().enumerate() {
            level_groups[*g as usize].push(pending[k]);
        }
        level_groups.retain(|g| !g.is_empty());

        // Lock every welded position used by more than one group.
        let mut owner = vec![u32::MAX; positions.len()];
        let mut shared = vec![false; positions.len()];
        for (g, members) in level_groups.iter().enumerate() {
            for c in members {
                for i in &clusters[*c as usize].indices {
                    let p = remap[*i as usize] as usize;
                    if owner[p] == u32::MAX {
                        owner[p] = g as u32;
                    } else if owner[p] != g as u32 {
                        shared[p] = true;
                    }
                }
            }
        }
        let locks: Vec<bool> = remap.iter().map(|p| shared[*p as usize]).collect();
        // Pruning removes whole disconnected parts (wires, bolts) that cannot simplify further,
        // but ignores locks: only safe when nothing is shared with another group.
        let mut options = SimplifyOptions::Sparse | SimplifyOptions::ErrorAbsolute;
        if !shared.iter().any(|s| *s) {
            options |= SimplifyOptions::Prune;
        }

        let mut next = Vec::new();
        let mut stuck = 0;
        let level_group_count = level_groups.len();
        for members in level_groups {
            let group_indices: Vec<u32> = members
                .iter()
                .flat_map(|c| clusters[*c as usize].indices.iter().copied())
                .collect();
            let triangles = group_indices.len() / 3;
            let target = ((triangles as f32 * settings.reduction) as usize).max(1) * 3;
            let mut simplify_error = 0.0f32;
            let simplified = meshopt::simplify_with_locks(
                &group_indices,
                &vertices,
                &locks,
                target,
                f32::MAX,
                options,
                Some(&mut simplify_error),
            );
            if simplified.len() as f32 > group_indices.len() as f32 * settings.min_reduction
                || simplified.is_empty()
            {
                // Stuck: the members carry over to the next level as they are.
                stuck += 1;
                next.extend(members);
                continue;
            }
            // The group's LOD bounds enclose its members' and bound their deviation.
            let member_lods: Vec<LodBounds> =
                members.iter().map(|c| clusters[*c as usize].lod).collect();
            let (center, radius) = sphere_of_spheres(&member_lods);
            let child_error = member_lods.iter().map(|l| l.error).fold(0.0f32, f32::max);
            let lod = LodBounds {
                center,
                radius,
                error: child_error + simplify_error,
            };
            let group_index = groups.len() as u32;
            for c in &members {
                let cluster = &mut clusters[*c as usize];
                cluster.parent_lod = lod;
                cluster.group = Some(group_index);
            }
            let simplified = assign_materials(positions, &remap, &clusters, &members, &simplified);
            let mut children = Vec::new();
            for (material, list) in &simplified {
                for (tris, vertex_count) in clusterize(positions, list, settings) {
                    let index = clusters.len() as u32;
                    clusters.push(Cluster {
                        bounds: sphere_of_points(positions, &tris),
                        indices: tris,
                        vertex_count,
                        level: level + 1,
                        lod,
                        parent_lod: LodBounds::ROOT,
                        group: None,
                        source_group: Some(group_index),
                        material: *material,
                    });
                    children.push(index);
                    next.push(index);
                }
            }
            groups.push(Group {
                level,
                members,
                children,
                lod,
            });
        }
        levels.push(LevelStats {
            level,
            clusters: pending.len(),
            triangles: level_triangles,
            groups: level_group_count,
            stuck_groups: stuck,
            max_error,
        });
        if stuck == level_group_count {
            // Nothing simplified further: the remaining clusters are the roots.
            break;
        }
        pending = next;
        level += 1;
    }
    Ok(ClusterDag {
        clusters,
        groups,
        levels,
        seconds: start.elapsed().as_secs_f64(),
    })
}

#[cfg(test)]
mod tests;
