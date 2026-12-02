//! Virtual shadow maps for the sun (TESTING.md → Lighting & shadows, M6.4):
//! - A cube over a plane: every plane pixel is shadowed exactly when a ray from it towards the
//!   sun hits the cube (CPU ray cast), up to the pixels at the shadow's edge.
//! - Page marking: the pages allocated for a view of a plane are the pages its pixels need (CPU
//!   computation of the clipmap level and page per pixel, with float margins).
//! - A virtual geometry sphere casts through its cluster LOD (not its proxy chunks), and its
//!   shadow matches the analytic sphere's the same way.
//! - Caching (M6.5): a static view renders no pages; moving the cube renders only pages its old
//!   and new bounds cover; moving the camera renders only pages new to the clipmap; turning the
//!   sun renders every page again. The shadow stays exact through all of it.
//! - Soft shadows (M6.6): under a 6° sun the penumbra of a plate 4.5 m up is several times wider
//!   than one 1.5 m up, and close to `2h · tan(3°) / cos²θ` (contact hardening); a spot light with
//!   a radius has a far wider partial shadow than without; contact shadows alone darken the plane
//!   where short rays to the sun hit the cube, and nowhere they do not.
//! - Local lights (M6.5): a spot light and a point light (its shadow across cube faces) darken
//!   exactly the plane pixels whose segment to the light the cube blocks (against the same
//!   frame without shadows); the point light's pages are cached, a moved cube renders some of
//!   them again, a moved light all of its own.
//! - Cube face edges (M6.11): a point light's hard shadow across a face edge matches the ray
//!   cast there, and a soft shadow whose penumbra crosses the edge matches a spot light's at the
//!   same place (each face reaches past its edge, so taps near it read real depths).
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::{
    assert_clean, device, presenter, scene_library, shadows_library, vgeo_sphere,
    visibility_library,
};
use fe_math::glam::DVec3;
use fe_math::{Affine3A, Camera, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::lighting::{LightShape, LocalLight};
use fe_render::mesh::{BuiltinMesh, MaterialId, MeshData, Submesh};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::ScenePath;
use fe_render::types::{SceneVertex, VGEO_CLUSTER, VSM_LEVELS, VSM_PAGE, VSM_PAGES};
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;

const SIZE: (u32, u32) = (320, 240);
/// Mirrors scene_gpu's clipmap constants.
const LEVEL0: f64 = 16.0;
const VIRTUAL: f64 = 16384.0;
const MARGIN: f64 = 3.0;
/// Soft shadows (M6.6) mark up to this many coarser levels too, with this margin: as many as a
/// penumbra from blockers up to 50 m away needs (M6.10, `vsm_soft_levels`).
const SOFT_LEVELS: u32 = 3;
const SOFT_MARGIN: f64 = 11.0;
const SOFT_MAX_DISTANCE: f64 = 50.0;

/// `vsm_soft_levels`: the coarser levels a penumbra of up to `max_radius` metres needs over
/// texels of `texel` metres.
fn soft_levels(max_radius: f64, texel: f64) -> u32 {
    (max_radius / (8.0 * texel))
        .max(1e-6)
        .log2()
        .ceil()
        .clamp(0.0, f64::from(SOFT_LEVELS)) as u32
}

fn shadow_presenter(device: &Arc<Device>) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.enable_shadows(&shadows_library()).expect("shadows");
    p.set_scene_path(ScenePath::Visibility).expect("path");
    // Shadow maps alone: the tests that compare against a frame without them would still see
    // contact shadows (M6.6 tests them separately).
    p.set_contact_shadows(false);
    p
}

/// A 40 × 40 m plane at y = 0 with the default (white, diffuse) material.
fn plane_scene(sun: Vec3) -> Scene {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sky = [0.0; 3];
    scene.sun.direction = sun;
    scene.sun.illuminance = 3.0;
    scene.camera = Camera {
        position: Vec3::new(0.0, 6.0, 9.0),
        target: Vec3::new(0.0, 0.0, 0.0),
        far: 500.0,
        ..Camera::default()
    };
    let corner = |x: f32, z: f32| SceneVertex {
        position: [x, 0.0, z],
        normal: [0.0, 1.0, 0.0],
        tangent: [1.0, 0.0, 0.0, 1.0],
        uv: [0.0, 0.0],
    };
    let mesh = scene.add_mesh(MeshData {
        name: "plane".into(),
        vertices: vec![
            corner(-20.0, -20.0),
            corner(20.0, -20.0),
            corner(20.0, 20.0),
            corner(-20.0, 20.0),
        ],
        indices: vec![0, 2, 1, 0, 3, 2],
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 6,
            material: MaterialId::DEFAULT,
        }],
        bounds: Sphere::new(Vec3::ZERO, 29.0),
        virtual_geometry: None,
        page_source: None,
    });
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    scene
}

/// The linear scene color's green channel per pixel, from a native capture (and the capture
/// directory, for other resources).
fn capture(p: &mut GpuPresenter, scene: &mut Scene) -> (Vec<f32>, tempfile::TempDir) {
    let list = DrawList::default();
    for _ in 0..3 {
        p.present_scene(&list, Some(scene), SIZE).expect("present");
    }
    capture_now(p, scene)
}

/// [`capture`] of the very next frame (the one that sees the scene's latest changes).
fn capture_now(p: &mut GpuPresenter, scene: &mut Scene) -> (Vec<f32>, tempfile::TempDir) {
    let list = DrawList::default();
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&list, Some(scene), dir.path())
        .expect("capture");
    let image = fe_platform::exr::load(&dir.path().join("scene_color.exr")).expect("exr");
    let g = image.channels.iter().position(|c| c == "G").expect("green");
    let pixels = (0..SIZE.0 * SIZE.1)
        .map(|i| image.get(i % SIZE.0, i / SIZE.0, g))
        .collect();
    (pixels, dir)
}

/// A captured buffer as words.
fn words(dir: &tempfile::TempDir, name: &str) -> Vec<u32> {
    std::fs::read(dir.path().join(name))
        .expect(name)
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect()
}

/// The clipmap pages the captured frame marked (needed by its pixels).
fn marked_pages(dir: &tempfile::TempDir) -> BTreeSet<u32> {
    words(dir, "vsm_marks.bin")
        .iter()
        .enumerate()
        .filter(|(_, m)| **m != 0)
        .map(|(i, _)| i as u32)
        .collect()
}

/// The clipmap pages the captured frame rendered (the rest came from the cache).
fn rendered_pages(dir: &tempfile::TempDir) -> BTreeSet<u32> {
    let list = words(dir, "vsm_render_list.bin");
    list[1..=list[0] as usize]
        .iter()
        .map(|e| e & ((1 << 19) - 1))
        .collect()
}

/// The camera ray through the centre of pixel `(x, y)`.
fn pixel_ray(camera: &Camera, x: u32, y: u32) -> (DVec3, DVec3) {
    let aspect = SIZE.0 as f32 / SIZE.1 as f32;
    let inverse = camera.view_projection(aspect).inverse().as_dmat4();
    let ndc_x = (f64::from(x) + 0.5) / f64::from(SIZE.0) * 2.0 - 1.0;
    let ndc_y = 1.0 - (f64::from(y) + 0.5) / f64::from(SIZE.1) * 2.0;
    let near = inverse.project_point3(DVec3::new(ndc_x, ndc_y, 1.0));
    let far = inverse.project_point3(DVec3::new(ndc_x, ndc_y, 0.5));
    (near, (far - near).normalize())
}

