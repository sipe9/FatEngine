//! Temporal antialiasing (TESTING.md → Lighting & shadows, M6.8):
//! - Motion vectors: the velocity of a floor under a moving camera and of a moving instance
//!   match a CPU reprojection (the jitter taken out).
//! - Edges: TAA's image of a slanted bright quad is closer to a supersampled reference than the
//!   aliased frame, also when it upscales a half-resolution render.
//! - No ghosting: where a bright quad moving across a dark background was, the background shows
//!   again.
//!
//! Each runs on both scene paths: the visibility buffer (M6.8) and the forward path (M6.12, its
//! velocity a second render target of the draw).
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, device, presenter, scene_library, visibility_library};
use fe_math::{Affine3A, Camera, Quat, Sphere, Vec3, Vec4};
use fe_platform::DrawList;
use fe_render::mesh::{MaterialData, MeshData, MeshId, Submesh};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::ScenePath;
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;

const SIZE: (u32, u32) = (64, 48);

fn taa_presenter(
    device: &Arc<Device>,
    size: (u32, u32),
    taa: bool,
    path: ScenePath,
) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, size);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(path).expect("path");
    p.set_taa(taa);
    p
}

/// A horizontal white Lambertian quad, `half` metres either side of the origin, facing up.
fn quad(scene: &mut Scene, half: f32, base: f32) -> MeshId {
    let corners = [
        Vec3::new(-half, 0.0, -half),
        Vec3::new(-half, 0.0, half),
        Vec3::new(half, 0.0, half),
        Vec3::new(half, 0.0, -half),
    ];
    let vertices = corners
        .iter()
        .map(|p| SceneVertex {
            position: p.to_array(),
            normal: [0.0, 1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
        })
        .collect();
    let material = scene.add_material(MaterialData {
        base_color: [base, base, base, 1.0],
        metallic: 0.0,
        roughness: 1.0,
        specular: 0.0,
        ..MaterialData::default_material()
    });
    scene.add_mesh(MeshData {
        name: "quad".into(),
        vertices,
        indices: vec![0, 1, 2, 0, 2, 3],
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 6,
            material,
        }],
        bounds: Sphere::new(Vec3::ZERO, half * 1.5),
        virtual_geometry: None,
        page_source: None,
    })
}

/// A scene lit by a uniform sky of 1 nit (white Lambertian surfaces show 1), black behind,
/// exposure 1, no sun.
fn lit_scene() -> Scene {
    let mut scene = Scene::new();
    scene.sun.illuminance = 0.0;
    scene.sky = [1.0; 3];
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene
}

fn place(scene: &mut Scene, key: u64, mesh: MeshId, transform: Affine3A) {
    scene.set(
        key,
        &InstanceDesc {
            mesh,
            transform,
            color: [1.0; 3],
        },
    );
}

fn run(p: &mut GpuPresenter, scene: &mut Scene, frames: u32) {
    let size = p.size();
    for _ in 0..frames {
        p.present_scene(&DrawList::default(), Some(scene), size)
            .expect("present");
    }
}

/// A linear image from a capture of the next frame: the file whose name contains `name`
/// (`(width, height, rgba per pixel)`).
fn capture(p: &mut GpuPresenter, scene: &mut Scene, name: &str) -> (u32, u32, Vec<[f32; 4]>) {
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&DrawList::default(), Some(scene), dir.path())
        .expect("capture");
    let path = std::fs::read_dir(dir.path())
        .expect("dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            let file = p.file_name().unwrap_or_default().to_string_lossy();
            file.starts_with(name) && file.ends_with(".exr")
        })
        .unwrap_or_else(|| panic!("{name} in the capture"));
    let image = fe_platform::exr::load(&path).expect("exr");
    let channel = |c: &str| image.channels.iter().position(|n| n == c);
    let rgba = ["R", "G", "B", "A"].map(channel);
    let (w, h) = (image.width, image.height);
    let pixels = (0..w * h)
        .map(|i| rgba.map(|c| c.map_or(0.0, |c| image.get(i % w, i / w, c))))
        .collect();
    (w, h, pixels)
}

/// Where the unjittered ray through screen position `s` (pixels) meets the plane `y = height`.
fn on_plane(camera: &Camera, size: (u32, u32), s: (f32, f32), height: f32) -> Option<Vec3> {
    let aspect = size.0 as f32 / size.1 as f32;
    let inverse = camera.view_projection(aspect).inverse();
    let ndc = (
        s.0 / size.0 as f32 * 2.0 - 1.0,
        1.0 - s.1 / size.1 as f32 * 2.0,
    );
    let near = inverse * Vec4::new(ndc.0, ndc.1, 1.0, 1.0);
    let dir = (near.truncate() / near.w - camera.position).normalize();
    let t = (height - camera.position.y) / dir.y;
    (t > 0.0).then(|| camera.position + dir * t)
}

