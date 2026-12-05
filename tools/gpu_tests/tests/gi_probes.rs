//! Probe GI, one cascade with bounces (M7.3, M7.4, TESTING.md → GPU functional):
//!
//! - A uniform sky with no geometry: every probe's irradiance is π times the sky's luminance in
//!   every direction, without noise, and its visibility saturates.
//! - An emissive white furnace: inside a closed box whose walls glow with luminance `Le` and
//!   reflect a share ρ, the probe rays' hits read the previous frame's probes, so every frame adds
//!   a bounce: the walls converge to `Le` / (1 − ρ) and the probes to π times that. Probes just
//!   outside the walls are marked inside geometry. Then the walls' emission is switched off and
//!   the light dies away within a frame budget (adaptive hysteresis).
//! - A Cornell box lit by two point lights, one switched off after the probes converge: within a
//!   frame budget the probes' indirect light (the frame with probe GI minus the frame without,
//!   the sky black) matches the reference's for the remaining light (all bounces: the reference's
//!   paths minus their first vertex), over blocks of pixels.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::rt::{
    capture, capture_images, engine_scene_at, put, rt_presenter, run, scene_reference,
};
use common::{assert_clean, device};
use fe_math::glam::DVec3;
use fe_math::{Affine3A, Camera, Sphere, Vec3};
use fe_render::gi::{GiSettings, IRRADIANCE_TEXELS, VISIBILITY_TEXELS};
use fe_render::mesh::{MaterialData, MeshData, Submesh};
use fe_render::scene::Scene;
use fe_render::scene_gpu::{DebugView, SceneReference};
use fe_render::types::SceneVertex;

/// `Probes.hlsli`'s `GI_STORE_SCALE`: the atlas holds irradiance times this.
const STORE_SCALE: f32 = 1.0 / 1024.0;
/// `Probes.hlsli`'s `GI_INSIDE`.
const INSIDE: f32 = 0.25;

/// The irradiance tile of the finest cascade's probe `(x, y, z)` (from its grid's first probe)
/// for a camera at `camera`, in a captured atlas: its texels (border included) as RGBA, the
/// stored scale taken out of RGB.
fn probe_tile(
    atlas: &common::rt::Image,
    settings: &GiSettings,
    camera: Vec3,
    coord: [u32; 3],
) -> Vec<[f32; 4]> {
    atlas_tile(atlas, settings, camera, coord, IRRADIANCE_TEXELS)
        .into_iter()
        .map(|t| {
            [
                t[0] / STORE_SCALE,
                t[1] / STORE_SCALE,
                t[2] / STORE_SCALE,
                t[3],
            ]
        })
        .collect()
}

/// The visibility tile of the finest cascade's probe `(x, y, z)` (border included).
fn visibility_tile(
    atlas: &common::rt::Image,
    settings: &GiSettings,
    camera: Vec3,
    coord: [u32; 3],
) -> Vec<[f32; 4]> {
    atlas_tile(atlas, settings, camera, coord, VISIBILITY_TEXELS)
}

/// The tile of the finest cascade's probe `(x, y, z)` in its grid (its slot: its world cell
/// modulo the grid size).
fn atlas_tile(
    atlas: &common::rt::Image,
    settings: &GiSettings,
    camera: Vec3,
    [x, y, z]: [u32; 3],
    texels_per_side: u32,
) -> Vec<[f32; 4]> {
    let ((width, _), texels) = atlas;
    let tile = texels_per_side + 2;
    let cell = fe_render::gi::grid_origin(camera, settings, 0)
        + fe_math::glam::IVec3::new(x as i32, y as i32, z as i32);
    let [column, row] = fe_render::gi::probe_tile(cell, 0, settings);
    let mut out = Vec::new();
    for ty in 0..tile {
        for tx in 0..tile {
            out.push(texels[((row * tile + ty) * width + column * tile + tx) as usize]);
        }
    }
    out
}

