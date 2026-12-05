//! Tools' selection (`Engine/Shaders/Select`, the editor's viewports):
//! - A pick finds the instance under a pixel (by key) a couple of frames later, and nothing on
//!   the background; the forward path answers nothing at once.
//! - An instance marked selected gets an outline in the selection colour around it, and a
//!   light tint on itself; unselected, the frame has neither.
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
const KEY: u64 = 42;

fn select_library() -> fe_asset::shader::ShaderLibrary {
    shader_library(
        "Engine/Shaders/Select.hlsl",
        "Select",
        &[
            ("pick", Stage::Compute, ShaderStage::Compute),
            ("outline_vs", Stage::Vertex, ShaderStage::Vertex),
            ("outline_ps", Stage::Pixel, ShaderStage::Pixel),
        ],
    )
}

fn select_presenter(device: &Arc<fe_rhi_d3d12::Device>, path: ScenePath) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(path).expect("path");
    assert!(p.enable_selection(&select_library()).expect("selection"));
    assert!(
        !p.enable_selection(&select_library()).expect("selection"),
        "the same library again changes nothing"
    );
    p
}

/// A white quad two metres across at the origin, facing up, lit by a uniform 1 nit sky in front
/// of black, seen from above and in front so it fills the middle of the frame.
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
        base_color: [1.0; 4],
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
        KEY,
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

fn run(p: &mut GpuPresenter, scene: &mut Scene, frames: u32) {
    for _ in 0..frames {
        p.present_scene(&DrawList::default(), Some(scene), SIZE)
            .expect("present");
    }
}

/// Asks what is at `pixel` and renders until the answer comes (a few frames at most).
fn pick(p: &mut GpuPresenter, scene: &mut Scene, pixel: (u32, u32)) -> Option<u64> {
    p.request_pick(pixel);
    for _ in 0..4 {
        run(p, scene, 1);
        if let Some(picked) = p.take_pick() {
            assert!(!p.pick_pending());
            if picked.key.is_some() {
                assert!(picked.depth > 0.0 && picked.depth <= 1.0, "{picked:?}");
            }
            return picked.key;
        }
        assert!(p.pick_pending());
    }
    panic!("no answer to the pick at {pixel:?}");
}

/// Pixels in the selection colour (the editor's accent, sRGB 255, 196, 0) and pixels tinted
/// towards it (white with a little of it).
fn outline_pixels(p: &mut GpuPresenter) -> (usize, usize) {
    let image = p.capture().expect("capture").expect("a frame");
    let (mut outline, mut tinted) = (0, 0);
    for y in 0..image.height {
        for x in 0..image.width {
            let [r, g, b, _] = image.pixel(x, y);
            if r > 230 && (170..=220).contains(&g) && b < 40 {
                outline += 1;
            }
            if r > 240 && (230..=252).contains(&g) && (190..=240).contains(&b) {
                tinted += 1;
            }
        }
    }
    (outline, tinted)
}

#[test]
fn picks_find_instances_and_selected_ones_are_outlined() {
    let device = Arc::new(device());
    let mut p = select_presenter(&device, ScenePath::Visibility);
    let mut scene = quad_scene();
    run(&mut p, &mut scene, 2);

    assert_eq!(
        pick(&mut p, &mut scene, (SIZE.0 / 2, SIZE.1 / 2)),
        Some(KEY)
    );
    assert_eq!(pick(&mut p, &mut scene, (0, 0)), None, "the background");

    assert_eq!(
        outline_pixels(&mut p),
        (0, 0),
        "nothing selected, no outline"
    );
    assert!(scene.set_selected(KEY, true));
    run(&mut p, &mut scene, 2);
    let (outline, tinted) = outline_pixels(&mut p);
    assert!(
        outline >= 20,
        "an outline around the quad: {outline} pixels"
    );
    assert!(tinted >= 100, "the quad tinted: {tinted} pixels");
    // Still picked while selected.
    assert_eq!(
        pick(&mut p, &mut scene, (SIZE.0 / 2, SIZE.1 / 2)),
        Some(KEY)
    );

    scene.set_selected(KEY, false);
    run(&mut p, &mut scene, 2);
    assert_eq!(outline_pixels(&mut p), (0, 0), "unselected again");
    drop(p);
    assert_clean(&device);
}

#[test]
fn the_forward_path_picks_nothing() {
    let device = Arc::new(device());
    let mut p = select_presenter(&device, ScenePath::Forward);
    let mut scene = quad_scene();
    run(&mut p, &mut scene, 1);
    p.request_pick((SIZE.0 / 2, SIZE.1 / 2));
    let picked = p.take_pick().expect("answered at once");
    assert_eq!(picked.key, None);
    drop(p);
    assert_clean(&device);
}
