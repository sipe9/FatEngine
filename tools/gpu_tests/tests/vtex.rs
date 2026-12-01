//! Virtual textures (TESTING.md → Virtual texturing, M5.2): with every tile resident, a
//! virtual texture renders like the same image cooked as a regular texture (tile borders,
//! page table lookups, trilinear across levels and the hand-off to the mip tail), on the
//! visibility and forward paths. WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, device, presenter, scene_library, visibility_library};
use fe_asset::material::TextureSlot;
use fe_asset::texture::TextureAsset;
use fe_cook::imported::{TextureSettings, TextureUsage};
use fe_math::{Affine3A, Camera, Quat, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::mesh::{MaterialData, MeshData, PageSourceRef, Submesh, TextureId};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::ScenePath;
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};

const SIZE: (u32, u32) = (192, 128);

/// A texture with detail at every scale: fine checks, thin lines on tile boundaries (seams
/// would show), and smooth color.
fn image(size: u32) -> Vec<u8> {
    let rgba = pattern(size);
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, size, size);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("header");
        writer.write_image_data(&rgba).expect("png");
    }
    bytes
}

fn pattern(size: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let check = ((x / 8 + y / 8) % 2) as f32;
            let line = x % 128 == 0 || y % 128 == 0 || x % 128 == 127 || y % 128 == 127;
            let (fx, fy) = (x as f32 / size as f32, y as f32 / size as f32);
            let r = 0.25 + 0.5 * fx + 0.15 * check;
            let g = 0.3 + 0.4 * (fy * std::f32::consts::TAU).sin().abs() + 0.1 * check;
            let b = if line { 0.95 } else { 0.2 + 0.3 * fy };
            out.extend([r, g, b].map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8));
            out.push(255);
        }
    }
    out
}

fn cook(png: &[u8], virtual_texture: bool) -> TextureAsset {
    let settings = TextureSettings {
        virtual_texture,
        ..TextureSettings::for_usage(TextureUsage::Color)
    };
    let bytes = fe_cook::texture_cook::cook_png(png, settings).expect("cook");
    fe_asset::texture::decode(&bytes).expect("decode")
}

/// A floor quad `extent` metres across in the XZ plane, its texture repeating `repeat` times.
fn floor(material: fe_render::mesh::MaterialId, extent: f32, repeat: f32) -> MeshData {
    let corner = |x: f32, z: f32| SceneVertex {
        position: [x * extent, 0.0, z * extent],
        normal: [0.0, 1.0, 0.0],
        tangent: [1.0, 0.0, 0.0, 1.0],
        uv: [(x + 1.0) * 0.5 * repeat, (z + 1.0) * 0.5 * repeat],
    };
    MeshData {
        name: "floor".into(),
        vertices: vec![
            corner(-1.0, -1.0),
            corner(-1.0, 1.0),
            corner(1.0, 1.0),
            corner(1.0, -1.0),
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 6,
            material,
        }],
        bounds: Sphere::new(Vec3::ZERO, extent * 2f32.sqrt()),
        virtual_geometry: None,
        page_source: None,
    }
}

/// Views: low over the floor (every level from magnified to the tail, grazing angles), and
/// close above it, looking down (mip 0 and 1 across tile edges and a texture edge).
const VIEWS: [(Vec3, Vec3); 2] = [
    (Vec3::new(0.0, 0.6, 3.5), Vec3::new(0.0, 0.0, -2.0)),
    (Vec3::new(1.33, 0.35, 1.3), Vec3::new(1.33, 0.0, 1.33)),
];