/// Where a ray meets an axis-aligned box (`None`: it misses).
fn ray_box(origin: DVec3, dir: DVec3, lo: DVec3, hi: DVec3) -> Option<f64> {
    let inv = dir.recip();
    let a = (lo - origin) * inv;
    let b = (hi - origin) * inv;
    let near = a.min(b).max_element();
    let far = a.max(b).min_element();
    (far >= near.max(0.0)).then_some(near.max(0.0))
}

/// Every plane pixel of `image` (`plane_scene`'s view, lit by `sun`) is shadowed exactly when a
/// ray from it towards the sun meets the occluder (`hit`: where a ray first meets it), up to the
/// pixels at the shadow's edge; lit pixels are fully lit (no acne).
fn assert_shadows(
    scene: &Scene,
    image: &[f32],
    sun: Vec3,
    hit: impl Fn(DVec3, DVec3) -> Option<f64>,
    name: &str,
) {
    let sun = sun.as_dvec3();
    // Expected per pixel: None off the plane (or on the cube), else shadowed or not.
    let expected: Vec<Option<bool>> = (0..SIZE.0 * SIZE.1)
        .map(|i| {
            let (origin, dir) = pixel_ray(&scene.camera, i % SIZE.0, i / SIZE.0);
            if dir.y >= 0.0 {
                return None;
            }
            let t = -origin.y / dir.y;
            if hit(origin, dir).is_some_and(|b| b < t) {
                return None; // the occluder hides the plane here
            }
            let point = origin + dir * t;
            if point.x.abs() > 20.0 || point.z.abs() > 20.0 {
                return None; // past the plane's edge
            }
            Some(hit(point + sun * 1e-4, sun).is_some())
        })
        .collect();
    // A lit white diffuse plane: E cos / π.
    let lit = 3.0 * sun.y / std::f64::consts::PI;
    let (mut checked, mut wrong, mut shadowed) = (0usize, Vec::new(), 0usize);
    for y in 1..SIZE.1 - 1 {
        for x in 1..SIZE.0 - 1 {
            let i = (y * SIZE.0 + x) as usize;
            let Some(shadow) = expected[i] else { continue };
            // Skip the shadow's edge (any neighbour expected otherwise).
            let w = SIZE.0 as usize;
            if [i - 1, i + 1, i - w, i + w]
                .iter()
                .any(|&n| expected[n] != Some(shadow))
            {
                continue;
            }
            checked += 1;
            shadowed += usize::from(shadow);
            let value = f64::from(image[i]);
            let looks_shadowed = value < lit * 0.5;
            if looks_shadowed != shadow {
                wrong.push((x, y, value, shadow));
            }
        }
    }
    eprintln!(
        "shadow test ({name}): {checked} plane pixels, {shadowed} shadowed, {} wrong",
        wrong.len()
    );
    assert!(
        shadowed > 200,
        "the {name} casts a shadow on screen: {shadowed}"
    );
    assert!(
        wrong.len() * 200 <= checked,
        "{} of {checked} pixels wrong, e.g. {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(8)]
    );
    // Lit pixels are fully lit (no acne), away from edges: within 2 pixels of the cube, the
    // shadow or the plane's edge TAA's resolve (a 3 × 3 filter, bilinear history) blends them.
    let w = SIZE.0 as i64;
    let near_edge = |i: usize| {
        let (x, y) = (i as i64 % w, i as i64 / w);
        (-2..=2).any(|dy: i64| {
            (-2..=2).any(|dx: i64| {
                let (xx, yy) = (x + dx, y + dy);
                xx >= 0
                    && yy >= 0
                    && xx < w
                    && yy < i64::from(SIZE.1)
                    && expected[(yy * w + xx) as usize] != Some(false)
            })
        })
    };
    let lit_pixels: Vec<f64> = (0..image.len())
        .filter(|&i| expected[i] == Some(false) && !near_edge(i))
        .map(|i| f64::from(image[i]))
        .collect();
    let dim = lit_pixels.iter().filter(|v| **v < lit * 0.97).count();
    assert!(
        dim * 200 <= lit_pixels.len(),
        "{dim} of {} lit pixels darkened (acne)",
        lit_pixels.len()
    );
}

#[test]
fn a_cube_shadows_exactly_where_rays_to_the_sun_are_blocked() {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    let sun = Vec3::new(0.9, 1.0, 0.6).normalize();
    let mut scene = plane_scene(sun);
    let (centre, half) = (DVec3::new(0.0, 1.5, 0.0), 0.75);
    scene.set(
        2,
        &InstanceDesc {
            mesh: BuiltinMesh::Cube.id(),
            transform: Affine3A::from_scale_rotation_translation(
                Vec3::splat(1.5),
                fe_math::Quat::IDENTITY,
                centre.as_vec3(),
            ),
            color: [1.0; 3],
        },
    );
    let (image, _dir) = capture(&mut p, &mut scene);
    let (lo, hi) = (centre - half, centre + half);
    assert_shadows(
        &scene,
        &image,
        sun,
        |origin, dir| ray_box(origin, dir, lo, hi),
        "cube",
    );
    drop(p);
    assert_clean(&device);
}

/// Where a ray meets a sphere (`None`: it misses).
fn ray_sphere(origin: DVec3, dir: DVec3, centre: DVec3, radius: f64) -> Option<f64> {
    let oc = origin - centre;
    let b = oc.dot(dir);
    let c = oc.length_squared() - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let far = -b + disc.sqrt();
    (far >= 0.0).then_some((-b - disc.sqrt()).max(0.0))
}

#[test]
fn virtual_geometry_casts_through_its_cluster_lod() {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    let sun = Vec3::new(-0.5, 1.0, 0.3).normalize();
    let mut scene = plane_scene(sun);
    let centre = DVec3::new(0.5, 1.4, -0.5);
    let sphere = scene.add_mesh(vgeo_sphere(96, 192));
    scene.set(
        2,
        &InstanceDesc {
            mesh: sphere,
            transform: Affine3A::from_translation(centre.as_vec3()),
            color: [1.0; 3],
        },
    );
    // Pages stream in over the first frames (from memory): let them settle.
    let list = DrawList::default();
    for _ in 0..24 {
        p.present_scene(&list, Some(&mut scene), SIZE)
            .expect("present");
    }
    // The captured frame's items are inspected: render every page in it, not from the cache.
    p.set_shadow_cache(false);
    let (image, dir) = capture(&mut p, &mut scene);
    if let Ok(keep) = std::env::var("FE_TEST_DUMP_DIR") {
        std::fs::copy(
            dir.path().join("frame.png"),
            std::path::Path::new(&keep).join("shadow-sphere.png"),
        )
        .ok();
    }
    assert_shadows(
        &scene,
        &image,
        sun,
        |origin, dir| ray_sphere(origin, dir, centre, 1.0),
        "virtual sphere",
    );
    // The sphere casts through virtual clusters; the plane's single chunk is the only chunk.
    let count = words(&dir, "vsm_item_count.bin")[0] as usize;
    let items = words(&dir, "vsm_items.bin");
    let chunks: BTreeSet<u32> = (0..count)
        .map(|i| items[i * 4 + 1])
        .filter(|c| c & VGEO_CLUSTER == 0)
        .collect();
    let clusters = (0..count)
        .filter(|i| items[i * 4 + 1] & VGEO_CLUSTER != 0)
        .count();
    eprintln!("virtual caster: {count} items, {clusters} virtual clusters, chunks {chunks:?}");
    assert!(clusters > 0, "the sphere casts through its clusters");
    assert_eq!(
        chunks.len(),
        1,
        "only the plane casts through chunks: {chunks:?}"
    );
    drop(p);
    assert_clean(&device);
}

