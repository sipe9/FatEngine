//! Hit shading and the reference path tracer on the scene (M7.2, TESTING.md → GPU functional):
//!
//! - Hit shading against the raster: primary rays shaded as ray hits are (`DebugView::RtShading`)
//!   match the forward raster's shading of the same frame away from edges (of instances, and in
//!   the image): a
//!   textured box (with mips), a glossy metal box, an emissive box, an alpha-tested quad with a
//!   hole and a ground, under a uniform sky and unshadowed point and spot lights.
//! - Hit shading's direct light against the reference: with a sun and shadowed point lights,
//!   hit shading with a budget for every light equals the reference's direct light (shadow rays
//!   both), and with a budget of one light the frames' mean converges to it (the light picked
//!   from the rest stands for all of them, unbiased).
//! - The reference on the scene against the GPU reference path tracer (`ReferenceTracer`, D-024)
//!   on the same triangles: direct light on spheres of the standard material (sun, point light,
//!   sky), and every bounce in a Cornell box lit by a point light; per-pixel χ² against both
//!   variances, and the image means.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, device, presenter, scene_library, shader_library, visibility_library};
use fe_asset::Guid;
use fe_asset::material::TextureSlot;
use fe_asset::shader::{ShaderLibrary, ShaderStage};
use fe_asset::texture::{PixelFormat, TextureAsset};
use fe_math::glam::DVec3;
use fe_math::{Affine3A, Camera, Quat, Sphere, Vec3};
use fe_platform::DrawList;
use fe_ref::Material;
use fe_ref::geometry::Shape;
use fe_render::lighting::{LightShape, LocalLight};
use fe_render::mesh::{MaterialData, MaterialId, MeshData, MeshId, Submesh};
use fe_render::reference::{Contributions, ReferenceImage, ReferenceSettings, ReferenceTracer};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::{DebugView, ScenePath, SceneReference};
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;
use fe_shader::Stage;

const SIZE: (u32, u32) = (160, 120);

fn reference_library() -> ShaderLibrary {
    shader_library(
        "Engine/Shaders/Reference.hlsl",
        "Reference",
        &[("trace_pixels", Stage::Compute, ShaderStage::Compute)],
    )
}

fn rt_presenter(device: &Arc<Device>, size: (u32, u32), view: DebugView) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, size);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(ScenePath::Forward).expect("path");
    p.set_taa(false);
    p.set_debug_view(view);
    p
}

/// Every Rgba32Float/16F texture of the next frame whose capture file starts with one of
/// `names`, RGBA per pixel, in that order.
fn capture(p: &mut GpuPresenter, scene: &mut Scene, names: &[&str]) -> Vec<Vec<[f32; 4]>> {
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&DrawList::default(), Some(scene), dir.path())
        .expect("capture");
    let files: Vec<_> = std::fs::read_dir(dir.path())
        .expect("dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    let (width, height) = p.size();
    names
        .iter()
        .map(|name| {
            let path = files
                .iter()
                .find(|p| {
                    let file = p.file_name().unwrap_or_default().to_string_lossy();
                    file.starts_with(name) && file.ends_with(".exr")
                })
                .unwrap_or_else(|| panic!("{name} in the capture"));
            let image = fe_platform::exr::load(path).expect("exr");
            assert_eq!((image.width, image.height), (width, height));
            let channel = |c: &str| image.channels.iter().position(|n| n == c);
            let rgba = ["R", "G", "B", "A"].map(channel);
            (0..width * height)
                .map(|i| rgba.map(|c| c.map_or(0.0, |c| image.get(i % width, i / width, c))))
                .collect()
        })
        .collect()
}

fn run(p: &mut GpuPresenter, scene: &mut Scene, frames: u32) {
    let size = p.size();
    for _ in 0..frames {
        p.present_scene(&DrawList::default(), Some(scene), size)
            .expect("present");
    }
}

/// Pixels whose 3 × 3 neighbourhood shows one instance (alpha: slot + 1) that is not the
/// background.
fn interior(ids: &[u32], (w, h): (u32, u32)) -> Vec<bool> {
    let (w, h) = (w as i32, h as i32);
    (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| {
            let at = |x: i32, y: i32| ids[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize];
            let v = at(x, y);
            v != 0 && (-1..=1).all(|dy| (-1..=1).all(|dx| at(x + dx, y + dy) == v))
        })
        .collect()
}

