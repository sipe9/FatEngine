//! The probe clipmap (TESTING.md → Global illumination, M7.5):
//! - Scrolling: when the camera crosses a cell the probes that stay in the grid keep their slots
//!   and their history; only the slab that entered starts over.
//! - The schedule: in a steady scene cascade k updates about one probe in 2^k a frame.
//! - Leaks: a closed room with walls a tenth of a probe spacing thick, under a bright sky, stays
//!   dark inside.
//! - An outdoor scale: a wall 60 m away shades the ground at its foot as the reference says
//!   through the coarse cascades, where one cascade leaves it open to the sky.
//! - Temporal stability: a converged static view changes little from frame to frame.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::rt::{capture, lambert, put, rt_presenter, run, scene_reference};
use common::{assert_clean, device};
use fe_math::glam::IVec3;
use fe_math::{Affine3A, Camera, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::GpuPresenter;
use fe_render::gi::{GiSettings, grid_origin, probe_index};
use fe_render::mesh::{MaterialId, MeshData, Submesh};
use fe_render::scene::Scene;
use fe_render::scene_gpu::{DebugView, SceneReference};
use fe_render::types::{GI_PROBE_SCHEDULED, SceneVertex};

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

/// A scene lit only by a uniform sky of `sky` nits: exposure 1, no sun, black background.
fn sky_scene(sky: f32) -> Scene {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sun.illuminance = 0.0;
    scene.sky = [sky; 3];
    scene
}

/// A probe's state as the GPU keeps it (`GpuProbe`).
#[derive(Debug, Clone, Copy)]
struct Probe {
    updates: u32,
    cell: IVec3,
    flags: u32,
}

/// Every probe's state after the next frame (from a capture of the `gi probes` buffer).
fn probe_states(p: &mut GpuPresenter, scene: &mut Scene) -> Vec<Probe> {
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&DrawList::default(), Some(scene), dir.path())
        .expect("capture");
    let bytes = std::fs::read(dir.path().join("gi_probes.bin")).expect("probe states");
    let word = |b: &[u8], i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().expect("4"));
    bytes
        .as_chunks::<48>()
        .0
        .iter()
        .map(|b| Probe {
            updates: word(b, 3),
            cell: IVec3::new(word(b, 4) as i32, word(b, 5) as i32, word(b, 6) as i32),
            flags: word(b, 7),
        })
        .collect()
}

/// Something to draw so the scene renders: a small box far below everything.
fn far_box(scene: &mut Scene) {
    let material = lambert(scene, [0.5; 3]);
    let mesh = scene.add_mesh(slab(Vec3::splat(0.1), material));
    put(
        scene,
        100,
        mesh,
        Affine3A::from_translation(Vec3::new(0.0, -5000.0, 0.0)),
    );
}

#[test]
fn the_grids_scroll_and_keep_their_probes() {
    let device = Arc::new(device());
    let mut scene = sky_scene(1.0);
    far_box(&mut scene);
    let at = Vec3::new(0.5, 1.5, 0.5);
    scene.camera = Camera {
        position: at,
        target: at + Vec3::new(0.0, -0.2, -1.0),
        ..Camera::default()
    };
    let settings = GiSettings {
        probes: [8, 4, 8],
        spacing: 1.0,
        cascades: 3,
        rays: 64,
        hysteresis: 0.9,
        update_period: 1,
    };
    let mut p = rt_presenter(&device, (32, 32), DebugView::Off);
    p.set_gi(Some(settings));
    run(&mut p, &mut scene, 15);
    let before = probe_states(&mut p, &mut scene);
    // One cell of the finest cascade along x: within the coarser cascades' cells.
    let moved = at + Vec3::X;
    scene.camera.position = moved;
    scene.camera.target += Vec3::X;
    let after = probe_states(&mut p, &mut scene);
    drop(p);
    let n = IVec3::new(8, 4, 8);
    for k in 0..settings.cascades {
        let old = grid_origin(at, &settings, k);
        let new = grid_origin(moved, &settings, k);
        assert_eq!(
            new - old,
            if k == 0 { IVec3::X } else { IVec3::ZERO },
            "cascade {k}"
        );
        let (mut kept, mut entered) = (0, 0);
        for z in 0..n.z {
            for y in 0..n.y {
                for x in 0..n.x {
                    let cell = new + IVec3::new(x, y, z);
                    let i = probe_index(cell, k, &settings) as usize;
                    assert_eq!(after[i].cell, cell, "cascade {k}: the slot holds its cell");
                    let was_in =
                        (cell - old).cmpge(IVec3::ZERO).all() && (cell - old).cmplt(n).all();
                    if was_in {
                        kept += 1;
                        assert_eq!(before[i].cell, cell);
                        assert!(
                            after[i].updates >= before[i].updates,
                            "cascade {k} {cell}: kept its updates ({} then {})",
                            before[i].updates,
                            after[i].updates
                        );
                    } else {
                        entered += 1;
                        assert!(
                            after[i].updates <= 1,
                            "cascade {k} {cell}: started over ({} updates)",
                            after[i].updates
                        );
                    }
                }
            }
        }
        let slab = if k == 0 { n.y * n.z } else { 0 };
        assert_eq!(
            (kept, entered),
            (n.x * n.y * n.z - slab, slab),
            "cascade {k}"
        );
    }
    assert_clean(&device);
}