/// The clipmap page per pixel of the plane (CPU), with `margin` texels around the sample, as
/// the shader marks them; `None` for pixels whose level is too close to a boundary to tell.
/// `soft`: the sun's soft shadows mark the coarser levels their penumbrae can need.
fn plane_pages(scene: &Scene, margin: f64, soft: bool) -> (BTreeSet<u32>, BTreeSet<u32>) {
    let camera = &scene.camera;
    let sun = scene.sun.direction.as_dvec3().normalize();
    let light_z = -sun;
    let reference = if light_z.y.abs() > 0.99 {
        DVec3::X
    } else {
        DVec3::Y
    };
    let light_x = light_z.cross(reference).normalize();
    let light_y = light_x.cross(light_z);
    let eye = camera.position.as_dvec3();
    let eye_light = (eye.dot(light_x), eye.dot(light_y));
    let forward = (camera.target.as_dvec3() - eye).normalize();
    let tan_y = (f64::from(camera.fov_y) * 0.5).tan();
    let texel0 = LEVEL0 / VIRTUAL;
    let (mut certain, mut possible) = (BTreeSet::new(), BTreeSet::new());
    for i in 0..SIZE.0 * SIZE.1 {
        let (origin, dir) = pixel_ray(camera, i % SIZE.0, i / SIZE.0);
        if dir.y >= 0.0 {
            continue;
        }
        let world = origin + dir * (-origin.y / dir.y);
        if world.x.abs() > 20.0 || world.z.abs() > 20.0 {
            continue;
        }
        let depth = (world - eye).dot(forward).max(f64::from(camera.near));
        let footprint = depth * 2.0 * tan_y / f64::from(SIZE.1);
        let raw = (footprint / texel0).log2();
        let ambiguous = (raw - raw.round()).abs() < 1e-3;
        let levels: Vec<u32> = if ambiguous {
            vec![raw.floor().max(0.0) as u32, raw.ceil().max(0.0) as u32]
        } else {
            vec![raw.ceil().clamp(0.0, f64::from(VSM_LEVELS - 1)) as u32]
        };
        let levels: Vec<u32> = levels
            .iter()
            .flat_map(|&l| {
                let texel = texel0 * 2f64.powi(l as i32);
                let tan = (f64::from(scene.sun.angular_diameter) * 0.5).tan();
                let extra = if soft {
                    soft_levels(SOFT_MAX_DISTANCE * tan, texel)
                } else {
                    0
                };
                l..=(l + extra).min(VSM_LEVELS - 1)
            })
            .collect();
        for &level in &levels {
            let texel = texel0 * 2f64.powi(level as i32);
            let page = texel * f64::from(VSM_PAGE);
            let rel = world - eye;
            let light = (rel.dot(light_x), rel.dot(light_y));
            let offset = (
                eye_light.0 - (eye_light.0 / page).floor() * page,
                eye_light.1 - (eye_light.1 / page).floor() * page,
            );
            let t = (
                (light.0 + offset.0) / texel + VIRTUAL * 0.5,
                (light.1 + offset.1) / texel + VIRTUAL * 0.5,
            );
            for k in 0..4 {
                let cx = t.0 + if k & 1 == 1 { margin } else { -margin };
                let cy = t.1 + if k & 2 == 2 { margin } else { -margin };
                let (px, py) = (
                    (cx / f64::from(VSM_PAGE)).floor(),
                    (cy / f64::from(VSM_PAGE)).floor(),
                );
                if px < 0.0 || py < 0.0 || px >= f64::from(VSM_PAGES) || py >= f64::from(VSM_PAGES)
                {
                    continue;
                }
                let index = (level * VSM_PAGES + py as u32) * VSM_PAGES + px as u32;
                possible.insert(index);
                if !ambiguous {
                    certain.insert(index);
                }
            }
        }
    }
    (certain, possible)
}

#[test]
fn page_marking_allocates_the_pages_the_view_needs() {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    let mut scene = plane_scene(Vec3::new(-0.3, 1.0, 0.45).normalize());
    // Hard shadows mark the pixel's level; soft ones (the default sun) also three coarser
    // levels, with a wider margin.
    for (soft, margin) in [(false, MARGIN), (true, SOFT_MARGIN)] {
        p.set_soft_shadows(soft);
        let (_, dir) = capture(&mut p, &mut scene);
        let gpu = marked_pages(&dir);
        let count = gpu.len();
        // Every marked page holds a physical page (the pool is far from full).
        let slots = words(&dir, "vsm_slots.bin");
        let held = slots
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|r| r[0] & 0x3FFF_FFFF != 0x3FFF_FFFF)
            .count();
        assert!(
            held >= count,
            "{held} physical pages hold the {count} marked pages"
        );
        // Float rounding moves samples by a hair: compare with slightly smaller and larger
        // margins.
        let (certain, _) = plane_pages(&scene, margin - 0.05, soft);
        let (_, possible) = plane_pages(&scene, margin + 0.05, soft);
        let missing: Vec<_> = certain.difference(&gpu).collect();
        let extra_pages: Vec<_> = gpu.difference(&possible).collect();
        eprintln!(
            "page marking (soft {soft}): {count} pages (CPU {} to {}); missing {}, extra {}",
            certain.len(),
            possible.len(),
            missing.len(),
            extra_pages.len()
        );
        assert!(count > 10, "a view of a plane needs pages: {count}");
        // Depth reconstruction from the visibility buffer differs from the analytic plane by a
        // hair too: allow a few pages at the margins.
        assert!(
            missing.len() * 50 <= certain.len() && extra_pages.len() * 50 <= count,
            "missing {missing:?}, extra {extra_pages:?}"
        );
    }
    drop(p);
    assert_clean(&device);
}

/// The clipmap pages (per level) a world-space sphere's light-space rectangle covers, with
/// `margin` texels of slack: the CPU side of the shader's `sphere_pages`.
fn sphere_pages(scene: &Scene, centre: DVec3, radius: f64, margin: f64) -> BTreeSet<u32> {
    let sun = scene.sun.direction.as_dvec3().normalize();
    let light_z = -sun;
    let reference = if light_z.y.abs() > 0.99 {
        DVec3::X
    } else {
        DVec3::Y
    };
    let light_x = light_z.cross(reference).normalize();
    let light_y = light_x.cross(light_z);
    let eye = scene.camera.position.as_dvec3();
    let eye_light = (eye.dot(light_x), eye.dot(light_y));
    let rel = centre - eye;
    let light = (rel.dot(light_x), rel.dot(light_y));
    let mut pages = BTreeSet::new();
    for level in 0..VSM_LEVELS {
        let texel = LEVEL0 / VIRTUAL * 2f64.powi(level as i32);
        let page = texel * f64::from(VSM_PAGE);
        let offset = (
            eye_light.0 - (eye_light.0 / page).floor() * page,
            eye_light.1 - (eye_light.1 / page).floor() * page,
        );
        let t = (
            (light.0 + offset.0) / texel + VIRTUAL * 0.5,
            (light.1 + offset.1) / texel + VIRTUAL * 0.5,
        );
        let r = radius / texel + margin;
        let range = |c: f64| {
            let lo = ((c - r) / f64::from(VSM_PAGE)).floor().max(0.0) as u32;
            let hi = ((c + r) / f64::from(VSM_PAGE))
                .floor()
                .min(f64::from(VSM_PAGES - 1)) as u32;
            lo..=hi
        };
        for y in range(t.1) {
            for x in range(t.0) {
                pages.insert((level * VSM_PAGES + y) * VSM_PAGES + x);
            }
        }
    }
    pages
}

