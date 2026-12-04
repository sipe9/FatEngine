//! RT reflections (TESTING.md → Global illumination, M7.7):
//! - A mirror-like metal floor reflects sunlit boxes as the reference path tracer does.
//! - A glossy metal floor's blurred reflection converges on the reference's.
//! - An open mirror floor under a uniform sky reflects it as the split-sum weight says.
//! - Rough surfaces are left alone (the probes' or the sky's specular light stays).
//! - A converged view is stable from frame to frame.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::rt::{capture, lambert, put, rt_presenter, run, scene_reference};
use common::{assert_clean, device};
use fe_math::{Affine3A, Camera, Sphere, Vec3};
use fe_render::GpuPresenter;
use fe_render::mesh::{MaterialData, MaterialId, MeshData, Submesh};
use fe_render::reflections::ReflectionSettings;
use fe_render::scene::Scene;
use fe_render::scene_gpu::{DebugView, ScenePath, SceneReference};
use fe_render::types::SceneVertex;

/// A box with half extents `half` around the origin, faces outwards.
fn slab(half: Vec3, material: MaterialId) -> MeshData {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let h = half.to_array();
    for axis in 0..3 {
        for sign in [-1.0f32, 1.0] {
            let mut n = [0.0f32; 3];
            n[axis] = sign;
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            let mut t = [0.0f32; 3];
            t[u] = 1.0;
            let base = vertices.len() as u32;
            for (a, b) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let mut p = [0.0f32; 3];
                p[axis] = sign * h[axis];
                p[u] = a * h[u];
                p[v] = b * h[v];
                vertices.push(SceneVertex {
                    position: p,
                    normal: n,
                    tangent: [t[0], t[1], t[2], 1.0],
                    uv: [a * 0.5 + 0.5, b * 0.5 + 0.5],
                });
            }
            if sign > 0.0 {
                indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
            } else {
                indices.extend([base, base + 2, base + 1, base, base + 3, base + 2]);
            }
        }
    }
    MeshData {
        name: "slab".into(),
        vertices,
        indices,
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 36,
            material,
        }],
        bounds: Sphere::new(Vec3::ZERO, half.length()),
        virtual_geometry: None,
        page_source: None,
    }
}

fn metal(scene: &mut Scene, color: [f32; 3], roughness: f32) -> MaterialId {
    scene.add_material(MaterialData {
        base_color: [color[0], color[1], color[2], 1.0],
        metallic: 1.0,
        roughness,
        specular: 1.0,
        ..MaterialData::default_material()
    })
}

const SIZE: (u32, u32) = (96, 96);
/// The floor's instance key (its slot in the RT debug view is the first).
const FLOOR: u64 = 1;

/// A metal floor of `roughness` (top at y = 0) under a sky of `sky` nits and a sun of `sun` lux
/// from behind the camera, with a red and a green box standing on it if `boxes`.
fn floor_scene(roughness: f32, sky: f32, sun: f32, boxes: bool) -> Scene {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sky = [sky; 3];
    scene.sun.illuminance = sun;
    scene.sun.direction = Vec3::new(0.3, 0.8, 1.0).normalize();
    scene.sun.angular_diameter = 0.0;
    let floor_material = metal(&mut scene, [0.9; 3], roughness);
    let floor = scene.add_mesh(slab(Vec3::new(20.0, 0.5, 20.0), floor_material));
    put(
        &mut scene,
        FLOOR,
        floor,
        Affine3A::from_translation(Vec3::new(0.0, -0.5, 0.0)),
    );
    if boxes {
        let red = lambert(&mut scene, [0.8, 0.15, 0.1]);
        let green = lambert(&mut scene, [0.15, 0.7, 0.2]);
        let cube_red = scene.add_mesh(slab(Vec3::splat(0.5), red));
        let cube_green = scene.add_mesh(slab(Vec3::splat(0.5), green));
        put(
            &mut scene,
            2,
            cube_red,
            Affine3A::from_translation(Vec3::new(-0.7, 0.5, -2.0)),
        );
        put(
            &mut scene,
            3,
            cube_green,
            Affine3A::from_translation(Vec3::new(0.7, 0.5, -2.6)),
        );
    }
    scene.camera = Camera {
        position: Vec3::new(0.0, 1.0, 2.0),
        target: Vec3::new(0.0, 0.0, -1.5),
        ..Camera::default()
    };
    scene
}

