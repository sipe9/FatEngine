//! Volumetric fog (TESTING.md → Global illumination, M7.8), against the analytic height fog
//! and fog integrated along each pixel's ray on the CPU; every surface black, so a pixel shows
//! only the fog in front of it:
//! - Nothing shadowing: the volume matches the analytic height fog it replaces, constant and
//!   falling off with height.
//! - A light shaft: under a roof with a hole the sun lights only the fog in the shaft; rays
//!   past it see the ambient light alone, rays through it the sun's share as integrated on the
//!   CPU.
//! - A point light: its light in the fog falls off with the inverse square law.
//! - A closed room with probe GI: the fog inside stays dark, where the height fog glows with
//!   the sky and the sun.
//! - A converged view holds still from frame to frame.
//! - The sun going out (a cut to after sunset) shows at once: the history starts over rather
//!   than fading the old light out, and with probe GI so do the probes, whose light from a
//!   sunlit floor would otherwise keep lighting the fog.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::rt::{capture, lambert, put, run};
use common::{assert_clean, device, presenter, scene_library, shadows_library, visibility_library};
use fe_math::{Affine3A, Camera, Mat4, Sphere, Vec3, Vec4};
use fe_render::atmosphere::HeightFog;
use fe_render::fog::VolumetricFogSettings;
use fe_render::gi::GiSettings;
use fe_render::lighting::LocalLight;
use fe_render::mesh::{MaterialId, MeshData, Submesh};
use fe_render::scene::Scene;
use fe_render::scene_gpu::ScenePath;
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;

const SIZE: (u32, u32) = (160, 120);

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

/// A black box from `min` to `max`, as instance `key`.
fn black_box(scene: &mut Scene, key: u64, min: Vec3, max: Vec3) {
    diffuse_box(scene, key, min, max, [0.0; 3]);
}

/// A Lambertian box of albedo `color` from `min` to `max`, as instance `key`.
fn diffuse_box(scene: &mut Scene, key: u64, min: Vec3, max: Vec3, color: [f32; 3]) {
    let material = lambert(scene, color);
    let mesh = scene.add_mesh(slab((max - min) * 0.5, material));
    put(
        scene,
        key,
        mesh,
        Affine3A::from_translation((min + max) * 0.5),
    );
}

/// The camera at `position` looking along −z (no yaw or roll), and a black wall across the view
/// at z = `wall`.
fn fog_scene(position: Vec3, wall: f32, fog: HeightFog) -> Scene {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.sky = [0.0; 3];
    scene.sun.illuminance = 0.0;
    scene.fog = Some(fog);
    black_box(
        &mut scene,
        1,
        Vec3::new(-60.0, -40.0, wall - 1.0),
        Vec3::new(60.0, 40.0, wall),
    );
    scene.camera = Camera {
        position,
        target: position - Vec3::Z,
        far: 500.0,
        ..Camera::default()
    };
    scene
}

/// Constant fog (no falloff with height).
fn constant_fog(density: f32, anisotropy: f32) -> HeightFog {
    HeightFog {
        density,
        height: 0.0,
        falloff: 0.0,
        albedo: [1.0; 3],
        anisotropy,
    }
}

/// Froxels of 4 pixels (40 × 30 × 64 at the test size), so the volume resolves the shafts and
/// the light's falloff the tests integrate on the CPU.
fn settings() -> VolumetricFogSettings {
    VolumetricFogSettings {
        tile: 4,
        ..VolumetricFogSettings::default()
    }
}

fn fog_presenter(device: &Arc<Device>, shadows: bool) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    if shadows {
        p.enable_shadows(&shadows_library()).expect("shadows");
        p.set_contact_shadows(false);
        p.set_soft_shadows(false);
    }
    p.set_scene_path(ScenePath::Visibility).expect("path");
    p.set_taa(false);
    p.set_volumetric_fog(Some(settings()));
    p
}

/// The scene colour's luminance (rgb mean) per pixel of the next frame.
fn luminance(p: &mut GpuPresenter, scene: &mut Scene) -> Vec<f32> {
    capture(p, scene, &["scene_color"])
        .remove(0)
        .iter()
        .map(|c| (c[0] + c[1] + c[2]) / 3.0)
        .collect()
}