fn cube(scene: &mut Scene, centre: DVec3, half: f64) {
    scene.set(
        2,
        &InstanceDesc {
            mesh: BuiltinMesh::Cube.id(),
            transform: Affine3A::from_scale_rotation_translation(
                Vec3::splat(half as f32 * 2.0),
                fe_math::Quat::IDENTITY,
                centre.as_vec3(),
            ),
            color: [1.0; 3],
        },
    );
}

#[test]
fn cached_pages_survive_and_only_what_changed_renders() {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    let sun = Vec3::new(0.9, 1.0, 0.6).normalize();
    let mut scene = plane_scene(sun);
    let half = 0.75;
    let (a, b) = (DVec3::new(0.0, 1.5, 0.0), DVec3::new(2.5, 1.2, -1.5));
    cube(&mut scene, a, half);
    let hit = |c: DVec3| move |o: DVec3, d: DVec3| ray_box(o, d, c - half, c + half);
    let list = DrawList::default();
    for _ in 0..4 {
        p.present_scene(&list, Some(&mut scene), SIZE)
            .expect("present");
    }

    // A static view: every page needed is cached.
    let (image, dir) = capture_now(&mut p, &mut scene);
    let marked = marked_pages(&dir);
    eprintln!(
        "static: {} pages needed, {} rendered",
        marked.len(),
        rendered_pages(&dir).len()
    );
    assert!(marked.len() > 10);
    assert!(
        rendered_pages(&dir).is_empty(),
        "a static view renders nothing"
    );
    assert_shadows(&scene, &image, sun, hit(a), "cached cube");

    // The cube moves: only pages its old or new bounds cover render, and the shadow follows.
    cube(&mut scene, b, half);
    let (image, dir) = capture_now(&mut p, &mut scene);
    let (marked, rendered) = (marked_pages(&dir), rendered_pages(&dir));
    let radius = half * 3f64.sqrt();
    let covered: BTreeSet<u32> = sphere_pages(&scene, a, radius, 1.0)
        .union(&sphere_pages(&scene, b, radius, 1.0))
        .copied()
        .collect();
    eprintln!(
        "moved: {} pages needed, {} rendered",
        marked.len(),
        rendered.len()
    );
    assert!(!rendered.is_empty(), "the moved cube's pages render");
    assert!(rendered.len() < marked.len(), "the other pages stay cached");
    let stray: Vec<_> = rendered.difference(&covered).collect();
    assert!(
        stray.is_empty(),
        "pages outside the cube's bounds rendered: {stray:?}"
    );
    assert_shadows(&scene, &image, sun, hit(b), "moved cube");

    // The camera moves: only pages new to the clipmap render.
    // Far enough that new pages enter the clipmap (the coarse levels have pages metres wide).
    let step = Vec3::new(5.0, 0.0, 0.0);
    scene.camera.position += step;
    scene.camera.target += step;
    let (image, dir) = capture_now(&mut p, &mut scene);
    let (marked, rendered) = (marked_pages(&dir), rendered_pages(&dir));
    eprintln!(
        "camera moved: {} pages needed, {} rendered",
        marked.len(),
        rendered.len()
    );
    assert!(!rendered.is_empty() && rendered.len() < marked.len());
    assert!(rendered.is_subset(&marked));
    assert_shadows(&scene, &image, sun, hit(b), "after a camera move");

    // The sun turns: every page renders again.
    // Towards +x, where the moved camera looks.
    let sun = Vec3::new(-0.6, 1.0, 0.7).normalize();
    scene.sun.direction = sun;
    let (image, dir) = capture_now(&mut p, &mut scene);
    let (marked, rendered) = (marked_pages(&dir), rendered_pages(&dir));
    eprintln!(
        "sun turned: {} pages needed, {} rendered",
        marked.len(),
        rendered.len()
    );
    assert_eq!(rendered, marked, "a new light direction renders every page");
    assert_shadows(&scene, &image, sun, hit(b), "after the sun turned");
    drop(p);
    assert_clean(&device);
}

/// The sun's pages end at this page id; local views' pages follow.
const SUN_PAGES: u32 = VSM_LEVELS * VSM_PAGES * VSM_PAGES;

/// A plane lit only by `light`, the cube at `centre`.
fn local_scene(light: LocalLight, centre: DVec3, half: f64) -> Scene {
    let mut scene = plane_scene(Vec3::Y);
    scene.sun.illuminance = 0.0;
    scene.lights = vec![light];
    cube(&mut scene, centre, half);
    scene
}

/// Every lit plane pixel (bright enough in `unshadowed`, the same frame without shadows) is dark
/// in `image` exactly when the cube (`lo`..`hi`) blocks the segment from it to the light, up to
/// the pixels at the shadow's edge; lit pixels keep their light (no acne).
fn assert_local_shadows(
    scene: &Scene,
    image: &[f32],
    unshadowed: &[f32],
    light: DVec3,
    (lo, hi): (DVec3, DVec3),
    name: &str,
) {
    let floor = unshadowed.iter().copied().fold(0.0f32, f32::max) * 0.05;
    let expected: Vec<Option<bool>> = (0..SIZE.0 * SIZE.1)
        .map(|i| {
            let (origin, dir) = pixel_ray(&scene.camera, i % SIZE.0, i / SIZE.0);
            if dir.y >= 0.0 || unshadowed[i as usize] < floor {
                return None;
            }
            let t = -origin.y / dir.y;
            if ray_box(origin, dir, lo, hi).is_some_and(|b| b < t) {
                return None; // the cube hides the plane here
            }
            let point = origin + dir * t;
            if point.x.abs() > 20.0 || point.z.abs() > 20.0 {
                return None;
            }
            let to = light - point;
            let blocked = ray_box(point + to.normalize() * 1e-4, to.normalize(), lo, hi)
                .is_some_and(|b| b < to.length());
            Some(blocked)
        })
        .collect();
    let w = SIZE.0 as usize;
    let (mut checked, mut shadowed, mut wrong, mut dim, mut lit) = (0, 0, Vec::new(), 0, 0);
    for y in 1..SIZE.1 as usize - 1 {
        for x in 1..w - 1 {
            let i = y * w + x;
            let Some(shadow) = expected[i] else { continue };
            if [i - 1, i + 1, i - w, i + w]
                .iter()
                .any(|&n| expected[n] != Some(shadow))
            {
                continue;
            }
            checked += 1;
            shadowed += usize::from(shadow);
            let ratio = image[i] / unshadowed[i].max(1e-9);
            if (ratio < 0.5) != shadow {
                wrong.push((x, y, ratio, shadow));
            }
            // Acne: lit pixels darkened away from the shadow (the 3 × 3 filter softens the shadow's
            // edge over a few pixels at this texel density).
            let near_shadow = (-3i32..=3).any(|dy| {
                (-3i32..=3).any(|dx| {
                    let (xx, yy) = (x as i32 + dx, y as i32 + dy);
                    xx >= 0
                        && yy >= 0
                        && (xx as usize) < w
                        && (yy as u32) < SIZE.1
                        && expected[yy as usize * w + xx as usize] == Some(true)
                })
            });
            if !shadow && !near_shadow {
                lit += 1;
                dim += usize::from(ratio < 0.97);
            }
        }
    }
    eprintln!(
        "shadow test ({name}): {checked} lit plane pixels, {shadowed} shadowed, {} wrong, {dim} dimmed",
        wrong.len()
    );
    assert!(shadowed > 200, "the {name} shadow is on screen: {shadowed}");
    assert!(
        wrong.len() * 200 <= checked,
        "{} of {checked} pixels wrong, e.g. {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(8)]
    );
    assert!(
        dim * 200 <= lit,
        "{dim} of {lit} lit pixels darkened (acne)"
    );
}

