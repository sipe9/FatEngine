//! GPU scene (TESTING.md → Renderer): delta upload keeps the GPU instance buffer equal to the
//! CPU mirror through random add/remove/update sequences, GPU frustum culling matches the CPU
//! reference, and instances render with depth. WARP, validation on.

#![cfg(windows)]

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::{TIMEOUT_MS, assert_clean, device, presenter, scene_library, words};
use fe_gpu_types::{GpuType, bytes_of};
use fe_math::{Affine3A, Camera, Frustum, Quat, Sphere, SplitMix64, Vec3};
use fe_platform::DrawList;
use fe_render::mesh::BuiltinMesh;
use fe_render::scene::{InstanceDesc, InstanceField, Scene};
use fe_render::scene_gpu::MAX_UPDATES_PER_FRAME;
use fe_render::types::{DrawArgs, GpuInstance};
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi::{BufferAccess, MemoryKind, QueueKind};
use fe_rhi_d3d12::Device;

const SIZE: (u32, u32) = (160, 90);

fn scene_presenter(device: &Arc<Device>) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p
}

/// The GPU instance buffer, read back (the scene leaves it in `ShaderRead`).
fn gpu_instances(device: &Device, p: &GpuPresenter) -> Vec<u8> {
    device.wait_idle(TIMEOUT_MS).expect("idle");
    let buffer = p
        .scene_renderer()
        .and_then(|s| s.instance_buffer())
        .expect("buffer");
    let readback = device
        .create_buffer(buffer.size(), MemoryKind::Readback, "test.instances")
        .expect("readback");
    let mut cmd = device.command_list(QueueKind::Graphics).expect("list");
    cmd.buffer_barrier(buffer, BufferAccess::ShaderRead, BufferAccess::CopySource);
    cmd.copy_buffer(&readback, buffer, buffer.size());
    cmd.buffer_barrier(buffer, BufferAccess::CopySource, BufferAccess::ShaderRead);
    let done = device.submit(cmd).expect("submit");
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .expect("wait");
    readback.readback().to_vec()
}

fn cube_at(x: f32, color: [f32; 3]) -> InstanceDesc {
    InstanceDesc {
        mesh: BuiltinMesh::Cube.id(),
        transform: Affine3A::from_translation(Vec3::new(x, 0.0, 0.0)),
        color,
    }
}

#[test]
fn delta_upload_keeps_the_gpu_buffer_equal_to_the_cpu_mirror() {
    let device = Arc::new(device());
    let mut p = scene_presenter(&device);
    let mut scene = Scene::new();
    let mut rng = SplitMix64(11);
    let mut live: Vec<u64> = Vec::new();
    let mut next_key = 0u64;
    let list = DrawList::default();
    for frame in 0..24 {
        // Random adds, updates and removes; frame 8 grows past the first capacity (1,024) and
        // past one frame's upload budget.
        let adds = if frame == 8 {
            MAX_UPDATES_PER_FRAME + 1500
        } else {
            rng.below(200) as usize
        };
        for _ in 0..adds {
            scene.set(
                next_key,
                &cube_at(rng.range(-50.0, 50.0), [rng.next_f32(), 0.5, 0.5]),
            );
            live.push(next_key);
            next_key += 1;
        }
        for _ in 0..rng.below(100) {
            if !live.is_empty() {
                let key = live[rng.below(live.len() as u32) as usize];
                scene.set(
                    key,
                    &cube_at(rng.range(-50.0, 50.0), [0.1, rng.next_f32(), 0.9]),
                );
            }
        }
        for _ in 0..rng.below(80) {
            if !live.is_empty() {
                let key = live.swap_remove(rng.below(live.len() as u32) as usize);
                assert!(scene.remove(key));
            }
        }
        p.present_scene(&list, Some(&mut scene), SIZE)
            .expect("present");
        if scene.pending_updates() > 0 {
            continue; // the rest uploads next frame
        }
        let gpu = gpu_instances(&device, &p);
        let stride = GpuInstance::SIZE;
        for slot in 0..scene.slot_count() {
            let expected = bytes_of(std::slice::from_ref(scene.slot(slot)));
            assert_eq!(
                &gpu[slot * stride..][..stride],
                expected,
                "frame {frame}, slot {slot}"
            );
        }
        assert!(
            gpu[scene.slot_count() * stride..].iter().all(|&b| b == 0),
            "unused slots are cleared"
        );
    }
    assert!(
        scene.len() > MAX_UPDATES_PER_FRAME,
        "the sequence grew the buffer"
    );
    assert!(p.scene_renderer().expect("scene").capacity() as usize >= scene.slot_count());
    drop(p);
    assert_clean(&device);
}