fn ids(view: &[[f32; 4]]) -> Vec<u32> {
    view.iter().map(|p| p[3].round() as u32).collect()
}

fn luminance(c: [f32; 4]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// A box `half` metres either side of the origin, each face's texture coordinates over [0, 1].
fn cube(half: f32, material: MaterialId) -> MeshData {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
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
                p[axis] = sign * half;
                p[u] = a * half;
                p[v] = b * half;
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
        name: "box".into(),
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
    }
}

/// A quad in the XY plane facing +Z, `half` metres either side of the origin, texture
/// coordinates over [0, 1] (u along +X, v down).
fn wall(half: f32, material: MaterialId) -> MeshData {
    let corner = |x: f32, y: f32| SceneVertex {
        position: [x * half, y * half, 0.0],
        normal: [0.0, 0.0, 1.0],
        tangent: [1.0, 0.0, 0.0, 1.0],
        uv: [x * 0.5 + 0.5, 0.5 - y * 0.5],
    };
    MeshData {
        name: "wall".into(),
        vertices: vec![
            corner(-1.0, -1.0),
            corner(1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, 1.0),
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 6,
            material,
        }],
        bounds: Sphere::new(Vec3::ZERO, half * 1.5),
        virtual_geometry: None,
        page_source: None,
    }
}

/// An RGBA8 texture of `size` with mips (box filtered) from `texel(u, v)` at texel centres.
fn texture(name: &str, size: u32, srgb: bool, texel: impl Fn(f32, f32) -> [u8; 4]) -> TextureAsset {
    let mut level: Vec<[f32; 4]> = (0..size * size)
        .map(|i| {
            let (x, y) = (i % size, i / size);
            texel(
                (x as f32 + 0.5) / size as f32,
                (y as f32 + 0.5) / size as f32,
            )
            .map(f32::from)
        })
        .collect();
    let mut mips = Vec::new();
    let mut n = size;
    loop {
        mips.push(
            level
                .iter()
                .flat_map(|c| c.map(|v| v.round() as u8))
                .collect::<Vec<u8>>(),
        );
        if n == 1 {
            break;
        }
        let half = n / 2;
        level = (0..half * half)
            .map(|i| {
                let (x, y) = (i % half, i / half);
                let at = |dx: u32, dy: u32| level[((y * 2 + dy) * n + x * 2 + dx) as usize];
                let (a, b, c, d) = (at(0, 0), at(1, 0), at(0, 1), at(1, 1));
                std::array::from_fn(|k| (a[k] + b[k] + c[k] + d[k]) * 0.25)
            })
            .collect();
        n = half;
    }
    TextureAsset {
        guid: Guid::from_u128(u128::from(size) << 64 | name.len() as u128),
        name: name.into(),
        format: if srgb {
            PixelFormat::Rgba8Srgb
        } else {
            PixelFormat::Rgba8
        },
        width: size,
        height: size,
        mips,
        virtual_texture: None,
        roughness: None,
    }
}

fn lambert(scene: &mut Scene, color: [f32; 3]) -> MaterialId {
    scene.add_material(MaterialData {
        base_color: [color[0], color[1], color[2], 1.0],
        metallic: 0.0,
        roughness: 1.0,
        specular: 0.0,
        ..MaterialData::default_material()
    })
}

fn put(scene: &mut Scene, key: u64, mesh: MeshId, transform: Affine3A) {
    scene.set(
        key,
        &InstanceDesc {
            mesh,
            transform,
            color: [1.0; 3],
        },
    );
}