/// The unit ray from the camera through pixel position `(x, y)`.
fn pixel_ray(camera: &Camera, x: f32, y: f32) -> Vec3 {
    let inverse: Mat4 = camera
        .view_projection(SIZE.0 as f32 / SIZE.1 as f32)
        .inverse();
    let ndc = Vec4::new(
        x / SIZE.0 as f32 * 2.0 - 1.0,
        1.0 - y / SIZE.1 as f32 * 2.0,
        1.0,
        1.0,
    );
    let near = inverse * ndc;
    (near.truncate() / near.w - camera.position).normalize()
}

fn henyey_greenstein(g: f32, c: f32) -> f32 {
    let d = (1.0 + g * g - 2.0 * g * c).max(1e-6);
    (1.0 - g * g) / (4.0 * std::f32::consts::PI * d * d.sqrt())
}

/// The light constant fog scatters towards the camera along `distance` metres of a ray (exposure
/// 1, albedo 1): ∫ σ L(x) exp(−σ x) dx, with `radiance(x)` the light arriving at `x` metres
/// times the phase function, marched in fine steps.
fn march(distance: f32, extinction: f32, radiance: impl Fn(f32) -> f32) -> f32 {
    let steps = 4096;
    let dx = distance / steps as f32;
    (0..steps)
        .map(|i| {
            let x = (i as f32 + 0.5) * dx;
            extinction * radiance(x) * (-extinction * x).exp() * dx
        })
        .sum()
}

/// The mean and the largest deviation from 1 of `a[i] / b[i]` over the pixels where `b` is
/// clearly lit.
fn ratios(a: &[f32], b: &[f32]) -> (f32, f32) {
    let floor = b.iter().cloned().fold(0.0f32, f32::max) * 0.05;
    let (mut sum, mut worst, mut n) = (0.0f64, 0.0f32, 0u32);
    for (x, y) in a.iter().zip(b) {
        if *y > floor {
            let r = x / y;
            sum += f64::from(r);
            worst = worst.max((r - 1.0).abs());
            n += 1;
        }
    }
    assert!(n as usize > a.len() / 2, "{n} lit pixels");
    ((sum / f64::from(n)) as f32, worst)
}

#[test]
fn unshadowed_fog_matches_the_height_fog() {
    let device = Arc::new(device());
    let mut p = fog_presenter(&device, false);
    for falloff in [0.0f32, 0.3] {
        let fog = HeightFog {
            falloff,
            ..constant_fog(0.03, 0.5)
        };
        let mut scene = fog_scene(Vec3::new(0.0, 1.5, 0.0), -20.0, fog);
        scene.sky = [0.5; 3];
        scene.sun.illuminance = 4.0;
        scene.sun.direction = Vec3::new(0.3, 0.8, 0.5).normalize();
        p.set_volumetric_fog(Some(settings()));
        run(&mut p, &mut scene, 16);
        let volume = luminance(&mut p, &mut scene);
        p.set_volumetric_fog(None);
        run(&mut p, &mut scene, 1);
        let analytic = luminance(&mut p, &mut scene);
        let (mean, worst) = ratios(&volume, &analytic);
        eprintln!(
            "falloff {falloff}: the volume against the height fog: mean ratio {mean:.4}, worst {worst:.4}"
        );
        assert!((mean - 1.0).abs() < 0.02, "{mean}");
        assert!(worst < 0.06, "{worst}");
    }
    drop(p);
    assert_clean(&device);
}

/// The roof with a [`HOLE`] × [`HOLE`] m hole centred on (0, [`ROOF`], [`SHAFT_Z`]).
const ROOF: f32 = 6.0;
const HOLE: f32 = 4.0;
const SHAFT_Z: f32 = -10.0;

