//! Pictures of LOD cuts (`fe-vgeo view`): clusters drawn with the reference path tracer, each
//! in its own colour or coloured by level, so the DAG can be looked at.

use std::path::Path;

use fe_ref::geometry::Shape;
use fe_ref::glam_vec3 as v3;
use fe_ref::{Camera, Material, RenderSettings, SceneBuilder};

use fe_vgeo_build::ClusterDag;
use fe_vgeo_build::select::{View, select};

/// How clusters are coloured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coloring {
    /// A distinct colour per cluster.
    Cluster,
    /// Level 0 blue, through green and yellow, to red at the coarsest level.
    Level,
}

fn hash_color(i: u32) -> [f64; 3] {
    let mut h = u64::from(i).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= h >> 29;
    let c = |s: u32| 0.25 + 0.6 * f64::from(((h >> s) & 0xFF) as u8) / 255.0;
    [c(0), c(8), c(16)]
}

fn level_color(level: u32, levels: u32) -> [f64; 3] {
    let t = f64::from(level) / f64::from(levels.max(2) - 1);
    let stops = [
        [0.15, 0.35, 0.85],
        [0.2, 0.75, 0.3],
        [0.95, 0.85, 0.2],
        [0.9, 0.2, 0.15],
    ];
    let x = t * 3.0;
    let k = (x.floor() as usize).min(2);
    let f = x - k as f64;
    [0, 1, 2].map(|c| stops[k][c] * (1.0 - f) + stops[k + 1][c] * f)
}

/// A framing camera for the mesh: (camera, bounding-sphere center, radius).
pub fn frame(positions: &[[f32; 3]]) -> (Camera, [f64; 3], f64) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in positions {
        for k in 0..3 {
            lo[k] = lo[k].min(f64::from(p[k]));
            hi[k] = hi[k].max(f64::from(p[k]));
        }
    }
    let center = [0, 1, 2].map(|k| (lo[k] + hi[k]) * 0.5);
    let radius = (0..3)
        .map(|k| (hi[k] - lo[k]) * 0.5)
        .map(|e| e * e)
        .sum::<f64>()
        .sqrt();
    let dir = v3(0.55, 0.3, 1.0).normalize();
    let camera = Camera {
        position: v3(center[0], center[1], center[2]) + dir * radius * 2.6,
        target: v3(center[0], center[1], center[2]),
        up: v3(0.0, 1.0, 0.0),
        fov_y: 40f64.to_radians(),
    };
    (camera, center, radius)
}

/// Renders the clusters in `selection` to a PNG preview (GPU when `gpu`, otherwise CPU).
pub fn render_cut(
    dag: &ClusterDag,
    positions: &[[f32; 3]],
    selection: &[u32],
    coloring: Coloring,
    camera: &Camera,
    out: &Path,
    gpu: bool,
) -> Result<(), String> {
    let mut b = SceneBuilder::new();
    let levels = dag.levels.len() as u32;
    for c in selection {
        let cluster = &dag.clusters[*c as usize];
        let rgb = match coloring {
            Coloring::Cluster => hash_color(*c),
            Coloring::Level => level_color(cluster.level, levels),
        };
        let material = Material::Lambert {
            albedo: v3(rgb[0], rgb[1], rgb[2]),
        };
        for t in cluster.indices.as_chunks::<3>().0.iter() {
            let p = [t[0], t[1], t[2]].map(|i| {
                let q = positions[i as usize];
                v3(f64::from(q[0]), f64::from(q[1]), f64::from(q[2]))
            });
            b.shape(Shape::Triangle { p }, material, None);
        }
    }
    b.sky(v3(0.55, 0.6, 0.7))
        .directional_light(v3(0.4, 1.0, 0.6), v3(2.2, 2.1, 1.9));
    let scene = b.build();
    let settings = RenderSettings {
        width: 480,
        height: 480,
        samples: 64,
        max_depth: 4,
        ..RenderSettings::default()
    };
    let image = render(&scene, camera, &settings, gpu)?;
    image
        .preview(0.0)
        .save_png(out)
        .map_err(|e| format!("{}: {e}", out.display()))
}

#[cfg(windows)]
fn render(
    scene: &fe_ref::Scene,
    camera: &Camera,
    settings: &RenderSettings,
    gpu: bool,
) -> Result<fe_ref::Render, String> {
    if gpu {
        let library = fe_ref::gpu::compile_library()?;
        return fe_ref::gpu::GpuRenderer::new(false, &library)?.render(scene, camera, settings);
    }
    Ok(fe_ref::render(scene, camera, settings))
}

#[cfg(not(windows))]
fn render(
    scene: &fe_ref::Scene,
    camera: &Camera,
    settings: &RenderSettings,
    _gpu: bool,
) -> Result<fe_ref::Render, String> {
    Ok(fe_ref::render(scene, camera, settings))
}

/// A LOD view as if the camera were `distance_scale` times further away (same framing).
pub fn distant_view(camera: &Camera, center: [f64; 3], distance_scale: f64, viewport: f32) -> View {
    let c = v3(center[0], center[1], center[2]);
    let p = c + (camera.position - c) * distance_scale;
    View::new(
        [p.x as f32, p.y as f32, p.z as f32],
        viewport,
        camera.fov_y as f32,
    )
}

/// The selection for a view at `tau` pixels.
pub fn cut(dag: &ClusterDag, view: &View, tau: f32) -> Vec<u32> {
    select(dag, view, tau)
}