/// The grid position of probe `(x, y, z)` for a camera at `camera`.
fn probe_position(settings: &GiSettings, camera: Vec3, [x, y, z]: [u32; 3]) -> Vec3 {
    let origin = fe_render::gi::grid_origin(camera, settings, 0);
    (origin.as_vec3() + Vec3::new(x as f32, y as f32, z as f32)) * settings.spacing
}

fn close(a: f32, b: f32, relative: f32) -> bool {
    (a - b).abs() <= relative * b.abs().max(1e-6)
}

#[test]
fn a_uniform_sky_gives_every_probe_its_irradiance() {
    let device = Arc::new(device());
    let sky = [0.6f32, 1.0, 1.8];
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sun.illuminance = 0.0;
    scene.sky = sky;
    scene.camera = Camera {
        position: Vec3::new(0.3, 1.2, 4.0),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    // Something to draw: a small box far below the probes' reach.
    let material = scene.add_material(MaterialData::default_material());
    let mesh = scene.add_mesh(inward_box(0.1, material));
    put(
        &mut scene,
        1,
        mesh,
        Affine3A::from_translation(Vec3::new(0.0, -5000.0, 0.0)),
    );
    let settings = GiSettings {
        probes: [4, 3, 5],
        spacing: 1.5,
        cascades: 1,
        rays: 64,
        hysteresis: 0.9,
        update_period: 1,
    };
    let mut p = rt_presenter(&device, (32, 32), DebugView::Off);
    p.set_gi(Some(settings));
    run(&mut p, &mut scene, 3);
    let images = capture_images(&mut p, &mut scene, &["gi_irradiance", "gi_visibility"]);
    assert_eq!(p.gi_updates(), 4);
    drop(p);
    assert_eq!(images[0].0, settings.irradiance_size());
    let max_distance = settings.max_distance(0);
    let camera = scene.camera.position;
    for z in 0..settings.probes[2] {
        for y in 0..settings.probes[1] {
            for x in 0..settings.probes[0] {
                for t in probe_tile(&images[0], &settings, camera, [x, y, z]) {
                    for c in 0..3 {
                        let want = std::f32::consts::PI * sky[c];
                        assert!(
                            close(t[c], want, 2e-3),
                            "probe ({x}, {y}, {z}): {t:?}, want {want} in channel {c}"
                        );
                    }
                }
                for t in visibility_tile(&images[1], &settings, camera, [x, y, z]) {
                    assert_eq!(t[2], 0.0, "probe ({x}, {y}, {z}) is not inside anything");
                }
            }
        }
    }
    // Visibility: every direction a miss, at the saturation distance.
    for t in &images[1].1 {
        assert!(close(t[0], max_distance, 2e-3), "{t:?}");
        assert!(close(t[1], max_distance * max_distance, 2e-3), "{t:?}");
    }
    assert_clean(&device);
}

/// A box `half` metres either side of the origin whose faces look in (normals and winding).
fn inward_box(half: f32, material: fe_render::mesh::MaterialId) -> MeshData {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for axis in 0..3 {
        for sign in [-1.0f32, 1.0] {
            // The face at `sign · half` along `axis`, its normal towards the centre.
            let mut n = Vec3::ZERO;
            n[axis] = -sign;
            let (u, v) = {
                let mut u = Vec3::ZERO;
                u[(axis + 1) % 3] = 1.0;
                let mut v = Vec3::ZERO;
                v[(axis + 2) % 3] = 1.0;
                (u, v)
            };
            let centre = -n * half;
            let first = vertices.len() as u32;
            for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                vertices.push(SceneVertex {
                    position: (centre + (u * a + v * b) * half).to_array(),
                    normal: n.to_array(),
                    tangent: [u.x, u.y, u.z, 1.0],
                    uv: [(a + 1.0) * 0.5, (b + 1.0) * 0.5],
                });
            }
            // Counter-clockwise seen from the normal's side.
            let ccw = u.cross(v).dot(n) > 0.0;
            let quad = if ccw {
                [0, 1, 2, 0, 2, 3]
            } else {
                [0, 2, 1, 0, 3, 2]
            };
            indices.extend(quad.map(|i| first + i));
        }
    }
    let count = indices.len() as u32;
    MeshData {
        name: "inward box".into(),
        vertices,
        indices,
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: count,
            material,
        }],
        bounds: Sphere::new(Vec3::ZERO, half * 3f32.sqrt() * 1.01),
        virtual_geometry: None,
        page_source: None,
    }
}

