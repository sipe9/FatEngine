//! The GPU reference path tracer (reference-validation.md level 3): the analytic suite on the
//! GPU, and agreement with the CPU reference `fe_ref` on the same scenes.

#![cfg(windows)]

mod common;

use std::f64::consts::PI;

use common::{assert_clean, device, shader_library};
use fe_asset::shader::{ShaderLibrary, ShaderStage};
use fe_math::glam::DVec3;
use fe_ref::Material;
use fe_ref::scenes::{self, Setup};
use fe_render::reference::{
    Contributions, ReferenceImage, ReferenceScene, ReferenceSettings, ReferenceTracer,
};
use fe_rhi_d3d12::Device;
use fe_shader::Stage;

fn library() -> ShaderLibrary {
    shader_library(
        "Engine/Shaders/Reference.hlsl",
        "Reference",
        &[("trace_pixels", Stage::Compute, ShaderStage::Compute)],
    )
}

/// The same scene for both tracers: spheres become icospheres (GPU v1 traces triangles), and
/// the CPU renders that same tessellation.
fn convert(setup: &Setup) -> (fe_ref::Scene, ReferenceScene, fe_math::Camera) {
    let cpu = fe_ref::gpu::tessellate(&setup.scene, 3);
    let gpu = fe_ref::gpu::reference_scene(&cpu).expect("triangles");
    (cpu, gpu, fe_ref::gpu::engine_camera(&setup.camera))
}

fn gpu_render(
    device: &Device,
    scene: &ReferenceScene,
    camera: &fe_math::Camera,
    s: &ReferenceSettings,
) -> ReferenceImage {
    let tracer = ReferenceTracer::new(device, &library()).expect("tracer");
    let image = tracer.render(device, scene, camera, s).expect("render");
    assert_eq!(image.invalid_samples, 0);
    image
}

fn settings(size: u32, samples: u32) -> ReferenceSettings {
    ReferenceSettings {
        width: size,
        height: size,
        samples,
        pixel_center: true,
        ..ReferenceSettings::default()
    }
}

#[test]
fn gpu_white_furnace_hides_a_perfect_diffuser() {
    let device = device();
    let (_, scene, camera) = convert(&scenes::furnace(
        Material::Lambert { albedo: DVec3::ONE },
        1.0,
    ));
    let image = gpu_render(&device, &scene, &camera, &settings(24, 4));
    for (i, p) in image.mean.iter().enumerate() {
        for c in p {
            assert!((c - 1.0).abs() < 1e-5, "pixel {i}: {p:?}");
        }
    }
    assert_clean(&device);
}

#[test]
fn gpu_point_light_follows_inverse_square_and_cosine() {
    let device = device();
    let (albedo, intensity, height) = (0.8, 10.0, 2.0);
    let setup = scenes::point_light_plane(DVec3::splat(albedo), DVec3::splat(intensity), height);
    let (_, scene, camera) = convert(&setup);
    let size = 24;
    let image = gpu_render(&device, &scene, &camera, &settings(size, 2));
    // The same camera rays in double precision.
    let cam = setup.camera;
    let forward = (cam.target - cam.position).normalize();
    let right = forward.cross(cam.up).normalize();
    let up = right.cross(forward);
    let half = (cam.fov_y * 0.5).tan();
    for y in 0..size {
        for x in 0..size {
            let ndc_x = 2.0 * (f64::from(x) + 0.5) / f64::from(size) - 1.0;
            let ndc_y = 1.0 - 2.0 * (f64::from(y) + 0.5) / f64::from(size);
            let dir = (forward + right * half * ndc_x + up * half * ndc_y).normalize();
            let t = -cam.position.y / dir.y;
            let expected = if t > 0.0 {
                let q = cam.position + dir * t;
                let to = DVec3::new(0.0, height, 0.0) - q;
                let d2 = to.length_squared();
                albedo / PI * intensity * (to.y / d2.sqrt()) / d2
            } else {
                0.0
            };
            let value = f64::from(image.pixel(x, y)[0]);
            assert!(
                (value - expected).abs() <= 1e-4 * expected.max(1e-3),
                "({x}, {y}): {value} vs {expected}"
            );
        }
    }
    assert_clean(&device);
}

