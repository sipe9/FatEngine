//! Light leaks through walls (GI v2 step 0, requirement R5 in `docs/research/gi-v2-design.md`):
//!
//! - A sealed box with 0.05 m single walls standing on sunlit ground: GI adds next to nothing
//!   inside (the reference: nothing).
//! - A room whose floor continues outside under its walls, lit by the sun through its door: GI's
//!   light on the floor inside matches the reference's.
//!
//! Both measure GI's own light, the frame with GI minus the frame without, the sky black and the
//! sun the only light: the direct sun is the same in both frames whatever the shadows do, and the
//! rays shade their hits with shadow rays, so what is left is GI's light, leaks included.
//!
//! Each runs with v1's probe clipmap (the demos' settings: 0.5 m probes, walls thinner than
//! that) and with GI v2's screen probes on the world radiance cache (visibility path). v1's are
//! ignored while it fails them: the box lets in 3.4 % of the outside's light on WARP and 6.2 % on
//! an RTX 5060 Ti (`FE_TEST_GPU=hardware`), and the floor gets 1.39 times the reference's light
//! on both. WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::rt::{capture, lambert, put, rt_presenter, run, scene_reference, slab};
use common::{assert_clean, device};
use fe_math::{Affine3A, Camera, Vec3};
use fe_render::GpuPresenter;
use fe_render::gi::GiSettings;
use fe_render::mesh::MaterialId;
use fe_render::radiance_cache::CacheSettings;
use fe_render::scene::Scene;
use fe_render::scene_gpu::{DebugView, ScenePath, SceneReference};
use fe_render::screen_probes::ScreenProbeSettings;

/// The GI under test.
#[derive(Clone, Copy, Debug)]
enum Gi {
    /// v1's probe clipmap.
    Probes,
    /// GI v2's screen probes on the world radiance cache (a small table for WARP), on the
    /// visibility path.
    ScreenProbes,
}

impl Gi {
    fn presenter(self, device: &Arc<fe_rhi_d3d12::Device>, size: (u32, u32)) -> GpuPresenter {
        let mut p = rt_presenter(device, size, DebugView::Off);
        if let Gi::ScreenProbes = self {
            p.set_scene_path(ScenePath::Visibility).expect("path");
        }
        p
    }

    /// Frames to converge: the cache's bounces build up a frame at a time (in the floor scene's
    /// white room, 0.89 of the reference's light at 320 frames, 0.99 at 480, 1.03 at 640), and
    /// the screen probes' running mean follows them.
    fn converge(self) -> u32 {
        match self {
            Gi::Probes => CONVERGE,
            Gi::ScreenProbes => 480,
        }
    }

    fn set(self, p: &mut GpuPresenter, on: bool) {
        match self {
            Gi::Probes => p.set_gi(on.then(settings)),
            Gi::ScreenProbes => {
                // A short history (as the cache's furnace test), so the bounces converge
                // within the run: these scenes check leaks, not noise.
                p.set_radiance_cache(on.then(|| CacheSettings {
                    slots_log2: 15,
                    update_budget: 8192,
                    warm_rays: 2048,
                    max_updates: 32,
                    ..CacheSettings::default()
                }));
                p.set_screen_probes(on.then(ScreenProbeSettings::default));
            }
        }
    }
}

/// Where pieces meet they overlap by this much (faces touching back to back make ray hits ties;
/// see `GIInterior/make_interior.py`).
const OVERLAP: f32 = 0.005;

/// The demos' probe GI: 0.5 m between the finest cascade's probes.
fn settings() -> GiSettings {
    GiSettings {
        probes: [16, 8, 16],
        spacing: 0.5,
        cascades: 2,
        rays: 64,
        hysteresis: 0.97,
        update_period: 1,
    }
}

/// Frames for v1's probes to converge.
const CONVERGE: u32 = 48;

/// Sunlit ground, no sky: exposure 1, a sun of 3 lux from the south-west, 50° up.
fn sun_scene() -> (Scene, MaterialId) {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sky = [0.0; 3];
    let up = 50f32.to_radians();
    scene.sun.direction = Vec3::new(-0.5 * up.cos(), up.sin(), 0.866 * up.cos()).normalize();
    scene.sun.illuminance = 3.0;
    let white = lambert(&mut scene, [0.8; 3]);
    let ground = scene.add_mesh(slab(Vec3::new(30.0, 0.1, 30.0), white));
    put(
        &mut scene,
        1,
        ground,
        Affine3A::from_translation(Vec3::new(0.0, -0.1, 0.0)),
    );
    (scene, white)
}

