//! Physical lighting (TESTING.md → Lighting & shadows, M6.1):
//! - Direct lighting from a sun, a point light and a uniform sky on spheres of the standard
//!   material matches the GPU reference path tracer (same tessellation, flat normals, single
//!   scattering): per-pixel χ² against the reference's variance, and the image means.
//! - Multiple-scattering energy compensation conserves energy: a white rough metal sphere in a
//!   white furnace disappears.
//! - Local lights follow the inverse-square law in lumens and their spot cones.
//! - Cook-time specular antialiasing (M6.2): a glossy plane with a fine bumpy normal map, much
//!   minified, matches a supersampled render far better with the normal map's roughness
//!   companion than without.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, device, presenter, scene_library, shader_library, visibility_library};
use fe_asset::shader::{ShaderLibrary, ShaderStage};
use fe_math::glam::DVec3;
use fe_math::{Camera, Sphere, Vec3};
use fe_platform::DrawList;
use fe_ref::Material;
use fe_ref::geometry::Shape;
use fe_render::lighting::{LightShape, LocalLight};
use fe_render::mesh::{MaterialData, MeshData, Submesh};
use fe_render::reference::{Contributions, ReferenceSettings, ReferenceTracer};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::ScenePath;
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;
use fe_shader::Stage;

const SIZE: u32 = 96;

fn reference_library() -> ShaderLibrary {
    shader_library(
        "Engine/Shaders/Reference.hlsl",
        "Reference",
        &[("trace_pixels", Stage::Compute, ShaderStage::Compute)],
    )
}

fn camera() -> Camera {
    Camera {
        position: Vec3::new(0.0, 0.3, 3.2),
        target: Vec3::ZERO,
        ..Camera::default()
    }
}

/// The rasterizer's scene: `triangles` with flat normals (as the reference traces them), one
/// material, a black background, exposure 1.
fn raster_scene(triangles: &[[Vec3; 3]], material: MaterialData) -> Scene {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.camera = camera();
    let mut vertices = Vec::new();
    for t in triangles {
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
    let material = scene.add_material(material);
    let count = vertices.len() as u32;
    let mesh = scene.add_mesh(MeshData {
        name: "sphere".into(),
        vertices,
        indices: (0..count).collect(),
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: count,
            material,
        }],
        bounds: Sphere::new(Vec3::ZERO, 1.1),
        virtual_geometry: None,
        page_source: None,
    });
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: fe_math::Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    scene
}

fn raster_presenter(device: &Arc<Device>) -> GpuPresenter {
    sized_presenter(device, (SIZE, SIZE))
}

fn sized_presenter(device: &Arc<Device>, size: (u32, u32)) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, size);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(ScenePath::Visibility).expect("path");
    p
}

/// The linear scene color after a few frames (RGB per pixel, the presenter's size), from a
/// native capture.
fn scene_color(p: &mut GpuPresenter, scene: &mut Scene) -> Vec<[f32; 3]> {
    let list = DrawList::default();
    let (width, height) = p.size();
    for _ in 0..3 {
        p.present_scene(&list, Some(scene), (width, height))
            .expect("present");
    }
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&list, Some(scene), dir.path())
        .expect("capture");
    let path = std::fs::read_dir(dir.path())
        .expect("dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.contains("scene") && name.contains("color") && name.ends_with(".exr")
        })
        .expect("scene color in the capture");
    let image = fe_platform::exr::load(&path).expect("exr");
    // EXR keeps channels in name order (A, B, G, R): look them up.
    let channel = |name: &str| {
        image
            .channels
            .iter()
            .position(|c| c == name)
            .expect("an RGB channel")
    };
    let rgb = [channel("R"), channel("G"), channel("B")];
    (0..width * height)
        .map(|i| {
            let (x, y) = (i % width, i / width);
            rgb.map(|c| image.get(x, y, c))
        })
        .collect()
}

struct Case {
    name: &'static str,
    base: [f64; 3],
    metallic: f64,
    roughness: f64,
}