#[test]
fn gpu_reflective_enclosure_converges_to_the_geometric_series() {
    // Any closed emitting enclosure of albedo ρ: L = Le / (1 − ρ) = 2.
    let device = device();
    let (_, scene, camera) = convert(&scenes::enclosure(None, 0.5));
    let mut s = settings(16, 256);
    s.max_depth = 64;
    let image = gpu_render(&device, &scene, &camera, &s);
    let n = image.mean.len() as f64;
    let mean: f64 = image.mean.iter().map(|p| f64::from(p[0])).sum::<f64>() / n;
    let sigma = (image.variance.iter().map(|v| f64::from(v[0])).sum::<f64>() / (n * n)).sqrt();
    assert!((mean - 2.0).abs() < 5.0 * sigma + 1e-4, "{mean} ± {sigma}");
    assert_clean(&device);
}

/// Per-pixel agreement of two independent renders: the mean of `(a − b)² / (var a + var b)`
/// is ~1 when they estimate the same image, and grows with any bias.
fn agreement(cpu: &fe_ref::Render, gpu: &ReferenceImage) -> (f64, f64, f64) {
    let mut chi = 0.0;
    let mut count = 0.0;
    let (mut cpu_sum, mut gpu_sum, mut var_sum) = (0.0, 0.0, 0.0);
    for (i, g) in gpu.mean.iter().enumerate() {
        for c in 0..3 {
            let a = cpu.mean[i][c];
            let b = f64::from(g[c]);
            let v = cpu.variance[i][c] + f64::from(gpu.variance[i][c]);
            cpu_sum += a;
            gpu_sum += b;
            var_sum += v;
            if v > 0.0 {
                chi += (a - b) * (a - b) / v;
                count += 1.0;
            }
        }
    }
    let n = (gpu.mean.len() * 3) as f64;
    let average_diff = (gpu_sum - cpu_sum) / n;
    let average_sigma = var_sum.sqrt() / n;
    (chi / count, average_diff, average_sigma)
}

#[test]
fn cpu_and_gpu_agree_on_the_cornell_box() {
    let device = device();
    let setup = scenes::cornell_box();
    let (cpu_scene, gpu_scene, camera) = convert(&setup);
    for (terms, contributions) in [
        ("all", Contributions::ALL),
        (
            "direct",
            Contributions {
                emitted: false,
                direct: true,
                indirect: false,
            },
        ),
    ] {
        let gpu_settings = ReferenceSettings {
            width: 32,
            height: 32,
            samples: 256,
            seed: 2,
            contributions,
            ..ReferenceSettings::default()
        };
        let gpu = gpu_render(&device, &gpu_scene, &camera, &gpu_settings);
        let cpu_settings = fe_ref::RenderSettings {
            width: 32,
            height: 32,
            samples: 256,
            seed: 1,
            contributions: fe_ref::Contributions {
                emitted: contributions.emitted,
                direct: contributions.direct,
                indirect: contributions.indirect,
            },
            ..fe_ref::RenderSettings::default()
        };
        let cpu = fe_ref::render(&cpu_scene, &setup.camera, &cpu_settings);
        let (chi, diff, sigma) = agreement(&cpu, &gpu);
        eprintln!("{terms}: χ² per pixel {chi:.3}, average difference {diff:.2e} ± {sigma:.2e}");
        assert!(
            chi < 1.5,
            "{terms}: CPU and GPU disagree per pixel (χ² {chi})"
        );
        assert!(
            diff.abs() < 5.0 * sigma,
            "{terms}: image averages differ by {diff} (σ {sigma})"
        );
    }
    assert_clean(&device);
}

#[test]
fn gpu_renders_are_deterministic() {
    let device = device();
    let (_, scene, camera) = convert(&scenes::material_spheres());
    let s = ReferenceSettings {
        width: 24,
        height: 16,
        samples: 8,
        ..ReferenceSettings::default()
    };
    let a = gpu_render(&device, &scene, &camera, &s);
    let b = gpu_render(&device, &scene, &camera, &s);
    assert_eq!(a, b);
    assert_clean(&device);
}
