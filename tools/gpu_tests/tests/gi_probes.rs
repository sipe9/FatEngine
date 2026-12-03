//! Probe GI, one cascade (M7.3, TESTING.md → GPU functional):
//!
//! - A uniform sky with no geometry: every probe's irradiance is π times the sky's luminance in
//!   every direction, and its visibility saturates.
//! - An emissive white furnace: inside a closed box whose walls glow with luminance `Le`, every
//!   probe sees irradiance π·Le from its first update, probes just outside the walls are marked
//!   inside geometry, and the walls shade to `Le` + albedo · `Le` (emission plus one bounce of
//!   the probes' light).
//! - A Cornell box lit by a point light: the probes' indirect light (the frame with probe GI
//!   minus the frame without, the sky black) against the reference on the scene's one bounce
//!   (two path vertices minus one), over blocks of pixels.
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
use fe_render::gi::{GiSettings, IRRADIANCE_TEXELS};
use fe_render::mesh::{MaterialData, MeshData, Submesh};
use fe_render::scene::Scene;
use fe_render::scene_gpu::{DebugView, SceneReference};
use fe_render::types::SceneVertex;

/// `Probes.hlsli`'s `GI_STORE_SCALE`: the atlas holds irradiance times this.
const STORE_SCALE: f32 = 1.0 / 1024.0;
/// `Probes.hlsli`'s `GI_INSIDE`.
const INSIDE: f32 = 0.25;

/// The irradiance tile of probe `(x, y, z)` in a captured atlas: its texels (border included)
/// as RGBA, the stored scale taken out of RGB.
fn probe_tile(
    atlas: &common::rt::Image,
    settings: &GiSettings,
    [x, y, z]: [u32; 3],
) -> Vec<[f32; 4]> {
    let ((width, _), texels) = atlas;
    let tile = IRRADIANCE_TEXELS + 2;
    let (column, row) = (x + settings.probes[0] * y, z);
    let mut out = Vec::new();
    for ty in 0..tile {
        for tx in 0..tile {
            let t = texels[((row * tile + ty) * width + column * tile + tx) as usize];
            out.push([
                t[0] / STORE_SCALE,
                t[1] / STORE_SCALE,
                t[2] / STORE_SCALE,
                t[3],
            ]);
        }
    }
    out
}

/// The grid position of probe `(x, y, z)` for a camera at `camera`.
fn probe_position(settings: &GiSettings, camera: Vec3, [x, y, z]: [u32; 3]) -> Vec3 {
    let origin = fe_render::gi::grid_origin(camera, settings);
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
        rays: 64,
        hysteresis: 0.9,
    };
    let mut p = rt_presenter(&device, (32, 32), DebugView::Off);
    p.set_gi(Some(settings));
    run(&mut p, &mut scene, 3);
    let images = capture_images(&mut p, &mut scene, &["gi_irradiance", "gi_visibility"]);
    assert_eq!(p.gi_updates(), 4);
    drop(p);
    assert_eq!(images[0].0, settings.irradiance_size());
    let max_distance = settings.max_distance();
    for z in 0..settings.probes[2] {
        for y in 0..settings.probes[1] {
            for x in 0..settings.probes[0] {
                for t in probe_tile(&images[0], &settings, [x, y, z]) {
                    for c in 0..3 {
                        let want = std::f32::consts::PI * sky[c];
                        assert!(
                            close(t[c], want, 2e-3),
                            "probe ({x}, {y}, {z}): {t:?}, want {want} in channel {c}"
                        );
                    }
                    assert_eq!(t[3], 0.0, "probe ({x}, {y}, {z}) is not inside anything");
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
fn an_emissive_white_furnace_converges_to_its_prediction() {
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
    // Probes at whole metres from −5 to 6: −3 to 3 inside the box, ±4 half a metre outside.
    let settings = GiSettings {
        probes: [12, 12, 12],
        spacing: 1.0,
        rays: 64,
        hysteresis: 0.97,
    };
    let size = (48u32, 48u32);
    let mut p = rt_presenter(&device, size, DebugView::Off);
    p.set_gi(Some(settings));
    run(&mut p, &mut scene, 2);
    let images = capture_images(&mut p, &mut scene, &["gi_irradiance", "scene_color"]);
    drop(p);
    let want = std::f32::consts::PI * emissive;
    let (mut inside, mut outside) = (0, 0);
    for z in 0..12 {
        for y in 0..12 {
            for x in 0..12 {
                let at = probe_position(&settings, camera, [x, y, z]);
                let tile = probe_tile(&images[0], &settings, [x, y, z]);
                if at.abs().max_element() < half {
                    inside += 1;
                    for t in &tile {
                        // (WARP's acceleration structures may let a ray through a corner.)
                        assert!(t[3] < INSIDE, "probe at {at} sees back faces: {t:?}");
                        for c in 0..3 {
                            assert!(close(t[c], want, 2e-3), "probe at {at}: {t:?}, want {want}");
                        }
                    }
                } else if at.abs().max_element() == half + 0.5
                    && at.abs().min_element() < half
                    && (at.abs().cmplt(Vec3::splat(half)).bitmask().count_ones() == 2)
                {
                    // Half a metre outside the middle of a face: inside geometry.
                    outside += 1;
                    assert!(tile[0][3] >= INSIDE, "probe at {at}: {:?}", tile[0]);
                }
            }
        }
    }
    assert_eq!((inside, outside), (343, 6 * 49));
    // The walls: emission plus one bounce of the probes' light.
    let want_wall = emissive + albedo * emissive;
    let ((w, h), pixels) = &images[1];
    assert_eq!((*w, *h), size);
    let mut worst = 0.0f32;
    for p in pixels {
        for v in &p[..3] {
            worst = worst.max((v - want_wall).abs() / want_wall);
        }
    }
    eprintln!(
        "furnace walls: worst {:.4} % off {want_wall}",
        worst * 100.0
    );
    assert!(worst < 0.005, "walls up to {worst} off {want_wall}");
    assert_clean(&device);
}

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
fn the_cornell_box_bounce_matches_the_reference() {
    let device = Arc::new(device());
    // The Cornell box lit by a point light under the ceiling (as `rt_hit.rs`), moved by half a
    // probe spacing so no probe sits on a wall, seen from just inside its open front.
    let setup = fe_ref::scenes::cornell_box();
    let mut builder = fe_ref::SceneBuilder::new();
    for i in 0..setup.scene.shape_count() {
        if setup.scene.emission(i).is_none() {
            builder.shape(*setup.scene.shape(i), *setup.scene.material(i), None);
        }
    }
    builder.point_light(DVec3::new(0.278, 0.5, 0.28), DVec3::splat(0.4));
    let cpu = builder.build();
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

    // The reference's one bounce: two path vertices minus one.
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
                roulette_depth: 8,
                pixel_center: true,
                ..SceneReference::default()
            },
        )
    };
    let direct = reference(1);
    let bounce = reference(2);

    // The probes' indirect light: the frame with probe GI minus the frame without (no sky).
    let settings = GiSettings {
        probes: [12, 12, 16],
        spacing,
        rays: 64,
        hysteresis: 0.97,
    };
    let mut scene = scene;
    let mut p = rt_presenter(&device, size, DebugView::Off);
    p.set_gi(Some(settings));
    run(&mut p, &mut scene, 16);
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
        "cornell box bounce: mean ratio {:.4}, block errors median {:.3} p90 {:.3} over {} blocks",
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
