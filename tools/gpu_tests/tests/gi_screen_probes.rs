//! Screen probes (GI v2 step 2, `fe_render::screen_probes`) on the world radiance cache, on the
//! visibility path:
//!
//! - An emissive white furnace: inside a closed box whose walls glow with luminance `Le` and
//!   reflect a share ρ, the probes' rays read the cache at their hits, and the walls converge to
//!   `Le` / (1 − ρ). This checks the probes' irradiance maps, their filter and the gather keep
//!   the light's energy.
//! - The Cornell box lit by its emissive ceiling light alone matches the reference over blocks of
//!   pixels.
//! - A still view is still once the probes have converged (requirement R2): the frame-to-frame
//!   change of GI's light is small against the light.
//! - A surface revealed when an occluder goes is lit on its first frame within 10 % of its
//!   converged light (requirement R9).
//!
//! GI's own light is the frame with the probes minus the frame without GI, the sky black. WARP,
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
use fe_render::mesh::MaterialData;
use fe_render::radiance_cache::CacheSettings;
use fe_render::scene::Scene;
use fe_render::scene_gpu::{DebugView, ScenePath, SceneReference};
use fe_render::screen_probes::ScreenProbeSettings;

fn lum(c: [f32; 4]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// A presenter on the visibility path without TAA.
fn probe_presenter(device: &Arc<fe_rhi_d3d12::Device>, size: (u32, u32)) -> GpuPresenter {
    let mut p = rt_presenter(device, size, DebugView::Off);
    p.set_scene_path(ScenePath::Visibility).expect("path");
    p
}

/// A small cache for WARP: few slots, updates and warm rays.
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

/// Turns the cache (`settings`) and the screen probes on, or both off.
fn set_gi(p: &mut GpuPresenter, settings: Option<CacheSettings>) {
    p.set_radiance_cache(settings);
    p.set_screen_probes(settings.map(|_| ScreenProbeSettings::default()));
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
    let size = (64u32, 64u32);
    let mut p = probe_presenter(&device, size);
    // As the cache's own furnace test: a short history, so the bounces' convergence shows without
    // waiting out a long running mean (the furnace has no noise). The probes' own running mean
    // (48 frames) trails the cache's rising light, and the cache's bounces now land a frame
    // later (its commit pass): 1.03 % low after 240 frames, 0.59 % after 320.
    set_gi(
        &mut p,
        Some(CacheSettings {
            max_updates: 32,
            ..small(0.5, 4.0)
        }),
    );
    const FRAMES: u32 = 320;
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
        "screen probe furnace after {FRAMES} frames: walls up to {:.3} % off {want} (mean {mean:.4})",
        worst * 100.0
    );
    assert!(worst < 0.01, "walls up to {worst} off {want}");
    assert_clean(&device);
}

/// The Cornell box (0.55 m) with its own emissive ceiling light and no other light, seen from in
/// front of its open side.
fn cornell() -> Scene {
    let setup = fe_ref::scenes::cornell_box();
    let camera = Camera {
        position: Vec3::new(0.278, 0.273, 0.06),
        target: Vec3::new(0.278, 0.273, 0.6),
        fov_y: 75f32.to_radians(),
        near: 0.01,
        ..Camera::default()
    };
    engine_scene_at(&setup.scene, camera, Vec3::ZERO)
}

/// The box is a tenth of the game's Cornell room: cells and levels a tenth as large.
fn cornell_cache() -> CacheSettings {
    small(0.025, 0.4)
}

