//! Ray tracing the scene (M7.1, TESTING.md → GPU functional): the BLAS per mesh and the TLAS of
//! the instances near the camera, through the RT debug view.
//!
//! - The debug view against the CPU and the raster: at every pixel away from silhouettes, the
//!   instance a primary ray hits is the one a CPU ray cast through the same triangles hits, the
//!   view covers what the raster covers, and its colour is the instance's. Both scene paths;
//!   boxes (rotated, scaled), a ground quad and a virtual geometry mesh (its proxy). The BLASes
//!   are compacted by then.
//! - Budgets: with room for one instance the TLAS holds the nearest; with room for two BLASes a
//!   walk past four meshes evicts the ones left behind, and the view still shows the nearest.
//! - The TLAS is kept while nothing changes, refitted while an instance moves, and built when
//!   instances come or go.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, device, presenter, scene_library, vgeo_sphere, visibility_library};
use fe_math::glam::Vec4Swizzles;
use fe_math::{Affine3A, Camera, Quat, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::mesh::{MaterialData, MeshData, MeshId, Submesh};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::{DebugView, ScenePath};
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};

const SIZE: (u32, u32) = (160, 120);

/// An axis-aligned box mesh, `half` metres either side of the origin.
fn cube(scene: &mut Scene, name: &str, half: f32) -> (MeshId, MeshData) {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for axis in 0..3 {
        for sign in [-1.0f32, 1.0] {
            let mut n = [0.0f32; 3];
            n[axis] = sign;
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            let base = vertices.len() as u32;
            for (a, b) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let mut p = [0.0f32; 3];
                p[axis] = sign * half;
                p[u] = a * half;
                p[v] = b * half;
                vertices.push(SceneVertex {
                    position: p,
                    normal: n,
                    tangent: [1.0, 0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                });
            }
            if sign > 0.0 {
                indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
            } else {
                indices.extend([base, base + 2, base + 1, base, base + 3, base + 2]);
            }
        }
    }
    let material = white(scene);
    let data = MeshData {
        name: name.into(),
        vertices,
        indices,
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 36,
            material,
        }],
        bounds: Sphere::new(Vec3::ZERO, half * 3f32.sqrt()),
        virtual_geometry: None,
        page_source: None,
    };
    (scene.add_mesh(data.clone()), data)
}

/// A horizontal quad, `half` metres either side of the origin, facing up.
fn quad(scene: &mut Scene, half: f32) -> (MeshId, MeshData) {
    let vertices = [(-1.0, -1.0), (-1.0, 1.0), (1.0, 1.0), (1.0, -1.0)]
        .iter()
        .map(|&(x, z)| SceneVertex {
            position: [x * half, 0.0, z * half],
            normal: [0.0, 1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
        })
        .collect();
    let material = white(scene);
    let data = MeshData {
        name: "ground".into(),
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
    };
    (scene.add_mesh(data.clone()), data)
}

fn white(scene: &mut Scene) -> fe_render::mesh::MaterialId {
    scene.add_material(MaterialData {
        base_color: [1.0; 4],
        metallic: 0.0,
        roughness: 1.0,
        specular: 0.0,
        ..MaterialData::default_material()
    })
}

/// Lit by a uniform sky (every surface shows), black behind.
fn lit_scene() -> Scene {
    let mut scene = Scene::new();
    scene.sun.illuminance = 0.0;
    scene.sky = [1.0; 3];
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene
}

/// A placed instance as the CPU sees it: slot, world-space triangles.
struct Placed {
    key: u64,
    triangles: Vec<[Vec3; 3]>,
    bounds: (Vec3, f32),
}

fn place(scene: &mut Scene, key: u64, mesh: (MeshId, &MeshData), transform: Affine3A) -> Placed {
    scene.set(
        key,
        &InstanceDesc {
            mesh: mesh.0,
            transform,
            color: [1.0; 3],
        },
    );
    let data = mesh.1;
    let world = |i: u32| transform.transform_point3(Vec3::from(data.vertices[i as usize].position));
    let triangles: Vec<[Vec3; 3]> = data
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| [world(t[0]), world(t[1]), world(t[2])])
        .collect();
    let center = transform.transform_point3(data.bounds.center);
    let radius = triangles
        .iter()
        .flatten()
        .map(|p| p.distance(center))
        .fold(0.0, f32::max);
    Placed {
        key,
        triangles,
        bounds: (center, radius * 1.001 + 1e-4),
    }
}