/// Boxes on a ground (one textured, one glossy metal, one rotated), seen from above and in
/// front; with `extras`, an emissive box and an alpha-tested quad with a hole in its left half
/// in front of the metal box.
fn boxes(extras: bool) -> Scene {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sun.illuminance = 0.0;
    scene.sky = [0.0; 3];
    scene.camera = Camera {
        position: Vec3::new(0.3, 2.6, 4.2),
        target: Vec3::new(0.0, 0.3, 0.0),
        ..Camera::default()
    };
    let ground_material = lambert(&mut scene, [0.6, 0.6, 0.6]);
    let ground = scene.add_mesh(MeshData {
        name: "ground".into(),
        ..wall(4.0, ground_material)
    });
    put(
        &mut scene,
        1,
        ground,
        Affine3A::from_rotation_x(-std::f32::consts::FRAC_PI_2),
    );
    // A smooth gradient: mips and footprints barely matter.
    let gradient = scene.add_texture(texture("gradient", 64, true, |u, v| {
        [
            (40.0 + 200.0 * u) as u8,
            (60.0 + 160.0 * v) as u8,
            (200.0 - 120.0 * u * v) as u8,
            255,
        ]
    }));
    let textured = scene.add_material(MaterialData {
        base_color: [1.0; 4],
        metallic: 0.0,
        roughness: 0.6,
        specular: 1.0,
        textures: vec![(TextureSlot::BaseColor, gradient)],
        ..MaterialData::default_material()
    });
    let metal = scene.add_material(MaterialData {
        base_color: [0.9, 0.7, 0.4, 1.0],
        metallic: 1.0,
        roughness: 0.35,
        specular: 1.0,
        ..MaterialData::default_material()
    });
    let plain = lambert(&mut scene, [0.3, 0.5, 0.8]);
    let textured_box = scene.add_mesh(cube(0.5, textured));
    let metal_box = scene.add_mesh(cube(0.45, metal));
    let plain_box = scene.add_mesh(cube(0.4, plain));
    put(
        &mut scene,
        2,
        textured_box,
        Affine3A::from_translation(Vec3::new(-1.2, 0.5, 0.0)),
    );
    put(
        &mut scene,
        3,
        metal_box,
        Affine3A::from_translation(Vec3::new(0.2, 0.45, -0.6)),
    );
    put(
        &mut scene,
        4,
        plain_box,
        Affine3A::from_rotation_translation(Quat::from_rotation_y(0.6), Vec3::new(1.3, 0.4, 0.3)),
    );
    if extras {
        let emissive = scene.add_material(MaterialData {
            base_color: [0.0, 0.0, 0.0, 1.0],
            emissive: [2.0, 0.6, 0.2],
            metallic: 0.0,
            roughness: 1.0,
            specular: 0.0,
            ..MaterialData::default_material()
        });
        let emissive_box = scene.add_mesh(cube(0.25, emissive));
        put(
            &mut scene,
            5,
            emissive_box,
            Affine3A::from_translation(Vec3::new(-0.3, 0.25, 1.2)),
        );
        // Opaque on the right half, transparent on the left.
        let mask = scene.add_texture(texture("mask", 32, false, |u, _| {
            [230, 220, 200, if u < 0.5 { 0 } else { 255 }]
        }));
        let cutout = scene.add_material(MaterialData {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            specular: 0.0,
            alpha_cutoff: 0.5,
            textures: vec![(TextureSlot::BaseColor, mask)],
            ..MaterialData::default_material()
        });
        let quad = scene.add_mesh(wall(0.5, cutout));
        put(
            &mut scene,
            6,
            quad,
            Affine3A::from_translation(Vec3::new(0.25, 0.5, 0.2)),
        );
    }
    scene
}

fn point(position: Vec3, lumens: f32, range: f32, shadows: bool) -> LocalLight {
    LocalLight {
        shadows,
        ..LocalLight::point(position, lumens, range)
    }
}

