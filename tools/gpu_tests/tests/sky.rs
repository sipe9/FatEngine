//! Sky and atmosphere (TESTING.md → Lighting & shadows, M6.7):
//! - The transmittance table matches the atmosphere's transmittance integrated on the CPU.
//! - The sky behind the scene (the sky view table, through both scene paths) matches the CPU
//!   reference of the same model (`fe_render::atmosphere::ReferenceSky`) at several sun angles,
//!   above and below the horizon.
//! - Sky lighting: a white Lambertian floor under the atmosphere shows the sky's irradiance (the
//!   reference integrated over the hemisphere) plus the sun through the atmosphere.
//! - Height fog: a black wall in fog shows the sky's light scattered in by exactly the fog's
//!   transmittance, and the sky behind is fogged out.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, device, presenter, scene_library, visibility_library};
use fe_math::glam::DVec3;
use fe_math::{Camera, Sphere, Vec3, Vec4};
use fe_platform::DrawList;
use fe_render::atmosphere::{
    Atmosphere, HeightFog, MULTISCATTER_BASE, MULTISCATTER_SIZE, ReferenceSky, TRANSMITTANCE_BASE,
    TRANSMITTANCE_SIZE,
};
use fe_render::mesh::{MaterialData, MeshData, Submesh};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::ScenePath;
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;

const SIZE: (u32, u32) = (96, 64);

fn sky_presenter(device: &Arc<Device>, path: ScenePath) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(path).expect("path");
    p
}

/// A scene with the Earth's atmosphere, a sun of 1 lux outside it at `elevation` degrees
/// (azimuth towards −Z), exposure 1.
fn sky_scene(elevation: f32) -> Scene {
    let mut scene = Scene::new();
    scene.exposure = 1.0;
    scene.atmosphere = Some(Atmosphere::default());
    scene.sun.illuminance = 1.0;
    let e = elevation.to_radians();
    scene.sun.direction = Vec3::new(0.0, e.sin(), -e.cos());
    scene.activate();
    scene
}