#[test]
fn an_emissive_white_furnace_converges_to_its_prediction_and_goes_dark() {
    let device = Arc::new(device());
    let half = 3.5f32;
    let emissive = 0.5f32;
    let albedo = 0.5f32;
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sun.illuminance = 0.0;
    scene.sky = [0.0; 3];
    let camera = Vec3::new(0.1, 0.1, 0.1);
    scene.camera = Camera {
        position: camera,
        target: Vec3::new(0.1, 0.1, -3.0),
        fov_y: 80f32.to_radians(),
        ..Camera::default()
    };
    let wall = |emissive: f32| MaterialData {
        base_color: [albedo, albedo, albedo, 1.0],
        metallic: 0.0,
        roughness: 1.0,
        specular: 0.0,
        emissive: [emissive; 3],
        ..MaterialData::default_material()
    };
    let material = scene.add_material(wall(emissive));
    let mesh = scene.add_mesh(inward_box(half, material));
    put(&mut scene, 1, mesh, Affine3A::IDENTITY);
    // Probes at whole metres from −5 to 6: −3 to 3 inside the box, ±4 half a metre outside.
    let settings = GiSettings {
        probes: [12, 12, 12],
        spacing: 1.0,
        cascades: 1,
        rays: 64,
        hysteresis: 0.97,
        update_period: 1,
    };
    let size = (48u32, 48u32);
    let mut p = rt_presenter(&device, size, DebugView::Off);
    p.set_gi(Some(settings));
    // Each frame a bounce more: the gap to the limit halves (ρ = ½) while the change is above
    // the probes' noise, then the hysteresis closes it.
    const FRAMES: u32 = 24;
    run(&mut p, &mut scene, FRAMES - 1);
    let images = capture_images(
        &mut p,
        &mut scene,
        &["gi_irradiance", "gi_visibility", "scene_color"],
    );
    // The limit: emission plus every bounce.
    let want_wall = emissive / (1.0 - albedo);
    let want = std::f32::consts::PI * want_wall;
    let (mut inside, mut outside) = (0, 0);
    let mut worst_probe = 0.0f32;
    for z in 0..12 {
        for y in 0..12 {
            for x in 0..12 {
                let at = probe_position(&settings, camera, [x, y, z]);
                let tile = probe_tile(&images[0], &settings, camera, [x, y, z]);
                let visibility = visibility_tile(&images[1], &settings, camera, [x, y, z]);
                if at.abs().max_element() < half {
                    inside += 1;
                    // (WARP's acceleration structures may let a ray through a corner.)
                    assert!(
                        visibility[0][2] < INSIDE,
                        "probe at {at} sees back faces: {:?}",
                        visibility[0]
                    );
                    for t in &tile {
                        for v in &t[..3] {
                            worst_probe = worst_probe.max((v - want).abs() / want);
                        }
                    }
                } else if at.abs().max_element() == half + 0.5
                    && at.abs().min_element() < half
                    && (at.abs().cmplt(Vec3::splat(half)).bitmask().count_ones() == 2)
                {
                    // Half a metre outside the middle of a face: inside geometry.
                    outside += 1;
                    assert!(
                        visibility[0][2] >= INSIDE,
                        "probe at {at}: {:?}",
                        visibility[0]
                    );
                }
            }
        }
    }
    assert_eq!((inside, outside), (343, 6 * 49));
    let worst_wall = |pixels: &[[f32; 4]], want: f32| {
        pixels
            .iter()
            .flat_map(|p| p[..3].iter())
            .map(|v| (v - want).abs() / want)
            .fold(0.0f32, f32::max)
    };
    let ((w, h), pixels) = &images[2];
    assert_eq!((*w, *h), size);
    let worst = worst_wall(pixels, want_wall);
    eprintln!(
        "furnace after {FRAMES} frames: probes up to {:.3} % off {want}, walls up to {:.3} % off {want_wall}",
        worst_probe * 100.0,
        worst * 100.0
    );
    assert!(worst_probe < 0.01, "probes up to {worst_probe} off {want}");
    assert!(worst < 0.01, "walls up to {worst} off {want_wall}");

    // The emission switched off: the walls go dark, each frame keeping ρ of the light while
    // the change is above the noise.
    scene.set_material(material, wall(0.0));
    const DARK_FRAMES: u32 = 12;
    run(&mut p, &mut scene, DARK_FRAMES - 1);
    let images = capture_images(&mut p, &mut scene, &["scene_color"]);
    drop(p);
    let left = images[0]
        .1
        .iter()
        .flat_map(|p| p[..3].iter())
        .fold(0.0f32, |a, v| a.max(*v));
    eprintln!(
        "furnace {DARK_FRAMES} frames after its emission went off: walls up to {:.4} % of before",
        left / want_wall * 100.0
    );
    assert!(left < 0.01 * want_wall, "walls still at {left}");
    assert_clean(&device);
}