#[test]
fn hit_shading_matches_the_raster() {
    let device = Arc::new(device());
    let mut scene = boxes(true);
    scene.sky = [0.5; 3];
    scene.lights = vec![
        point(Vec3::new(-0.4, 1.8, 1.4), 60.0, 6.0, false),
        LocalLight {
            shape: LightShape::Spot {
                direction: Vec3::new(0.2, -1.0, -0.3),
                inner: 0.3,
                outer: 0.6,
            },
            ..point(Vec3::new(1.2, 2.2, 0.6), 120.0, 0.0, false)
        },
    ];
    let mut p = rt_presenter(&device, SIZE, DebugView::RtShading);
    run(&mut p, &mut scene, 4);
    let images = capture(&mut p, &mut scene, &["rt_view", "scene_color"]);
    let (view, raster) = (&images[0], &images[1]);
    let ids = ids(view);
    // Away from edges: of instances, and in the image (a box's faces meet with a jump in their
    // texture coordinates, where which face a pixel centre falls on is a coin toss).
    let w = SIZE.0 as usize;
    let smooth = |i: usize| {
        let (x, y) = (i % w, i / w);
        x > 0
            && y > 0
            && x + 1 < w
            && y + 1 < SIZE.1 as usize
            && [i - 1, i + 1, i - w, i + w]
                .into_iter()
                .all(|j| (0..3).all(|c| (raster[j][c] - raster[i][c]).abs() < 0.04))
    };
    let inside: Vec<bool> = interior(&ids, SIZE)
        .into_iter()
        .enumerate()
        .map(|(i, inside)| inside && smooth(i))
        .collect();
    let mut slots: Vec<u32> = ids.iter().copied().filter(|&i| i > 0).collect();
    slots.sort_unstable();
    slots.dedup();
    assert!(slots.len() >= 6, "every instance shows: {slots:?}");
    let (mut count, mut bad, mut sum_view, mut sum_raster) = (0usize, 0usize, 0.0f64, 0.0f64);
    let mut worst = (0.0f32, 0usize);
    for i in (0..view.len()).filter(|&i| inside[i]) {
        count += 1;
        let (a, b) = (view[i], raster[i]);
        let error = (0..3)
            .map(|c| (a[c] - b[c]).abs() / (0.01 * b[c].abs() + 1e-3))
            .fold(0.0, f32::max);
        if error > 1.0 {
            bad += 1;
        }
        if error > worst.0 {
            worst = (error, i);
        }
        sum_view += f64::from(luminance(a));
        sum_raster += f64::from(luminance(b));
    }
    let ratio = sum_view / sum_raster;
    let (x, y) = (worst.1 as u32 % SIZE.0, worst.1 as u32 / SIZE.0);
    eprintln!(
        "hit shading vs raster: {count} pixels, {bad} past 1 % + 0.001, mean ratio {ratio:.5}, \
         worst {:.2} at ({x}, {y}): {:?} vs {:?}",
        worst.0, view[worst.1], raster[worst.1]
    );
    assert!(count > 8000, "{count} interior pixels");
    assert!(bad * 200 <= count, "{bad} of {count} pixels differ");
    assert!((ratio - 1.0).abs() < 0.005, "mean ratio {ratio}");
    // The hole: left of the quad's middle the metal box behind shows, right of it the quad.
    let quad_slot = slots.iter().copied().max().expect("slots");
    let row = SIZE.1 as usize / 2;
    let row_ids: Vec<u32> = (0..SIZE.0 as usize)
        .map(|x| ids[row * SIZE.0 as usize + x])
        .collect();
    assert!(
        row_ids.contains(&quad_slot),
        "the quad is on the middle row: {row_ids:?}"
    );
    drop(p);
    assert_clean(&device);
}

/// The reference on the scene: its mean (pre-exposed) and the variance of the mean per pixel,
/// after `samples` samples per pixel.
fn scene_reference(
    p: &mut GpuPresenter,
    scene: &mut Scene,
    settings: SceneReference,
) -> ReferenceImage {
    p.set_scene_reference(settings);
    let mut frames = 0;
    while p.reference_samples() < settings.max_samples {
        run(p, scene, 1);
        frames += 1;
        assert!(frames < 400, "the reference keeps starting over");
    }
    let images = capture(p, scene, &["rt_reference_mean", "rt_reference_m2"]);
    let (mean, m2) = (&images[0], &images[1]);
    let (width, height) = p.size();
    ReferenceImage {
        width,
        height,
        mean: mean.iter().map(|m| [m[0], m[1], m[2]]).collect(),
        variance: mean
            .iter()
            .zip(m2)
            .map(|(m, q)| {
                let n = m[3].max(2.0);
                [0, 1, 2].map(|c| q[c] / (n * (n - 1.0)))
            })
            .collect(),
        invalid_samples: m2.iter().map(|q| q[3] as u64).sum(),
    }
}

