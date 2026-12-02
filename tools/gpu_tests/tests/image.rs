//! The image (TESTING.md → Lighting & shadows, M6.8):
//! - Tonemapping: the frame is the CPU reference tone curve (`fe_render::exposure::tonemap`) of
//!   the linear scene color, sRGB-encoded, for AgX and ACES (and a plain clamp by default).
//! - Auto exposure: a uniformly lit view is exposed to middle grey, adapts towards a new
//!   brightness at the configured rate (never overshooting), and stays inside its EV range.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, device, presenter, scene_library, visibility_library};
use fe_math::{Camera, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::exposure::{AutoExposure, MIDDLE_GREY, Tonemapper, ev100_from_exposure, tonemap};
use fe_render::lighting::LocalLight;
use fe_render::mesh::{MaterialData, MeshData, Submesh};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::ScenePath;
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;

const SIZE: (u32, u32) = (64, 48);

fn image_presenter(device: &Arc<Device>) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(ScenePath::Visibility).expect("path");
    p
}

/// A white Lambertian floor filling the view from above, lit by a uniform sky of `sky` nits
/// (luminance `sky` everywhere), no sun.
fn floor_scene(sky: f32) -> Scene {
    let mut scene = Scene::new();
    scene.sun.illuminance = 0.0;
    scene.sky = [sky; 3];
    scene.exposure = 1.0;
    let half = 100.0f32;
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
        base_color: [1.0; 4],
        metallic: 0.0,
        roughness: 1.0,
        specular: 0.0,
        ..MaterialData::default_material()
    });
    let mesh = scene.add_mesh(MeshData {
        name: "floor".into(),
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
    });
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: fe_math::Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    scene.camera = Camera {
        position: Vec3::new(0.0, 5.0, 0.001),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    scene
}

/// Presents `frames` frames.
fn run(p: &mut GpuPresenter, scene: &mut Scene, frames: u32) {
    let list = DrawList::default();
    for _ in 0..frames {
        p.present_scene(&list, Some(scene), SIZE).expect("present");
    }
}

/// The linear scene color (RGB per pixel) of a native capture of the next frame.
fn scene_color(p: &mut GpuPresenter, scene: &mut Scene) -> Vec<[f32; 3]> {
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&DrawList::default(), Some(scene), dir.path())
        .expect("capture");
    let exr = std::fs::read_dir(dir.path())
        .expect("dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.contains("scene") && name.contains("color") && name.ends_with(".exr")
        })
        .expect("scene color in the capture");
    let image = fe_platform::exr::load(&exr).expect("exr");
    let channel = |name: &str| {
        image
            .channels
            .iter()
            .position(|c| c == name)
            .expect("an RGB channel")
    };
    let rgb = [channel("R"), channel("G"), channel("B")];
    (0..SIZE.0 * SIZE.1)
        .map(|i| rgb.map(|c| image.get(i % SIZE.0, i / SIZE.0, c)))
        .collect()
}

fn srgb8(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    let e = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (e * 255.0).round()
}

#[test]
fn the_frame_is_the_tone_curve_of_the_scene_color() {
    let device = Arc::new(device());
    let mut p = image_presenter(&device);
    // A floor under a point light: a falloff from far over white to near black.
    let mut scene = floor_scene(0.02);
    scene.lights = vec![LocalLight::point(Vec3::new(0.0, 0.3, 0.0), 40.0, 0.0)];
    for kind in [Tonemapper::None, Tonemapper::Agx, Tonemapper::Aces] {
        p.set_tonemapper(kind);
        run(&mut p, &mut scene, 3);
        let frame = p.capture().expect("capture").expect("frame");
        let linear = scene_color(&mut p, &mut scene);
        let (mut worst, mut bright) = (0.0f32, 0);
        for (i, c) in linear.iter().enumerate() {
            bright += usize::from(c[1] > 1.0);
            let expected = tonemap(kind, *c);
            for k in 0..3 {
                let got = f32::from(frame.rgba[i * 4 + k]);
                worst = worst.max((got - srgb8(expected[k])).abs());
            }
        }
        eprintln!("{kind:?}: worst difference {worst} of 255");
        assert!(bright > 50, "the test covers values over 1");
        assert!(worst <= 1.0, "{kind:?}: {worst}");
    }
    drop(p);
    assert_clean(&device);
}

#[test]
fn auto_exposure_finds_middle_grey_and_adapts() {
    let device = Arc::new(device());
    let mut p = image_presenter(&device);
    let mut scene = floor_scene(500.0);
    let auto = AutoExposure::default();
    scene.auto_exposure = Some(auto);
    // Measurements arrive a few frames late; the first is taken as it is.
    run(&mut p, &mut scene, 6);
    let centre = |image: &[[f32; 3]]| image[(SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) as usize][1];
    let grey = centre(&scene_color(&mut p, &mut scene));
    assert!((grey / MIDDLE_GREY - 1.0).abs() < 0.01, "exposed to {grey}");
    let exposure = p.scene_renderer().expect("scene").exposure();
    assert!((exposure * 500.0 / MIDDLE_GREY - 1.0).abs() < 0.01);

    // Ten times brighter: the exposure darkens step by step towards 0.18 again, without
    // overshooting.
    scene.sky = [5000.0; 3];
    let mut last = ev100_from_exposure(exposure);
    for _ in 0..40 {
        run(&mut p, &mut scene, 1);
        let ev = ev100_from_exposure(p.scene_renderer().expect("scene").exposure());
        assert!(ev >= last - 1e-4, "darkening steadily: {last} then {ev}");
        last = ev;
    }
    let ev_now = ev100_from_exposure(p.scene_renderer().expect("scene").exposure());
    let ev_goal = ev100_from_exposure(MIDDLE_GREY / 5000.0);
    let ev_start = ev100_from_exposure(MIDDLE_GREY / 500.0);
    assert!(
        ev_now > ev_start + 0.5 && ev_now < ev_goal,
        "adapting: {ev_start} → {ev_now} → {ev_goal}"
    );
    run(&mut p, &mut scene, 400);
    let settled = centre(&scene_color(&mut p, &mut scene));
    assert!(
        (settled / MIDDLE_GREY - 1.0).abs() < 0.02,
        "settled at {settled}"
    );

    // A dark scene stays within the EV range.
    scene.sky = [1e-4; 3];
    run(&mut p, &mut scene, 600);
    let ev = ev100_from_exposure(p.scene_renderer().expect("scene").exposure());
    assert!((ev - auto.min_ev100).abs() < 0.05, "clamped at {ev}");
    drop(p);
    assert_clean(&device);
}
