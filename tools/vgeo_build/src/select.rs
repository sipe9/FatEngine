//! LOD selection: the per-cluster test the runtime will run on the GPU, here on the CPU for
//! tests, tools and debug views.

use crate::{ClusterDag, LodBounds};

/// Where the camera is and how world sizes become pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub position: [f32; 3],
    /// Pixels per world unit at distance 1: `viewport height / (2 tan(fov_y / 2))`.
    pub projection_scale: f32,
}

impl View {
    pub fn new(position: [f32; 3], viewport_height: f32, fov_y: f32) -> View {
        View {
            position,
            projection_scale: viewport_height / (2.0 * (fov_y * 0.5).tan()),
        }
    }
}

/// Smallest distance used for projection (inside a sphere the error is "huge", not infinite).
const MIN_DISTANCE: f32 = 1e-6;

/// The error of `lod` projected to the screen, in pixels: `error / distance-to-sphere`.
/// Monotonic up the DAG: a parent's sphere encloses its children's and its error is larger,
/// so its distance is smaller and its projected error larger.
pub fn projected_error(lod: &LodBounds, view: &View) -> f32 {
    if lod.error.is_infinite() {
        return f32::INFINITY;
    }
    let d = [0, 1, 2].map(|i| lod.center[i] - view.position[i]);
    let distance = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() - lod.radius;
    lod.error / distance.max(MIN_DISTANCE) * view.projection_scale
}

/// The clusters to draw for an error threshold of `tau` pixels: those whose own error is
/// within it and whose parent's is not. Always a complete, crack-free cut of the DAG.
pub fn select(dag: &ClusterDag, view: &View, tau: f32) -> Vec<u32> {
    dag.clusters
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            // A root's parent is infinitely coarse: never good enough, even for τ = ∞.
            let parent_too_coarse =
                c.parent_lod.error.is_infinite() || projected_error(&c.parent_lod, view) > tau;
            projected_error(&c.lod, view) <= tau && parent_too_coarse
        })
        .map(|(i, _)| i as u32)
        .collect()
}

/// The triangle list of a selection.
pub fn cut_indices(dag: &ClusterDag, selection: &[u32]) -> Vec<u32> {
    selection
        .iter()
        .flat_map(|c| dag.clusters[*c as usize].indices.iter().copied())
        .collect()
}