fn presenter(device: &Arc<Device>) -> GpuPresenter {
    let mut p = rt_presenter(device, SIZE, DebugView::Off);
    p.set_scene_path(ScenePath::Visibility).expect("path");
    p
}

use fe_rhi_d3d12::Device;

/// Pixels whose primary ray hits the floor, away from other instances (the RT debug view's
/// slots, each pixel's 3 × 3 neighbourhood on the floor).
fn floor_pixels(p: &mut GpuPresenter, scene: &mut Scene) -> Vec<bool> {
    p.set_debug_view(DebugView::RayTraced);
    run(p, scene, 1);
    let view = capture(p, scene, &["rt_view"]).remove(0);
    p.set_debug_view(DebugView::Off);
    let ids: Vec<u32> = view.iter().map(|c| c[3].round() as u32).collect();
    let floor_id = ids[(SIZE.1 - 1) as usize * SIZE.0 as usize + SIZE.0 as usize / 2];
    assert!(floor_id > 0, "the floor fills the bottom of the view");
    let (w, h) = (SIZE.0 as i32, SIZE.1 as i32);
    (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| {
            (-1..=1).all(|dy| {
                (-1..=1).all(|dx| {
                    let (qx, qy) = (x + dx, y + dy);
                    qx >= 0
                        && qy >= 0
                        && qx < w
                        && qy < h
                        && ids[(qy * w + qx) as usize] == floor_id
                })
            })
        })
        .collect()
}

/// The raster's scene colour after `frames` frames (rgb).
fn raster(p: &mut GpuPresenter, scene: &mut Scene, frames: u32) -> Vec<[f32; 3]> {
    run(p, scene, frames);
    capture(p, scene, &["scene_color"])
        .remove(0)
        .into_iter()
        .map(|c| [c[0], c[1], c[2]])
        .collect()
}

/// The reference on the scene: one bounce off the floor (the hit's direct light and what its
/// BSDF ray sees), 1,024 samples through pixel centres.
fn reference(p: &mut GpuPresenter, scene: &mut Scene) -> Vec<[f32; 3]> {
    p.set_debug_view(DebugView::Reference);
    let image = scene_reference(
        p,
        scene,
        SceneReference {
            samples_per_frame: 128,
            max_samples: 1024,
            max_depth: 2,
            pixel_center: true,
            ..SceneReference::default()
        },
    );
    p.set_debug_view(DebugView::Off);
    image.mean
}

fn lum(c: [f32; 3]) -> f64 {
    f64::from(0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2])
}

/// Over the floor's pixels where the reference is lit: the raster's light over the reference's;
/// over 4 × 4 blocks wholly on the floor (the reference's noise averaged), the relative L1 error
/// of their means (Σ |ours − reference| / Σ reference); the pixel count.
fn agreement(ours: &[[f32; 3]], truth: &[[f32; 3]], mask: &[bool]) -> (f64, f64, usize) {
    let (mut a, mut b, mut n) = (0.0, 0.0, 0usize);
    for i in 0..ours.len() {
        if !mask[i] || lum(truth[i]) < 1e-3 {
            continue;
        }
        a += lum(ours[i]);
        b += lum(truth[i]);
        n += 1;
    }
    let (w, h) = (SIZE.0 as usize, SIZE.1 as usize);
    let (mut error, mut total) = (0.0f64, 0.0f64);
    for by in (0..h - 3).step_by(4) {
        for bx in (0..w - 3).step_by(4) {
            let pixels: Vec<usize> = (0..16).map(|k| (by + k / 4) * w + bx + k % 4).collect();
            if !pixels.iter().all(|&i| mask[i]) {
                continue;
            }
            let ours_sum: f64 = pixels.iter().map(|&i| lum(ours[i])).sum();
            let truth_sum: f64 = pixels.iter().map(|&i| lum(truth[i])).sum();
            error += (ours_sum - truth_sum).abs();
            total += truth_sum;
        }
    }
    (a / b, error / total.max(1e-12), n)
}

