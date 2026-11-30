//! Invariants of a cluster DAG (virtual-geometry.md: offline build, unit tested).

use std::collections::HashMap;

use crate::{BuildSettings, ClusterDag, LodBounds, position_remap};

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let d = [0, 1, 2].map(|i| a[i] - b[i]);
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

/// Whether sphere `inner` lies inside `outer` (with a relative tolerance for float rounding).
pub fn encloses(outer: &LodBounds, inner: &LodBounds) -> bool {
    distance(outer.center, inner.center) + inner.radius
        <= outer.radius * (1.0 + 1e-4) + 1e-6 * (1.0 + outer.radius)
}

fn sorted_triangle(t: &[u32; 3]) -> [u32; 3] {
    // Rotate so the smallest index comes first (keeps the winding).
    let k = (0..3).min_by_key(|i| t[*i]).unwrap_or(0);
    [t[k], t[(k + 1) % 3], t[(k + 2) % 3]]
}

/// Checks every structural invariant; returns the problems found.
pub fn check(dag: &ClusterDag, indices: &[u32], settings: &BuildSettings) -> Vec<String> {
    let mut problems = Vec::new();
    // Level 0 is exactly the source mesh.
    let mut source: Vec<[u32; 3]> = indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(sorted_triangle)
        .collect();
    let mut level0: Vec<[u32; 3]> = dag
        .clusters
        .iter()
        .filter(|c| c.level == 0)
        .flat_map(|c| {
            c.indices
                .as_chunks::<3>()
                .0
                .iter()
                .map(sorted_triangle)
                .collect::<Vec<_>>()
        })
        .collect();
    source.sort_unstable();
    level0.sort_unstable();
    if source != level0 {
        problems.push(format!(
            "level 0 is not the source mesh ({} vs {} triangles)",
            level0.len(),
            source.len()
        ));
    }
    for (i, c) in dag.clusters.iter().enumerate() {
        let tris = c.indices.len() / 3;
        if tris == 0
            || tris > settings.max_triangles
            || c.vertex_count as usize > settings.max_vertices
        {
            problems.push(format!(
                "cluster {i}: {tris} triangles, {} vertices",
                c.vertex_count
            ));
        }
        if c.lod.error > c.parent_lod.error {
            problems.push(format!(
                "cluster {i}: error {} above its parent's {}",
                c.lod.error, c.parent_lod.error
            ));
        }
        if c.group.is_some() && !encloses(&c.parent_lod, &c.lod) {
            problems.push(format!("cluster {i}: LOD sphere not inside its parent's"));
        }
        if c.level == 0 && c.lod.error != 0.0 {
            problems.push(format!("source cluster {i} has error {}", c.lod.error));
        }
    }
    for (g, group) in dag.groups.iter().enumerate() {
        for m in &group.members {
            let c = &dag.clusters[*m as usize];
            if c.group != Some(g as u32) || c.parent_lod != group.lod {
                problems.push(format!("group {g}: member {m} does not point back to it"));
            }
        }
        if group.children.is_empty() {
            problems.push(format!("group {g} produced no clusters"));
        }
        for ch in &group.children {
            let c = &dag.clusters[*ch as usize];
            if c.source_group != Some(g as u32) || c.lod != group.lod {
                problems.push(format!(
                    "group {g}: child {ch} does not carry its LOD bounds"
                ));
            }
        }
        // Simplification reduces.
        let before: usize = group
            .members
            .iter()
            .map(|m| dag.clusters[*m as usize].indices.len())
            .sum();
        let after: usize = group
            .children
            .iter()
            .map(|c| dag.clusters[*c as usize].indices.len())
            .sum();
        if after >= before {
            problems.push(format!(
                "group {g}: {after} indices after simplifying {before}"
            ));
        }
    }
    if dag.roots().next().is_none() {
        problems.push("no root clusters".into());
    }
    problems
}

/// Whether a triangle list (with positions welded) is a closed, consistently oriented
/// surface: every edge used exactly twice, once in each direction. Returns the first problem.
pub fn closed_surface(positions: &[[f32; 3]], indices: &[u32]) -> Result<(), String> {
    let remap = position_remap(positions);
    let mut directed: HashMap<(u32, u32), u32> = HashMap::new();
    for t in indices.as_chunks::<3>().0.iter() {
        let v = [t[0], t[1], t[2]].map(|i| remap[i as usize]);
        if v[0] == v[1] || v[1] == v[2] || v[2] == v[0] {
            return Err(format!("degenerate triangle {v:?}"));
        }
        for k in 0..3 {
            *directed.entry((v[k], v[(k + 1) % 3])).or_insert(0) += 1;
        }
    }
    for ((a, b), count) in &directed {
        if *count != 1 {
            return Err(format!("edge {a}->{b} used {count} times in one direction"));
        }
        if directed.get(&(*b, *a)) != Some(&1) {
            return Err(format!("edge {a}-{b} is open (a crack or hole)"));
        }
    }
    Ok(())
}