/// The primary ray through pixel `(x, y)`'s centre, as `pixel_ray` makes it.
fn pixel_ray(camera: &Camera, x: u32, y: u32) -> Vec3 {
    let aspect = SIZE.0 as f32 / SIZE.1 as f32;
    let inverse = camera.view_projection(aspect).inverse();
    let ndc = [
        (x as f32 + 0.5) / SIZE.0 as f32 * 2.0 - 1.0,
        1.0 - (y as f32 + 0.5) / SIZE.1 as f32 * 2.0,
    ];
    let near = inverse * fe_math::Vec4::new(ndc[0], ndc[1], 1.0, 1.0);
    (near.xyz() / near.w - camera.position).normalize()
}

/// Möller–Trumbore, both faces: the hit distance.
fn hit(origin: Vec3, dir: Vec3, [a, b, c]: [Vec3; 3]) -> Option<f32> {
    let (e1, e2) = (b - a, c - a);
    let p = dir.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let s = origin - a;
    let u = s.dot(p) * inv;
    let q = s.cross(e1);
    let v = dir.dot(q) * inv;
    let t = e2.dot(q) * inv;
    (u >= 0.0 && v >= 0.0 && u + v <= 1.0 && t > 0.0).then_some(t)
}

/// Per pixel, the slot + 1 of the nearest instance a CPU ray hits (0: none).
fn cpu_ids(scene: &Scene, camera: &Camera, placed: &[Placed]) -> Vec<u32> {
    let mut ids = Vec::with_capacity((SIZE.0 * SIZE.1) as usize);
    for y in 0..SIZE.1 {
        for x in 0..SIZE.0 {
            let dir = pixel_ray(camera, x, y);
            let mut best = (f32::INFINITY, 0);
            for p in placed {
                // Bounding sphere first.
                let oc = camera.position - p.bounds.0;
                let b = oc.dot(dir);
                if b * b - (oc.length_squared() - p.bounds.1 * p.bounds.1) < 0.0 {
                    continue;
                }
                for t in p
                    .triangles
                    .iter()
                    .filter_map(|tri| hit(camera.position, dir, *tri))
                {
                    if t < best.0 {
                        best = (t, scene.slot_of(p.key).expect("placed") + 1);
                    }
                }
            }
            ids.push(best.1);
        }
    }
    ids
}

/// Pixels whose 3×3 neighbourhood all has the same value in `map` (away from edges).
fn interior(map: &[u32]) -> Vec<bool> {
    let (w, h) = (SIZE.0 as i32, SIZE.1 as i32);
    (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| {
            let at = |x: i32, y: i32| map[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize];
            let v = at(x, y);
            (-1..=1).all(|dy| (-1..=1).all(|dx| at(x + dx, y + dy) == v))
        })
        .collect()
}

/// `hash_color` of the shaders.
fn hash_color(mut x: u32) -> [f32; 3] {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    [x & 255, (x >> 8) & 255, (x >> 16) & 255].map(|c| c as f32 / 255.0 * 0.8 + 0.2)
}

fn rt_presenter(device: &Arc<fe_rhi_d3d12::Device>, path: ScenePath) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(path).expect("path");
    p.set_taa(false);
    p
}

fn run(p: &mut GpuPresenter, scene: &mut Scene, frames: u32) {
    for _ in 0..frames {
        p.present_scene(&DrawList::default(), Some(scene), SIZE)
            .expect("present");
    }
}

/// A capture of the next frame: the EXR whose name starts with `name`, RGBA per pixel.
fn capture(p: &mut GpuPresenter, scene: &mut Scene, name: &str) -> Vec<[f32; 4]> {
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
    assert_eq!((image.width, image.height), SIZE);
    let channel = |c: &str| image.channels.iter().position(|n| n == c);
    let rgba = ["R", "G", "B", "A"].map(channel);
    (0..SIZE.0 * SIZE.1)
        .map(|i| rgba.map(|c| c.map_or(0.0, |c| image.get(i % SIZE.0, i / SIZE.0, c))))
        .collect()
}

/// The slot + 1 the RT view shows per pixel (its alpha).
fn view_ids(view: &[[f32; 4]]) -> Vec<u32> {
    view.iter().map(|p| p[3].round() as u32).collect()
}

#[test]
fn the_rt_view_hits_what_cpu_rays_and_the_raster_hit() {
    rt_view_against_cpu_and_raster(ScenePath::Forward);
}

#[test]
fn the_rt_view_hits_what_cpu_rays_and_the_raster_hit_on_the_visibility_path() {
    rt_view_against_cpu_and_raster(ScenePath::Visibility);
}