fn field_scene() -> Scene {
    let mut scene = Scene::new();
    InstanceField {
        count: 3_000,
        seed: 5,
        spacing: 3.0,
    }
    .populate(&mut scene);
    scene.camera = Camera {
        position: Vec3::new(20.0, 15.0, 60.0),
        target: Vec3::new(-10.0, 2.0, 0.0),
        far: 120.0,
        ..Camera::default()
    };
    scene
}

#[test]
fn gpu_culling_matches_the_cpu_frustum_test() {
    let device = Arc::new(device());
    let mut p = scene_presenter(&device);
    let mut scene = field_scene();
    let list = DrawList::default();
    // Upload, then two more frames so the stats of a fully uploaded frame are read back.
    for _ in 0..3 {
        p.present_scene(&list, Some(&mut scene), SIZE)
            .expect("present");
    }
    device.wait_idle(TIMEOUT_MS).expect("idle");
    let slot = ((p.frames() - 1) % 2) as usize;
    let gpu_counts = p.scene_renderer().expect("scene").visible_counts(slot);

    let frustum =
        Frustum::from_view_projection(&scene.camera.view_projection(SIZE.0 as f32 / SIZE.1 as f32));
    let (mut strict, mut loose) = ([0u32; 3], [0u32; 3]);
    let mut cpu_visible = BTreeSet::new();
    for i in 0..scene.slot_count() {
        let inst = scene.slot(i);
        let s = Sphere::new(
            Vec3::new(inst.bounds[0], inst.bounds[1], inst.bounds[2]),
            inst.bounds[3],
        );
        let shrink = Sphere::new(s.center, (s.radius - 1e-3).max(0.0));
        let grow = Sphere::new(s.center, s.radius + 1e-3);
        let m = inst.mesh as usize;
        if frustum.intersects_sphere(&shrink) {
            strict[m] += 1;
        }
        if frustum.intersects_sphere(&grow) {
            loose[m] += 1;
        }
        if frustum.intersects_sphere(&s) {
            cpu_visible.insert(i as u32);
        }
    }
    for m in 0..3 {
        assert!(
            (strict[m]..=loose[m]).contains(&gpu_counts[m]),
            "mesh {m}: GPU {} vs CPU {}..={}",
            gpu_counts[m],
            strict[m],
            loose[m]
        );
    }
    let total: u32 = gpu_counts.iter().sum();
    assert!(
        total > 100 && (total as usize) < scene.len(),
        "a partial view: {total} of {}",
        scene.len()
    );

    // The visible lists themselves (from a native capture): exactly the CPU-visible slots.
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&list, Some(&mut scene), dir.path())
        .expect("capture");
    let args = words(&std::fs::read(dir.path().join("draw_args.bin")).expect("args"));
    let visible = words(&std::fs::read(dir.path().join("visible_instances.bin")).expect("visible"));
    // One draw per built-in mesh; each draw's list starts at its `visible_offset`, sized by
    // its mesh's live instances.
    let table = p.scene_renderer().expect("scene").draw_table().to_vec();
    assert_eq!(table.len(), 3);
    let words_per_draw = DrawArgs::SIZE / 4;
    let mut gpu_visible = BTreeSet::new();
    for m in 0..3 {
        assert_eq!(table[m].mesh as usize, m);
        let count = args[m * words_per_draw + 2] as usize;
        assert_eq!(count as u32, gpu_counts[m], "capture and readback agree");
        let offset = table[m].visible_offset as usize;
        assert!(
            count as u32 <= scene.mesh_instances()[m],
            "within the draw's list"
        );
        for &slot in &visible[offset..offset + count] {
            assert_eq!(
                scene.slot(slot as usize).mesh as usize,
                m,
                "slot {slot} in mesh {m}'s list"
            );
            assert!(gpu_visible.insert(slot), "slot {slot} listed twice");
        }
    }
    let differ = gpu_visible.symmetric_difference(&cpu_visible).count();
    assert!(
        differ <= 2,
        "{differ} slots differ between GPU and CPU culling (float noise only)"
    );
    drop(p);
    assert_clean(&device);
}