/// GI's own light after `frames` frames with the probes, per pixel (the frame with them minus the
/// frame without GI), and the frame without.
fn probe_light(p: &mut GpuPresenter, scene: &mut Scene, frames: u32) -> (Vec<f32>, Vec<f32>) {
    set_gi(p, Some(cornell_cache()));
    run(p, scene, frames - 1);
    let with = capture(p, scene, &["scene_color"]).remove(0);
    set_gi(p, None);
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

const BOUNCES: u32 = 7;

#[test]
fn the_cornell_box_ceiling_light_lights_it_through_the_screen_probes() {
    let device = Arc::new(device());
    let scene = cornell();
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
    const FRAMES: u32 = 128;
    let mut scene = scene.clone();
    let mut p = probe_presenter(&device, size);
    let (ours, without) = probe_light(&mut p, &mut scene, FRAMES);
    drop(p);
    let n = (size.0 * size.1) as usize;
    let truth: Vec<f32> = (0..n)
        .map(|i| {
            let [r, g, b] = lit.mean[i];
            lum([r, g, b, 0.0])
        })
        .collect();
    // Pixels on the box, not the emitter itself (the engine shows only the emitter without GI).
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
    if let Ok(dir) = std::env::var("FE_DUMP_DIR") {
        let scale = truth.iter().cloned().fold(0.0f32, f32::max).max(1e-6);
        for (name, img) in [("ours", &ours), ("truth", &truth)] {
            let mut bytes = format!(
                "P5
{} {}
255
",
                size.0, size.1
            )
            .into_bytes();
            bytes.extend(
                img.iter()
                    .map(|v| ((v / scale).clamp(0.0, 1.0).sqrt() * 255.0) as u8),
            );
            std::fs::write(format!("{dir}/{name}.pgm"), bytes).expect("dump");
        }
    }
    // Each block's ratio to the reference, top row first (".." where a block has no pixels).
    for row in a
        .chunks((size.0 / block) as usize)
        .zip(b.chunks((size.0 / block) as usize))
    {
        let line: Vec<String> = row
            .0
            .iter()
            .zip(row.1)
            .map(|(a, b)| match (a, b) {
                (Some(a), Some(b)) => format!("{:5.2}", a / b),
                _ => "   ..".to_owned(),
            })
            .collect();
        eprintln!("{}", line.join(" "));
    }
    errors.sort_by(|x, y| x.abs().total_cmp(&y.abs()));
    let median = errors[errors.len() / 2].abs();
    let p90 = errors[errors.len() * 9 / 10].abs();
    eprintln!(
        "cornell box ceiling light through the screen probes after {FRAMES} frames: mean ratio {:.4}, block errors median {:.3} p90 {:.3} over {} blocks",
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

#[test]
fn a_still_view_of_the_cornell_box_is_still() {
    let device = Arc::new(device());
    let mut scene = cornell();
    let size = (64u32, 64u32);
    let mut p = probe_presenter(&device, size);
    set_gi(&mut p, Some(cornell_cache()));
    const SETTLE: u32 = 96;
    const MEASURED: usize = 8;
    run(&mut p, &mut scene, SETTLE);
    let frames: Vec<Vec<f32>> = (0..MEASURED)
        .map(|_| {
            capture(&mut p, &mut scene, &["scene_color"])
                .remove(0)
                .iter()
                .map(|c| lum(*c))
                .collect()
        })
        .collect();
    drop(p);
    // The mean absolute change between consecutive frames against the mean light, over the
    // pixels GI lights (not the emitter, not the background).
    let lit: Vec<usize> = (0..frames[0].len())
        .filter(|&i| frames[0][i] > 0.0 && frames[0][i] < 1.0)
        .collect();
    let mean = lit.iter().map(|&i| frames[0][i]).sum::<f32>() / lit.len() as f32;
    let mut change = 0.0f32;
    for pair in frames.windows(2) {
        change += lit
            .iter()
            .map(|&i| (pair[1][i] - pair[0][i]).abs())
            .sum::<f32>()
            / lit.len() as f32;
    }
    change /= (MEASURED - 1) as f32;
    eprintln!(
        "still cornell box with screen probes: frame-to-frame change {:.3} % of the mean light {mean:.4} over {} pixels",
        100.0 * change / mean,
        lit.len()
    );
    assert!(lit.len() > 1000, "{} lit pixels", lit.len());
    assert!(change < 0.03 * mean, "change {change} against mean {mean}");
    assert_clean(&device);
}

/// The black panel's instance key in `a_revealed_surface_is_lit_on_its_first_frame`.
const PANEL: u64 = 1 << 40;

#[test]
fn a_revealed_surface_is_lit_on_its_first_frame() {
    // R9: a black panel just in front of the camera hides the left half of the Cornell box while
    // GI converges, then goes. The revealed half's light on the first frame it is seen (new
    // probes starting from the world cache, the gather falling back to it) against the same view
    // converged without the panel. The panel is outside the box's open side, black, so the box's
    // light is the same with and without it.
    let device = Arc::new(device());
    let mut scene = cornell();
    let black = lambert(&mut scene, [0.0; 3]);
    let panel = scene.add_mesh(slab(Vec3::new(0.5, 0.5, 0.005), black));
    // Its right edge on the camera's axis: it covers the left half of the view.
    put(
        &mut scene,
        PANEL,
        panel,
        Affine3A::from_translation(Vec3::new(0.278 - 0.5, 0.273, 0.1)),
    );
    let size = (64u32, 64u32);
    let mut p = probe_presenter(&device, size);
    set_gi(&mut p, Some(cornell_cache()));
    const SETTLE: u32 = 96;
    const CONVERGE: u32 = 128;
    run(&mut p, &mut scene, SETTLE);
    let hidden = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    assert!(scene.remove(PANEL));
    let first = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    run(&mut p, &mut scene, CONVERGE - 1);
    let converged = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    set_gi(&mut p, None);
    run(&mut p, &mut scene, 1);
    let without = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    drop(p);
    let light = |frame: &[[f32; 4]]| -> Vec<f32> {
        frame
            .iter()
            .zip(&without)
            .map(|(a, b)| lum(*a) - lum(*b))
            .collect()
    };
    let (first, converged) = (light(&first), light(&converged));
    // The revealed pixels: those the panel hid (black with GI on), lit by GI once it is gone, not
    // the emitter.
    let n = (size.0 * size.1) as usize;
    let keep: Vec<bool> = (0..n)
        .map(|i| lum(hidden[i]) <= 0.0 && converged[i] > 0.0 && lum(without[i]) <= 0.0)
        .collect();
    let revealed = keep.iter().filter(|k| **k).count();
    let block = 8;
    let a = blocks(&first, &keep, size, block);
    let b = blocks(&converged, &keep, size, block);
    let pairs: Vec<(f64, f64)> = a
        .iter()
        .zip(&b)
        .filter_map(|(a, b)| Some((*a.as_ref()?, *b.as_ref()?)))
        .collect();
    let (sum_a, sum_b) = pairs
        .iter()
        .fold((0.0, 0.0), |(x, y), (a, b)| (x + a, y + b));
    let mut errors: Vec<f64> = pairs.iter().map(|(a, b)| ((a - b) / b).abs()).collect();
    errors.sort_by(f64::total_cmp);
    let median = errors[errors.len() / 2];
    eprintln!(
        "revealed cornell box on its first frame: {revealed} pixels, light {:.4} of the converged, block errors median {median:.3} over {} blocks",
        sum_a / sum_b,
        errors.len()
    );
    assert!(revealed > 1000, "{revealed} revealed pixels");
    assert!(
        (sum_a / sum_b - 1.0).abs() < 0.1,
        "first frame's light {} of the converged",
        sum_a / sum_b
    );
    assert!(median < 0.2, "median block error {median}");
    assert_clean(&device);
}

#[test]
#[ignore = "debugging aid: FE_DUMP_DIR"]
fn dump_cornell_probe_light() {
    let device = Arc::new(device());
    let mut scene = cornell();
    let size = (64u32, 64u32);
    let mut p = probe_presenter(&device, size);
    let (ours, _) = probe_light(&mut p, &mut scene, 128);
    drop(p);
    let dir = std::env::var("FE_DUMP_DIR").expect("FE_DUMP_DIR");
    let name = std::env::var("FE_DUMP_NAME").unwrap_or_else(|_| "dump".to_owned());
    let mut bytes = format!("P5\n{} {}\n255\n", size.0, size.1).into_bytes();
    bytes.extend(
        ours.iter()
            .map(|v| ((v / 0.2).clamp(0.0, 1.0).sqrt() * 255.0) as u8),
    );
    std::fs::write(format!("{dir}/{name}.pgm"), bytes).expect("dump");
    let mean = ours.iter().sum::<f32>() / ours.len() as f32;
    eprintln!("dumped {name}: mean {mean}");
}