fn rt_view_against_cpu_and_raster(path: ScenePath) {
    let device = Arc::new(device());
    let mut p = rt_presenter(&device, path);
    let mut scene = lit_scene();
    let (cube_id, cube_data) = cube(&mut scene, "cube", 0.5);
    let (ground_id, ground_data) = quad(&mut scene, 6.0);
    let sphere_data = vgeo_sphere(12, 24);
    let sphere_id = scene.add_mesh(sphere_data.clone());
    let cube_mesh = (cube_id, &cube_data);
    let placed = vec![
        place(&mut scene, 1, (ground_id, &ground_data), Affine3A::IDENTITY),
        place(
            &mut scene,
            2,
            cube_mesh,
            Affine3A::from_translation(Vec3::new(-1.5, 0.5, 0.0)),
        ),
        place(
            &mut scene,
            3,
            cube_mesh,
            Affine3A::from_scale_rotation_translation(
                Vec3::new(1.0, 2.0, 0.6),
                Quat::from_rotation_y(0.6) * Quat::from_rotation_x(0.3),
                Vec3::new(0.3, 1.0, -1.0),
            ),
        ),
        place(
            &mut scene,
            4,
            (sphere_id, &sphere_data),
            Affine3A::from_scale_rotation_translation(
                Vec3::splat(0.8),
                Quat::IDENTITY,
                Vec3::new(1.8, 0.8, 0.5),
            ),
        ),
    ];
    scene.camera = Camera {
        position: Vec3::new(0.5, 3.0, 6.0),
        target: Vec3::new(0.0, 0.6, 0.0),
        ..Camera::default()
    };

    // The raster: what the scene color covers (black background, every surface lit).
    run(&mut p, &mut scene, 3);
    let raster: Vec<u32> = capture(&mut p, &mut scene, "scene_color")
        .iter()
        .map(|c| u32::from(c[0] + c[1] + c[2] > 0.01))
        .collect();

    // The RT view, after enough frames for every BLAS to be compacted.
    p.set_debug_view(DebugView::RayTraced);
    run(&mut p, &mut scene, 6);
    let view = capture(&mut p, &mut scene, "rt_view");
    let ids = view_ids(&view);
    let expected = cpu_ids(&scene, &scene.camera, &placed);
    let inside = interior(&expected);
    let (mut compared, mut wrong) = (0, 0);
    let mut per_instance = [0u32; 5];
    for i in 0..ids.len() {
        if !inside[i] {
            continue;
        }
        compared += 1;
        if ids[i] != expected[i] {
            wrong += 1;
            continue;
        }
        if ids[i] > 0 {
            per_instance[(ids[i] as usize).min(4)] += 1;
            // The instance's colour, darker near triangle edges only.
            let hash = hash_color(ids[i] - 1);
            let shade = view[i][0] / hash[0];
            assert!(
                (0.59..=1.01).contains(&shade)
                    && (0..3).all(|c| (view[i][c] - hash[c] * shade).abs() < 2e-3),
                "pixel {i}: colour {:?} is not instance {}'s {hash:?}",
                &view[i][..3],
                ids[i] - 1
            );
        }
    }
    // Coverage against the raster, away from both images' edges.
    let rt_covered: Vec<u32> = ids.iter().map(|&id| u32::from(id > 0)).collect();
    let both = interior(&raster);
    let (mut coverage_compared, mut coverage_wrong) = (0, 0);
    for i in 0..ids.len() {
        if inside[i] && both[i] {
            coverage_compared += 1;
            coverage_wrong += usize::from(rt_covered[i] != raster[i]);
        }
    }
    let stats = p.scene_renderer().expect("scene").rt_stats();
    eprintln!(
        "rt view ({path:?}): {compared} interior pixels, {wrong} wrong; per slot {per_instance:?}; \
         coverage {coverage_compared} compared, {coverage_wrong} differ; {stats:?}"
    );
    assert_eq!(wrong, 0, "RT instance ids differ from CPU rays");
    assert_eq!(coverage_wrong, 0, "RT coverage differs from the raster");
    assert!(
        compared > (SIZE.0 * SIZE.1 / 2) as usize,
        "{compared} interior pixels"
    );
    assert!(
        per_instance.iter().skip(1).all(|&n| n > 50),
        "every instance shows: {per_instance:?}"
    );
    // Three meshes, four instances.
    assert_eq!(stats.blas_count, 3);
    assert_eq!(stats.compacted_count, 3);
    // Every BLAS was copied to its compacted size (no smaller on WARP; hardware shrinks them).
    assert_eq!(stats.compactions, 3, "{stats:?}");
    assert!(
        stats.compacted_bytes > 0 && stats.compacted_bytes <= stats.built_bytes,
        "{stats:?}"
    );
    assert_eq!(stats.instances, 4);
    assert_clean(&device);
}

