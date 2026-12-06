//! The world radiance cache (GI v2 step 1, `fe_render::radiance_cache`), on the visibility path
//! (its gather allocates the entries the view asks for):
//!
//! - An emissive white furnace: inside a closed box whose walls glow with luminance `Le` and
//!   reflect a share ρ, entries' rays read the cache at their hits, so every update adds a
//!   bounce: the walls converge to `Le` / (1 − ρ).
//! - Light at 500 m (requirement R1 in `docs/research/gi-v2-design.md`): a wall 30 m away and the
//!   same wall 450 m away, both lit only by the sunlit ground in front of them, get the light an
//!   infinite lit plane gives a vertical wall (half the ground's exitance). v1's probes stopped
//!   at about 60 m.
//! - The Cornell box lit by its emissive ceiling light alone matches the reference over blocks of
//!   pixels.
//!
//! GI's own light is the frame with the cache minus the frame without, the sky black. WARP,
//! validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::rt::{
    blocks, capture, engine_scene_at, inward_box, lambert, put, rt_presenter, run, scene_reference,
    slab,
};
use common::{assert_clean, device};
use fe_math::{Affine3A, Camera, Vec3};
use fe_render::GpuPresenter;
use fe_render::mesh::{MaterialData, MaterialId};
use fe_render::radiance_cache::CacheSettings;
use fe_render::scene::Scene;
use fe_render::scene_gpu::{DebugView, ScenePath, SceneReference};