/// A 2 m tall black roof at y = [`ROOF`] over the view with a hole, the camera under it looking
/// at a black wall 20 m away; a sun almost straight above and a dim sky.
fn shaft_scene() -> (Scene, f32, f32) {
    let extinction = 0.05;
    let anisotropy = 0.3;
    let mut scene = fog_scene(
        Vec3::new(0.0, 2.0, 0.0),
        -20.0,
        constant_fog(extinction, anisotropy),
    );
    scene.sky = [0.05; 3];
    scene.sun.illuminance = 20.0;
    scene.sun.direction = Vec3::new(0.0, 1.0, 0.05).normalize();
    let (h, top) = (HOLE * 0.5, ROOF + 2.0);
    let roof = [
        // Behind the camera to the hole, past the hole to the wall, and either side of it.
        (
            Vec3::new(-60.0, ROOF, SHAFT_Z + h),
            Vec3::new(60.0, top, 30.0),
        ),
        (
            Vec3::new(-60.0, ROOF, -60.0),
            Vec3::new(60.0, top, SHAFT_Z - h),
        ),
        (
            Vec3::new(-60.0, ROOF, SHAFT_Z - h),
            Vec3::new(-h, top, SHAFT_Z + h),
        ),
        (
            Vec3::new(h, ROOF, SHAFT_Z - h),
            Vec3::new(60.0, top, SHAFT_Z + h),
        ),
    ];
    for (i, (min, max)) in roof.into_iter().enumerate() {
        black_box(&mut scene, 10 + i as u64, min, max);
    }
    (scene, extinction, anisotropy)
}

#[test]
fn the_sun_lights_only_the_fog_in_a_shaft() {
    let device = Arc::new(device());
    let (mut scene, extinction, g) = shaft_scene();
    let mut p = fog_presenter(&device, true);
    run(&mut p, &mut scene, 32);
    let image = luminance(&mut p, &mut scene);
    drop(p);
    let sun = scene.sun.direction;
    let sky = scene.sky[0];
    let sun_lux = scene.sun.illuminance;
    let camera = scene.camera;
    // Per pixel whose ray reaches the wall below the roof: the shaft's share of its length,
    // the CPU's fog (ambient and sun), and the GPU's.
    let (mut shaft, mut open) = (Vec::new(), Vec::new());
    for y in 0..SIZE.1 {
        for x in 0..SIZE.0 {
            let dir = pixel_ray(&camera, x as f32 + 0.5, y as f32 + 0.5);
            let distance = (-20.0 - camera.position.z) / dir.z;
            let at_wall = camera.position + dir * distance;
            if at_wall.y > ROOF - 0.5 {
                continue;
            }
            // In the shaft: under the hole, moved along the sunlight from the roof down.
            let in_shaft = |t: f32| {
                let p = camera.position + dir * t;
                let down = ROOF - p.y;
                let q = p + sun / sun.y * down;
                q.x.abs() < HOLE * 0.5 && (q.z - SHAFT_Z).abs() < HOLE * 0.5
            };
            let phase = henyey_greenstein(g, dir.dot(sun));
            let ambient = march(distance, extinction, |_| sky);
            let sunlit = march(distance, extinction, |t| {
                if in_shaft(t) { sun_lux * phase } else { 0.0 }
            });
            let inside = (0..256)
                .filter(|i| in_shaft((*i as f32 + 0.5) / 256.0 * distance))
                .count() as f32
                / 256.0;
            let measured = image[(y * SIZE.0 + x) as usize];
            if inside > 0.1 {
                shaft.push((measured, ambient + sunlit));
            } else if inside == 0.0 {
                open.push((measured, ambient));
            }
        }
    }
    let total = |v: &[(f32, f32)]| {
        let (m, e) = v.iter().fold((0.0f64, 0.0f64), |(m, e), (a, b)| {
            (m + f64::from(*a), e + f64::from(*b))
        });
        (m / e) as f32
    };
    let (shaft_ratio, open_ratio) = (total(&shaft), total(&open));
    let ambient_only = open.iter().map(|(_, e)| *e).sum::<f32>() / open.len().max(1) as f32;
    let sunlit_mean = shaft.iter().map(|(_, e)| *e).sum::<f32>() / shaft.len().max(1) as f32;
    eprintln!(
        "shaft: {} pixels through it at {shaft_ratio:.4} of the CPU's fog (mean {sunlit_mean:.4}), {} past it at {open_ratio:.4} (ambient alone, mean {ambient_only:.4})",
        shaft.len(),
        open.len()
    );
    assert!(
        shaft.len() > 200 && open.len() > 200,
        "{} {}",
        shaft.len(),
        open.len()
    );
    assert!(sunlit_mean > ambient_only * 3.0, "the shaft is bright");
    assert!((shaft_ratio - 1.0).abs() < 0.1, "{shaft_ratio}");
    assert!((open_ratio - 1.0).abs() < 0.05, "{open_ratio}");
    assert_clean(&device);
}