#[test]
fn instances_render_with_depth_over_the_background() {
    let device = Arc::new(device());
    let mut p = scene_presenter(&device);
    let mut scene = Scene::new();
    scene.background = [0.0, 0.0, 1.0];
    scene.camera = Camera {
        position: Vec3::new(0.0, 0.0, 6.0),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    scene.light = Vec3::Z; // facing the camera: full diffuse on the front faces
    let green = InstanceDesc {
        mesh: BuiltinMesh::Cube.id(),
        transform: Affine3A::from_translation(Vec3::new(0.0, 0.0, 1.0)),
        color: [0.0, 1.0, 0.0],
    };
    let red_behind = InstanceDesc {
        mesh: BuiltinMesh::Sphere.id(),
        transform: Affine3A::from_scale_rotation_translation(
            Vec3::splat(3.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 0.0, -2.0),
        ),
        color: [1.0, 0.0, 0.0],
    };
    scene.set(1, &green);
    scene.set(2, &red_behind);
    let mut list = DrawList::default();
    list.clear([1.0, 1.0, 1.0]); // ignored over a scene: the overlay draws without background
    list.rect(0, 0, 4, 4, [1.0, 1.0, 0.0]);
    p.present_scene(&list, Some(&mut scene), SIZE)
        .expect("present");
    let image = p.capture().expect("capture").expect("frame");
    if let Ok(path) = std::env::var("FE_TEST_DUMP") {
        image.save_png(std::path::Path::new(&path)).expect("dump");
    }
    let (cx, cy) = (SIZE.0 / 2, SIZE.1 / 2);
    assert_eq!(
        image.pixel(cx, cy)[..3],
        [0, 255, 0],
        "the near green cube wins the depth test"
    );
    // The cube spans ±7.8 px around the centre, the sphere ±14.6 px (lit at an angle there).
    let [r, g, b, _] = image.pixel(cx + 11, cy);
    assert!(
        r > 150 && g < 8 && b < 8,
        "the red sphere around it: {:?}",
        [r, g, b]
    );
    assert_eq!(
        image.pixel(SIZE.0 - 2, SIZE.1 - 2)[..3],
        [0, 0, 255],
        "background"
    );
    assert_eq!(
        image.pixel(1, 1)[..3],
        [255, 255, 0],
        "the overlay draws over the scene"
    );

    // Move the cube behind the sphere: now the sphere covers it.
    scene.set(
        1,
        &InstanceDesc {
            transform: Affine3A::from_translation(Vec3::new(0.0, 0.0, -6.0)),
            ..green
        },
    );
    p.present_scene(&list, Some(&mut scene), SIZE)
        .expect("present");
    let image = p.capture().expect("capture").expect("frame");
    assert_eq!(image.pixel(cx, cy)[..3], [255, 0, 0]);
    // Timings are read when a frame slot comes around again.
    for _ in 0..2 {
        p.present_scene(&list, Some(&mut scene), SIZE)
            .expect("present");
    }
    let timings = p.gpu_timings();
    for pass in ["cull", "scene", "overlay"] {
        assert!(
            timings.iter().any(|t| t.name == pass),
            "{pass} timed: {timings:?}"
        );
    }
    drop(p);
    assert_clean(&device);
}