/// Bounces the Cornell box reference follows (the box is open at the front, its walls reflect
/// at most about 0.7: more add little).
const BOUNCES: u32 = 7;
/// Frames the probes have after the light goes off. Probe rays read the previous frame's probes,
/// so the old light leaves through the bounces at the box's bounce gain per frame even without
/// any history: about four frames to within 15 %, noisily. Change detection (per texel, per
/// probe and over each probe's neighbourhood) drops the history while the change is coherent;
/// 16 frames leaves the probes settled near their converged answer.
const FRAME_BUDGET: u32 = 16;

/// Mean of `values` over `block` × `block` pixel blocks that `keep` keeps entirely.
fn blocks(values: &[f32], keep: &[bool], (w, h): (u32, u32), block: u32) -> Vec<Option<f64>> {
    let mut out = Vec::new();
    for by in 0..h / block {
        for bx in 0..w / block {
            let mut sum = 0.0f64;
            let mut all = true;
            for y in by * block..(by + 1) * block {
                for x in bx * block..(bx + 1) * block {
                    let i = (y * w + x) as usize;
                    all &= keep[i];
                    sum += f64::from(values[i]);
                }
            }
            out.push(all.then(|| sum / f64::from(block * block)));
        }
    }
    out
}

#[test]
fn the_cornell_box_bounces_match_the_reference_after_a_light_goes_off() {
    let device = Arc::new(device());
    // The Cornell box lit by a point light under the ceiling (as `rt_hit.rs`) and a second one
    // low by the red wall, moved by half a probe spacing so no probe sits on a wall, seen from
    // just inside its open front.
    let setup = fe_ref::scenes::cornell_box();
    let builder = |lights: &[(DVec3, f64)]| {
        let mut builder = fe_ref::SceneBuilder::new();
        for i in 0..setup.scene.shape_count() {
            if setup.scene.emission(i).is_none() {
                builder.shape(*setup.scene.shape(i), *setup.scene.material(i), None);
            }
        }
        for (at, intensity) in lights {
            builder.point_light(*at, DVec3::splat(*intensity));
        }
        builder.build()
    };
    let ceiling = (DVec3::new(0.278, 0.5, 0.28), 0.4);
    let low = (DVec3::new(0.1, 0.1, 0.3), 0.3);
    // The reference has the light that stays on.
    let cpu = builder(&[ceiling]);
    let spacing = 0.08f32;
    let offset = Vec3::splat(spacing * 0.5);
    let camera = Camera {
        position: Vec3::new(0.278, 0.273, 0.06) + offset,
        target: Vec3::new(0.278, 0.273, 0.6) + offset,
        fov_y: 75f32.to_radians(),
        near: 0.01,
        ..Camera::default()
    };
    let scene = engine_scene_at(&cpu, camera, offset);
    let size = (64u32, 64u32);

    // The reference's indirect light: its paths minus their first vertex.
    let reference = |depth: u32| {
        let mut p = rt_presenter(&device, size, DebugView::Reference);
        let mut scene = scene.clone();
        scene_reference(
            &mut p,
            &mut scene,
            SceneReference {
                samples_per_frame: 128,
                max_samples: 256,
                max_depth: depth,
                roulette_depth: 16,
                pixel_center: true,
                ..SceneReference::default()
            },
        )
    };
    let direct = reference(1);
    let bounce = reference(BOUNCES + 1);

    // The probes' indirect light, converged with both lights on, a frame budget after the low
    // one goes off: the frame with probe GI minus the frame without (no sky).
    let settings = GiSettings {
        probes: [12, 12, 16],
        spacing,
        cascades: 1,
        rays: 64,
        hysteresis: 0.97,
        update_period: 1,
    };
    let mut scene = engine_scene_at(&builder(&[ceiling, low]), camera, offset);
    let mut p = rt_presenter(&device, size, DebugView::Off);
    p.set_gi(Some(settings));
    run(&mut p, &mut scene, 24);
    assert_eq!(scene.lights.len(), 2);
    scene.lights.truncate(1);
    run(&mut p, &mut scene, FRAME_BUDGET - 1);
    let with_gi = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    p.set_gi(None);
    run(&mut p, &mut scene, 1);
    let without = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    drop(p);

    let n = (size.0 * size.1) as usize;
    let lum = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let ours: Vec<f32> = (0..n)
        .map(|i| lum([0, 1, 2].map(|c| with_gi[i][c] - without[i][c])))
        .collect();
    let truth: Vec<f32> = (0..n)
        .map(|i| lum([0, 1, 2].map(|c| bounce.mean[i][c] - direct.mean[i][c])))
        .collect();
    // Pixels on the box (the reference saw a surface: some direct or bounced light).
    let keep: Vec<bool> = (0..n)
        .map(|i| truth[i] > 0.0 && bounce.mean[i].iter().any(|c| *c > 0.0))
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
        "cornell box bounces {FRAME_BUDGET} frames after a light went off: mean ratio {:.4}, block errors median {:.3} p90 {:.3} over {} blocks",
        sum_a / sum_b,
        median,
        p90,
        errors.len()
    );
    eprintln!("blocks (ours / truth):");
    for (i, (a, b)) in a.iter().zip(&b).enumerate() {
        if let (Some(a), Some(b)) = (a, b) {
            eprint!("{:5.2}", a / b);
        } else {
            eprint!("   - ");
        }
        if (i + 1) % (size.0 / block) as usize == 0 {
            eprintln!();
        }
    }
    assert!(errors.len() >= 40, "{} blocks", errors.len());
    assert!(
        (sum_a / sum_b - 1.0).abs() < 0.1,
        "mean ratio {}",
        sum_a / sum_b
    );
    assert!(median < 0.15, "median block error {median}");
    assert!(p90 < 0.3, "90th percentile block error {p90}");
    assert_clean(&device);
}