#[test]
fn direct_lighting_matches_the_reference_path_tracer() {
    let device = Arc::new(device());
    let tracer = ReferenceTracer::new(&device, &reference_library()).expect("tracer");
    let sun_direction = Vec3::new(-0.5, 0.8, 0.6).normalize();
    let (sun_lux, point_cd, sky_nits) = (3.0, 4.0, 0.25);
    let point = Vec3::new(1.4, -0.6, 1.6);
    let cases = [
        Case {
            name: "rough dielectric",
            base: [0.8, 0.3, 0.2],
            metallic: 0.0,
            roughness: 0.8,
        },
        Case {
            name: "glossy dielectric",
            base: [0.2, 0.5, 0.9],
            metallic: 0.0,
            roughness: 0.35,
        },
        Case {
            name: "rough metal",
            base: [0.95, 0.75, 0.4],
            metallic: 1.0,
            roughness: 0.6,
        },
        Case {
            name: "glossy metal",
            base: [0.9, 0.9, 0.9],
            metallic: 1.0,
            roughness: 0.3,
        },
    ];
    for case in &cases {
        let material = Material::Standard {
            base_color: DVec3::from(case.base),
            metallic: case.metallic,
            roughness: case.roughness,
        };
        let mut builder = fe_ref::SceneBuilder::new();
        builder
            .sphere(DVec3::ZERO, 1.0, material)
            .directional_light(sun_direction.as_dvec3(), DVec3::splat(sun_lux))
            .point_light(point.as_dvec3(), DVec3::splat(point_cd))
            .sky(DVec3::splat(sky_nits));
        let cpu = fe_ref::gpu::tessellate(&builder.build(), 3);
        let gpu = fe_ref::gpu::reference_scene(&cpu).expect("triangles");
        let reference = tracer
            .render(
                &device,
                &gpu,
                &camera(),
                &ReferenceSettings {
                    width: SIZE,
                    height: SIZE,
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
        let triangles: Vec<[Vec3; 3]> = (0..cpu.shape_count())
            .filter_map(|i| match cpu.shape(i) {
                Shape::Triangle { p } => Some(p.map(|v| v.as_vec3())),
                Shape::Sphere { .. } => None,
            })
            .collect();
        let mut scene = raster_scene(
            &triangles,
            MaterialData {
                base_color: [
                    case.base[0] as f32,
                    case.base[1] as f32,
                    case.base[2] as f32,
                    1.0,
                ],
                metallic: case.metallic as f32,
                roughness: case.roughness as f32,
                specular: 1.0,
                ..MaterialData::default_material()
            },
        );
        scene.sun.direction = sun_direction;
        scene.sun.illuminance = sun_lux as f32;
        scene.sky = [sky_nits as f32; 3];
        scene.lights = vec![LocalLight::point(
            point,
            point_cd as f32 * 4.0 * std::f32::consts::PI,
            0.0,
        )];
        // A renderer per scene: it follows one scene's tables.
        let mut raster = raster_presenter(&device);
        raster.set_energy_compensation(false);
        let image = scene_color(&mut raster, &mut scene);
        drop(raster);

        // Pixels inside the sphere in both (not on its silhouette).
        let lit = |i: usize| {
            reference.mean[i].iter().any(|c| *c > 0.0) && image[i].iter().any(|c| *c > 0.0)
        };
        let inside = |i: usize| {
            let (x, y) = ((i as u32) % SIZE, (i as u32) / SIZE);
            x > 0
                && y > 0
                && x + 1 < SIZE
                && y + 1 < SIZE
                && [i - 1, i + 1, i - SIZE as usize, i + SIZE as usize]
                    .into_iter()
                    .all(lit)
                && lit(i)
        };
        let (mut chi2, mut count, mut sum_t, mut sum_r) = (0.0f64, 0usize, 0.0f64, 0.0f64);
        for i in (0..(SIZE * SIZE) as usize).filter(|i| inside(*i)) {
            for c in 0..3 {
                let (t, r) = (f64::from(image[i][c]), f64::from(reference.mean[i][c]));
                // Half floats round the rasterizer's value: add that to the variance.
                let var = f64::from(reference.variance[i][c]) + (r * 5e-4).powi(2) + 1e-12;
                chi2 += (t - r).powi(2) / var;
                count += 1;
                sum_t += t;
                sum_r += r;
            }
        }
        let chi2 = chi2 / count as f64;
        let ratio = sum_t / sum_r;
        eprintln!(
            "{}: χ² {chi2:.3}, mean ratio {ratio:.4} over {} pixels",
            case.name,
            count / 3
        );
        assert!(count > 3000, "{}: {count} samples", case.name);
        assert!(chi2 < 1.5, "{}: χ² {chi2}", case.name);
        assert!(
            (ratio - 1.0).abs() < 0.01,
            "{}: mean ratio {ratio}",
            case.name
        );
    }
    assert_clean(&device);
}

/// A white furnace: a uniform white sky around a white rough metal sphere. With energy
/// compensation the sphere reflects all of it (invisible); single scattering loses some.
#[test]
fn energy_compensation_makes_rough_metal_vanish_in_a_furnace() {
    let device = Arc::new(device());
    let mut raster = raster_presenter(&device);
    let triangles: Vec<[Vec3; 3]> = fe_ref::gpu::icosphere(DVec3::ZERO, 1.0, 4)
        .into_iter()
        .map(|t| t.map(|v| v.as_vec3()))
        .collect();
    let mut scene = raster_scene(
        &triangles,
        MaterialData {
            base_color: [1.0; 4],
            metallic: 1.0,
            roughness: 1.0,
            specular: 1.0,
            ..MaterialData::default_material()
        },
    );
    scene.sun.illuminance = 0.0;
    scene.sky = [1.0; 3];
    let mean = |image: &[[f32; 3]]| {
        let lit: Vec<f32> = image.iter().map(|p| p[1]).filter(|v| *v > 0.0).collect();
        (lit.iter().sum::<f32>() / lit.len() as f32, lit.len())
    };
    let (compensated, pixels) = mean(&scene_color(&mut raster, &mut scene));
    raster.set_energy_compensation(false);
    let (single, _) = mean(&scene_color(&mut raster, &mut scene));
    eprintln!("furnace: compensated {compensated}, single scattering {single}");
    assert!(pixels > 2000);
    assert!(
        (compensated - 1.0).abs() < 0.01,
        "compensated: {compensated}"
    );
    assert!(single < 0.9, "single scattering loses energy: {single}");
    drop(raster);
    assert_clean(&device);
}

/// A point light over a white Lambertian sphere's top: illuminance `lm / 4π / d²`, gone past
/// its range, and a spot light lights only inside its cone.
#[test]
fn local_lights_follow_lumens_distance_and_cones() {
    let device = Arc::new(device());
    let mut raster = raster_presenter(&device);
    let triangles: Vec<[Vec3; 3]> = fe_ref::gpu::icosphere(DVec3::ZERO, 1.0, 4)
        .into_iter()
        .map(|t| t.map(|v| v.as_vec3()))
        .collect();
    let mut scene = raster_scene(
        &triangles,
        MaterialData {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            specular: 0.0,
            ..MaterialData::default_material()
        },
    );
    // Seen from straight above: the centre pixel is the sphere's top, facing the light.
    scene.camera = Camera {
        position: Vec3::new(0.0, 4.0, 0.0001),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    scene.sun.illuminance = 0.0;
    scene.sky = [0.0; 3];
    let centre = |image: &[[f32; 3]]| image[(SIZE / 2 * SIZE + SIZE / 2) as usize][1];
    let lumens = 1000.0f32;
    for d in [1.0f32, 2.0] {
        scene.lights = vec![LocalLight::point(Vec3::new(0.0, 1.0 + d, 0.0), lumens, 0.0)];
        let lit = centre(&scene_color(&mut raster, &mut scene));
        // A white Lambertian surface: luminance = E / π.
        let expected = lumens / (4.0 * std::f32::consts::PI) / (d * d) / std::f32::consts::PI;
        assert!(
            (lit / expected - 1.0).abs() < 0.02,
            "d {d}: {lit} vs {expected}"
        );
    }
    scene.lights = vec![LocalLight::point(Vec3::new(0.0, 3.0, 0.0), lumens, 1.5)];
    assert_eq!(
        centre(&scene_color(&mut raster, &mut scene)),
        0.0,
        "past the range"
    );
    let spot = |direction: Vec3| LocalLight {
        shape: LightShape::Spot {
            direction,
            inner: 0.2,
            outer: 0.3,
        },
        ..LocalLight::point(Vec3::new(0.0, 2.0, 0.0), lumens, 0.0)
    };
    scene.lights = vec![spot(-Vec3::Y)];
    let on_axis = centre(&scene_color(&mut raster, &mut scene));
    let expected = lumens / (4.0 * std::f32::consts::PI) / std::f32::consts::PI;
    assert!(
        (on_axis / expected - 1.0).abs() < 0.02,
        "spot on axis: {on_axis} vs {expected}"
    );
    scene.lights = vec![spot(Vec3::new(1.0, -1.0, 0.0).normalize())];
    assert_eq!(
        centre(&scene_color(&mut raster, &mut scene)),
        0.0,
        "outside the cone"
    );
    drop(raster);
    assert_clean(&device);
}

/// A 256² normal map of random tilts per texel, slopes uniform within ±20° on each axis (a
/// fine bump pattern), as PNG bytes.
fn bumpy_normal_png() -> Vec<u8> {
    let size = 256u32;
    let tilt = 20f32.to_radians().tan();
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut uniform = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
    };
    for _ in 0..size * size {
        let sx = uniform() * tilt;
        let sy = uniform() * tilt;
        let n = Vec3::new(sx, sy, 1.0).normalize();
        let enc = |v: f32| ((v * 0.5 + 0.5) * 255.0).round() as u8;
        rgba.extend_from_slice(&[enc(n.x), enc(n.y), enc(n.z), 255]);
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .expect("png header")
        .write_image_data(&rgba)
        .expect("png data");
    out
}

/// The bumpy glossy plane under a low sun reflected towards the camera.
fn bumpy_plane_scene(normal_map: fe_asset::texture::TextureAsset) -> Scene {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sky = [0.05; 3];
    let eye = Vec3::new(0.0, 1.5, 4.0);
    let centre = Vec3::new(0.0, 0.0, -2.0);
    scene.camera = Camera {
        position: eye,
        target: centre,
        ..Camera::default()
    };
    // The mirror direction of the view at the plane's centre: a highlight there.
    let v = (eye - centre).normalize();
    scene.sun.direction = Vec3::new(-v.x, v.y, -v.z);
    scene.sun.illuminance = 3.0;
    let texture = scene.add_texture(normal_map);
    let material = scene.add_material(MaterialData {
        base_color: [0.02, 0.02, 0.02, 1.0],
        metallic: 0.0,
        roughness: 0.15,
        specular: 1.0,
        textures: vec![(fe_asset::material::TextureSlot::Normal, texture)],
        ..MaterialData::default_material()
    });
    // A 6 × 6 m plane facing up, the normal map repeated twice across (85 texels per metre):
    // near enough that 12 × supersampling resolves the bumps the 1 × render minifies.
    let corner = |x: f32, z: f32, u: f32, v: f32| SceneVertex {
        position: [x, 0.0, z],
        normal: [0.0, 1.0, 0.0],
        tangent: [1.0, 0.0, 0.0, 1.0],
        uv: [u, v],
    };
    let mesh = scene.add_mesh(MeshData {
        name: "plane".into(),
        vertices: vec![
            corner(-3.0, -4.0, 0.0, 0.0),
            corner(3.0, -4.0, 2.0, 0.0),
            corner(3.0, 2.0, 2.0, 2.0),
            corner(-3.0, 2.0, 0.0, 2.0),
        ],
        // Counter-clockwise seen from above.
        indices: vec![0, 2, 1, 0, 3, 2],
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 6,
            material,
        }],
        bounds: Sphere::new(Vec3::new(0.0, 0.0, -1.0), 4.5),
        virtual_geometry: None,
        page_source: None,
    });
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: fe_math::Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    scene
}

#[test]
fn the_normal_map_roughness_companion_antialiases_minified_bumps() {
    let device = Arc::new(device());
    let bytes = fe_cook::texture_cook::cook_png(
        &bumpy_normal_png(),
        fe_cook::imported::TextureSettings::for_usage(fe_cook::imported::TextureUsage::Normal),
    )
    .expect("cook");
    let with = fe_asset::texture::decode(&bytes).expect("decode");
    assert!(with.roughness.is_some(), "normal maps carry the companion");
    let mut without = with.clone();
    without.roughness = None;
    let size = 96u32;
    let factor = 12u32;
    let render = |normal_map: &fe_asset::texture::TextureAsset, scale: u32| {
        let mut scene = bumpy_plane_scene(normal_map.clone());
        let mut p = sized_presenter(&device, (size * scale, size * scale));
        scene_color(&mut p, &mut scene)
    };
    // Ground truth by brute force: 12 × 12 supersampled without the companion (the bumps
    // resolved), box filtered down.
    let fine = render(&without, factor);
    let truth: Vec<f32> = (0..size * size)
        .map(|i| {
            let (x, y) = (i % size, i / size);
            let mut sum = 0.0;
            for sy in 0..factor {
                for sx in 0..factor {
                    let at = ((y * factor + sy) * size * factor + x * factor + sx) as usize;
                    sum += fine[at][1];
                }
            }
            sum / (factor * factor) as f32
        })
        .collect();
    let error = |image: &[[f32; 3]]| {
        let total: f32 = truth.iter().sum();
        image
            .iter()
            .zip(&truth)
            .map(|(p, t)| (p[1] - t).abs())
            .sum::<f32>()
            / total
    };
    let with_error = error(&render(&with, 1));
    let without_error = error(&render(&without, 1));
    eprintln!("relative error: with the companion {with_error:.4}, without {without_error:.4}");
    // Without it the minified bumps average to a flat mirror and the sun's highlight blows up
    // (2.3 times the reference); with it the error drops to about a third (a single widened lobe
    // cannot match the highlight's shape exactly).
    assert!(
        without_error > 1.0,
        "the bumps alias without it: {without_error}"
    );
    assert!(
        with_error < without_error * 0.5,
        "with {with_error}, without {without_error}"
    );
    assert_clean(&device);
}