/// A box from `min` to `max`, keyed `key`.
fn block(scene: &mut Scene, key: u64, material: MaterialId, min: Vec3, max: Vec3) {
    let mesh = scene.add_mesh(slab((max - min) * 0.5, material));
    put(
        scene,
        key,
        mesh,
        Affine3A::from_translation((min + max) * 0.5),
    );
}

fn lum(c: [f32; 4]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// GI's own light seen from `camera`, per pixel: the frame with `gi` (converged) minus the frame
/// without; and the frame with it. On a copy of `scene` (a presenter takes a scene's mesh
/// uploads, so each presenter needs one no other has presented).
fn gi_light(
    device: &Arc<fe_rhi_d3d12::Device>,
    scene: &Scene,
    camera: Camera,
    size: (u32, u32),
    gi: Gi,
) -> (Vec<f32>, Vec<f32>) {
    let mut scene = scene.clone();
    scene.camera = camera;
    let mut p = gi.presenter(device, size);
    gi.set(&mut p, true);
    run(&mut p, &mut scene, gi.converge());
    let with_gi = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    gi.set(&mut p, false);
    run(&mut p, &mut scene, 1);
    let without = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    let gi = with_gi
        .iter()
        .zip(&without)
        .map(|(a, b)| lum(*a) - lum(*b))
        .collect();
    (gi, with_gi.iter().map(|c| lum(*c)).collect())
}

fn mean(values: &[f32]) -> f32 {
    values.iter().sum::<f32>() / values.len() as f32
}

#[test]
#[ignore = "GI v2 (R5): v1's probes leak light into the box (3.4 % on WARP)"]
fn a_sealed_box_with_thin_walls_stays_dark_in_the_sun() {
    sealed_box(Gi::Probes);
}

#[test]
fn a_sealed_box_with_thin_walls_stays_dark_in_the_sun_with_screen_probes() {
    sealed_box(Gi::ScreenProbes);
}

fn sealed_box(gi: Gi) {
    let device = Arc::new(device());
    // A box 2 x 2 x 2 m inside, its walls and roof 0.05 m thick (a tenth of the probe spacing),
    // standing in the ground (the ground is its floor).
    let (mut scene, white) = sun_scene();
    let (t, h, e) = (0.05, 2.0, OVERLAP);
    let walls = [
        (
            Vec3::new(-1.0 - t, -e, -1.0 - t),
            Vec3::new(-1.0, h, 1.0 + t),
        ),
        (Vec3::new(1.0, -e, -1.0 - t), Vec3::new(1.0 + t, h, 1.0 + t)),
        (Vec3::new(-1.0, -e, -1.0 - t), Vec3::new(1.0, h, -1.0)),
        (Vec3::new(-1.0, -e, 1.0), Vec3::new(1.0, h, 1.0 + t)),
        (
            Vec3::new(-1.0 - t, h - e, -1.0 - t),
            Vec3::new(1.0 + t, h + t, 1.0 + t),
        ),
    ];
    for (i, (min, max)) in walls.into_iter().enumerate() {
        block(&mut scene, 10 + i as u64, white, min, max);
    }
    let size = (32u32, 32u32);
    // Inside, looking down at the floor and a wall's foot.
    let (inside, _) = gi_light(
        &device,
        &scene,
        Camera {
            position: Vec3::new(0.5, 1.4, 0.6),
            target: Vec3::new(-0.6, 0.0, -0.8),
            fov_y: 80f32.to_radians(),
            near: 0.02,
            ..Camera::default()
        },
        size,
        gi,
    );
    // The same ground outside in the sun, away from the box.
    let (_, outside) = gi_light(
        &device,
        &scene,
        Camera {
            position: Vec3::new(8.0, 1.6, 8.0),
            target: Vec3::new(12.0, 0.0, 12.0),
            ..Camera::default()
        },
        size,
        gi,
    );
    let (dark, lit) = (mean(&inside), mean(&outside));
    eprintln!(
        "sealed box in the sun ({gi:?}): GI inside {dark:.5}, outside {lit:.5} ({:.2} %)",
        dark / lit * 100.0
    );
    assert!(lit > 0.3, "the ground outside is sunlit: {lit}");
    assert!(
        dark < 0.005 * lit,
        "light leaks in: {:.2} % of the outside's (limit 0.5 %)",
        dark / lit * 100.0
    );
    assert_clean(&device);
}

#[test]
#[ignore = "GI v2 (R5): v1's floor inside gets 1.39 times the reference's light"]
fn a_floor_that_runs_on_under_the_walls_matches_the_reference_inside() {
    floor_under_walls(Gi::Probes);
}

#[test]
fn a_floor_that_runs_on_under_the_walls_matches_the_reference_inside_with_screen_probes() {
    floor_under_walls(Gi::ScreenProbes);
}

fn floor_under_walls(gi: Gi) {
    let device = Arc::new(device());
    // A room 4 x 3 x 4 m inside with 0.2 m walls standing on the ground, which runs on under them
    // as its floor; a door 1.2 x 2.1 m in the south wall (+Z) lets the sun in.
    let (mut scene, white) = sun_scene();
    let (t, h, e) = (0.2, 3.0, OVERLAP);
    let (door_x0, door_x1, door_h) = (-0.6, 0.6, 2.1);
    let walls = [
        (
            Vec3::new(-2.0 - t, -e, -2.0 - t),
            Vec3::new(-2.0, h, 2.0 + t),
        ),
        (Vec3::new(2.0, -e, -2.0 - t), Vec3::new(2.0 + t, h, 2.0 + t)),
        (Vec3::new(-2.0, -e, -2.0 - t), Vec3::new(2.0, h, -2.0)),
        (Vec3::new(-2.0, -e, 2.0), Vec3::new(door_x0, h, 2.0 + t)),
        (Vec3::new(door_x1, -e, 2.0), Vec3::new(2.0, h, 2.0 + t)),
        (
            Vec3::new(door_x0 - e, door_h, 2.0),
            Vec3::new(door_x1 + e, h, 2.0 + t),
        ),
        (
            Vec3::new(-2.0 - t, h - e, -2.0 - t),
            Vec3::new(2.0 + t, h + t, 2.0 + t),
        ),
    ];
    for (i, (min, max)) in walls.into_iter().enumerate() {
        block(&mut scene, 10 + i as u64, white, min, max);
    }
    // From the door's side, looking down at the floor along the north and west walls' feet
    // (away from the sun's patch).
    let camera = Camera {
        position: Vec3::new(1.2, 1.7, 1.2),
        target: Vec3::new(-1.6, 0.0, -1.4),
        fov_y: 75f32.to_radians(),
        near: 0.02,
        ..Camera::default()
    };
    let size = (48u32, 48u32);
    let (ours, _) = gi_light(&device, &scene, camera, size, gi);

    // The reference's indirect light: its paths minus their first vertex.
    let reference = |depth: u32| {
        let mut p = rt_presenter(&device, size, DebugView::Reference);
        let mut scene = scene.clone();
        scene.camera = camera;
        scene_reference(
            &mut p,
            &mut scene,
            SceneReference {
                samples_per_frame: 128,
                max_samples: 512,
                max_depth: depth,
                roulette_depth: 16,
                pixel_center: true,
                ..SceneReference::default()
            },
        )
    };
    let direct = reference(1);
    // Deep enough for the room's bounces (white walls at 0.8 keep about 70 % of the light a
    // bounce: 8 vertices left out a fifth of the indirect light, and GI that had not converged
    // passed against it).
    let all = reference(32);
    let truth: Vec<f32> = all
        .mean
        .iter()
        .zip(&direct.mean)
        .map(|(a, d)| {
            let l = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
            l(*a) - l(*d)
        })
        .collect();
    let (light, reference) = (mean(&ours), mean(&truth));
    eprintln!(
        "floor under the walls ({gi:?}): GI's light inside {light:.5}, the reference's {reference:.5} (ratio {:.3})",
        light / reference
    );
    assert!(reference > 0.0, "the reference sees bounce light inside");
    assert!(
        (light / reference - 1.0).abs() < 0.1,
        "GI's light inside is {:.3} of the reference's (limit 1 ± 0.1)",
        light / reference
    );
    assert_clean(&device);
}