/// The frame with shadows, then the same frame without (shadows back on after).
fn capture_pair(
    p: &mut GpuPresenter,
    scene: &mut Scene,
) -> (Vec<f32>, Vec<f32>, tempfile::TempDir) {
    let (image, dir) = capture_now(p, scene);
    p.set_shadows(false);
    let (unshadowed, _) = capture_now(p, scene);
    p.set_shadows(true);
    (image, unshadowed, dir)
}

#[test]
fn a_spot_light_shadows_exactly_where_its_rays_are_blocked() {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    let position = DVec3::new(0.0, 6.0, 0.5);
    let light = LocalLight {
        shape: LightShape::Spot {
            direction: Vec3::new(0.1, -1.0, -0.15),
            inner: 0.55,
            outer: 0.7,
        },
        shadows: true,
        ..LocalLight::point(position.as_vec3(), 1500.0, 20.0)
    };
    let (centre, half) = (DVec3::new(0.4, 1.5, 0.0), 0.75);
    let mut scene = local_scene(light, centre, half);
    let (image, _) = capture(&mut p, &mut scene);
    p.set_shadows(false);
    let (unshadowed, _) = capture(&mut p, &mut scene);
    let bounds = (centre - half, centre + half);
    assert_local_shadows(&scene, &image, &unshadowed, position, bounds, "spot light");
    drop(p);
    assert_clean(&device);
}

#[test]
fn a_point_light_shadows_across_cube_faces_and_caches_its_pages() {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    // Low and to the side: the cube's shadow on the plane runs from the light's -Y face into its
    // side faces.
    let mut position = DVec3::new(-2.0, 2.4, 1.0);
    let light = |position: DVec3| LocalLight {
        shadows: true,
        ..LocalLight::point(position.as_vec3(), 2500.0, 25.0)
    };
    let half = 0.6;
    let mut centre = DVec3::new(0.0, 0.8, 0.0);
    let mut scene = local_scene(light(position), centre, half);
    let list = DrawList::default();
    for _ in 0..4 {
        p.present_scene(&list, Some(&mut scene), SIZE)
            .expect("present");
    }
    // A static view: the point light's pages are cached.
    let (image, unshadowed, dir) = capture_pair(&mut p, &mut scene);
    let marked = marked_pages(&dir);
    let local = marked.iter().filter(|&&v| v >= SUN_PAGES).count();
    let faces: BTreeSet<u32> = marked
        .iter()
        .filter(|&&v| v >= SUN_PAGES)
        .map(|v| (v - SUN_PAGES) / 1365)
        .collect();
    eprintln!(
        "point light: {local} pages needed in faces {faces:?}, {} rendered",
        rendered_pages(&dir).len()
    );
    assert!(
        faces.len() >= 3,
        "the plane spans several cube faces: {faces:?}"
    );
    assert!(
        rendered_pages(&dir).is_empty(),
        "a static view renders nothing"
    );
    let bounds = |c: DVec3| (c - half, c + half);
    assert_local_shadows(
        &scene,
        &image,
        &unshadowed,
        position,
        bounds(centre),
        "point light",
    );

    // The cube moves: some of the light's pages render again, the shadow follows. (A frame
    // without shadows resets the cache: warm it up again first.)
    for _ in 0..2 {
        p.present_scene(&list, Some(&mut scene), SIZE)
            .expect("present");
    }
    centre = DVec3::new(1.0, 0.8, -1.0);
    cube(&mut scene, centre, half);
    let (_, dir) = capture_now(&mut p, &mut scene);
    let (marked, rendered) = (marked_pages(&dir), rendered_pages(&dir));
    let local_rendered = rendered.iter().filter(|&&v| v >= SUN_PAGES).count();
    let local_marked = marked.iter().filter(|&&v| v >= SUN_PAGES).count();
    eprintln!("moved cube: {local_rendered} of {local_marked} local pages rendered");
    assert!(local_rendered > 0 && local_rendered < local_marked);
    let (image, unshadowed, _) = capture_pair(&mut p, &mut scene);
    assert_local_shadows(
        &scene,
        &image,
        &unshadowed,
        position,
        bounds(centre),
        "point light, moved cube",
    );
    for _ in 0..2 {
        p.present_scene(&list, Some(&mut scene), SIZE)
            .expect("present");
    }

    // The light moves: all of its pages render again.
    position = DVec3::new(-1.5, 2.6, 1.5);
    scene.lights = vec![light(position)];
    let (_, dir) = capture_now(&mut p, &mut scene);
    let (marked, rendered) = (marked_pages(&dir), rendered_pages(&dir));
    let local_marked: BTreeSet<u32> = marked.into_iter().filter(|&v| v >= SUN_PAGES).collect();
    let local_rendered: BTreeSet<u32> = rendered.into_iter().filter(|&v| v >= SUN_PAGES).collect();
    eprintln!(
        "moved light: {} of {} local pages rendered",
        local_rendered.len(),
        local_marked.len()
    );
    assert_eq!(
        local_rendered, local_marked,
        "a moved light renders all of its pages"
    );
    let (image, unshadowed, _) = capture_pair(&mut p, &mut scene);
    assert_local_shadows(
        &scene,
        &image,
        &unshadowed,
        position,
        bounds(centre),
        "point light, moved light",
    );
    drop(p);
    assert_clean(&device);
}

/// A thin plate `y` metres up over `x0..x1`, `z0..z1` (instance `key`).
fn plate(scene: &mut Scene, key: u64, (x0, x1): (f32, f32), (z0, z1): (f32, f32), y: f32) {
    scene.set(
        key,
        &InstanceDesc {
            mesh: BuiltinMesh::Cube.id(),
            transform: Affine3A::from_scale_rotation_translation(
                Vec3::new(x1 - x0, 0.05, z1 - z0),
                fe_math::Quat::IDENTITY,
                Vec3::new((x0 + x1) * 0.5, y, (z0 + z1) * 0.5),
            ),
            color: [1.0; 3],
        },
    );
}

