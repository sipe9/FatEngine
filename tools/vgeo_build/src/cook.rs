//! Cooking a mesh's virtual geometry (virtual-geometry.md, offline build steps 5–8): the DAG
//! from [`crate::build_with_materials`], quantized and packed into pages
//! ([`fe_asset::vgeo::VirtualGeometry`]), a BVH over cluster groups, and the proxy mesh.

use std::collections::HashMap;

use fe_asset::vgeo::{
    BVH_WIDTH, BvhNode, ClusterVertices, LodSphere, NONE, PAGE_SIZE, Page, VCluster, VGroup,
    VirtualGeometry, describe_cluster, encode_cluster, encoded_size,
};

use crate::{BuildError, BuildSettings, ClusterDag, LodBounds, build_with_materials};

/// A mesh to cook: vertex streams (same length), a triangle list and a material per triangle.
#[derive(Debug, Clone, Copy)]
pub struct SourceMesh<'a> {
    pub positions: &'a [[f32; 3]],
    pub normals: &'a [[f32; 3]],
    pub tangents: Option<&'a [[f32; 4]]>,
    pub uv0: Option<&'a [[f32; 2]]>,
    pub indices: &'a [u32],
    pub materials: &'a [u32],
}

/// Cook settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CookSettings {
    pub build: BuildSettings,
    /// The position grid divides the mesh's largest extent into `2^precision_bits` steps.
    pub precision_bits: u32,
    /// The proxy mesh aims for this fraction of the source triangles (at least the roots).
    pub proxy_fraction: f32,
}

impl Default for CookSettings {
    fn default() -> Self {
        CookSettings {
            build: BuildSettings::default(),
            precision_bits: 16,
            proxy_fraction: 1.0 / 32.0,
        }
    }
}

/// The cooked virtual geometry and the proxy mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct Cooked {
    pub vgeo: VirtualGeometry,
    /// The proxy mesh: per material, a triangle list into the source vertices.
    pub proxy: Vec<(u32, Vec<u32>)>,
    /// The world error of the proxy's cut.
    pub proxy_error: f32,
    pub dag_seconds: f64,
}

fn lod_sphere(l: &LodBounds) -> LodSphere {
    LodSphere {
        center: l.center,
        radius: l.radius,
        error: l.error,
    }
}

/// A sphere around spheres: centred on their bounding box, just large enough for each.
fn enclose(spheres: &[([f32; 3], f32)]) -> ([f32; 3], f32) {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for (c, r) in spheres {
        for k in 0..3 {
            lo[k] = lo[k].min(c[k] - r);
            hi[k] = hi[k].max(c[k] + r);
        }
    }
    let center = [0, 1, 2].map(|k| (lo[k] + hi[k]) * 0.5);
    let radius = spheres
        .iter()
        .map(|(c, r)| {
            let d: f32 = (0..3).map(|k| (c[k] - center[k]).powi(2)).sum();
            d.sqrt() + r
        })
        .fold(0.0, f32::max);
    // A hair larger, so float rounding never breaks containment.
    (center, radius * (1.0 + 1e-6) + 1e-7)
}

/// Cooks the virtual geometry of `mesh`.
pub fn cook(mesh: &SourceMesh<'_>, settings: &CookSettings) -> Result<Cooked, BuildError> {
    let n = mesh.positions.len();
    if mesh.normals.len() != n
        || mesh.tangents.is_some_and(|t| t.len() != n)
        || mesh.uv0.is_some_and(|t| t.len() != n)
    {
        return Err(BuildError("vertex streams differ in length".into()));
    }
    if !(1..=24).contains(&settings.precision_bits) {
        return Err(BuildError("precision_bits must be 1..=24".into()));
    }
    // Snap positions to the encoding grid first: vertices that decode to the same point weld
    // in the DAG too, so nearly coincident seams (e.g. a UV seam computed as sin 2π against
    // sin 0) close instead of leaving pinholes between LOD levels.
    let snapped: Vec<[f32; 3]> = if mesh.positions.iter().flatten().all(|v| v.is_finite()) {
        let (origin, step) = grid(mesh.positions, settings.precision_bits);
        mesh.positions
            .iter()
            .map(|p| {
                [0, 1, 2].map(|k| {
                    let q = ((p[k] - origin[k]) / step).round().max(0.0) as u32;
                    origin[k] + q as f32 * step
                })
            })
            .collect()
    } else {
        // Rejected by the build below.
        mesh.positions.to_vec()
    };
    let mesh = SourceMesh {
        positions: &snapped,
        ..*mesh
    };
    let dag = build_with_materials(
        mesh.positions,
        mesh.indices,
        mesh.materials,
        &settings.build,
    )?;
    let dag_seconds = dag.seconds;
    let vgeo = encode(&mesh, &dag, settings)?;
    let (proxy, proxy_error) = proxy(&dag, mesh.indices.len() / 3, settings.proxy_fraction);
    Ok(Cooked {
        vgeo,
        proxy,
        proxy_error,
        dag_seconds,
    })
}