#[test]
fn hit_shading_direct_light_matches_the_reference() {
    let device = Arc::new(device());
    let mut scene = boxes(false);
    scene.sun.direction = Vec3::new(-0.4, 0.8, 0.45).normalize();
    scene.sun.illuminance = 2.0;
    scene.sun.angular_diameter = 0.0;
    scene.lights = vec![
        point(Vec3::new(-0.2, 1.4, 1.0), 40.0, 0.0, true),
        point(Vec3::new(1.6, 1.0, -0.8), 25.0, 5.0, true),
        point(Vec3::new(-1.8, 0.9, -1.0), 30.0, 0.0, true),
    ];
    let mut p = rt_presenter(&device, SIZE, DebugView::Reference);
    // The reference scatters once: no multiple-scattering compensation in hit shading either.
    p.set_energy_compensation(false);
    // Direct light only, through pixel centres: no randomness left (hard sun, point lights).
    let reference = scene_reference(
        &mut p,
        &mut scene,
        SceneReference {
            samples_per_frame: 4,
            max_samples: 4,
            max_depth: 1,
            pixel_center: true,
            ..SceneReference::default()
        },
    );
    p.set_debug_view(DebugView::RtShading);
    p.set_rt_light_budget(8);
    run(&mut p, &mut scene, 2);
    let every = &capture(&mut p, &mut scene, &["rt_view"])[0];
    let inside = interior(&ids(every), SIZE);
    let mut count = 0usize;
    let mut shadowed = 0usize;
    for i in (0..every.len()).filter(|&i| inside[i]) {
        count += 1;
        for c in 0..3 {
            let (a, r) = (every[i][c], reference.mean[i][c]);
            assert!(
                (a - r).abs() <= 1e-3 * r.abs() + 1e-5,
                "pixel {i} channel {c}: hit shading {a} vs reference {r}"
            );
        }
        if luminance(every[i]) < 0.02 {
            shadowed += 1;
        }
    }
    eprintln!("budget 8: {count} pixels equal the reference, {shadowed} in shadow");
    assert!(count > 8000, "{count} interior pixels");
    assert!(shadowed > 100, "shadows show: {shadowed}");

    // One shadow ray for the strongest light, one for a light picked from the other two: the
    // mean over frames converges to the reference.
    p.set_rt_light_budget(1);
    let frames = 48;
    let mut sum = vec![[0.0f64; 3]; every.len()];
    let mut sum2 = vec![[0.0f64; 3]; every.len()];
    for _ in 0..frames {
        let view = &capture(&mut p, &mut scene, &["rt_view"])[0];
        for (i, v) in view.iter().enumerate() {
            for c in 0..3 {
                let x = f64::from(v[c]);
                sum[i][c] += x;
                sum2[i][c] += x * x;
            }
        }
    }
    let n = f64::from(frames);
    let (mut chi2, mut terms, mut sum_mean, mut sum_ref, mut noisy) = (0.0, 0usize, 0.0, 0.0, 0);
    for i in (0..every.len()).filter(|&i| inside[i]) {
        for c in 0..3 {
            let mean = sum[i][c] / n;
            let var = ((sum2[i][c] / n - mean * mean).max(0.0) / (n - 1.0)) + 1e-12;
            let r = f64::from(reference.mean[i][c]);
            if var > 1e-9 {
                noisy += 1;
                chi2 += (mean - r).powi(2) / var;
                terms += 1;
            }
            sum_mean += mean;
            sum_ref += r;
        }
    }
    let chi2 = chi2 / terms.max(1) as f64;
    let ratio = sum_mean / sum_ref;
    eprintln!("budget 1: χ² {chi2:.3} over {noisy} noisy values, mean ratio {ratio:.5}");
    assert!(noisy > 1000, "picking from the rest is random: {noisy}");
    assert!(chi2 < 1.5, "χ² {chi2}");
    assert!((ratio - 1.0).abs() < 0.01, "mean ratio {ratio}");
    drop(p);
    assert_clean(&device);
}