/// The 10–90% width (metres along z) of the shadow edge in `ratio` (shadowed / unshadowed per
/// pixel) on the plane, averaged over plane points with `x` in `xs`, across `zs`.
fn penumbra_width(scene: &Scene, ratio: &[f32], xs: (f64, f64), zs: (f64, f64)) -> f64 {
    let bins = 200;
    let bin = |z: f64| ((z - zs.0) / (zs.1 - zs.0) * f64::from(bins)) as i64;
    let (mut sum, mut count) = (vec![0.0f64; bins as usize], vec![0u32; bins as usize]);
    for i in 0..SIZE.0 * SIZE.1 {
        let (origin, dir) = pixel_ray(&scene.camera, i % SIZE.0, i / SIZE.0);
        if dir.y >= 0.0 {
            continue;
        }
        let point = origin + dir * (-origin.y / dir.y);
        let b = bin(point.z);
        if point.x < xs.0 || point.x > xs.1 || b < 0 || b >= i64::from(bins) {
            continue;
        }
        sum[b as usize] += f64::from(ratio[i as usize]);
        count[b as usize] += 1;
    }
    let profile: Vec<(f64, f64)> = (0..bins as usize)
        .filter(|&b| count[b] > 0)
        .map(|b| {
            let z = zs.0 + (b as f64 + 0.5) / f64::from(bins) * (zs.1 - zs.0);
            (z, sum[b] / f64::from(count[b]))
        })
        .collect();
    // From the shadowed side (low z) to the lit side: where the profile first reaches 10% and
    // 90% of the light.
    let first = |level: f64| {
        let k = profile
            .iter()
            .position(|(_, v)| *v >= level)
            .expect("the profile reaches it");
        if k == 0 {
            return profile[0].0;
        }
        let ((z0, v0), (z1, v1)) = (profile[k - 1], profile[k]);
        z0 + (level - v0) / (v1 - v0).max(1e-9) * (z1 - z0)
    };
    first(0.9) - first(0.1)
}

/// Shadowed over unshadowed, per pixel.
fn ratio(image: &[f32], unshadowed: &[f32]) -> Vec<f32> {
    image
        .iter()
        .zip(unshadowed)
        .map(|(a, b)| a / b.max(1e-9))
        .collect()
}

/// The green channel of TAA's output (`taa_color`) after `frames` frames have accumulated.
fn taa_image(p: &mut GpuPresenter, scene: &mut Scene, frames: u32) -> Vec<f32> {
    let list = DrawList::default();
    for _ in 0..frames {
        p.present_scene(&list, Some(scene), SIZE).expect("present");
    }
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&list, Some(scene), dir.path())
        .expect("capture");
    let path = std::fs::read_dir(dir.path())
        .expect("dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            let file = p.file_name().unwrap_or_default().to_string_lossy();
            file.starts_with("taa_color") && file.ends_with(".exr")
        })
        .expect("taa_color in the capture");
    let image = fe_platform::exr::load(&path).expect("exr");
    assert_eq!((image.width, image.height), SIZE, "TAA at the render size");
    let g = image.channels.iter().position(|c| c == "G").expect("green");
    (0..SIZE.0 * SIZE.1)
        .map(|i| image.get(i % SIZE.0, i / SIZE.0, g))
        .collect()
}

#[test]
fn penumbrae_widen_with_the_distance_to_the_occluder() {
    check_penumbrae(false);
}

/// On TAA (M6.10) the filters take half their taps with noise that moves every frame; the
/// accumulated penumbrae keep their widths.
#[test]
fn penumbrae_keep_their_widths_on_taa() {
    check_penumbrae(true);
}

fn check_penumbrae(taa: bool) {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    p.set_taa(taa);
    // A 6° sun tilted towards +z (tan θ = 0.6), a camera looking straight down.
    let tan_theta = 0.6f64;
    let sun = Vec3::new(0.0, 1.0, -tan_theta as f32).normalize();
    let mut scene = plane_scene(sun);
    scene.sun.angular_diameter = 6f32.to_radians();
    scene.camera = Camera {
        position: Vec3::new(0.0, 14.0, 0.0),
        target: Vec3::ZERO,
        up: Vec3::NEG_Z,
        fov_y: 0.6,
        far: 100.0,
        ..Camera::default()
    };
    // Plates 1.5 m and 4.5 m up; their shadows' far edges (z = -1 + h · tan θ) are in view.
    let heights = [1.5f64, 4.5];
    plate(&mut scene, 2, (-3.5, -0.5), (-3.0, -1.0), heights[0] as f32);
    plate(&mut scene, 3, (0.5, 3.5), (-3.0, -1.0), heights[1] as f32);
    let (image, unshadowed) = if taa {
        let image = taa_image(&mut p, &mut scene, 60);
        p.set_shadows(false);
        (image, taa_image(&mut p, &mut scene, 60))
    } else {
        let (image, _) = capture(&mut p, &mut scene);
        p.set_shadows(false);
        (image, capture(&mut p, &mut scene).0)
    };
    let ratio = ratio(&image, &unshadowed);
    let cos2 = 1.0 / (1.0 + tan_theta * tan_theta);
    let tan_alpha = 3f64.to_radians().tan();
    let mut widths = Vec::new();
    for (h, xs) in heights.iter().zip([(-2.5, -1.5), (1.5, 2.5)]) {
        let edge = -1.0 + h * tan_theta;
        let full = 2.0 * h * tan_alpha / cos2;
        let width = penumbra_width(
            &scene,
            &ratio,
            xs,
            (edge - full * 1.5 - 0.3, edge + full * 1.5 + 0.3),
        );
        // A disc light's 10–90% width is 0.687 of its full penumbra.
        let expected = 0.687 * full;
        eprintln!(
            "plate {h} m up (taa {taa}): penumbra 10-90% {width:.3} m (expected {expected:.3})"
        );
        widths.push((width, expected));
    }
    let (low, high) = (widths[0], widths[1]);
    assert!(
        (high.0 / low.0) > 2.0,
        "the higher plate's penumbra is wider: {:.3} against {:.3}",
        high.0,
        low.0
    );
    assert!(
        (high.0 - high.1).abs() <= 0.35 * high.1,
        "the 4.5 m plate's penumbra {:.3} m against {:.3} m",
        high.0,
        high.1
    );
    drop(p);
    assert_clean(&device);
}

#[test]
fn a_local_light_with_a_radius_casts_soft_shadows() {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    let position = DVec3::new(0.0, 6.0, 0.5);
    let light = |radius: f32| LocalLight {
        shape: LightShape::Spot {
            direction: Vec3::new(0.1, -1.0, -0.15),
            inner: 0.55,
            outer: 0.7,
        },
        shadows: true,
        radius,
        ..LocalLight::point(position.as_vec3(), 1500.0, 20.0)
    };
    let (centre, half) = (DVec3::new(0.4, 1.5, 0.0), 0.75);
    let mut scene = local_scene(light(0.0), centre, half);
    p.set_shadows(false);
    let (unshadowed, _) = capture(&mut p, &mut scene);
    p.set_shadows(true);
    let mut bands = Vec::new();
    for radius in [0.0, 0.5] {
        scene.lights = vec![light(radius)];
        let (image, _) = capture(&mut p, &mut scene);
        let ratio = ratio(&image, &unshadowed);
        let lit = unshadowed.iter().copied().fold(0.0f32, f32::max) * 0.05;
        let (mut partial, mut umbra) = (0, 0);
        for (i, r) in ratio.iter().enumerate() {
            if unshadowed[i] < lit {
                continue;
            }
            partial += usize::from((0.15..0.85).contains(r));
            umbra += usize::from(*r < 0.05);
        }
        eprintln!("spot light radius {radius}: {partial} penumbra pixels, {umbra} umbra");
        bands.push((partial, umbra));
    }
    // The hard shadow's edge already spans a few pixels (the 3 × 3 filter at this light's texel
    // size); the radius more than doubles that band and eats into the umbra, which remains.
    assert!(
        bands[1].0 > 2 * bands[0].0.max(10),
        "a radius widens the penumbra: {bands:?}"
    );
    assert!(
        bands[1].1 < bands[0].1 && bands[1].1 > 50,
        "the umbra shrinks but stays: {bands:?}"
    );
    drop(p);
    assert_clean(&device);
}