/// After a few frames, a native capture: the linear scene color (RGB per pixel) and the
/// atmosphere's table buffer (`float4` per element), if captured.
fn render(p: &mut GpuPresenter, scene: &mut Scene) -> (Vec<[f32; 3]>, Vec<[f32; 4]>) {
    let list = DrawList::default();
    for _ in 0..3 {
        p.present_scene(&list, Some(scene), SIZE).expect("present");
    }
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&list, Some(scene), dir.path())
        .expect("capture");
    let files: Vec<std::path::PathBuf> = std::fs::read_dir(dir.path())
        .expect("dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    let exr = files
        .iter()
        .find(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.contains("scene") && name.contains("color") && name.ends_with(".exr")
        })
        .expect("scene color in the capture");
    let image = fe_platform::exr::load(exr).expect("exr");
    let channel = |name: &str| {
        image
            .channels
            .iter()
            .position(|c| c == name)
            .expect("an RGB channel")
    };
    let rgb = [channel("R"), channel("G"), channel("B")];
    let color = (0..SIZE.0 * SIZE.1)
        .map(|i| rgb.map(|c| image.get(i % SIZE.0, i / SIZE.0, c)))
        .collect();
    let luts = files
        .iter()
        .find(|p| p.file_name().is_some_and(|n| n == "atmosphere_luts.bin"))
        .map(|p| {
            std::fs::read(p)
                .expect("luts")
                .as_chunks::<16>()
                .0
                .iter()
                .map(|e| {
                    std::array::from_fn(|k| {
                        f32::from_le_bytes(e[k * 4..k * 4 + 4].try_into().expect("4"))
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (color, luts)
}

/// The world direction through a pixel's centre (as `sky_background`).
fn pixel_direction(camera: &Camera, x: u32, y: u32) -> Vec3 {
    let aspect = SIZE.0 as f32 / SIZE.1 as f32;
    let inverse = camera.view_projection(aspect).inverse();
    let ndc = (
        (x as f32 + 0.5) / SIZE.0 as f32 * 2.0 - 1.0,
        1.0 - (y as f32 + 0.5) / SIZE.1 as f32 * 2.0,
    );
    let p = inverse * Vec4::new(ndc.0, ndc.1, 0.5, 1.0);
    (p.truncate() / p.w - camera.position).normalize()
}

#[test]
fn the_transmittance_and_multiple_scattering_tables_match_the_cpu() {
    let device = Arc::new(device());
    let mut p = sky_presenter(&device, ScenePath::Visibility);
    let mut scene = sky_scene(30.0);
    let (_, luts) = render(&mut p, &mut scene);
    assert!(!luts.is_empty(), "the tables are in the capture");
    let a = Atmosphere::default();
    let (bottom, top) = (f64::from(a.bottom_radius), f64::from(a.top_radius));
    let h = (top * top - bottom * bottom).sqrt();
    let (w, rows) = TRANSMITTANCE_SIZE;
    let mut worst = 0.0f64;
    for y in (0..rows).step_by(7) {
        for x in (0..w).step_by(17) {
            // Bruneton's parameterization, as `transmittance_r_mu`.
            let (ux, uy) = (
                f64::from(x) / f64::from(w - 1),
                f64::from(y) / f64::from(rows - 1),
            );
            let rho = h * uy;
            let r = (rho * rho + bottom * bottom).sqrt();
            let (d_min, d_max) = (top - r, rho + h);
            let d = d_min + ux * (d_max - d_min);
            let mu = if d == 0.0 {
                1.0
            } else {
                ((h * h - rho * rho - d * d) / (2.0 * r * d)).clamp(-1.0, 1.0)
            };
            let dir = DVec3::new((1.0 - mu * mu).max(0.0).sqrt(), mu, 0.0);
            // Inside the shell: off the ground (rays along the horizon), below the top.
            let p = DVec3::new(0.0, (r + 1e-6).min(top - 1e-6), 0.0);
            let cpu = a.transmittance_along(p, dir, 512);
            let gpu = luts[(TRANSMITTANCE_BASE + y * w + x) as usize];
            for c in 0..3 {
                let err = (f64::from(gpu[c]) - cpu[c]).abs();
                worst = worst.max(err);
                assert!(
                    err < 0.01 + 0.02 * cpu[c],
                    "({x}, {y}) r {r:.1} mu {mu:.4} channel {c}: {} vs {}",
                    gpu[c],
                    cpu[c]
                );
            }
        }
    }
    eprintln!("transmittance: worst absolute error {worst:.5}");
    // Multiple scattering (Ψ_ms) up to 50 km, where the sky's light is scattered (above, the
    // GPU's tabulated transmittance and the CPU's integral part a little more), the ground row
    // included.
    let reference = ReferenceSky::new(a);
    let (w, rows) = MULTISCATTER_SIZE;
    for y in 0..=rows / 2 {
        for x in 0..w {
            let mu_s = f64::from(x) / f64::from(w - 1) * 2.0 - 1.0;
            let r = (bottom + f64::from(y) / f64::from(rows - 1) * (top - bottom))
                .clamp(bottom + 1e-4, top - 1e-4);
            let cpu = reference.multiscatter(r, mu_s);
            let gpu = luts[(MULTISCATTER_BASE + y * w + x) as usize];
            for c in 0..3 {
                assert!(
                    (f64::from(gpu[c]) - cpu[c]).abs() < 0.04 * cpu[c] + 5e-5,
                    "multiple scattering ({x}, {y}) channel {c}: {} vs {}",
                    gpu[c],
                    cpu[c]
                );
            }
        }
    }
    drop(p);
    assert_clean(&device);
}

#[test]
fn the_sky_matches_the_reference_model() {
    let device = Arc::new(device());
    let reference = ReferenceSky::new(Atmosphere::default());
    let mut vis = sky_presenter(&device, ScenePath::Visibility);
    let mut forward = sky_presenter(&device, ScenePath::Forward);
    // (sun elevation, camera height, camera pitch): low and high suns from the ground, and the
    // ground below the horizon from 2 km up.
    for (elevation, height, pitch) in [
        (45.0f32, 2.0f32, 20.0f32),
        (8.0, 2.0, 20.0),
        (30.0, 2000.0, -25.0),
    ] {
        // Looking along +X, across the sun's azimuth (−Z) and away from it (+Z). A scene per
        // renderer (each takes the scene's meshes).
        let pitch = pitch.to_radians();
        let make = || {
            let mut scene = sky_scene(elevation);
            scene.camera = Camera {
                position: Vec3::new(0.0, height, 0.0),
                target: Vec3::new(0.0, height, 0.0) + Vec3::new(pitch.cos(), pitch.sin(), 0.0),
                fov_y: 80f32.to_radians(),
                ..Camera::default()
            };
            scene
        };
        let scene = make();
        let (image, _) = render(&mut vis, &mut make());
        let (image_forward, _) = render(&mut forward, &mut make());
        let sun = scene.sun.direction;
        let mut errors = Vec::new();
        for y in (2..SIZE.1).step_by(5) {
            for x in (2..SIZE.0).step_by(5) {
                let dir = pixel_direction(&scene.camera, x, y);
                // Away from the sun's Mie peak, and from the horizon's seam in the table.
                if dir.dot(sun) > 0.97 {
                    continue;
                }
                let p = scene.camera.position;
                let horizon = {
                    let a = Atmosphere::default();
                    let r = a.planet_position(p).length();
                    -(1.0 - (f64::from(a.bottom_radius) / r).powi(2)).sqrt()
                };
                if (f64::from(dir.y) - horizon).abs() < 0.03 {
                    continue;
                }
                let cpu = reference.luminance(p, dir, sun, 48);
                let i = (y * SIZE.0 + x) as usize;
                for c in 0..3 {
                    let gpu = f64::from(image[i][c]);
                    errors.push((gpu - cpu[c]).abs() / cpu[c].max(1e-4));
                    assert!(
                        (gpu - cpu[c]).abs() < 0.05 * cpu[c] + 2e-4,
                        "sun {elevation}°, ({x}, {y}) {dir} channel {c}: {gpu} vs {}",
                        cpu[c]
                    );
                    assert!(
                        (image_forward[i][c] - image[i][c]).abs() <= 1e-3 * image[i][c] + 1e-6,
                        "both paths draw the same sky"
                    );
                }
            }
        }
        let mean = errors.iter().sum::<f64>() / errors.len() as f64;
        eprintln!(
            "sky at {elevation}°, {height} m: {} samples, mean relative error {mean:.4}",
            errors.len()
        );
        assert!(mean < 0.01, "{mean}");
    }
    drop((vis, forward));
    assert_clean(&device);
}

/// A white (or black) quad `half` metres either side of `center`, facing `normal`.
fn quad_scene(scene: &mut Scene, center: Vec3, normal: Vec3, half: f32, base: f32) {
    let u = if normal.y.abs() > 0.9 {
        Vec3::X
    } else {
        Vec3::Y
    };
    let t = u.cross(normal).normalize() * half;
    let b = normal.cross(t).normalize() * half;
    let corners = [
        center - t - b,
        center + t - b,
        center + t + b,
        center - t + b,
    ];
    let vertices: Vec<SceneVertex> = corners
        .iter()
        .map(|p| SceneVertex {
            position: p.to_array(),
            normal: normal.to_array(),
            tangent: [1.0, 0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
        })
        .collect();
    // Counter-clockwise seen from the front.
    let a = (corners[1] - corners[0]).cross(corners[2] - corners[0]);
    let indices = if a.dot(normal) > 0.0 {
        vec![0, 1, 2, 0, 2, 3]
    } else {
        vec![0, 2, 1, 0, 3, 2]
    };
    let material = scene.add_material(MaterialData {
        base_color: [base, base, base, 1.0],
        metallic: 0.0,
        roughness: 1.0,
        specular: 0.0,
        ..MaterialData::default_material()
    });
    let mesh = scene.add_mesh(MeshData {
        name: "quad".into(),
        vertices,
        indices,
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 6,
            material,
        }],
        bounds: Sphere::new(center, half * 1.5),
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
}

#[test]
fn sky_lighting_matches_the_irradiance_of_the_reference_sky() {
    let device = Arc::new(device());
    let mut p = sky_presenter(&device, ScenePath::Visibility);
    let elevation = 40.0f32;
    let mut scene = sky_scene(elevation);
    quad_scene(&mut scene, Vec3::ZERO, Vec3::Y, 50.0, 1.0);
    scene.camera = Camera {
        position: Vec3::new(0.0, 3.0, 0.5),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    let (image, _) = render(&mut p, &mut scene);
    let a = Atmosphere::default();
    let reference = ReferenceSky::new(a);
    let sun = scene.sun.direction;
    // The sky's irradiance on the floor, by quadrature over the upper hemisphere (from the
    // floor's centre, 3 m below the camera: the same sky).
    let (rings, segments) = (24u32, 48u32);
    let mut irradiance = DVec3::ZERO;
    for i in 0..rings {
        let theta = (f64::from(i) + 0.5) / f64::from(rings) * std::f64::consts::FRAC_PI_2;
        for j in 0..segments {
            let phi = (f64::from(j) + 0.5) / f64::from(segments) * std::f64::consts::TAU;
            let d = DVec3::new(
                theta.sin() * phi.cos(),
                theta.cos(),
                theta.sin() * phi.sin(),
            );
            let l = reference.luminance(Vec3::ZERO, d.as_vec3(), sun, 32);
            let solid_angle = theta.sin()
                * (std::f64::consts::FRAC_PI_2 / f64::from(rings))
                * (std::f64::consts::TAU / f64::from(segments));
            irradiance += l * theta.cos() * solid_angle;
        }
    }
    let t = a.sun_transmittance(Vec3::ZERO, sun);
    let centre = image[(SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) as usize];
    for c in 0..3 {
        let sky = irradiance[c] / std::f64::consts::PI;
        let direct = f64::from(t[c]) * f64::from(sun.y) / std::f64::consts::PI;
        let expected = sky + direct;
        eprintln!(
            "channel {c}: {} vs {expected:.5} (sky {sky:.5}, sun {direct:.5})",
            centre[c]
        );
        assert!(
            (f64::from(centre[c]) - expected).abs() < 0.04 * expected,
            "channel {c}: {} vs {expected}",
            centre[c]
        );
    }
    drop(p);
    assert_clean(&device);
}

#[test]
fn height_fog_scatters_in_what_it_takes_out() {
    let device = Arc::new(device());
    let mut p = sky_presenter(&device, ScenePath::Visibility);
    let mut scene = Scene::new();
    scene.exposure = 1.0;
    scene.sun.illuminance = 0.0;
    scene.sky = [1.0; 3];
    scene.background = [0.0; 3];
    let fog = HeightFog {
        density: 0.02,
        height: 0.0,
        falloff: 0.1,
        albedo: [1.0; 3],
        anisotropy: 0.0,
    };
    scene.fog = Some(fog);
    // A black wall 40 m ahead, facing the camera, filling the lower half of the view.
    quad_scene(&mut scene, Vec3::new(0.0, 0.0, -40.0), Vec3::Z, 20.0, 0.0);
    scene.camera = Camera {
        position: Vec3::new(0.0, 2.0, 0.0),
        target: Vec3::new(0.0, 2.0, -1.0),
        ..Camera::default()
    };
    let (image, _) = render(&mut p, &mut scene);
    // A pixel below the centre: on the wall.
    let (x, y) = (SIZE.0 / 2, SIZE.1 * 3 / 4);
    let dir = pixel_direction(&scene.camera, x, y);
    let hit = scene.camera.position + dir * (40.0 / -dir.z);
    let t = fog.transmittance(scene.camera.position, hit);
    let wall = image[(y * SIZE.0 + x) as usize][1];
    // Black under a uniform sky of 1 nit: only what the fog scatters in, 1 − T.
    assert!(
        (wall - (1.0 - t)).abs() < 2e-3,
        "wall {wall} vs {} (T {t})",
        1.0 - t
    );
    // The (black) background above the wall is fogged over 100 km: thin fog high up, so only
    // part of the way.
    let dir = pixel_direction(&scene.camera, x, 2);
    let t = fog.transmittance(
        scene.camera.position,
        scene.camera.position + dir * 100_000.0,
    );
    let sky = image[(2 * SIZE.0 + x) as usize][1];
    assert!(
        (sky - (1.0 - t)).abs() < 2e-3,
        "sky {sky} vs {} (T {t})",
        1.0 - t
    );
    assert!(t > 0.1 && t < 0.9, "partly fogged: {t}");
    drop(p);
    assert_clean(&device);
}