#[test]
fn budgets_keep_the_nearest_instances_and_evict_blases_left_behind() {
    let device = Arc::new(device());
    let mut p = rt_presenter(&device, ScenePath::Forward);
    let mut scene = lit_scene();
    // Four meshes (one BLAS each), four metres apart along x.
    let meshes: Vec<(MeshId, MeshData)> = (0..4)
        .map(|i| cube(&mut scene, &format!("cube{i}"), 0.5))
        .collect();
    let placed: Vec<Placed> = meshes
        .iter()
        .enumerate()
        .map(|(i, (id, data))| {
            place(
                &mut scene,
                10 + i as u64,
                (*id, data),
                Affine3A::from_translation(Vec3::new(i as f32 * 4.0, 0.0, 0.0)),
            )
        })
        .collect();
    p.set_debug_view(DebugView::RayTraced);
    p.set_rt_instance_budget(1);
    // Room for two BLASes (each a 64 KiB granule).
    p.set_rt_blas_budget(2 << 16);
    for (i, placed) in placed.iter().enumerate() {
        // Look at cube i from just in front of it: it is the nearest.
        scene.camera = Camera {
            position: Vec3::new(i as f32 * 4.0 + 0.3, 0.6, 2.0),
            target: Vec3::new(i as f32 * 4.0, 0.0, 0.0),
            ..Camera::default()
        };
        run(&mut p, &mut scene, 3);
        let ids = view_ids(&capture(&mut p, &mut scene, "rt_view"));
        let expected = cpu_ids(&scene, &scene.camera, std::slice::from_ref(placed));
        let inside = interior(&expected);
        let wrong = (0..ids.len())
            .filter(|&j| inside[j] && ids[j] != expected[j])
            .count();
        let slot = scene.slot_of(placed.key).expect("placed") + 1;
        let stats = p.scene_renderer().expect("scene").rt_stats();
        eprintln!("stop {i}: {wrong} wrong; {stats:?}");
        assert_eq!(wrong, 0, "stop {i}: only the nearest cube shows");
        assert!(expected.contains(&slot));
        assert_eq!((stats.instances, stats.over_budget), (1, 3));
        assert!(
            stats.blas_count <= 2 && stats.blas_bytes <= 2 << 16,
            "{stats:?}"
        );
    }
    let stats = p.scene_renderer().expect("scene").rt_stats();
    assert!(stats.evictions >= 2, "{stats:?}");
    assert_eq!(stats.starved, 0);
    assert_clean(&device);
}

#[test]
fn the_tlas_is_kept_refitted_and_built_as_instances_change() {
    let device = Arc::new(device());
    let mut p = rt_presenter(&device, ScenePath::Forward);
    let mut scene = lit_scene();
    let (id, data) = cube(&mut scene, "cube", 0.5);
    let mut placed = vec![
        place(
            &mut scene,
            1,
            (id, &data),
            Affine3A::from_translation(Vec3::new(-1.0, 0.0, 0.0)),
        ),
        place(
            &mut scene,
            2,
            (id, &data),
            Affine3A::from_translation(Vec3::new(1.0, 0.0, 0.0)),
        ),
    ];
    scene.camera = Camera {
        position: Vec3::new(0.0, 1.5, 5.0),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    p.set_debug_view(DebugView::RayTraced);
    let stats = |p: &GpuPresenter| p.scene_renderer().expect("scene").rt_stats();
    // Settle: built, compacted (a compaction moves the BLAS: built again).
    run(&mut p, &mut scene, 6);
    let settled = stats(&p);

    // Nothing changes: kept.
    run(&mut p, &mut scene, 4);
    let still = stats(&p);
    assert_eq!(still.tlas_skips - settled.tlas_skips, 4, "{still:?}");
    assert_eq!(still.tlas_builds, settled.tlas_builds);

    // One moves each frame: refitted.
    for step in 1..=5 {
        let transform = Affine3A::from_translation(Vec3::new(1.0, 0.1 * step as f32, 0.0));
        placed[1] = place(&mut scene, 2, (id, &data), transform);
        run(&mut p, &mut scene, 1);
    }
    let moved = stats(&p);
    assert_eq!(moved.tlas_refits - still.tlas_refits, 5, "{moved:?}");
    assert_eq!(moved.tlas_builds, still.tlas_builds);
    // The refitted TLAS has the cube where it moved to.
    let ids = view_ids(&capture(&mut p, &mut scene, "rt_view"));
    let expected = cpu_ids(&scene, &scene.camera, &placed);
    let inside = interior(&expected);
    let wrong = (0..ids.len())
        .filter(|&j| inside[j] && ids[j] != expected[j])
        .count();
    assert_eq!(wrong, 0, "the refitted TLAS follows the moved instance");

    // Another instance: built.
    placed.push(place(
        &mut scene,
        3,
        (id, &data),
        Affine3A::from_translation(Vec3::new(0.0, 1.2, 0.0)),
    ));
    run(&mut p, &mut scene, 1);
    let added = stats(&p);
    assert!(added.tlas_builds > moved.tlas_builds, "{added:?}");
    assert_eq!(added.instances, 3);
    eprintln!("tlas: {settled:?} -> {added:?}");
    assert_clean(&device);
}