/// Frames the probes have to converge on a small emitter (few of a probe's rays find it, so its
/// light is noisy and converges by the running mean, then the hysteresis).
const EMITTER_FRAMES: u32 = 64;

#[test]
fn the_cornell_box_ceiling_light_lights_it_through_the_probes() {
    let device = Arc::new(device());
    // The Cornell box with its own emissive ceiling light and no other light: everything the
    // probes add is the emitter's light (its first bounce off the walls included), found only by
    // probe rays that hit it.
    let setup = fe_ref::scenes::cornell_box();
    let spacing = 0.08f32;
    let offset = Vec3::splat(spacing * 0.5);
    let camera = Camera {
        position: Vec3::new(0.278, 0.273, 0.06) + offset,
        target: Vec3::new(0.278, 0.273, 0.6) + offset,
        fov_y: 75f32.to_radians(),
        near: 0.01,
        ..Camera::default()
    };
    let scene = engine_scene_at(&setup.scene, camera, offset);
    let size = (64u32, 64u32);
    let reference = |depth: u32| {
        let mut p = rt_presenter(&device, size, DebugView::Reference);
        let mut scene = scene.clone();
        scene_reference(
            &mut p,
            &mut scene,
            SceneReference {
                samples_per_frame: 256,
                max_samples: 2048,
                max_depth: depth,
                roulette_depth: 16,
                pixel_center: true,
                ..SceneReference::default()
            },
        )
    };
    // Without probes the engine shows only the emitter itself (it has no area light shading), so
    // on every other pixel the probes give all of the emitter's light, its direct light
    // included: the full reference there.
    let lit = reference(BOUNCES + 1);
    let settings = GiSettings {
        probes: [12, 12, 16],
        spacing,
        cascades: 1,
        rays: 64,
        hysteresis: 0.97,
        update_period: 1,
    };
    let mut scene = scene.clone();
    let mut p = rt_presenter(&device, size, DebugView::Off);
    p.set_gi(Some(settings));
    run(&mut p, &mut scene, EMITTER_FRAMES - 1);
    let with_gi = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    p.set_gi(None);
    run(&mut p, &mut scene, 1);
    let without = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    drop(p);

    let n = (size.0 * size.1) as usize;
    let lum = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let ours: Vec<f32> = (0..n)
        .map(|i| lum([0, 1, 2].map(|c| with_gi[i][c] - without[i][c])))
        .collect();
    let truth: Vec<f32> = (0..n).map(|i| lum(lit.mean[i])).collect();
    // Pixels on the box, not the emitter itself.
    let keep: Vec<bool> = (0..n)
        .map(|i| truth[i] > 0.0 && lum([0, 1, 2].map(|c| without[i][c])) <= 0.0)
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
        "cornell box ceiling light through the probes after {EMITTER_FRAMES} frames: mean ratio {:.4}, block errors median {:.3} p90 {:.3} over {} blocks",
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
fn held_probes_keep_their_light_until_the_camera_takes_the_grid_elsewhere() {
    // The furnace while it still gains a bounce a frame: held, the probes' light stays as it
    // is frame after frame; let go, it moves on; held again, a camera a cell away still
    // updates them (their grid scrolled).
    let device = Arc::new(device());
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
        base_color: [0.5, 0.5, 0.5, 1.0],
        metallic: 0.0,
        roughness: 1.0,
        specular: 0.0,
        emissive: [0.5; 3],
        ..MaterialData::default_material()
    });
    let mesh = scene.add_mesh(inward_box(3.5, material));
    put(&mut scene, 1, mesh, Affine3A::IDENTITY);
    let settings = GiSettings {
        probes: [12, 12, 12],
        spacing: 1.0,
        cascades: 1,
        rays: 64,
        hysteresis: 0.97,
        update_period: 1,
    };
    let mut p = rt_presenter(&device, (48, 48), DebugView::Off);
    p.set_gi(Some(settings));
    run(&mut p, &mut scene, 3);
    p.hold_gi(true);
    let held = capture_images(&mut p, &mut scene, &["gi_irradiance", "scene_color"]);
    let updates = p.gi_updates();
    run(&mut p, &mut scene, 2);
    let still = capture_images(&mut p, &mut scene, &["gi_irradiance", "scene_color"]);
    assert_eq!(p.gi_updates(), updates, "held probes are not updated");
    assert!(held[0].1 == still[0].1, "held probes keep their light");
    assert!(held[1].1 == still[1].1, "the picture stays as it was");
    p.hold_gi(false);
    let moved_on = capture_images(&mut p, &mut scene, &["gi_irradiance"]);
    assert_eq!(p.gi_updates(), updates + 1);
    assert!(
        moved_on[0].1 != still[0].1,
        "let go, the probes gain a bounce"
    );
    p.hold_gi(true);
    scene.camera.position.x += 1.0;
    scene.camera.target.x += 1.0;
    run(&mut p, &mut scene, 1);
    assert_eq!(
        p.gi_updates(),
        updates + 2,
        "a scrolled grid updates even when held"
    );
    drop(p);
    assert_clean(&device);
}