#[test]
fn a_point_light_lights_the_fog_by_the_inverse_square_law() {
    let device = Arc::new(device());
    let extinction = 0.05;
    let mut scene = fog_scene(
        Vec3::new(0.0, 1.5, 0.0),
        -25.0,
        constant_fog(extinction, 0.0),
    );
    let light = LocalLight::point(Vec3::new(2.0, 1.5, -10.0), 4000.0, 30.0);
    scene.lights.push(light);
    let mut p = fog_presenter(&device, false);
    run(&mut p, &mut scene, 32);
    let image = luminance(&mut p, &mut scene);
    drop(p);
    let camera = scene.camera;
    let intensity = light.intensity();
    let (mut measured, mut expected, mut worst, mut n) = (0.0f64, 0.0f64, 0.0f32, 0u32);
    for y in 0..SIZE.1 {
        for x in 0..SIZE.0 {
            let dir = pixel_ray(&camera, x as f32 + 0.5, y as f32 + 0.5);
            let distance = (-25.0 - camera.position.z) / dir.z;
            // Rays passing within 1.5 m of the light are left out: froxels cannot resolve the
            // inverse square law's peak.
            let to = light.position - camera.position;
            let closest = (to - dir * to.dot(dir).clamp(0.0, distance)).length();
            if closest < 1.5 {
                continue;
            }
            let cpu = march(distance, extinction, |t| {
                let d2 = (camera.position + dir * t - light.position).length_squared();
                let r = d2 / (light.range * light.range);
                let window = (1.0 - r * r).clamp(0.0, 1.0).powi(2);
                intensity * window / d2 / (4.0 * std::f32::consts::PI)
            });
            if cpu < 1e-4 {
                continue;
            }
            let gpu = image[(y * SIZE.0 + x) as usize];
            measured += f64::from(gpu);
            expected += f64::from(cpu);
            worst = worst.max((gpu / cpu - 1.0).abs());
            n += 1;
        }
    }
    let ratio = (measured / expected) as f32;
    eprintln!("point light: {n} pixels at {ratio:.4} of the CPU's fog, worst {worst:.4}");
    assert!(n > 1000, "{n}");
    assert!((ratio - 1.0).abs() < 0.05, "{ratio}");
    assert!(worst < 0.25, "{worst}");
    assert_clean(&device);
}

#[test]
fn fog_in_a_closed_room_stays_dark_with_probe_gi() {
    let device = Arc::new(device());
    // A closed black room 8 × 4 × 8 m inside, walls 0.5 m thick, under a bright sky and sun.
    let mut scene = fog_scene(Vec3::new(0.0, 2.0, 3.0), -3.9, constant_fog(0.05, 0.3));
    scene.sky = [2.0; 3];
    scene.sun.illuminance = 50.0;
    scene.sun.direction = Vec3::new(0.3, 0.9, 0.2).normalize();
    let walls = [
        (Vec3::new(-4.5, -0.5, -4.5), Vec3::new(4.5, 0.0, 4.5)),
        (Vec3::new(-4.5, 4.0, -4.5), Vec3::new(4.5, 4.5, 4.5)),
        (Vec3::new(-4.5, 0.0, -4.5), Vec3::new(-4.0, 4.0, 4.5)),
        (Vec3::new(4.0, 0.0, -4.5), Vec3::new(4.5, 4.0, 4.5)),
        (Vec3::new(-4.0, 0.0, -4.5), Vec3::new(4.0, 4.0, -4.0)),
        (Vec3::new(-4.0, 0.0, 4.0), Vec3::new(4.0, 4.0, 4.5)),
    ];
    for (i, (min, max)) in walls.into_iter().enumerate() {
        black_box(&mut scene, 20 + i as u64, min, max);
    }
    let mut p = fog_presenter(&device, true);
    p.set_gi(Some(GiSettings {
        probes: [12, 6, 12],
        spacing: 1.0,
        cascades: 2,
        rays: 64,
        hysteresis: 0.9,
        update_period: 1,
    }));
    run(&mut p, &mut scene, 24);
    let volume = luminance(&mut p, &mut scene);
    p.set_volumetric_fog(None);
    run(&mut p, &mut scene, 1);
    let analytic = luminance(&mut p, &mut scene);
    drop(p);
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
    let (inside, glowing) = (mean(&volume), mean(&analytic));
    eprintln!("closed room: volumetric fog {inside:.5}, height fog {glowing:.5}");
    assert!(glowing > 0.1, "{glowing}");
    assert!(inside < glowing * 0.02, "{inside} {glowing}");
    assert_clean(&device);
}

