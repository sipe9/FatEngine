//! Ground-truth ambient occlusion (TESTING.md → Global illumination, M7.6):
//! - An open plane is unoccluded.
//! - A step: the floor in front of a long wall of height h sees the cosine-weighted visibility
//!   the analytic form factor gives, (1 + x / √(x² + h²)) / 2 at distance x: closely with many
//!   slices and steps, and brighter by a few hundredths at most with the default ones.
//! - Shading: GTAO darkens the sky's light near the step through the multiple-bounce fit, and
//!   leaves the sun's alone.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::rt::{capture_images, lambert, put, run};
use common::{assert_clean, device, presenter, scene_library, visibility_library};
use fe_math::{Affine3A, Camera, Mat4, Sphere, Vec3, Vec4};
use fe_render::gtao::{GtaoSettings, half_size, multi_bounce};
use fe_render::mesh::{MaterialId, MeshData, Submesh};
use fe_render::scene::Scene;
use fe_render::scene_gpu::ScenePath;
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;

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

/// The floor's albedo.
const ALBEDO: f32 = 0.5;
/// The step's height in metres.
const STEP: f32 = 0.25;

/// The floor (top at y = 0), and with `step` a 20 m long wall of height [`STEP`] whose front
/// face is at z = 0, lit by a uniform sky of `sky` nits and a sun of `sun` lux from above and
/// behind the camera.
fn step_scene(step: bool, sky: f32, sun: f32) -> Scene {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sky = [sky; 3];
    scene.sun.illuminance = sun;
    scene.sun.direction = Vec3::new(0.0, 1.0, 0.6).normalize();
    let floor_material = lambert(&mut scene, [ALBEDO; 3]);
    let floor = scene.add_mesh(slab(Vec3::new(20.0, 0.5, 20.0), floor_material));
    put(
        &mut scene,
        1,
        floor,
        Affine3A::from_translation(Vec3::new(0.0, -0.5, 0.0)),
    );
    if step {
        let wall = scene.add_mesh(slab(Vec3::new(10.0, STEP * 0.5, 0.5), floor_material));
        put(
            &mut scene,
            2,
            wall,
            Affine3A::from_translation(Vec3::new(0.0, STEP * 0.5, -0.5)),
        );
    }
    // Looking down at the floor in front of the wall (no yaw or roll: a line along x on the
    // floor is a row of pixels).
    scene.camera = Camera {
        position: Vec3::new(0.0, 1.0, 1.6),
        target: Vec3::new(0.0, 0.0, 0.15),
        ..Camera::default()
    };
    scene
}

const SIZE: (u32, u32) = (256, 256);

fn gtao_presenter(device: &Arc<Device>, settings: Option<GtaoSettings>) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(ScenePath::Visibility).expect("path");
    p.set_taa(false);
    p.set_gtao(settings);
    p
}

/// Occluders within 2 m (fading from 0.77 m), up to half the height on screen: the step's top
/// edge stays inside the unfaded range for the distances tested.
fn settings() -> GtaoSettings {
    GtaoSettings {
        radius: 2.0,
        max_screen_radius: 0.5,
        ..GtaoSettings::default()
    }
}

/// Where the ray through full-resolution pixel position `(x, y)` meets the floor (y = 0).
fn floor_point(inverse: Mat4, camera: Vec3, x: f32, y: f32) -> Option<Vec3> {
    let ndc = Vec4::new(
        x / SIZE.0 as f32 * 2.0 - 1.0,
        1.0 - y / SIZE.1 as f32 * 2.0,
        1.0,
        1.0,
    );
    let near = inverse * ndc;
    let dir = (near.truncate() / near.w - camera).normalize();
    (dir.y < -1e-4).then(|| camera + dir * (-camera.y / dir.y))
}

/// The analytic visibility of the floor at distance `x` in front of an infinitely long wall of
/// height `h`: one minus the form factor to the wall.
fn step_visibility(x: f32, h: f32) -> f32 {
    0.5 * (1.0 + x / (x * x + h * h).sqrt())
}