/// The engine's scene of a (tessellated) `fe_ref` scene: its triangles with flat normals, a
/// submesh per material, its lights (point lights casting shadows, a hard sun), its sky;
/// exposure 1, black background.
fn engine_scene(cpu: &fe_ref::Scene, camera: Camera) -> Scene {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.camera = camera;
    scene.sun.illuminance = 0.0;
    scene.sky = [0.0; 3];
    let mut groups: Vec<(String, Vec<[Vec3; 3]>, MaterialData)> = Vec::new();
    for i in 0..cpu.shape_count() {
        let Shape::Triangle { p } = *cpu.shape(i) else {
            panic!("tessellated");
        };
        let material = cpu.material(i);
        let key = format!("{material:?}");
        let f = |v: DVec3| [v.x as f32, v.y as f32, v.z as f32];
        let data = match *material {
            Material::Lambert { albedo } => {
                let a = f(albedo);
                MaterialData {
                    base_color: [a[0], a[1], a[2], 1.0],
                    metallic: 0.0,
                    roughness: 1.0,
                    specular: 0.0,
                    ..MaterialData::default_material()
                }
            }
            Material::Standard {
                base_color,
                metallic,
                roughness,
            } => {
                let b = f(base_color);
                MaterialData {
                    base_color: [b[0], b[1], b[2], 1.0],
                    metallic: metallic as f32,
                    roughness: roughness as f32,
                    specular: 1.0,
                    ..MaterialData::default_material()
                }
            }
            Material::Black => MaterialData {
                base_color: [0.0, 0.0, 0.0, 1.0],
                specular: 0.0,
                ..MaterialData::default_material()
            },
        };
        let triangle = p.map(|v| v.as_vec3());
        match groups.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.1.push(triangle),
            None => groups.push((key, vec![triangle], data)),
        }
    }
    let mut vertices = Vec::new();
    let mut submeshes = Vec::new();
    for (_, triangles, data) in groups {
        let material = scene.add_material(data);
        let first = vertices.len() as u32;
        for t in &triangles {
            let n = (t[1] - t[0]).cross(t[2] - t[0]).normalize();
            for p in t {
                vertices.push(SceneVertex {
                    position: p.to_array(),
                    normal: n.to_array(),
                    tangent: [1.0, 0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                });
            }
        }
        submeshes.push(Submesh {
            first_index: first,
            index_count: vertices.len() as u32 - first,
            material,
        });
    }
    let count = vertices.len() as u32;
    let center = vertices
        .iter()
        .map(|v| Vec3::from(v.position))
        .sum::<Vec3>()
        / count as f32;
    let radius = vertices
        .iter()
        .map(|v| Vec3::from(v.position).distance(center))
        .fold(0.0, f32::max);
    let mesh = scene.add_mesh(MeshData {
        name: "reference".into(),
        vertices,
        indices: (0..count).collect(),
        submeshes,
        bounds: Sphere::new(center, radius * 1.01),
        virtual_geometry: None,
        page_source: None,
    });
    put(&mut scene, 1, mesh, Affine3A::IDENTITY);
    for light in cpu.point_lights() {
        let i = light.intensity.as_vec3();
        let peak = i.max_element();
        scene.lights.push(LocalLight {
            color: (i / peak).to_array(),
            shadows: true,
            ..LocalLight::point(
                light.position.as_vec3(),
                peak * 4.0 * std::f32::consts::PI,
                0.0,
            )
        });
    }
    if let Some(sun) = cpu.directional_lights().first() {
        scene.sun.direction = sun.direction.as_vec3();
        scene.sun.illuminance = sun.irradiance.x as f32;
        scene.sun.angular_diameter = 0.0;
    }
    if let Some(sky) = cpu.sky() {
        scene.sky = [sky.x as f32, sky.y as f32, sky.z as f32];
    }
    scene
}

/// χ² per value of `a` against `b` over the pixels both cover (not their silhouettes), and the
/// ratio of their sums.
fn compare(a: &ReferenceImage, b: &ReferenceImage) -> (f64, f64, usize) {
    let (w, h) = (a.width as usize, a.height as usize);
    let lit = |i: usize| a.mean[i].iter().any(|c| *c > 0.0) && b.mean[i].iter().any(|c| *c > 0.0);
    let (mut chi2, mut count, mut sum_a, mut sum_b) = (0.0f64, 0usize, 0.0f64, 0.0f64);
    for i in 0..w * h {
        let (x, y) = (i % w, i / w);
        if x == 0 || y == 0 || x + 1 == w || y + 1 == h {
            continue;
        }
        if ![i, i - 1, i + 1, i - w, i + w].into_iter().all(lit) {
            continue;
        }
        for c in 0..3 {
            let (va, vb) = (f64::from(a.mean[i][c]), f64::from(b.mean[i][c]));
            let var = f64::from(a.variance[i][c]) + f64::from(b.variance[i][c]) + 1e-12;
            chi2 += (va - vb).powi(2) / var;
            count += 1;
            sum_a += va;
            sum_b += vb;
        }
    }
    (chi2 / count.max(1) as f64, sum_a / sum_b, count / 3)
}