#[test]
fn coarse_cascades_update_less_often() {
    let device = Arc::new(device());
    let mut scene = sky_scene(1.0);
    far_box(&mut scene);
    scene.camera = Camera {
        position: Vec3::new(0.5, 1.5, 0.5),
        target: Vec3::new(0.5, 1.3, -0.5),
        ..Camera::default()
    };
    let settings = GiSettings {
        probes: [8, 4, 8],
        spacing: 1.0,
        cascades: 4,
        rays: 64,
        hysteresis: 0.9,
        update_period: 1,
    };
    let mut p = rt_presenter(&device, (32, 32), DebugView::Off);
    p.set_gi(Some(settings));
    // Long enough for every probe to have settled (no change, no fresh ones).
    run(&mut p, &mut scene, 40);
    let states = probe_states(&mut p, &mut scene);
    drop(p);
    let per = settings.probe_count() as usize;
    for k in 0..settings.cascades as usize {
        let scheduled = states[k * per..(k + 1) * per]
            .iter()
            .filter(|s| s.flags & GI_PROBE_SCHEDULED != 0)
            .count();
        let expected = per as f64 / f64::from(settings.period(k as u32));
        eprintln!("cascade {k}: {scheduled} of {per} updated (expected about {expected})");
        assert!(
            (scheduled as f64 - expected).abs() <= expected * 0.25 + 2.0,
            "cascade {k}: {scheduled} vs {expected}"
        );
    }
    assert_clean(&device);
}