#[test]
fn a_converged_view_holds_still() {
    let device = Arc::new(device());
    let (mut scene, _, _) = shaft_scene();
    let mut p = fog_presenter(&device, true);
    run(&mut p, &mut scene, 48);
    let a = luminance(&mut p, &mut scene);
    let b = luminance(&mut p, &mut scene);
    drop(p);
    let change = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).sum::<f32>() / a.iter().sum::<f32>();
    eprintln!("frame to frame: {:.5} of the image changes", change);
    assert!(change < 0.01, "{change}");
    assert_clean(&device);
}

#[test]
fn the_history_starts_over_when_the_sun_goes_out() {
    // Converged with the sun in the shaft, then the sun gone (a cut to after sunset): the next
    // frame shows the fog as it is without it, not the old shaft fading.
    let device = Arc::new(device());
    let (mut scene, _, _) = shaft_scene();
    let mut p = fog_presenter(&device, true);
    run(&mut p, &mut scene, 32);
    let lit = luminance(&mut p, &mut scene);
    scene.sun.illuminance = 0.0;
    let first = luminance(&mut p, &mut scene);
    run(&mut p, &mut scene, 32);
    let settled = luminance(&mut p, &mut scene);
    drop(p);
    let sum = |v: &[f32]| v.iter().sum::<f32>();
    let change = first
        .iter()
        .zip(&settled)
        .map(|(x, y)| (x - y).abs())
        .sum::<f32>()
        / sum(&settled);
    eprintln!(
        "sun out: the first frame is {:.4} of the settled fog (lit {:.4}), {change:.4} of it differs",
        sum(&first) / sum(&settled),
        sum(&lit) / sum(&settled)
    );
    assert!(sum(&lit) > sum(&settled) * 1.5, "the sun lit the fog");
    assert!(change < 0.02, "{change}");
    assert_clean(&device);
}

#[test]
fn the_probes_start_over_when_the_sun_goes_out() {
    // Probe GI: a white floor in the sun lights the fog from below through the probes. With the
    // sun gone and no sky, nothing lights anything; the next frame is dark only if the probes
    // start over with the froxels (keeping 0.9 of their light, they would light the fog and the
    // floor for frames).
    let device = Arc::new(device());
    let mut scene = fog_scene(Vec3::new(0.0, 2.0, 3.0), -12.0, constant_fog(0.05, 0.3));
    scene.sun.illuminance = 50.0;
    scene.sun.direction = Vec3::new(0.3, 0.9, 0.2).normalize();
    diffuse_box(
        &mut scene,
        30,
        Vec3::new(-20.0, -0.5, -20.0),
        Vec3::new(20.0, 0.0, 20.0),
        [0.8; 3],
    );
    let mut p = fog_presenter(&device, true);
    p.set_gi(Some(GiSettings {
        probes: [12, 6, 12],
        spacing: 1.0,
        cascades: 2,
        rays: 64,
        hysteresis: 0.9,
        update_period: 1,
    }));
    run(&mut p, &mut scene, 24);
    let lit = luminance(&mut p, &mut scene);
    scene.sun.illuminance = 0.0;
    let first = luminance(&mut p, &mut scene);
    drop(p);
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
    let (lit, first) = (mean(&lit), mean(&first));
    eprintln!("sun out with probe GI: lit {lit:.4}, the next frame {first:.6}");
    assert!(lit > 0.5, "{lit}");
    assert!(first < lit * 0.002, "{first} {lit}");
    assert_clean(&device);
}