#[test]
fn contact_shadows_darken_where_short_rays_to_the_sun_are_blocked() {
    check_contact_shadows(false);
}

/// On TAA (M6.10) the march takes half its steps with a jitter moving every frame.
#[test]
fn contact_shadows_hold_on_taa() {
    check_contact_shadows(true);
}

fn check_contact_shadows(taa: bool) {
    let device = Arc::new(device());
    // Contact shadows alone: the visibility path without the shadow map pipelines.
    let mut p = presenter(&device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(ScenePath::Visibility).expect("path");
    p.set_taa(taa);
    let frame = |p: &mut GpuPresenter, scene: &mut Scene| {
        if taa {
            taa_image(p, scene, 40)
        } else {
            capture(p, scene).0
        }
    };
    // A low sun and a cube resting on the plane.
    let sun = Vec3::new(0.9, 0.5, 0.3).normalize();
    let mut scene = plane_scene(sun);
    scene.camera.position = Vec3::new(-3.0, 4.0, 6.0);
    let (centre, half) = (DVec3::new(0.0, 0.75, 0.0), 0.75);
    cube(&mut scene, centre, half);
    p.set_contact_shadows(false);
    let unshadowed = frame(&mut p, &mut scene);
    // Shadows off (`--shadows off`) means no contact shadows either.
    p.set_contact_shadows(true);
    p.set_shadows(false);
    let off = frame(&mut p, &mut scene);
    if !taa {
        assert_eq!(off, unshadowed, "shadows off turns contact shadows off");
    }
    p.set_shadows(true);
    let image = frame(&mut p, &mut scene);
    let (lo, hi) = (centre - half, centre + half);
    let sun = sun.as_dvec3();
    let (mut near, mut near_dark, mut clear, mut clear_dark) = (0, 0, 0, 0);
    for i in 0..SIZE.0 * SIZE.1 {
        let (origin, dir) = pixel_ray(&scene.camera, i % SIZE.0, i / SIZE.0);
        if dir.y >= 0.0 {
            continue;
        }
        let t = -origin.y / dir.y;
        if ray_box(origin, dir, lo, hi).is_some_and(|b| b < t) {
            continue;
        }
        let point = origin + dir * t;
        let dark = image[i as usize] < 0.5 * unshadowed[i as usize];
        match ray_box(point + sun * 1e-4, sun, lo, hi) {
            // Blocked within the first 0.2 m (the ray is 0.3 m, from a little above the plane).
            Some(d) if d < 0.2 => {
                near += 1;
                near_dark += usize::from(dark);
            }
            Some(_) => {}
            None => {
                clear += 1;
                clear_dark += usize::from(dark);
            }
        }
    }
    eprintln!(
        "contact shadows (taa {taa}): {near_dark} of {near} near-contact pixels dark, {clear_dark} of {clear} clear ones"
    );
    assert!(near > 50, "the contact region is on screen: {near}");
    assert!(
        near_dark * 10 >= near * 7,
        "{near_dark} of {near} near-contact pixels dark"
    );
    assert!(
        clear_dark * 200 <= clear,
        "{clear_dark} of {clear} unblocked pixels dark"
    );
    drop(p);
    assert_clean(&device);
}

#[test]
fn a_full_pool_drops_the_finest_pages_first() {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    // The view needs 17 pages (soft shadows mark a coarser level too); the pool holds 16.
    p.set_shadow_pool(16);
    let sun = Vec3::new(0.9, 1.0, 0.6).normalize();
    let mut scene = plane_scene(sun);
    let (centre, half) = (DVec3::new(0.0, 1.5, 0.0), 0.75);
    cube(&mut scene, centre, half);
    let (image, dir) = capture(&mut p, &mut scene);
    let level = |index: u32| index / (VSM_PAGES * VSM_PAGES);
    let mut marked = [0u32; VSM_LEVELS as usize];
    for page in marked_pages(&dir) {
        marked[level(page) as usize] += 1;
    }
    let mut held = [0u32; VSM_LEVELS as usize];
    for record in words(&dir, "vsm_slots.bin").as_chunks::<4>().0 {
        let index = record[0] & 0x3FFF_FFFF;
        if index != 0x3FFF_FFFF {
            held[level(index) as usize] += 1;
        }
    }
    eprintln!("full pool: marked per level {marked:?}, held {held:?}");
    assert_eq!(
        held.iter().sum::<u32>(),
        16,
        "every physical page holds a page"
    );
    // From the coarsest level down: whole levels, then at most one partly, then none.
    let mut partial = false;
    for l in (0..VSM_LEVELS as usize).rev() {
        if partial {
            assert_eq!(held[l], 0, "level {l} held below a partly held level");
        } else if held[l] < marked[l] {
            partial = true;
        }
    }
    // The shadow is still there, from coarser levels.
    let lit = 3.0 * f64::from(sun.y) / std::f64::consts::PI;
    let (lo, hi) = (centre - half, centre + half);
    let sun_d = sun.as_dvec3();
    let mut shadowed = 0;
    for i in 0..SIZE.0 * SIZE.1 {
        let (origin, dir) = pixel_ray(&scene.camera, i % SIZE.0, i / SIZE.0);
        if dir.y >= 0.0 {
            continue;
        }
        let t = -origin.y / dir.y;
        let point = origin + dir * t;
        if ray_box(origin, dir, lo, hi).is_none_or(|b| b >= t)
            && ray_box(point + sun_d * 1e-4, sun_d, lo, hi).is_some()
            && f64::from(image[i as usize]) < lit * 0.5
        {
            shadowed += 1;
        }
    }
    eprintln!("full pool: {shadowed} shadowed pixels where the cube blocks the sun");
    assert!(
        shadowed > 400,
        "the shadow survives a full pool: {shadowed}"
    );
    drop(p);
    assert_clean(&device);
}

/// The cube's shadow stays exact on TAA (M6.10: halved taps, noise moving every frame).
#[test]
fn a_cube_shadows_exactly_on_taa() {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    p.set_taa(true);
    let sun = Vec3::new(0.9, 1.0, 0.6).normalize();
    let mut scene = plane_scene(sun);
    let (centre, half) = (DVec3::new(0.0, 1.5, 0.0), 0.75);
    cube(&mut scene, centre, half);
    let image = taa_image(&mut p, &mut scene, 40);
    assert_shadows(
        &scene,
        &image,
        sun,
        |o, d| ray_box(o, d, centre - half, centre + half),
        "cube on TAA",
    );
    drop(p);
    assert_clean(&device);
}

/// Whether `point` lies within `fraction` of a cube face edge seen from a point light at
/// `light` (its two largest direction components nearly equal).
fn near_face_edge(light: DVec3, point: DVec3, fraction: f64) -> bool {
    let d = (point - light).abs();
    let mut a = [d.x, d.y, d.z];
    a.sort_by(f64::total_cmp);
    (a[2] - a[1]) < fraction * a[2]
}

/// Plane pixels whose direction from `light` is near a cube face edge: those the cube
/// (`lo`..`hi`, if any) shadows must be dark and those it does not must keep their light, away
/// from the shadow's own edge. Returns (checked, wrong, dimmed).
fn face_edge_errors(
    scene: &Scene,
    image: &[f32],
    unshadowed: &[f32],
    light: DVec3,
    cube: Option<(DVec3, DVec3)>,
) -> (usize, usize, usize) {
    let floor = unshadowed.iter().copied().fold(0.0f32, f32::max) * 0.05;
    let w = SIZE.0 as usize;
    let classify = |i: usize| -> Option<(bool, bool)> {
        let (origin, dir) = pixel_ray(&scene.camera, (i % w) as u32, (i / w) as u32);
        if dir.y >= 0.0 || unshadowed[i] < floor {
            return None;
        }
        let t = -origin.y / dir.y;
        if cube.is_some_and(|(lo, hi)| ray_box(origin, dir, lo, hi).is_some_and(|b| b < t)) {
            return None;
        }
        let point = origin + dir * t;
        let to = light - point;
        let blocked = cube.is_some_and(|(lo, hi)| {
            ray_box(point + to.normalize() * 1e-4, to.normalize(), lo, hi)
                .is_some_and(|b| b < to.length())
        });
        Some((blocked, near_face_edge(light, point, 0.05)))
    };
    let classes: Vec<Option<(bool, bool)>> = (0..w * SIZE.1 as usize).map(classify).collect();
    let (mut checked, mut wrong, mut dim) = (0, 0, 0);
    for y in 3..SIZE.1 as usize - 3 {
        for x in 3..w - 3 {
            let i = y * w + x;
            let Some((shadow, edge)) = classes[i] else {
                continue;
            };
            if !edge {
                continue;
            }
            // Away from the shadow's own edge (the filter softens it over a few pixels).
            let mixed = (-3i32..=3).any(|dy| {
                (-3i32..=3).any(|dx| {
                    let n = (y as i32 + dy) as usize * w + (x as i32 + dx) as usize;
                    classes[n].is_some_and(|(s, _)| s != shadow)
                })
            });
            if mixed {
                continue;
            }
            checked += 1;
            let ratio = image[i] / unshadowed[i].max(1e-9);
            wrong += usize::from((ratio < 0.5) != shadow);
            dim += usize::from(!shadow && ratio < 0.97);
        }
    }
    (checked, wrong, dim)
}

/// M6.11: a point light's cube faces reach past their edges (`CUBE_FACE_TAN_HALF`), so filter
/// taps near an edge read real depths in the face's guard band, and marking covers the pages
/// they read: shadows have no seam where faces meet. A hard shadow
/// across a face edge matches the ray cast there, and a soft shadow whose penumbra crosses the
/// edge matches a spot light's at the same place.
#[test]
fn point_light_faces_meet_without_a_seam() {
    let device = Arc::new(device());
    let mut p = shadow_presenter(&device);
    // 1.5 m over the plane: the faces meet on the plane along a 3 m square around the light.
    let position = DVec3::new(0.0, 1.5, 0.0);
    let light = |radius: f32| LocalLight {
        shadows: true,
        radius,
        ..LocalLight::point(position.as_vec3(), 2500.0, 25.0)
    };
    // A cube by the +X face's edge: its shadow runs from the -Y face into the +X face.
    let (centre, half) = (DVec3::new(1.2, 0.3, 0.8), 0.3);
    let mut scene = local_scene(light(0.0), centre, half);
    let bounds = (centre - half, centre + half);
    let (image, unshadowed, _) = {
        let list = DrawList::default();
        for _ in 0..3 {
            p.present_scene(&list, Some(&mut scene), SIZE)
                .expect("present");
        }
        capture_pair(&mut p, &mut scene)
    };
    let (checked, wrong, dim) =
        face_edge_errors(&scene, &image, &unshadowed, position, Some(bounds));
    eprintln!("hard point light at face edges: {checked} pixels, {wrong} wrong, {dim} dimmed");
    assert!(checked > 150, "face edges on screen: {checked}");
    assert!(
        wrong * 400 <= checked && dim * 400 <= checked,
        "a seam: {wrong} wrong, {dim} dimmed of {checked}"
    );
    assert_local_shadows(
        &scene,
        &image,
        &unshadowed,
        position,
        bounds,
        "point light at face edges",
    );

    // A soft light: its penumbra crosses the edge, and its taps with it. A spot light at the same
    // place with the same radius, aimed at the shadow, sees it inside its one view: the two
    // shadows agree where the point light's faces meet.
    // On the plane the -Y face meets the +X face along x = 1.5 m. The cube's far top edge
    // (x 0.98, y 0.5) casts a shadow edge along z at x 1.47, just inside the -Y face, its
    // penumbra (about 0.2 m wide) reaching into the +X face. Taps clamped to the +X face's edge
    // (reading its lit border) would cut the penumbra off there.
    let (centre, half) = (DVec3::new(0.73, 0.25, 0.0), 0.25);
    // Close over the edge.
    let camera = Camera {
        position: Vec3::new(1.5, 1.8, 1.6),
        target: Vec3::new(1.5, 0.0, 0.0),
        ..scene.camera
    };
    let mut soft_ratio = |light: LocalLight| {
        let mut scene = local_scene(light, centre, half);
        scene.camera = camera;
        let list = DrawList::default();
        for _ in 0..3 {
            p.present_scene(&list, Some(&mut scene), SIZE)
                .expect("present");
        }
        let (image, unshadowed, _) = capture_pair(&mut p, &mut scene);
        (ratio(&image, &unshadowed), unshadowed)
    };
    let (point_ratio, point_lit) = soft_ratio(light(0.4));
    let aim = (DVec3::new(1.5, 0.0, 0.0) - position).normalize().as_vec3();
    let (spot_ratio, spot_lit) = soft_ratio(LocalLight {
        shape: LightShape::Spot {
            direction: aim,
            inner: 0.6,
            outer: 0.7,
        },
        ..light(0.4)
    });
    let w = SIZE.0 as usize;
    let floor = point_lit.iter().copied().fold(0.0f32, f32::max) * 0.05;
    let (mut compared, mut apart, mut total) = (0, 0, 0.0f64);
    for i in 0..w * SIZE.1 as usize {
        let (origin, dir) = pixel_ray(&camera, (i % w) as u32, (i / w) as u32);
        if dir.y >= 0.0 || point_lit[i] < floor || spot_lit[i] < floor * 4.0 {
            continue;
        }
        let point = origin + dir * (-origin.y / dir.y);
        let in_cone = (point - position).normalize().dot(aim.as_dvec3()) > 0.6f64.cos();
        if !in_cone || !near_face_edge(position, point, 0.08) {
            continue;
        }
        if point_ratio[i].min(spot_ratio[i]) > 0.97 {
            continue; // lit by both: no shadow near
        }
        compared += 1;
        let d = f64::from((point_ratio[i] - spot_ratio[i]).abs());
        total += d;
        apart += usize::from(d > 0.2);
    }
    let mean = total / compared.max(1) as f64;
    eprintln!(
        "soft point light at face edges: {compared} shadow pixels against a spot light, mean difference {mean:.3}, {apart} apart by over 0.2"
    );
    assert!(
        compared > 50,
        "the soft shadow meets a face edge on screen: {compared}"
    );
    // Faces of exactly 90° (before M6.11) clamp taps to the edge and cut the penumbra off there:
    // mean 0.12, a quarter of the pixels apart. With the guard band: about 0.06 and one in twenty
    // (the rest is the filters' own difference: a face's texels are smaller at its edges).
    assert!(
        mean < 0.09 && apart * 10 <= compared,
        "a seam: mean difference {mean:.3}, {apart} of {compared} apart by over 0.2"
    );
    drop(p);
    assert_clean(&device);
}
