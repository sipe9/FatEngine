//! Debug lines (`Engine/Shaders/Debug`, `fe_render::debug`):
//! - In the visibility path a line in front of a surface is drawn in full, one behind it faint
//!   (`DebugDraw::HIDDEN_ALPHA`), and one over the background in full.
//! - In the forward path, with no depth to compare, every line is drawn in full.
//! - An empty list draws nothing, and a segment crossing the near plane is cut, not lost.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, device, presenter, scene_library, shader_library, visibility_library};
use fe_asset::shader::ShaderStage;
use fe_math::{Affine3A, Camera, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::mesh::{MaterialData, MeshData, Submesh};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::ScenePath;
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};
use fe_shader::Stage;

const SIZE: (u32, u32) = (64, 48);

fn debug_library() -> fe_asset::shader::ShaderLibrary {
    shader_library(
        "Engine/Shaders/Debug.hlsl",
        "Debug",
        &[
            ("lines_vs", Stage::Vertex, ShaderStage::Vertex),
            ("lines_ps", Stage::Pixel, ShaderStage::Pixel),
        ],
    )
}

fn lines_presenter(device: &Arc<fe_rhi_d3d12::Device>, path: ScenePath) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(path).expect("path");
    assert!(p.enable_debug_lines(&debug_library()).expect("debug lines"));
    assert!(
        !p.enable_debug_lines(&debug_library()).expect("debug lines"),
        "the same library again changes nothing"
    );
    p
}

/// A grey quad two metres across at the origin, facing up, lit by a uniform sky in front of
/// black, seen from above and in front so it fills the middle of the frame.
fn quad_scene() -> Scene {
    let mut scene = Scene::new();
    scene.sun.illuminance = 0.0;
    scene.sky = [1.0; 3];
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    let half = 1.0;
    let vertices = [(-half, -half), (-half, half), (half, half), (half, -half)]
        .iter()
        .map(|&(x, z)| SceneVertex {
            position: [x, 0.0, z],
            normal: [0.0, 1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
        })
        .collect();
    let material = scene.add_material(MaterialData {
        base_color: [0.5, 0.5, 0.5, 1.0],
        metallic: 0.0,
        roughness: 1.0,
        specular: 0.0,
        ..MaterialData::default_material()
    });
    let mesh = scene.add_mesh(MeshData {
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
    });
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    scene.camera = Camera {
        position: Vec3::new(0.0, 4.0, 3.0),
        target: Vec3::ZERO,
        up: Vec3::Y,
        fov_y: 0.8,
        near: 0.1,
        far: 100.0,
    };
    scene
}

/// Red above the quad (in front of it), green below it (hidden by it), blue off its side over
/// the background.
fn add_lines(scene: &mut Scene) {
    let debug = &mut scene.debug;
    debug.set_width(2.0);
    debug.line(
        Vec3::new(-0.7, 0.3, 0.3),
        Vec3::new(0.7, 0.3, 0.3),
        [1.0, 0.0, 0.0],
    );
    debug.line(
        Vec3::new(-0.7, -0.3, -0.3),
        Vec3::new(0.7, -0.3, -0.3),
        [0.0, 1.0, 0.0],
    );
    debug.line(
        Vec3::new(1.6, 0.0, -0.5),
        Vec3::new(1.6, 0.0, 0.5),
        [0.0, 0.0, 1.0],
    );
}

#[derive(Debug, Default, PartialEq)]
struct Counts {
    red: usize,
    green: usize,
    faint_green: usize,
    blue: usize,
}

fn present(p: &mut GpuPresenter, scene: &mut Scene, frames: u32) -> Counts {
    for _ in 0..frames {
        p.present_scene(&DrawList::default(), Some(scene), SIZE)
            .expect("present");
    }
    let image = p.capture().expect("capture").expect("a frame");
    let mut counts = Counts::default();
    for y in 0..image.height {
        for x in 0..image.width {
            let [r, g, b, _] = image.pixel(x, y);
            let (r, g, b) = (r as i32, g as i32, b as i32);
            if r > 200 && g < 60 && b < 60 {
                counts.red += 1;
            }
            if g > 200 && r < 60 && b < 60 {
                counts.green += 1;
            }
            // A quarter of green over the grey quad: green leads, but the grey shows through.
            if g - r > 25 && r > 30 && (r - b).abs() < 12 {
                counts.faint_green += 1;
            }
            if b > 200 && r < 60 && g < 60 {
                counts.blue += 1;
            }
        }
    }
    counts
}

#[test]
fn lines_are_solid_in_front_and_faint_behind() {
    let device = Arc::new(device());
    let mut p = lines_presenter(&device, ScenePath::Visibility);
    let mut scene = quad_scene();
    assert_eq!(
        present(&mut p, &mut scene, 2),
        Counts::default(),
        "no lines, none drawn"
    );

    add_lines(&mut scene);
    let counts = present(&mut p, &mut scene, 2);
    assert!(counts.red >= 15, "the line in front, in full: {counts:?}");
    assert_eq!(
        counts.green, 0,
        "nothing of the hidden line in full: {counts:?}"
    );
    assert!(
        counts.faint_green >= 15,
        "the hidden line, faint: {counts:?}"
    );
    assert!(counts.blue >= 8, "the line over the background: {counts:?}");
    drop(p);
    assert_clean(&device);
}

#[test]
fn the_forward_path_draws_every_line_in_full() {
    let device = Arc::new(device());
    let mut p = lines_presenter(&device, ScenePath::Forward);
    let mut scene = quad_scene();
    add_lines(&mut scene);
    let counts = present(&mut p, &mut scene, 2);
    assert!(
        counts.red >= 15 && counts.green >= 15 && counts.blue >= 8,
        "{counts:?}"
    );
    drop(p);
    assert_clean(&device);
}

#[test]
fn a_line_through_the_near_plane_is_cut_not_lost() {
    let device = Arc::new(device());
    let mut p = lines_presenter(&device, ScenePath::Visibility);
    let mut scene = quad_scene();
    // From above the quad's front edge to a point a metre behind the camera and off to its
    // side: only the part in front of the near plane can show, and it does.
    let camera = scene.camera.position;
    let back = (camera - scene.camera.target).normalize();
    scene.debug.set_width(2.0);
    scene.debug.line(
        Vec3::new(0.0, 0.3, 0.6),
        camera + back + Vec3::X,
        [1.0, 0.0, 0.0],
    );
    let counts = present(&mut p, &mut scene, 2);
    assert!(counts.red >= 10, "{counts:?}");
    drop(p);
    assert_clean(&device);
}