#[test]
fn the_scene_reference_matches_the_reference_path_tracer() {
    let device = Arc::new(device());
    let tracer = ReferenceTracer::new(&device, &reference_library()).expect("tracer");

    // Direct light on spheres: a sun, a point light and a sky.
    let size = 64u32;
    let camera = Camera {
        position: Vec3::new(0.0, 0.3, 3.2),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    for (name, material) in [
        (
            "rough dielectric",
            Material::Standard {
                base_color: DVec3::new(0.8, 0.3, 0.2),
                metallic: 0.0,
                roughness: 0.8,
            },
        ),
        (
            "glossy metal",
            Material::Standard {
                base_color: DVec3::new(0.9, 0.9, 0.9),
                metallic: 1.0,
                roughness: 0.3,
            },
        ),
    ] {
        let mut builder = fe_ref::SceneBuilder::new();
        builder
            .sphere(DVec3::ZERO, 1.0, material)
            .directional_light(DVec3::new(-0.5, 0.8, 0.6), DVec3::splat(3.0))
            .point_light(DVec3::new(1.4, -0.6, 1.6), DVec3::splat(4.0))
            .sky(DVec3::splat(0.25));
        let cpu = fe_ref::gpu::tessellate(&builder.build(), 3);
        let truth = tracer
            .render(
                &device,
                &fe_ref::gpu::reference_scene(&cpu).expect("triangles"),
                &camera,
                &ReferenceSettings {
                    width: size,
                    height: size,
                    samples: 512,
                    pixel_center: true,
                    contributions: Contributions {
                        emitted: false,
                        direct: true,
                        indirect: false,
                    },
                    ..ReferenceSettings::default()
                },
            )
            .expect("reference");
        let mut scene = engine_scene(&cpu, camera);
        let mut p = rt_presenter(&device, (size, size), DebugView::Reference);
        let ours = scene_reference(
            &mut p,
            &mut scene,
            SceneReference {
                samples_per_frame: 64,
                max_samples: 512,
                max_depth: 1,
                pixel_center: true,
                ..SceneReference::default()
            },
        );
        drop(p);
        let (chi2, ratio, pixels) = compare(&ours, &truth);
        eprintln!("{name}: χ² {chi2:.3}, mean ratio {ratio:.4} over {pixels} pixels");
        assert!(pixels > 600, "{name}: {pixels} pixels");
        assert!(chi2 < 1.5, "{name}: χ² {chi2}");
        assert!((ratio - 1.0).abs() < 0.01, "{name}: mean ratio {ratio}");
    }

    // Every bounce in a Cornell box lit by a point light under the ceiling.
    let setup = fe_ref::scenes::cornell_box();
    let mut builder = fe_ref::SceneBuilder::new();
    for i in 0..setup.scene.shape_count() {
        if setup.scene.emission(i).is_none() {
            builder.shape(*setup.scene.shape(i), *setup.scene.material(i), None);
        }
    }
    builder.point_light(DVec3::new(0.278, 0.5, 0.28), DVec3::splat(0.4));
    let cpu = builder.build();
    let camera = fe_ref::gpu::engine_camera(&setup.camera);
    let truth = tracer
        .render(
            &device,
            &fe_ref::gpu::reference_scene(&cpu).expect("triangles"),
            &camera,
            &ReferenceSettings {
                width: size,
                height: size,
                samples: 1024,
                pixel_center: true,
                ..ReferenceSettings::default()
            },
        )
        .expect("reference");
    let mut scene = engine_scene(&cpu, camera);
    let mut p = rt_presenter(&device, (size, size), DebugView::Reference);
    let ours = scene_reference(
        &mut p,
        &mut scene,
        SceneReference {
            samples_per_frame: 128,
            max_samples: 1024,
            pixel_center: true,
            ..SceneReference::default()
        },
    );
    drop(p);
    let (chi2, ratio, pixels) = compare(&ours, &truth);
    eprintln!("cornell box: χ² {chi2:.3}, mean ratio {ratio:.4} over {pixels} pixels");
    assert!(pixels > 3000, "cornell box: {pixels} pixels");
    assert!(chi2 < 1.5, "cornell box: χ² {chi2}");
    assert!(
        (ratio - 1.0).abs() < 0.01,
        "cornell box: mean ratio {ratio}"
    );
    assert_clean(&device);
}