/// The raw and blurred GTAO textures of the next frame (visibility, view depth per texel).
fn gtao_images(p: &mut GpuPresenter, scene: &mut Scene) -> (Vec<[f32; 4]>, Vec<[f32; 4]>) {
    let mut images = capture_images(p, scene, &["gtao_raw", "gtao."]);
    let half = half_size(SIZE);
    assert!(images.iter().all(|(size, _)| *size == half));
    let blurred = images.pop().expect("blurred").1;
    let raw = images.pop().expect("raw").1;
    (raw, blurred)
}

#[test]
fn an_open_plane_is_unoccluded() {
    let device = Arc::new(device());
    let mut scene = step_scene(false, 1.0, 0.0);
    let mut p = gtao_presenter(&device, Some(settings()));
    run(&mut p, &mut scene, 1);
    let (raw, blurred) = gtao_images(&mut p, &mut scene);
    drop(p);
    // One texel's two slices scatter around the true value (not clamped before the blur): the
    // raw mean and the blurred minimum.
    let floor: Vec<f32> = raw.iter().filter(|t| t[1] > 0.0).map(|t| t[0]).collect();
    assert!(floor.len() > raw.len() / 2, "the floor fills the view");
    let mean = floor.iter().sum::<f32>() / floor.len() as f32;
    // Away from the edges, where the blur has all of the slice pattern.
    let half = half_size(SIZE);
    let lowest = blurred
        .iter()
        .enumerate()
        .filter(|(i, t)| {
            let (x, y) = (*i as u32 % half.0, *i as u32 / half.0);
            t[1] > 0.0 && (3..half.0 - 3).contains(&x) && (3..half.1 - 3).contains(&y)
        })
        .map(|(_, t)| t[0])
        .fold(1.0f32, f32::min);
    eprintln!("open plane: mean raw visibility {mean:.4}, lowest blurred {lowest:.4}");
    assert!((mean - 1.0).abs() < 0.01, "{mean}");
    assert!(lowest > 0.97, "{lowest}");
    assert_clean(&device);
}

/// GTAO's mean visibility against the form factor's in bands of distance in front of the step,
/// with `settings`: (measured, expected) per band. The raw texels across the middle of each row
/// (the slices' rotation averages out along it).
fn step_bands(device: &Arc<Device>, settings: GtaoSettings) -> Vec<(f32, f32)> {
    let mut scene = step_scene(true, 1.0, 0.0);
    let mut p = gtao_presenter(device, Some(settings));
    run(&mut p, &mut scene, 1);
    let (raw, _) = gtao_images(&mut p, &mut scene);
    drop(p);
    let camera = scene.camera.position;
    let inverse = scene
        .camera
        .view_projection(SIZE.0 as f32 / SIZE.1 as f32)
        .inverse();
    let half = half_size(SIZE);
    let bands = [(0.02f32, 0.06f32), (0.06, 0.12), (0.12, 0.2), (0.2, 0.3)];
    bands
        .into_iter()
        .map(|(near, far)| {
            let (mut measured, mut expected, mut n) = (0.0f64, 0.0f64, 0u32);
            for y in 0..half.1 {
                for x in 0..half.0 {
                    let texel = raw[(y * half.0 + x) as usize];
                    if texel[1] <= 0.0 {
                        continue;
                    }
                    let Some(at) = floor_point(
                        inverse,
                        camera,
                        (2 * x) as f32 + 0.5,
                        (2 * y) as f32 + 0.5,
                    ) else {
                        continue;
                    };
                    if at.z < near || at.z >= far || at.x.abs() > 0.6 {
                        continue;
                    }
                    measured += f64::from(texel[0]);
                    expected += f64::from(step_visibility(at.z, STEP));
                    n += 1;
                }
            }
            assert!(n >= 16, "band {near}–{far}: {n} texels");
            let (measured, expected) = (measured / f64::from(n), expected / f64::from(n));
            eprintln!(
                "  {near:.2}–{far:.2} m from the step: visibility {measured:.4}, form factor {expected:.4} ({n} texels)"
            );
            (measured as f32, expected as f32)
        })
        .collect()
}