fn lum(c: [f32; 4]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

#[test]
fn a_thin_walled_room_keeps_the_sky_out() {
    let device = Arc::new(device());
    // A closed room 4 x 3 x 4 m inside on open ground, its walls and roof 0.1 m thick (a tenth of
    // the probe spacing), under a sky of 1 nit: nothing lights it inside.
    let mut scene = sky_scene(1.0);
    let white = lambert(&mut scene, [0.8; 3]);
    let ground = scene.add_mesh(slab(Vec3::new(30.0, 0.1, 30.0), white));
    put(
        &mut scene,
        1,
        ground,
        Affine3A::from_translation(Vec3::new(0.0, -0.1, 0.0)),
    );
    let wall_x = scene.add_mesh(slab(Vec3::new(0.05, 1.55, 2.1), white));
    let wall_z = scene.add_mesh(slab(Vec3::new(2.1, 1.55, 0.05), white));
    let roof = scene.add_mesh(slab(Vec3::new(2.1, 0.05, 2.1), white));
    put(
        &mut scene,
        2,
        wall_x,
        Affine3A::from_translation(Vec3::new(-2.05, 1.5, 0.0)),
    );
    put(
        &mut scene,
        3,
        wall_x,
        Affine3A::from_translation(Vec3::new(2.05, 1.5, 0.0)),
    );
    put(
        &mut scene,
        4,
        wall_z,
        Affine3A::from_translation(Vec3::new(0.0, 1.5, -2.05)),
    );
    put(
        &mut scene,
        5,
        wall_z,
        Affine3A::from_translation(Vec3::new(0.0, 1.5, 2.05)),
    );
    put(
        &mut scene,
        6,
        roof,
        Affine3A::from_translation(Vec3::new(0.0, 3.05, 0.0)),
    );
    // Inside, looking at the far wall and the floor.
    scene.camera = Camera {
        position: Vec3::new(0.3, 1.6, 1.6),
        target: Vec3::new(-0.2, 0.9, -2.0),
        fov_y: 80f32.to_radians(),
        near: 0.05,
        ..Camera::default()
    };
    // The finest cascade (1 m) covers the whole room with a cell to spare, so what is seen
    // inside comes from probes 1 m apart around 0.1 m walls.
    let settings = GiSettings {
        probes: [10, 8, 10],
        spacing: 1.0,
        cascades: 2,
        rays: 64,
        hysteresis: 0.97,
        update_period: 1,
    };
    let size = (32u32, 32u32);
    let mut p = rt_presenter(&device, size, DebugView::Off);
    p.set_gi(Some(settings));
    run(&mut p, &mut scene, 32);
    let inside = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    // The same white surface under the open sky (outside, looking at the ground).
    scene.camera = Camera {
        position: Vec3::new(8.0, 1.6, 8.0),
        target: Vec3::new(12.0, 0.0, 12.0),
        ..Camera::default()
    };
    run(&mut p, &mut scene, 32);
    let outside = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    drop(p);
    let mean = |image: &[[f32; 4]]| image.iter().map(|c| lum(*c)).sum::<f32>() / image.len() as f32;
    let (lit, dark) = (mean(&outside), mean(&inside));
    eprintln!(
        "thin-walled room: inside {dark:.5}, outside {lit:.5} ({:.2} %)",
        dark / lit * 100.0
    );
    assert!(lit > 0.3, "the open ground sees the sky: {lit}");
    // WARP's acceleration structures let some rays through thin slabs' edges and corners (the
    // room is all of them): 4.7 % there, 0.7 % on an RTX 5080.
    let limit = if device.info().kind == fe_rhi::AdapterKind::Software {
        0.06
    } else {
        0.02
    };
    assert!(dark < limit * lit, "light leaks in: {dark} vs {lit}");
    assert_clean(&device);
}

#[test]
fn a_far_wall_shades_the_ground_through_the_coarse_cascades() {
    let device = Arc::new(device());
    // Open ground under a sky of 1 nit with a wall 40 m high 60 m ahead: the ground at its foot
    // sees half the sky.
    let build = || {
        let mut scene = sky_scene(1.0);
        let white = lambert(&mut scene, [0.7; 3]);
        let ground = scene.add_mesh(slab(Vec3::new(500.0, 0.5, 500.0), white));
        put(
            &mut scene,
            1,
            ground,
            Affine3A::from_translation(Vec3::new(0.0, -0.5, 0.0)),
        );
        let wall = scene.add_mesh(slab(Vec3::new(100.0, 20.0, 1.0), white));
        put(
            &mut scene,
            2,
            wall,
            Affine3A::from_translation(Vec3::new(0.0, 20.0, -61.0)),
        );
        // From 20 m up, looking down at the ground by the wall's foot, 23 to 34 m away: past
        // the finest cascade's reach (16 m across).
        scene.camera = Camera {
            position: Vec3::new(0.0, 20.0, -20.0),
            target: Vec3::new(0.0, 0.0, -54.0),
            fov_y: 20f32.to_radians(),
            near: 0.1,
            far: 2000.0,
            ..Camera::default()
        };
        scene
    };
    let size = (32u32, 32u32);
    let reference = {
        let mut p = rt_presenter(&device, size, DebugView::Reference);
        let mut scene = build();
        scene_reference(
            &mut p,
            &mut scene,
            SceneReference {
                samples_per_frame: 64,
                max_samples: 256,
                max_depth: 4,
                roulette_depth: 3,
                pixel_center: true,
                ..SceneReference::default()
            },
        )
    };
    let probes = |cascades: u32| {
        let mut p = rt_presenter(&device, size, DebugView::Off);
        let mut scene = build();
        // 2 m doubling: the third cascade (8 m) reaches from the camera down to the ground and
        // out to the wall; the first alone covers 16 m around the camera.
        p.set_gi(Some(GiSettings {
            probes: [8, 8, 8],
            spacing: 2.0,
            cascades,
            rays: 64,
            hysteresis: 0.97,
            update_period: 1,
        }));
        run(&mut p, &mut scene, 40);
        capture(&mut p, &mut scene, &["scene_color"]).remove(0)
    };
    let five = probes(4);
    let one = probes(1);
    // Ground pixels (the lower half of the view: the ground 7 to 17 m from the wall).
    let rows = size.1 / 2..size.1;
    let ratio = |image: &[[f32; 4]]| {
        let (mut a, mut b) = (0.0f64, 0.0f64);
        for y in rows.clone() {
            for x in 0..size.0 {
                let i = (y * size.0 + x) as usize;
                a += f64::from(lum(image[i]));
                let m = reference.mean[i];
                b += f64::from(lum([m[0], m[1], m[2], 1.0]));
            }
        }
        a / b
    };
    let (r5, r1) = (ratio(&five), ratio(&one));
    eprintln!(
        "ground at a far wall's foot against the reference: 4 cascades {r5:.3}, 1 cascade {r1:.3}"
    );
    assert!((r5 - 1.0).abs() < 0.15, "four cascades: {r5}");
    assert!(
        r1 > r5 + 0.1,
        "one cascade leaves it open to the sky: {r1} vs {r5}"
    );
    assert_clean(&device);
}

#[test]
fn a_converged_view_is_stable_from_frame_to_frame() {
    let device = Arc::new(device());
    // Sky light around a few boxes on the ground: probes see both open sky and occluders.
    let mut scene = sky_scene(1.0);
    let white = lambert(&mut scene, [0.7; 3]);
    let red = lambert(&mut scene, [0.8, 0.2, 0.1]);
    let ground = scene.add_mesh(slab(Vec3::new(40.0, 0.5, 40.0), white));
    put(
        &mut scene,
        1,
        ground,
        Affine3A::from_translation(Vec3::new(0.0, -0.5, 0.0)),
    );
    let block = scene.add_mesh(slab(Vec3::new(1.0, 1.5, 1.0), red));
    for (i, x) in [-3.0f32, 0.5, 3.5].into_iter().enumerate() {
        put(
            &mut scene,
            2 + i as u64,
            block,
            Affine3A::from_translation(Vec3::new(x, 1.5, -1.5 - x * 0.2)),
        );
    }
    scene.camera = Camera {
        position: Vec3::new(0.0, 2.0, 4.0),
        target: Vec3::new(0.0, 0.8, -1.5),
        ..Camera::default()
    };
    let size = (32u32, 32u32);
    let mut p = rt_presenter(&device, size, DebugView::Off);
    // The finest cascade covers the blocks and the ground around them.
    p.set_gi(Some(GiSettings {
        probes: [16, 8, 16],
        spacing: 1.0,
        cascades: 2,
        rays: 64,
        hysteresis: 0.97,
        update_period: 1,
    }));
    run(&mut p, &mut scene, 48);
    let a = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    let b = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    p.set_gi(None);
    run(&mut p, &mut scene, 1);
    let open = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
    drop(p);
    let (mut diff, mut total, mut occlusion) = (0.0f64, 0.0f64, 0.0f64);
    for ((x, y), o) in a.iter().zip(&b).zip(&open) {
        diff += f64::from((lum(*x) - lum(*y)).abs());
        total += f64::from(lum(*x));
        occlusion += f64::from((lum(*o) - lum(*x)).abs());
    }
    let change = diff / total;
    eprintln!(
        "frame to frame: mean change {:.3} % of the light (the probes change it by {:.1} % from the open sky)",
        change * 100.0,
        occlusion / total * 100.0
    );
    assert!(occlusion / total > 0.05, "the probes shade the view");
    assert!(change < 0.01, "{change}");
    assert_clean(&device);
}