#[test]
fn a_mirror_floor_reflects_the_boxes_as_the_reference_does() {
    let device = Arc::new(device());
    // A black sky: only the sunlit boxes' reflections light the floor.
    let mut scene = floor_scene(0.05, 0.0, 10.0, true);
    let mut p = presenter(&device);
    p.set_reflections(Some(ReflectionSettings::default()));
    let mask = floor_pixels(&mut p, &mut scene);
    let ours = raster(&mut p, &mut scene, 16);
    let truth = reference(&mut p, &mut scene);
    p.set_reflections(None);
    let without = raster(&mut p, &mut scene, 1);
    drop(p);
    let (ratio, error, n) = agreement(&ours, &truth, &mask);
    let (ratio_without, _, _) = agreement(&without, &truth, &mask);
    eprintln!(
        "mirror floor: {n} reflecting pixels, light {ratio:.4} of the reference, block error {:.1} % (without reflections {ratio_without:.4})",
        error * 100.0
    );
    assert!(n > 200, "{n} reflecting pixels");
    assert!((ratio - 1.0).abs() < 0.05, "{ratio}");
    assert!(error < 0.08, "{error}");
    assert!(
        ratio_without < 0.2,
        "without reflections the boxes are not reflected"
    );
    assert_clean(&device);
}

#[test]
fn a_glossy_floor_converges_on_the_reference() {
    let device = Arc::new(device());
    let mut scene = floor_scene(0.2, 0.0, 10.0, true);
    let mut p = presenter(&device);
    p.set_reflections(Some(ReflectionSettings::default()));
    let mask = floor_pixels(&mut p, &mut scene);
    let ours = raster(&mut p, &mut scene, 48);
    let truth = reference(&mut p, &mut scene);
    drop(p);
    let (ratio, error, n) = agreement(&ours, &truth, &mask);
    eprintln!(
        "glossy floor: {n} reflecting pixels, light {ratio:.4} of the reference, block error {:.1} %",
        error * 100.0
    );
    assert!(n > 200, "{n} reflecting pixels");
    assert!((ratio - 1.0).abs() < 0.08, "{ratio}");
    assert!(error < 0.12, "{error}");
    assert_clean(&device);
}

#[test]
fn an_open_mirror_floor_reflects_a_uniform_sky() {
    let device = Arc::new(device());
    let mut scene = floor_scene(0.05, 1.0, 0.0, false);
    let mut p = presenter(&device);
    p.set_reflections(Some(ReflectionSettings::default()));
    let mask = floor_pixels(&mut p, &mut scene);
    let ours = raster(&mut p, &mut scene, 4);
    let truth = reference(&mut p, &mut scene);
    // Without reflections the sky's specular light is the same split sum: the same image.
    p.set_reflections(None);
    let without = raster(&mut p, &mut scene, 1);
    drop(p);
    let (ratio, error, n) = agreement(&ours, &truth, &mask);
    let (same, _, _) = agreement(&ours, &without, &mask);
    eprintln!(
        "open mirror floor under a uniform sky: light {ratio:.4} of the reference (block error {:.1} %), {same:.5} of the probes' (sky's) specular light",
        error * 100.0
    );
    assert!(n > 2000, "{n}");
    assert!((ratio - 1.0).abs() < 0.03, "{ratio}");
    assert!((same - 1.0).abs() < 0.002, "{same}");
    assert_clean(&device);
}

#[test]
fn rough_surfaces_are_left_alone() {
    let device = Arc::new(device());
    let mut scene = floor_scene(0.6, 1.0, 10.0, true);
    let mut p = presenter(&device);
    let without = raster(&mut p, &mut scene, 1);
    p.set_reflections(Some(ReflectionSettings::default()));
    let with = raster(&mut p, &mut scene, 2);
    drop(p);
    let worst = with
        .iter()
        .zip(&without)
        .flat_map(|(a, b)| (0..3).map(move |c| (a[c] - b[c]).abs()))
        .fold(0.0f32, f32::max);
    eprintln!("rough floor: reflections change the image by {worst:.2e} at most");
    assert!(worst < 1e-5, "{worst}");
    assert_clean(&device);
}

#[test]
fn a_converged_glossy_view_is_stable() {
    let device = Arc::new(device());
    let mut scene = floor_scene(0.2, 0.2, 10.0, true);
    let mut p = presenter(&device);
    p.set_reflections(Some(ReflectionSettings::default()));
    let mask = floor_pixels(&mut p, &mut scene);
    let a = raster(&mut p, &mut scene, 48);
    let b = raster(&mut p, &mut scene, 1);
    drop(p);
    let (mut diff, mut total) = (0.0f64, 0.0f64);
    for i in (0..a.len()).filter(|&i| mask[i]) {
        diff += (lum(a[i]) - lum(b[i])).abs();
        total += lum(a[i]);
    }
    let change = diff / total;
    eprintln!(
        "glossy floor: frame to frame change {:.3} % of its light",
        change * 100.0
    );
    assert!(change < 0.02, "{change}");
    assert_clean(&device);
}