fn lum(c: [f32; 4]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// A presenter on the visibility path without TAA.
fn cache_presenter(device: &Arc<fe_rhi_d3d12::Device>, size: (u32, u32)) -> GpuPresenter {
    let mut p = rt_presenter(device, size, DebugView::Off);
    p.set_scene_path(ScenePath::Visibility).expect("path");
    p
}

/// A small table for WARP: few slots, updates and warm rays.
fn small(cell: f32, near: f32) -> CacheSettings {
    CacheSettings {
        slots_log2: 14,
        cell,
        near,
        update_budget: 4096,
        warm_rays: 1024,
        ..CacheSettings::default()
    }
}

/// GI's own light seen from `scene.camera` after `frames` frames with the cache, per pixel: the
/// frame with it minus the frame without; and the frame without.
fn cache_light(
    p: &mut GpuPresenter,
    scene: &mut Scene,
    settings: CacheSettings,
    frames: u32,
) -> (Vec<f32>, Vec<f32>) {
    p.set_radiance_cache(Some(settings));
    run(p, scene, frames - 1);
    let with = capture(p, scene, &["scene_color"]).remove(0);
    p.set_radiance_cache(None);
    run(p, scene, 1);
    let without = capture(p, scene, &["scene_color"]).remove(0);
    (
        with.iter()
            .zip(&without)
            .map(|(a, b)| lum(*a) - lum(*b))
            .collect(),
        without.iter().map(|c| lum(*c)).collect(),
    )
}

#[test]
fn an_emissive_white_furnace_converges_to_its_prediction() {
    let device = Arc::new(device());
    let (half, emissive, albedo) = (3.5f32, 0.5f32, 0.5f32);
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sun.illuminance = 0.0;
    scene.sky = [0.0; 3];
    scene.camera = Camera {
        position: Vec3::new(0.1, 0.1, 0.1),
        target: Vec3::new(0.1, 0.1, -3.0),
        fov_y: 80f32.to_radians(),
        ..Camera::default()
    };
    let material = scene.add_material(MaterialData {
        base_color: [albedo, albedo, albedo, 1.0],
        metallic: 0.0,
        roughness: 1.0,
        specular: 0.0,
        emissive: [emissive; 3],
        ..MaterialData::default_material()
    });
    let mesh = scene.add_mesh(inward_box(half, material));
    put(&mut scene, 1, mesh, Affine3A::IDENTITY);
    let size = (48u32, 48u32);
    let mut p = cache_presenter(&device, size);
    // The running mean's first values miss later bounces, a bias that fades once it has become a
    // moving mean. The furnace has no noise (every ray sees the same light), so a short history
    // (32 updates, every entry updated every frame here) tests the bounces' convergence without
    // waiting out a long one. Updates are committed after their pass (deterministic: no ray
    // reads an entry another group is updating), so a frame adds exactly one bounce and the
    // early bias takes 200 frames to fall under 1 % (160 left 1.07 %).
    p.set_radiance_cache(Some(CacheSettings {
        max_updates: 32,
        ..small(0.5, 4.0)
    }));
    const FRAMES: u32 = 200;
    run(&mut p, &mut scene, FRAMES - 1);
    let pixels = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    drop(p);
    let want = emissive / (1.0 - albedo);
    let worst = pixels
        .iter()
        .flat_map(|c| c[..3].iter())
        .map(|v| (v - want).abs() / want)
        .fold(0.0f32, f32::max);
    let mean = pixels.iter().map(|c| lum(*c)).sum::<f32>() / pixels.len() as f32;
    eprintln!(
        "cache furnace after {FRAMES} frames: walls up to {:.3} % off {want} (mean {mean:.4})",
        worst * 100.0
    );
    assert!(worst < 0.01, "walls up to {worst} off {want}");
    assert_clean(&device);
}

/// A wall `width` wide and `height` tall from `min` (its corner nearest the origin) along x or
/// z, 0.5 m thick.
fn wall(scene: &mut Scene, key: u64, material: MaterialId, min: Vec3, size: Vec3) {
    let mesh = scene.add_mesh(slab(size * 0.5, material));
    put(
        scene,
        key,
        mesh,
        Affine3A::from_translation(min + size * 0.5),
    );
}

#[test]
fn walls_at_30_m_and_450_m_get_the_light_of_the_lit_ground_in_front() {
    let device = Arc::new(device());
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sky = [0.0; 3];
    // The sun almost overhead, a little towards +x and -z: the walls' faces towards the camera
    // (+z and -x) get none of it directly.
    scene.sun.direction = Vec3::new(0.05, 1.0, -0.02).normalize();
    let sun = 3.0f32;
    scene.sun.illuminance = sun;
    let (ground_albedo, wall_albedo) = (0.5f32, 0.5f32);
    let ground = lambert(&mut scene, [ground_albedo; 3]);
    let white = lambert(&mut scene, [wall_albedo; 3]);
    let plane = scene.add_mesh(slab(Vec3::new(700.0, 0.1, 700.0), ground));
    put(
        &mut scene,
        1,
        plane,
        Affine3A::from_translation(Vec3::new(0.0, -0.1, 0.0)),
    );
    wall(
        &mut scene,
        2,
        white,
        Vec3::new(-10.0, 0.0, -30.5),
        Vec3::new(20.0, 20.0, 0.5),
    );
    wall(
        &mut scene,
        3,
        white,
        Vec3::new(450.0, 0.0, -10.0),
        Vec3::new(0.5, 20.0, 20.0),
    );
    // The infinite lit plane fills the lower half of a vertical face's hemisphere: irradiance
    // ρ_g · E_sun · cos θ / 2, the face's luminance ρ_w / π times that (the light between the
    // wall and the ground in front adds a few percent).
    let cos_sun = scene.sun.direction.y;
    let want = wall_albedo / std::f32::consts::PI * (ground_albedo * sun * cos_sun * 0.5);
    let size = (64u32, 64u32);
    let eye = Vec3::new(0.0, 5.0, 0.0);
    let measure = |target: Vec3, fov_degrees: f32| {
        let mut scene = scene.clone();
        scene.camera = Camera {
            position: eye,
            target,
            fov_y: fov_degrees.to_radians(),
            far: 2000.0,
            ..Camera::default()
        };
        let mut p = cache_presenter(&device, size);
        let (gi, without) = cache_light(&mut p, &mut scene, small(0.25, 4.0), 96);
        // The wall: not sunlit (the ground is), not the black sky (no GI there).
        let wall: Vec<f32> = gi
            .iter()
            .zip(&without)
            .filter(|(g, w)| **w < 0.05 && **g > 1e-4)
            .map(|(g, _)| *g)
            .collect();
        assert!(
            wall.len() > (size.0 * size.1 / 4) as usize,
            "{} wall pixels",
            wall.len()
        );
        wall.iter().sum::<f32>() / wall.len() as f32
    };
    let near = measure(Vec3::new(0.0, 8.0, -30.0), 40.0);
    let far = measure(Vec3::new(450.0, 8.0, 0.0), 2.4);
    eprintln!(
        "cache light on a wall in front of lit ground: {near:.4} at 30 m, {far:.4} at 450 m (want about {want:.4})"
    );
    for (name, got) in [("30 m", near), ("450 m", far)] {
        assert!(
            (got / want - 1.0).abs() < 0.2,
            "{name}: {got} for about {want}"
        );
    }
    assert!(
        (far / near - 1.0).abs() < 0.15,
        "{far} at 450 m, {near} at 30 m"
    );
    assert_clean(&device);
}

/// Bounces the Cornell box reference follows (the box is open at the front, its walls reflect
/// at most about 0.7: more add little).
const BOUNCES: u32 = 7;

#[test]
fn the_cornell_box_ceiling_light_lights_it_through_the_cache() {
    let device = Arc::new(device());
    // The Cornell box (0.55 m) with its own emissive ceiling light and no other light: all the
    // cache adds is the emitter's light, found only by entries' rays that hit it.
    let setup = fe_ref::scenes::cornell_box();
    let offset = Vec3::ZERO;
    let camera = Camera {
        position: Vec3::new(0.278, 0.273, 0.06),
        target: Vec3::new(0.278, 0.273, 0.6),
        fov_y: 75f32.to_radians(),
        near: 0.01,
        ..Camera::default()
    };
    let scene = engine_scene_at(&setup.scene, camera, offset);
    let size = (64u32, 64u32);
    let lit = {
        let mut p = rt_presenter(&device, size, DebugView::Reference);
        let mut scene = scene.clone();
        scene_reference(
            &mut p,
            &mut scene,
            SceneReference {
                samples_per_frame: 256,
                max_samples: 2048,
                max_depth: BOUNCES + 1,
                roulette_depth: 16,
                pixel_center: true,
                ..SceneReference::default()
            },
        )
    };
    // The box is a tenth of the game's Cornell room: cells and levels a tenth as large.
    const FRAMES: u32 = 128;
    let mut scene = scene.clone();
    let mut p = cache_presenter(&device, size);
    let (ours, without) = cache_light(&mut p, &mut scene, small(0.025, 0.4), FRAMES);
    drop(p);
    let n = (size.0 * size.1) as usize;
    let truth: Vec<f32> = (0..n)
        .map(|i| {
            let [r, g, b] = lit.mean[i];
            lum([r, g, b, 0.0])
        })
        .collect();
    // Pixels on the box, not the emitter itself (the engine shows only the emitter without GI:
    // it has no area light shading).
    let keep: Vec<bool> = (0..n)
        .map(|i| truth[i] > 0.0 && without[i] <= 0.0)
        .collect();
    let block = 8;
    let a = blocks(&ours, &keep, size, block);
    let b = blocks(&truth, &keep, size, block);
    let mut errors: Vec<f64> = a
        .iter()
        .zip(&b)
        .filter_map(|(a, b)| Some((a.as_ref()? - b.as_ref()?) / b.as_ref()?))
        .collect();
    let (sum_a, sum_b) = a
        .iter()
        .zip(&b)
        .filter_map(|(a, b)| Some((a.as_ref()?, b.as_ref()?)))
        .fold((0.0, 0.0), |(x, y), (a, b)| (x + a, y + b));
    errors.sort_by(|x, y| x.abs().total_cmp(&y.abs()));
    let median = errors[errors.len() / 2].abs();
    let p90 = errors[errors.len() * 9 / 10].abs();
    eprintln!(
        "cornell box ceiling light through the cache after {FRAMES} frames: mean ratio {:.4}, block errors median {:.3} p90 {:.3} over {} blocks",
        sum_a / sum_b,
        median,
        p90,
        errors.len()
    );
    assert!(errors.len() >= 40, "{} blocks", errors.len());
    assert!(
        (sum_a / sum_b - 1.0).abs() < 0.15,
        "mean ratio {}",
        sum_a / sum_b
    );
    assert!(median < 0.2, "median block error {median}");
    assert!(p90 < 0.4, "90th percentile block error {p90}");
    assert_clean(&device);
}