#[test]
fn a_step_occludes_as_the_form_factor_says() {
    let device = Arc::new(device());
    // Many slices and steps: GTAO converges on the form factor (to within the heightfield's
    // and the wall's finite length).
    eprintln!("8 slices, 32 steps:");
    let fine = step_bands(
        &device,
        GtaoSettings {
            slices: 8,
            steps: 32,
            ..settings()
        },
    );
    // The default slices and steps: sparse steps miss some of the wall's top edge, so the floor
    // comes out brighter than the truth, never darker.
    eprintln!("the default 2 slices, 8 steps:");
    let default = step_bands(&device, settings());
    let error = |bands: &[(f32, f32)]| {
        bands
            .iter()
            .map(|(m, e)| m - e)
            .fold((f32::MAX, f32::MIN), |(lo, hi), d| (lo.min(d), hi.max(d)))
    };
    let (fine_lo, fine_hi) = error(&fine);
    let (default_lo, default_hi) = error(&default);
    assert!(fine_lo > -0.02 && fine_hi < 0.02, "{fine_lo} {fine_hi}");
    assert!(
        default_lo > -0.02 && default_hi < 0.06,
        "{default_lo} {default_hi}"
    );
    assert_clean(&device);
}

/// The scene colour's luminance (rgb mean) per pixel of the next frame.
fn scene_color(p: &mut GpuPresenter, scene: &mut Scene) -> Vec<f32> {
    capture_images(p, scene, &["scene_color"])
        .remove(0)
        .1
        .iter()
        .map(|c| (c[0] + c[1] + c[2]) / 3.0)
        .collect()
}

#[test]
fn gtao_darkens_the_sky_light_and_not_the_sun() {
    let device = Arc::new(device());
    let mut p = gtao_presenter(&device, None);
    // Sky light: with GTAO against without, along the floor in front of the step.
    let mut sky = step_scene(true, 1.0, 0.0);
    run(&mut p, &mut sky, 1);
    let open = scene_color(&mut p, &mut sky);
    p.set_gtao(Some(settings()));
    run(&mut p, &mut sky, 1);
    let occluded = scene_color(&mut p, &mut sky);
    // Sun light only: GTAO changes nothing.
    let mut sun = step_scene(true, 0.0, 10.0);
    run(&mut p, &mut sun, 1);
    let sun_with = scene_color(&mut p, &mut sun);
    p.set_gtao(None);
    run(&mut p, &mut sun, 1);
    let sun_without = scene_color(&mut p, &mut sun);
    drop(p);

    let camera = sky.camera.position;
    let inverse = sky
        .camera
        .view_projection(SIZE.0 as f32 / SIZE.1 as f32)
        .inverse();
    let (mut near_ratio, mut near_expected, mut near_n) = (0.0f64, 0.0f64, 0u32);
    let (mut far_ratio, mut far_n) = (0.0f64, 0u32);
    for y in 0..SIZE.1 {
        for x in 0..SIZE.0 {
            let i = (y * SIZE.0 + x) as usize;
            let Some(at) = floor_point(inverse, camera, x as f32 + 0.5, y as f32 + 0.5) else {
                continue;
            };
            if at.x.abs() > 0.6 || open[i] <= 0.0 {
                continue;
            }
            let ratio = f64::from(occluded[i] / open[i]);
            if (0.05..0.15).contains(&at.z) {
                near_ratio += ratio;
                near_expected += f64::from(multi_bounce(step_visibility(at.z, STEP), ALBEDO));
                near_n += 1;
            } else if at.z > 0.9 {
                // Within 2 % of open (the form factor at 0.9 m).
                far_ratio += ratio;
                far_n += 1;
            }
        }
    }
    assert!(near_n >= 16 && far_n >= 16, "{near_n} {far_n}");
    let (near_ratio, near_expected) = (
        near_ratio / f64::from(near_n),
        near_expected / f64::from(near_n),
    );
    let far_ratio = far_ratio / f64::from(far_n);
    let sun_change = sun_with
        .iter()
        .zip(&sun_without)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    eprintln!(
        "sky light near the step: {near_ratio:.4} of the open (multiple-bounce fit of the form factor {near_expected:.4}); away from it {far_ratio:.4}; sun light changes by {sun_change:.2e} at most"
    );
    assert!(
        (near_ratio - near_expected).abs() < 0.05,
        "{near_ratio} {near_expected}"
    );
    assert!(far_ratio > 0.97, "{far_ratio}");
    assert!(sun_change < 1e-5, "{sun_change}");
    assert_clean(&device);
}
