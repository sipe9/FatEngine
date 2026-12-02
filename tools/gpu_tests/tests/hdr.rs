//! HDR output (TESTING.md → Lighting & shadows, M6.8), offscreen on WARP:
//! - scRGB: the frame is the HDR display mapping of the scene color (paper white, a roll-off
//!   to the peak; `fe_render::exposure::display_nits`) over 80 nits, and the overlay's white is
//!   paper white.
//! - HDR10: the encoded output is that, in Rec. 2020, PQ-encoded to 10 bits.
//! - HDR tone curves (M6.12): with AgX or ACES the scRGB frame is the curve shaped to the peak
//!   (`fe_render::exposure::hdr_tonemap`), middle grey at the SDR curve's nits.
//! - Screenshots of HDR frames come back as SDR (paper white is white).

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, device, overlay_library, presenter, scene_library, visibility_library};
use fe_math::{Affine3A, Camera, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::exposure::{
    DisplayOutput, HdrOutput, REC709_TO_REC2020, SCRGB_NITS, Tonemapper, display_nits, hdr_tonemap,
    pq_encode, tonemap,
};
use fe_render::lighting::LocalLight;
use fe_render::mesh::{MaterialData, MeshData, Submesh};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::ScenePath;
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;

const SIZE: (u32, u32) = (64, 48);
/// The overlay's white rectangle (top left corner).
const RECT: (u32, u32) = (6, 4);

fn hdr_presenter(device: &Arc<Device>, mode: HdrOutput) -> (GpuPresenter, DisplayOutput) {
    let mut p = presenter(device, PresentTarget::Offscreen, SIZE);
    let output = DisplayOutput {
        mode,
        paper_white: 200.0,
        peak: 1000.0,
    };
    p.set_output(output, &overlay_library()).expect("output");
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(ScenePath::Visibility).expect("path");
    (p, output)
}

/// A white Lambertian floor under a point light close above it: values from dark to far above
/// paper white.
fn scene() -> Scene {
    let mut scene = Scene::new();
    scene.sun.illuminance = 0.0;
    scene.sky = [0.02; 3];
    scene.exposure = 1.0;
    let half = 50.0f32;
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
            transform: Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    scene.lights = vec![LocalLight::point(Vec3::new(0.0, 0.3, 0.0), 400.0, 0.0)];
    scene.camera = Camera {
        position: Vec3::new(0.0, 5.0, 0.001),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    scene
}

fn overlay() -> DrawList {
    let mut list = DrawList::default();
    list.rect(0, 0, RECT.0, RECT.1, [1.0; 3]);
    list
}

/// Presents a few frames, then captures one: every file of the capture by name.
fn capture(p: &mut GpuPresenter, scene: &mut Scene) -> tempfile::TempDir {
    let list = overlay();
    for _ in 0..3 {
        p.present_scene(&list, Some(scene), SIZE).expect("present");
    }
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&list, Some(scene), dir.path())
        .expect("capture");
    dir
}

fn exr_rgb(dir: &std::path::Path, stem: &str) -> Vec<[f32; 3]> {
    let image = fe_platform::exr::load(&dir.join(format!("{stem}.exr"))).expect("exr");
    let channel = |c: &str| image.channels.iter().position(|n| n == c).expect("channel");
    let rgb = [channel("R"), channel("G"), channel("B")];
    (0..image.width * image.height)
        .map(|i| rgb.map(|c| image.get(i % image.width, i / image.width, c)))
        .collect()
}

fn in_rect(i: usize) -> bool {
    let (x, y) = (i as u32 % SIZE.0, i as u32 / SIZE.0);
    x < RECT.0 && y < RECT.1
}

#[test]
fn scrgb_frames_are_the_display_mapping_in_nits() {
    let device = Arc::new(device());
    let (mut p, output) = hdr_presenter(&device, HdrOutput::ScRgb);
    let mut scene = scene();
    let dir = capture(&mut p, &mut scene);
    let linear = exr_rgb(dir.path(), "scene_color");
    let frame = exr_rgb(dir.path(), "frame");
    let (mut above, mut worst) = (0, 0.0f32);
    for (i, (c, f)) in linear.iter().zip(&frame).enumerate() {
        let expected = if in_rect(i) {
            [output.paper_white / SCRGB_NITS; 3]
        } else {
            display_nits(*c, &output).map(|n| n / SCRGB_NITS)
        };
        above += usize::from(c[1] > 1.0);
        for k in 0..3 {
            let err = (f[k] - expected[k]).abs() / expected[k].max(1e-3);
            worst = worst.max(err);
            assert!(
                err < 2e-3,
                "pixel {i} channel {k}: {} vs {}",
                f[k],
                expected[k]
            );
        }
    }
    eprintln!("scRGB: {above} pixels above paper white, worst relative error {worst}");
    assert!(above > 50);
    // Screenshots map paper white to white.
    let shot = p.capture().expect("capture").expect("frame");
    assert_eq!(&shot.rgba[..3], &[255, 255, 255]);
    drop(p);
    assert_clean(&device);
}

#[test]
fn hdr_tone_curves_reach_the_peak_and_keep_middle_grey() {
    let device = Arc::new(device());
    let (mut p, output) = hdr_presenter(&device, HdrOutput::ScRgb);
    for kind in [Tonemapper::Agx, Tonemapper::Aces] {
        p.set_tonemapper(kind);
        let mut scene = scene();
        let dir = capture(&mut p, &mut scene);
        let linear = exr_rgb(dir.path(), "scene_color");
        let frame = exr_rgb(dir.path(), "frame");
        let (mut above, mut brightest, mut worst) = (0, 0.0f32, 0.0f32);
        for (i, (c, f)) in linear.iter().zip(&frame).enumerate() {
            if in_rect(i) {
                continue;
            }
            let expected = hdr_tonemap(kind, *c, &output).map(|n| n / SCRGB_NITS);
            // Above what the SDR curve can show at paper white.
            let sdr = tonemap(kind, *c)[1] * output.paper_white / SCRGB_NITS;
            above += usize::from(f[1] > sdr * 1.5 && f[1] > output.paper_white / SCRGB_NITS);
            brightest = brightest.max(f[1] * SCRGB_NITS);
            for k in 0..3 {
                let err = (f[k] - expected[k]).abs() / expected[k].max(1e-2);
                worst = worst.max(err);
                assert!(
                    err < 3e-3,
                    "{kind:?} pixel {i} channel {k}: {} vs {}",
                    f[k],
                    expected[k]
                );
            }
        }
        eprintln!(
            "{kind:?}: {above} pixels well above the SDR curve, brightest {brightest:.0} nits, worst relative error {worst}"
        );
        assert!(above > 50, "{kind:?}: highlights use the headroom");
        assert!(brightest > 0.8 * output.peak && brightest <= output.peak * 1.001);
    }
    drop(p);
    assert_clean(&device);
}

#[test]
fn hdr10_output_is_pq_encoded_rec2020() {
    let device = Arc::new(device());
    let (mut p, output) = hdr_presenter(&device, HdrOutput::Hdr10);
    let mut scene = scene();
    let dir = capture(&mut p, &mut scene);
    let frame = exr_rgb(dir.path(), "frame");
    let raw = std::fs::read(dir.path().join("hdr_output.bin")).expect("hdr output");
    assert_eq!(raw.len(), (SIZE.0 * SIZE.1 * 4) as usize);
    let mut worst = 0i32;
    for (i, (f, word)) in frame.iter().zip(raw.as_chunks::<4>().0).enumerate() {
        let v = u32::from_le_bytes(*word);
        let got = [v & 1023, (v >> 10) & 1023, (v >> 20) & 1023];
        let nits = f.map(|c| c.max(0.0) * SCRGB_NITS);
        let wide: [f32; 3] = std::array::from_fn(|r| {
            REC709_TO_REC2020[r][0] * nits[0]
                + REC709_TO_REC2020[r][1] * nits[1]
                + REC709_TO_REC2020[r][2] * nits[2]
        });
        for k in 0..3 {
            let expected = (pq_encode(wide[k]) * 1023.0).round() as i32;
            let err = (got[k] as i32 - expected).abs();
            worst = worst.max(err);
            assert!(err <= 1, "pixel {i} channel {k}: {} vs {expected}", got[k]);
        }
        if in_rect(i) {
            // Paper white (200 nits) is PQ 0.58.
            let paper = (pq_encode(output.paper_white) * 1023.0).round() as i32;
            assert!((got[1] as i32 - paper).abs() <= 1, "{} vs {paper}", got[1]);
        }
    }
    eprintln!("HDR10: worst difference {worst} of 1023");
    drop(p);
    assert_clean(&device);
}