/// The unjittered screen uv of a world point.
fn uv_of(camera: &Camera, size: (u32, u32), p: Vec3) -> (f32, f32) {
    let aspect = size.0 as f32 / size.1 as f32;
    let c = camera.view_projection(aspect) * p.extend(1.0);
    (c.x / c.w * 0.5 + 0.5, 0.5 - c.y / c.w * 0.5)
}

#[test]
fn motion_vectors_follow_the_camera_and_moving_instances() {
    motion_vectors(ScenePath::Visibility);
}

#[test]
fn forward_motion_vectors_follow_the_camera_and_moving_instances() {
    motion_vectors(ScenePath::Forward);
}

fn motion_vectors(path: ScenePath) {
    let device = Arc::new(device());
    let mut p = taa_presenter(&device, SIZE, true, path);
    let mut scene = lit_scene();
    let floor = quad(&mut scene, 50.0, 0.5);
    let tile = quad(&mut scene, 0.6, 1.0);
    place(&mut scene, 1, floor, Affine3A::IDENTITY);
    let lift = 0.5f32;
    let start = Vec3::new(-0.3, lift, 0.0);
    place(&mut scene, 2, tile, Affine3A::from_translation(start));
    let before = Camera {
        position: Vec3::new(0.0, 4.0, 3.0),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    scene.camera = before;
    run(&mut p, &mut scene, 3);
    // Next frame: the camera moves and turns a little, the tile slides along x.
    let after = Camera {
        position: Vec3::new(0.4, 3.8, 3.2),
        target: Vec3::new(0.1, 0.0, 0.0),
        ..Camera::default()
    };
    scene.camera = after;
    let shift = Vec3::new(0.25, 0.0, 0.1);
    place(
        &mut scene,
        2,
        tile,
        Affine3A::from_translation(start + shift),
    );
    let (w, h, velocity) = capture(&mut p, &mut scene, "velocity");
    assert_eq!((w, h), SIZE);
    let jitter = p.scene_renderer().expect("scene").taa_jitter();
    let (mut floor_checked, mut tile_checked, mut worst) = (0, 0, 0.0f32);
    for y in 0..SIZE.1 {
        for x in 0..SIZE.0 {
            let s = (x as f32 + 0.5 - jitter[0], y as f32 + 0.5 - jitter[1]);
            // The tile (above the floor) if the ray meets it well inside its edges, else the
            // floor well away from the tile.
            let on_tile = on_plane(&after, SIZE, s, lift).filter(|q| {
                let local = *q - (start + shift);
                local.x.abs() < 0.5 && local.z.abs() < 0.5
            });
            let near_tile = on_plane(&after, SIZE, s, lift).is_some_and(|q| {
                let local = q - (start + shift);
                local.x.abs() < 0.75 && local.z.abs() < 0.75
            });
            let (now, then) = match on_tile {
                Some(q) => {
                    tile_checked += 1;
                    (q, q - shift)
                }
                None if !near_tile => {
                    let Some(q) = on_plane(&after, SIZE, s, 0.0) else {
                        continue;
                    };
                    floor_checked += 1;
                    (q, q)
                }
                None => continue,
            };
            let a = uv_of(&after, SIZE, now);
            let b = uv_of(&before, SIZE, then);
            let v = velocity[(y * SIZE.0 + x) as usize];
            let err = (v[0] - (a.0 - b.0)).abs().max((v[1] - (a.1 - b.1)).abs());
            worst = worst.max(err);
            assert!(
                err < 2e-3,
                "({x}, {y}) {}: {v:?} vs ({}, {})",
                if on_tile.is_some() { "tile" } else { "floor" },
                a.0 - b.0,
                a.1 - b.1
            );
        }
    }
    eprintln!(
        "motion vectors ({path:?}): {floor_checked} floor and {tile_checked} tile pixels, worst {worst}"
    );
    assert!(floor_checked > 1000 && tile_checked > 50);
    drop(p);
    assert_clean(&device);
}

/// A slanted bright quad on black, seen from above: sharp edges at every angle.
fn edge_scene() -> Scene {
    let mut scene = lit_scene();
    let tile = quad(&mut scene, 1.0, 1.0);
    place(
        &mut scene,
        1,
        tile,
        Affine3A::from_rotation_translation(Quat::from_rotation_y(0.37), Vec3::ZERO),
    );
    scene.camera = Camera {
        position: Vec3::new(0.0, 3.0, 0.001),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    scene
}

/// Mean absolute difference of green between an image and a reference of 4× the resolution,
/// box-filtered down.
fn error_against(reference: &[[f32; 4]], image: &[[f32; 4]], size: (u32, u32)) -> f32 {
    let mut total = 0.0;
    for y in 0..size.1 {
        for x in 0..size.0 {
            let mut box_sum = 0.0;
            for dy in 0..4 {
                for dx in 0..4 {
                    box_sum += reference[((y * 4 + dy) * size.0 * 4 + x * 4 + dx) as usize][1];
                }
            }
            total += (image[(y * size.0 + x) as usize][1] - box_sum / 16.0).abs();
        }
    }
    total / (size.0 * size.1) as f32
}

#[test]
fn taa_antialiases_edges_and_upscales() {
    antialiased_edges(ScenePath::Visibility);
}

#[test]
fn forward_taa_antialiases_edges_and_upscales() {
    antialiased_edges(ScenePath::Forward);
}

fn antialiased_edges(path: ScenePath) {
    let device = Arc::new(device());
    // The reference: 4× the resolution, no TAA, box-filtered down.
    let mut reference = taa_presenter(&device, (SIZE.0 * 4, SIZE.1 * 4), false, path);
    let mut scene = edge_scene();
    run(&mut reference, &mut scene, 2);
    let (_, _, high) = capture(&mut reference, &mut scene, "scene_color");
    drop(reference);

    let mut aliased = taa_presenter(&device, SIZE, false, path);
    let mut scene = edge_scene();
    run(&mut aliased, &mut scene, 2);
    let (_, _, raw) = capture(&mut aliased, &mut scene, "scene_color");
    drop(aliased);
    let raw_error = error_against(&high, &raw, SIZE);

    let mut taa = taa_presenter(&device, SIZE, true, path);
    let mut scene = edge_scene();
    run(&mut taa, &mut scene, 40);
    let (w, h, resolved) = capture(&mut taa, &mut scene, "taa_color");
    assert_eq!((w, h), SIZE);
    let taa_error = error_against(&high, &resolved, SIZE);
    drop(taa);

    // Half the resolution in each direction, upscaled by TAA.
    let mut upscaled = taa_presenter(&device, SIZE, true, path);
    upscaled.set_render_scale(0.5);
    let mut scene = edge_scene();
    run(&mut upscaled, &mut scene, 60);
    let (_, _, low) = capture(&mut upscaled, &mut scene, "scene_color");
    let (w, h, up) = capture(&mut upscaled, &mut scene, "taa_color");
    assert_eq!(
        low.len(),
        (SIZE.0 / 2 * SIZE.1 / 2) as usize,
        "rendered at half size"
    );
    assert_eq!((w, h), SIZE, "resolved at the output size");
    let up_error = error_against(&high, &up, SIZE);
    drop(upscaled);
    eprintln!(
        "edge error ({path:?}): aliased {raw_error:.4}, taa {taa_error:.4}, taa from half size {up_error:.4}"
    );
    assert!(taa_error < raw_error * 0.6, "{taa_error} vs {raw_error}");
    assert!(up_error < raw_error, "{up_error} vs {raw_error}");
    assert_clean(&device);
}

#[test]
fn taa_does_not_ghost_moving_objects() {
    no_ghosting(ScenePath::Visibility);
}

#[test]
fn forward_taa_does_not_ghost_moving_objects() {
    no_ghosting(ScenePath::Forward);
}

fn no_ghosting(path: ScenePath) {
    let device = Arc::new(device());
    let mut p = taa_presenter(&device, SIZE, true, path);
    let mut scene = lit_scene();
    let tile = quad(&mut scene, 0.25, 1.0);
    scene.camera = Camera {
        position: Vec3::new(0.0, 3.0, 0.001),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    // The tile crosses the view from left to right, 0.05 m (about a pixel) a frame.
    let at = |frame: u32| Vec3::new(-1.5 + 0.05 * frame as f32, 0.0, 0.0);
    for frame in 0..40 {
        place(&mut scene, 1, tile, Affine3A::from_translation(at(frame)));
        run(&mut p, &mut scene, 1);
    }
    place(&mut scene, 1, tile, Affine3A::from_translation(at(40)));
    let (_, _, image) = capture(&mut p, &mut scene, "taa_color");
    let camera = scene.camera;
    let (mut trail, mut inside, mut trail_pixels, mut inside_pixels) = (0.0f32, 0.0f32, 0, 0);
    for y in 0..SIZE.1 {
        for x in 0..SIZE.0 {
            let Some(q) = on_plane(&camera, SIZE, (x as f32 + 0.5, y as f32 + 0.5), 0.0) else {
                continue;
            };
            let now = q - at(40);
            if now.z.abs() > 0.15 {
                continue;
            }
            let g = image[(y * SIZE.0 + x) as usize][1];
            if now.x.abs() < 0.15 {
                inside += g;
                inside_pixels += 1;
            } else if now.x < -0.45 && now.x > -1.2 {
                // Where the tile was 4 to 19 frames ago.
                trail = trail.max(g);
                trail_pixels += 1;
            }
        }
    }
    let inside = inside / inside_pixels.max(1) as f32;
    eprintln!(
        "moving tile ({path:?}): {inside_pixels} pixels average {inside:.3}; trail of {trail_pixels} at most {trail:.3}"
    );
    assert!(inside_pixels > 4 && trail_pixels > 10);
    assert!(inside > 0.9, "the tile shows where it is: {inside}");
    assert!(trail < 0.05, "no trail behind it: {trail}");
    drop(p);
    assert_clean(&device);
}