/// The position grid of a mesh: origin and step.
fn grid(positions: &[[f32; 3]], bits: u32) -> ([f32; 3], f32) {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for p in positions {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let extent = (0..3).map(|k| hi[k] - lo[k]).fold(0.0f32, f32::max);
    let step = if extent > 0.0 {
        extent / (1u32 << bits) as f32
    } else {
        1e-6
    };
    (lo, step)
}

fn encode(
    mesh: &SourceMesh<'_>,
    dag: &ClusterDag,
    settings: &CookSettings,
) -> Result<VirtualGeometry, BuildError> {
    let (origin, step) = grid(mesh.positions, settings.precision_bits);
    let quantize =
        |p: &[f32; 3]| [0, 1, 2].map(|k| ((p[k] - origin[k]) / step).round().max(0.0) as u32);

    // Page order: roots first, then coarse to fine, each group's children together.
    let mut order: Vec<u32> = (0..dag.clusters.len() as u32).collect();
    order.sort_by_key(|c| {
        let cl = &dag.clusters[*c as usize];
        (
            cl.group.is_some(),
            std::cmp::Reverse(cl.level),
            cl.source_group.unwrap_or(u32::MAX),
            *c,
        )
    });

    let mut records: Vec<Option<VCluster>> = vec![None; dag.clusters.len()];
    let mut pages: Vec<Page> = vec![Page { bytes: Vec::new() }];
    let mut root_pages = 0u32;
    for c in order {
        let cl = &dag.clusters[c as usize];
        // Local vertices, in first-use order.
        let mut local: HashMap<u32, u32> = HashMap::new();
        let mut source: Vec<u32> = Vec::new();
        let indices: Vec<u32> = cl
            .indices
            .iter()
            .map(|i| {
                *local.entry(*i).or_insert_with(|| {
                    source.push(*i);
                    (source.len() - 1) as u32
                })
            })
            .collect();
        let q: Vec<[u32; 3]> = source
            .iter()
            .map(|i| quantize(&mesh.positions[*i as usize]))
            .collect();
        let normals: Vec<[f32; 3]> = source.iter().map(|i| mesh.normals[*i as usize]).collect();
        let tangents: Option<Vec<[f32; 4]>> = mesh
            .tangents
            .map(|t| source.iter().map(|i| t[*i as usize]).collect());
        let uv0: Option<Vec<[f32; 2]>> = mesh
            .uv0
            .map(|t| source.iter().map(|i| t[*i as usize]).collect());
        let v = ClusterVertices {
            q: &q,
            normals: &normals,
            tangents: tangents.as_deref(),
            uv0: uv0.as_deref(),
            indices: &indices,
        };
        let mut record = VCluster {
            page: 0,
            offset: 0,
            vertex_count: 0,
            triangle_count: 0,
            material: cl.material,
            level: cl.level,
            group: cl.group.unwrap_or(NONE),
            bounds: [
                cl.bounds.center[0],
                cl.bounds.center[1],
                cl.bounds.center[2],
                cl.bounds.radius,
            ],
            lod: lod_sphere(&cl.lod),
            parent_lod: lod_sphere(&cl.parent_lod),
            q_min: [0; 3],
            q_bits: [0; 3],
            attributes: 0,
            uv_min: [0.0; 2],
            uv_scale: [0.0; 2],
        };
        describe_cluster(&v, &mut record);
        let size = encoded_size(
            record.vertex_count,
            record.triangle_count,
            record.q_bits,
            record.attributes,
        );
        let page = pages.last_mut().expect("a page");
        let start = page.bytes.len().div_ceil(4) * 4;
        if start + size > PAGE_SIZE && !page.bytes.is_empty() {
            pages.push(Page { bytes: Vec::new() });
        }
        let page_index = pages.len() - 1;
        let page = &mut pages[page_index];
        let before = page.bytes.len().div_ceil(4) * 4;
        encode_cluster(&v, &record, &mut page.bytes);
        record.page = page_index as u32;
        record.offset = before as u32;
        if cl.group.is_none() {
            root_pages = root_pages.max(page_index as u32 + 1);
        }
        records[c as usize] = Some(record);
    }
    let clusters: Vec<VCluster> = records
        .into_iter()
        .map(|r| r.ok_or_else(|| BuildError("a cluster was not encoded".into())))
        .collect::<Result<_, _>>()?;
    let groups: Vec<VGroup> = dag
        .groups
        .iter()
        .map(|g| VGroup {
            level: g.level,
            lod: lod_sphere(&g.lod),
            members: g.members.clone(),
            children: g.children.clone(),
        })
        .collect();
    let (bvh, bvh_clusters) = build_bvh(&clusters);
    Ok(VirtualGeometry {
        origin,
        step,
        clusters,
        groups,
        bvh,
        bvh_clusters,
        pages,
        root_pages,
        streamed: Vec::new(),
        page_section: 0,
        section: None,
        levels: dag.levels.len() as u32,
        source_triangles: (mesh.indices.len() / 3) as u64,
    })
}

/// A set of clusters sharing a parent (a group's members, or the roots).
struct Leaf {
    clusters: Vec<u32>,
    bounds: ([f32; 3], f32),
    lod: LodSphere,
}

/// A 4-wide BVH over the clusters' parent sets. Node 0 is the root; children always come after
/// their parent.
fn build_bvh(clusters: &[VCluster]) -> (Vec<BvhNode>, Vec<u32>) {
    let mut sets: std::collections::BTreeMap<u32, Vec<u32>> = std::collections::BTreeMap::new();
    for (i, c) in clusters.iter().enumerate() {
        sets.entry(c.group).or_default().push(i as u32);
    }
    let mut leaves: Vec<Leaf> = sets
        .into_values()
        .map(|members| {
            let spheres: Vec<([f32; 3], f32)> = members
                .iter()
                .map(|c| {
                    let b = clusters[*c as usize].bounds;
                    ([b[0], b[1], b[2]], b[3])
                })
                .collect();
            // Members of one group share their parent LOD; roots have an infinite one.
            let parent = clusters[members[0] as usize].parent_lod;
            let lod = if parent.error.is_infinite() {
                let (center, radius) = enclose(&spheres);
                LodSphere {
                    center,
                    radius,
                    error: f32::INFINITY,
                }
            } else {
                parent
            };
            Leaf {
                bounds: enclose(&spheres),
                clusters: members,
                lod,
            }
        })
        .collect();
    let mut nodes: Vec<BvhNode> = Vec::new();
    let mut list: Vec<u32> = Vec::new();
    let count = leaves.len();
    node(&mut leaves[..count], &mut nodes, &mut list);
    (nodes, list)
}

fn node(leaves: &mut [Leaf], nodes: &mut Vec<BvhNode>, list: &mut Vec<u32>) -> u32 {
    let index = nodes.len() as u32;
    if let [leaf] = leaves {
        let first = list.len() as u32;
        list.extend_from_slice(&leaf.clusters);
        nodes.push(BvhNode {
            bounds: [
                leaf.bounds.0[0],
                leaf.bounds.0[1],
                leaf.bounds.0[2],
                leaf.bounds.1,
            ],
            lod: leaf.lod,
            children: [NONE; BVH_WIDTH],
            first_cluster: first,
            cluster_count: leaf.clusters.len() as u32,
        });
        return index;
    }
    nodes.push(BvhNode {
        bounds: [0.0; 4],
        lod: LodSphere {
            center: [0.0; 3],
            radius: 0.0,
            error: 0.0,
        },
        children: [NONE; BVH_WIDTH],
        first_cluster: 0,
        cluster_count: 0,
    });
    // Up to four leaves become children; more are split in half along the longest axis of
    // their centres, then each half again.
    let parts: Vec<&mut [Leaf]> = if leaves.len() <= BVH_WIDTH {
        leaves.chunks_mut(1).collect()
    } else {
        split_longest(leaves);
        let mid = leaves.len() / 2;
        let (a, b) = leaves.split_at_mut(mid);
        split_longest(a);
        split_longest(b);
        let (a1, a2) = a.split_at_mut(a.len() / 2);
        let (b1, b2) = b.split_at_mut(b.len() / 2);
        vec![a1, a2, b1, b2]
    };
    let mut children = [NONE; BVH_WIDTH];
    let mut bounds = Vec::new();
    let mut lods = Vec::new();
    let mut error = 0.0f32;
    for (k, part) in parts.into_iter().enumerate() {
        let child = node(part, nodes, list);
        children[k] = child;
        let c = nodes[child as usize];
        bounds.push(([c.bounds[0], c.bounds[1], c.bounds[2]], c.bounds[3]));
        lods.push((c.lod.center, c.lod.radius));
        error = error.max(c.lod.error);
    }
    let (bc, br) = enclose(&bounds);
    let (lc, lr) = enclose(&lods);
    let n = &mut nodes[index as usize];
    n.children = children;
    n.bounds = [bc[0], bc[1], bc[2], br];
    n.lod = LodSphere {
        center: lc,
        radius: lr,
        error,
    };
    index
}

fn split_longest(leaves: &mut [Leaf]) {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for l in leaves.iter() {
        for k in 0..3 {
            lo[k] = lo[k].min(l.bounds.0[k]);
            hi[k] = hi[k].max(l.bounds.0[k]);
        }
    }
    let axis = (0..3)
        .max_by(|a, b| (hi[*a] - lo[*a]).total_cmp(&(hi[*b] - lo[*b])))
        .unwrap_or(0);
    leaves.sort_by(|a, b| a.bounds.0[axis].total_cmp(&b.bounds.0[axis]));
}

/// The proxy mesh: the cut with the smallest world error whose triangles fit the target.
fn proxy(dag: &ClusterDag, source_triangles: usize, fraction: f32) -> (Vec<(u32, Vec<u32>)>, f32) {
    let target = ((source_triangles as f32 * fraction) as usize).max(dag.root_triangles());
    let cut = |e: f32| -> Vec<u32> {
        dag.clusters
            .iter()
            .enumerate()
            .filter(|(_, c)| c.lod.error <= e && e < c.parent_lod.error)
            .map(|(i, _)| i as u32)
            .collect()
    };
    let triangles = |sel: &[u32]| -> usize {
        sel.iter()
            .map(|c| dag.clusters[*c as usize].indices.len() / 3)
            .sum()
    };
    let mut errors: Vec<f32> = dag
        .clusters
        .iter()
        .map(|c| c.lod.error)
        .filter(|e| e.is_finite())
        .collect();
    errors.sort_by(f32::total_cmp);
    errors.dedup();
    // Cuts get coarser as the error grows: the first that fits.
    let error = errors
        .iter()
        .copied()
        .find(|e| triangles(&cut(*e)) <= target)
        .unwrap_or_else(|| errors.last().copied().unwrap_or(0.0));
    let mut by_material: std::collections::BTreeMap<u32, Vec<u32>> =
        std::collections::BTreeMap::new();
    for c in cut(error) {
        let cl = &dag.clusters[c as usize];
        by_material
            .entry(cl.material)
            .or_default()
            .extend_from_slice(&cl.indices);
    }
    (by_material.into_iter().collect(), error)
}