/// Renders the floor with `texture` on `path` from each of [`VIEWS`]; with `tiles`, a virtual
/// texture streams its tiles from memory (else it draws its mip tail only). The frames and
/// the virtual tiles resident.
fn render(
    device: &Arc<fe_rhi_d3d12::Device>,
    texture: TextureAsset,
    path: ScenePath,
    tiles: bool,
) -> (Vec<fe_platform::Image>, usize) {
    let mut p: GpuPresenter = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(path).expect("path");
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.light = Vec3::Y;
    let source = fe_io::vgeo_pages::SectionPages::for_texture(&texture).filter(|_| tiles);
    let id: TextureId = match source {
        Some(source) => scene.add_virtual_texture(texture, PageSourceRef(Arc::new(source))),
        None => scene.add_texture(texture),
    };
    let material = scene.add_material(MaterialData {
        specular: 0.0,
        textures: vec![(TextureSlot::BaseColor, id)],
        ..MaterialData::default_material()
    });
    let mesh = scene.add_mesh(floor(material, 4.0, 3.0));
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: Affine3A::from_rotation_translation(Quat::IDENTITY, Vec3::ZERO),
            color: [1.0; 3],
        },
    );
    let mut images = Vec::new();
    for (eye, target) in VIEWS {
        scene.camera = Camera {
            position: eye,
            target,
            near: 0.05,
            far: 50.0,
            ..Camera::default()
        };
        let mut image = None;
        // A few frames: the tables reach the GPU on the first, the HZB settles.
        for _ in 0..3 {
            p.present_scene(&DrawList::default(), Some(&mut scene), SIZE)
                .expect("present");
            image = p.capture().expect("capture");
        }
        images.push(image.expect("frame"));
    }
    let resident = p
        .scene_renderer()
        .expect("scene")
        .virtual_textures()
        .resident();
    drop(p);
    (images, resident)
}

/// Mean and largest per-channel difference (0–255) between two frames.
fn difference(a: &fe_platform::Image, b: &fe_platform::Image) -> (f64, u8) {
    let mut sum = 0u64;
    let mut worst = 0u8;
    let mut count = 0u64;
    for y in 0..a.height {
        for x in 0..a.width {
            let (pa, pb) = (a.pixel(x, y), b.pixel(x, y));
            for c in 0..3 {
                let d = pa[c].abs_diff(pb[c]);
                sum += u64::from(d);
                worst = worst.max(d);
                count += 1;
            }
        }
    }
    (sum as f64 / count as f64, worst)
}

#[test]
fn resident_virtual_textures_render_like_regular_textures() {
    let device = Arc::new(device());
    let png = image(1024);
    let regular = cook(&png, false);
    let virtual_texture = cook(&png, true);
    assert_eq!(
        virtual_texture
            .virtual_texture
            .as_ref()
            .expect("virtual")
            .tail_level,
        3
    );
    for path in [ScenePath::Visibility, ScenePath::Forward] {
        let (expected, none) = render(&device, regular.clone(), path, true);
        assert_eq!(none, 0);
        let (actual, resident) = render(&device, virtual_texture.clone(), path, true);
        // 1024²: 8 x 8 + 4 x 4 + 2 x 2 tiles, all resident.
        assert_eq!(resident, 84, "{path:?}");
        // Control: the mip tail alone (128²) is visibly worse, so the comparison discriminates.
        let (tail_only, _) = render(&device, virtual_texture.clone(), path, false);
        let (tail_mean, _) = difference(&expected[1], &tail_only[1]);
        eprintln!("{path:?}: the tail alone differs by {tail_mean:.3} in the close view");
        assert!(
            tail_mean > 4.0,
            "{path:?}: the tail alone differs by {tail_mean:.3} only"
        );
        for (view, (e, a)) in expected.iter().zip(&actual).enumerate() {
            let covered = (0..e.height)
                .flat_map(|y| (0..e.width).map(move |x| (x, y)))
                .filter(|&(x, y)| e.pixel(x, y)[..3] != [0, 0, 0])
                .count();
            assert!(covered > 1000, "{path:?} view {view}: the floor is in view");
            let (mean, worst) = difference(e, a);
            eprintln!("{path:?} view {view}: mean {mean:.3}, largest {worst}");
            // Up close (fine levels, tile edges) the images match to rounding. At grazing
            // angles virtual textures cap anisotropy at 8:1 (the tile border) where the
            // hardware goes to 16:1, so distant texels filter a little differently.
            let (max_mean, max_worst) = if view == 1 { (0.2, 8) } else { (1.5, 64) };
            assert!(
                mean < max_mean && worst <= max_worst,
                "{path:?} view {view}: mean difference {mean:.3}, largest {worst}"
            );
        }
    }
    assert_clean(&device);
}
