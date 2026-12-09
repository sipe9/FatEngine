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
    scene.sun.direction = Vec3::Y;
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
        images.push(settled_frame(&mut p, &mut scene));
    }
    let resident = vt_stats(&p).resident as usize;
    drop(p);
    (images, resident)
}

fn vt_stats(p: &GpuPresenter) -> fe_render::vtex_stream::VtStats {
    p.scene_renderer()
        .expect("scene")
        .virtual_textures()
        .stats()
}

/// Presents frames until virtual texture streaming has settled for 4 frames in a row (at least
/// 16, so feedback covers every pixel; at most 96); the last frame.
fn settled_frame(p: &mut GpuPresenter, scene: &mut Scene) -> fe_platform::Image {
    let mut image = None;
    let mut settled = 0;
    for frame in 0..96 {
        p.present_scene(&DrawList::default(), Some(scene), SIZE)
            .expect("present");
        image = p.capture().expect("capture");
        settled = if vt_stats(p).settled() {
            settled + 1
        } else {
            0
        };
        if frame >= 16 && settled >= 4 {
            break;
        }
    }
    image.expect("frame")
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
        // 1024²: 8 x 8 + 4 x 4 + 2 x 2 tiles; the views stream in what they sample.
        assert!(
            resident > 4 && resident <= 84,
            "{path:?}: {resident} tiles resident"
        );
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

/// A quad `half` metres from its centre to each edge in the XY plane, facing +Z, its texture
/// once across (v = 0 at the top).
fn wall(material: fe_render::mesh::MaterialId, half: f32) -> MeshData {
    let corner = |x: f32, y: f32| SceneVertex {
        position: [x * half, y * half, 0.0],
        normal: [0.0, 0.0, 1.0],
        tangent: [1.0, 0.0, 0.0, -1.0],
        uv: [(x + 1.0) * 0.5, (1.0 - y) * 0.5],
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
        bounds: Sphere::new(Vec3::ZERO, half * 2f32.sqrt()),
        virtual_geometry: None,
        page_source: None,
    }
}

/// The tiles the material pass should request for `camera` looking at [`wall`] (`half`, the
/// texture `size` texels across): a ray through every pixel centre, the UV gradients from the
/// rays one pixel right and down (as the material pass computes them), and `vt_lod`'s level
/// rule. `jitter` perturbs UVs and levels to bound rounding: the result with `jitter` 0 and the
/// union over jitters.
fn expected_tiles(
    camera: &Camera,
    half: f32,
    size: u32,
    jitter: f32,
) -> (
    std::collections::BTreeSet<u32>,
    std::collections::BTreeSet<u32>,
) {
    use fe_asset::texture::{tail_level, tile_index, tiles_across};
    let (w, h) = SIZE;
    let inverse = camera.view_projection(w as f32 / h as f32).inverse();
    // UV where the ray through (`px`, `py`) meets the wall's plane, and whether it hits the
    // wall itself (the material pass extends the surface's plane for its gradients).
    let uv_at = |px: f32, py: f32| -> Option<(fe_math::Vec2, bool)> {
        let ndc = fe_math::Vec2::new(px / w as f32 * 2.0 - 1.0, 1.0 - py / h as f32 * 2.0);
        let near = inverse.project_point3(Vec3::new(ndc.x, ndc.y, 1.0));
        let far = inverse.project_point3(Vec3::new(ndc.x, ndc.y, 0.5));
        let dir = far - near;
        if dir.z.abs() < 1e-9 {
            return None;
        }
        let t = -near.z / dir.z;
        let p = near + dir * t;
        let uv = fe_math::Vec2::new((p.x / half + 1.0) * 0.5, (1.0 - p.y / half) * 0.5);
        Some((uv, p.x.abs() <= half && p.y.abs() <= half))
    };
    let tail = tail_level(size);
    let mut certain = std::collections::BTreeSet::new();
    let mut possible = std::collections::BTreeSet::new();
    for py in 0..h {
        for px in 0..w {
            let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
            let (Some((uv, true)), Some((ux, _)), Some((uy, _))) =
                (uv_at(cx, cy), uv_at(cx + 1.0, cy), uv_at(cx, cy + 1.0))
            else {
                continue;
            };
            let (dx, dy) = ((ux - uv) * size as f32, (uy - uv) * size as f32);
            let (lx, ly) = (dx.length(), dy.length());
            let (major, minor) = (lx.max(ly), lx.min(ly).max(1e-8));
            let lod = (major / (major / minor).min(8.0)).max(1e-8).log2();
            let mut tiles = Vec::new();
            for (dl, du) in [
                (0.0, 0.0),
                (jitter, jitter),
                (-jitter, -jitter),
                (jitter, -jitter),
                (-jitter, jitter),
            ] {
                let l = lod + dl * 4.0;
                if l >= tail as f32 {
                    tiles.push(None);
                    continue;
                }
                let level = l.max(0.0) as u32;
                let n = tiles_across(size, level);
                let p = (uv + fe_math::Vec2::splat(du)).fract();
                let (tx, ty) = (
                    ((p.x * n as f32) as u32).min(n - 1),
                    ((p.y * n as f32) as u32).min(n - 1),
                );
                tiles.push(Some(tile_index(size, level, tx, ty) as u32));
            }
            if tiles.iter().all(|t| *t == tiles[0])
                && let Some(t) = tiles[0]
            {
                certain.insert(t);
            }
            possible.extend(tiles.into_iter().flatten());
        }
    }
    (certain, possible)
}

#[test]
fn feedback_requests_the_tiles_the_view_samples() {
    let device = Arc::new(device());
    let texture = cook(&image(1024), true);
    let mut p: GpuPresenter = presenter(&device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(ScenePath::Visibility).expect("path");
    let mut scene = Scene::new();
    let tiles = fe_io::vgeo_pages::SectionPages::for_texture(&texture).expect("tiles");
    let id = scene.add_virtual_texture(texture, PageSourceRef(Arc::new(tiles)));
    let material = scene.add_material(MaterialData {
        specular: 0.0,
        textures: vec![(TextureSlot::BaseColor, id)],
        ..MaterialData::default_material()
    });
    let half = 2.0;
    let mesh = scene.add_mesh(wall(material, half));
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    // Head on, filling the view (one level); then tilted, from close to far (several levels).
    let cameras = [
        Camera {
            position: Vec3::new(0.0, 0.0, 1.6),
            target: Vec3::ZERO,
            ..Camera::default()
        },
        Camera {
            position: Vec3::new(-1.7, 0.2, 0.9),
            target: Vec3::new(1.0, 0.0, 0.0),
            near: 0.05,
            ..Camera::default()
        },
    ];
    for (view, camera) in cameras.iter().enumerate() {
        scene.camera = *camera;
        let mut seen = std::collections::BTreeSet::new();
        let mut frames = std::collections::BTreeSet::new();
        // Feedback is read back a few frames late: only frames rendered with this camera count
        // (later than the latest one read so far), for all 16 pattern phases.
        let stale = p
            .scene_renderer()
            .expect("scene")
            .virtual_textures()
            .feedback()
            .frame
            + 3;
        for _ in 0..24 {
            p.present_scene(&DrawList::default(), Some(&mut scene), SIZE)
                .expect("present");
            let renderer = p.scene_renderer().expect("scene");
            let feedback = renderer.virtual_textures().feedback().clone();
            if feedback.frame > stale && frames.insert(feedback.frame) {
                assert_eq!(feedback.dropped, 0);
                assert_eq!(
                    feedback.requested as usize,
                    feedback.tiles.len(),
                    "view {view}: the stamps deduplicate"
                );
                seen.extend(feedback.tiles);
            }
        }
        assert!(
            frames.len() >= 16,
            "view {view}: every pattern phase read back"
        );
        let (certain, possible) = expected_tiles(camera, half, 1024, 0.002);
        let missing: Vec<_> = certain.difference(&seen).collect();
        let extra: Vec<_> = seen.difference(&possible).collect();
        let levels: std::collections::BTreeSet<u32> = seen
            .iter()
            .map(|&t| {
                p.scene_renderer()
                    .expect("scene")
                    .virtual_textures()
                    .locate(t)
                    .expect("a tile")
                    .1
            })
            .collect();
        eprintln!(
            "view {view}: {} tiles requested on levels {levels:?}; expected {} certain, {} possible",
            seen.len(),
            certain.len(),
            possible.len()
        );
        let describe = |set: &std::collections::BTreeSet<u32>| -> Vec<(u32, u32, u32)> {
            let vt = p.scene_renderer().expect("scene").virtual_textures();
            set.iter()
                .map(|&t| {
                    let (_, l, x, y) = vt.locate(t).expect("a tile");
                    (l, x, y)
                })
                .collect()
        };
        eprintln!("  gpu {:?}", describe(&seen));
        eprintln!("  cpu {:?}", describe(&possible));
        assert!(
            missing.is_empty(),
            "view {view}: not requested: {missing:?}"
        );
        assert!(
            extra.is_empty(),
            "view {view}: requested, not sampled: {extra:?}"
        );
        if view == 1 {
            assert!(levels.len() >= 2, "the tilted view samples several levels");
        }
    }
    drop(p);
    assert_clean(&device);
}

/// A floor scene with `texture` (streamed from memory when virtual) and a presenter whose
/// virtual texture cache holds `cache` bytes per format.
fn floor_rig(
    device: &Arc<fe_rhi_d3d12::Device>,
    texture: TextureAsset,
    cache: Option<u64>,
) -> (GpuPresenter, Scene) {
    let mut p: GpuPresenter = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(ScenePath::Visibility).expect("path");
    if let Some(bytes) = cache {
        p.set_vt_cache(bytes);
    }
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.sun.direction = Vec3::Y;
    let id = match fe_io::vgeo_pages::SectionPages::for_texture(&texture) {
        Some(tiles) => scene.add_virtual_texture(texture, PageSourceRef(Arc::new(tiles))),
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
            transform: Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    (p, scene)
}

/// Close views straight down on three parts of the floor (each needs a few fine tiles).
fn close_view(x: f32, z: f32) -> Camera {
    Camera {
        position: Vec3::new(x, 0.35, z - 0.03),
        target: Vec3::new(x, 0.0, z),
        near: 0.05,
        far: 50.0,
        ..Camera::default()
    }
}

#[test]
fn a_small_cache_streams_on_camera_cuts_without_holes() {
    let device = Arc::new(device());
    let png = image(1024);
    let regular = cook(&png, false);
    let virtual_texture = cook(&png, true);
    let views = [
        close_view(1.33, 1.33),
        close_view(-2.0, -1.5),
        close_view(0.5, -2.6),
        close_view(1.33, 1.33),
    ];
    // References: the regular texture, and the virtual one drawn from its tail alone (the
    // coarsest stand-in a frame may show while tiles stream).
    let mut references = Vec::new();
    let mut tails = Vec::new();
    for (texture, out, tail_only) in [
        (regular.clone(), &mut references, false),
        (virtual_texture.clone(), &mut tails, true),
    ] {
        let mut texture = texture;
        if tail_only {
            // Without a tile source the virtual texture draws its tail.
            if let Some(vt) = texture.virtual_texture.as_mut() {
                vt.section = None;
            }
        }
        let (mut p, mut scene) = floor_rig(&device, texture, None);
        for camera in &views {
            scene.camera = *camera;
            out.push(settled_frame(&mut p, &mut scene));
        }
    }
    // The cache: 16 BC7 slots (4 x 4), against the texture's 84 tiles.
    let (mut p, mut scene) = floor_rig(&device, virtual_texture, Some(16 * 18_496 + 1000));
    assert_eq!(
        vt_stats(&p).slots,
        0,
        "atlases are made with the first texture"
    );
    let mut cut_frames = Vec::new();
    for (view, camera) in views.iter().enumerate() {
        scene.camera = *camera;
        let (tail_mean, _) = difference(&references[view], &tails[view]);
        let mut converged = None;
        for frame in 0..64 {
            p.present_scene(&DrawList::default(), Some(&mut scene), SIZE)
                .expect("present");
            let image = p.capture().expect("capture").expect("frame");
            let stats = vt_stats(&p);
            assert!(stats.resident <= stats.slots, "{stats:?}");
            assert_eq!(stats.failures, 0);
            // No holes or wrong tiles: while streaming, a frame is never further from the
            // reference than the coarsest stand-in.
            let (mean, _) = difference(&references[view], &image);
            assert!(
                mean <= tail_mean + 0.5,
                "view {view} frame {frame}: mean difference {mean:.3}, the tail's {tail_mean:.3}"
            );
            if converged.is_none() && mean < 0.2 && stats.settled() {
                converged = Some(frame);
            }
            if converged.is_some_and(|c| frame >= c + 3) {
                break;
            }
        }
        let converged = converged.unwrap_or_else(|| panic!("view {view} did not converge"));
        cut_frames.push(converged);
        let (mean, worst) = difference(
            &references[view],
            &p.capture().expect("capture").expect("frame"),
        );
        assert!(
            mean < 0.2 && worst <= 8,
            "view {view}: mean {mean:.3}, largest {worst}"
        );
    }
    let stats = vt_stats(&p);
    eprintln!("converged after {cut_frames:?} frames; {stats:?}");
    assert_eq!(stats.slots, 16);
    assert!(
        stats.evictions > 0,
        "the views do not fit the cache together"
    );
    // Back on the first view: its tiles were evicted and stream again.
    assert!(stats.loads > u64::from(stats.slots), "{stats:?}");
    drop(p);
    assert_clean(&device);
}

/// A gray pattern (an occlusion map): rings, so a misplaced tile would show.
fn gray_image(size: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 - size as f32 * 0.3, y as f32 - size as f32 * 0.6);
            let v = 0.55 + 0.45 * ((fx * fx + fy * fy).sqrt() * 0.05).sin();
            let g = (v.clamp(0.0, 1.0) * 255.0) as u8;
            rgba.extend([g, g, g, 255]);
        }
    }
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

fn cook_linear(png: &[u8], virtual_texture: bool) -> TextureAsset {
    let settings = TextureSettings {
        virtual_texture,
        ..TextureSettings::for_usage(TextureUsage::Linear)
    };
    let bytes = fe_cook::texture_cook::cook_png(png, settings).expect("cook");
    fe_asset::texture::decode(&bytes).expect("decode")
}

/// The floor with a base color and an occlusion map: regular textures, or virtual ones added
/// as a stack (`stack`) or each alone, tiles from memory (or none: tails only).
fn layered_rig(
    device: &Arc<fe_rhi_d3d12::Device>,
    color: TextureAsset,
    occlusion: TextureAsset,
    cache: Option<u64>,
    stack: bool,
) -> (GpuPresenter, Scene) {
    let mut p: GpuPresenter = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(ScenePath::Visibility).expect("path");
    if let Some(bytes) = cache {
        p.set_vt_cache(bytes);
    }
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.sun.direction = Vec3::Y;
    let source = |t: &TextureAsset| {
        fe_io::vgeo_pages::SectionPages::for_texture(t).map(|s| PageSourceRef(Arc::new(s)))
    };
    let ids: Vec<TextureId> = match (source(&color), source(&occlusion)) {
        (Some(a), Some(b)) if stack => scene.add_virtual_stack(vec![(color, a), (occlusion, b)]),
        (a, b) => vec![
            match a {
                Some(a) => scene.add_virtual_texture(color, a),
                None => scene.add_texture(color),
            },
            match b {
                Some(b) => scene.add_virtual_texture(occlusion, b),
                None => scene.add_texture(occlusion),
            },
        ],
    };
    let material = scene.add_material(MaterialData {
        specular: 0.0,
        textures: vec![
            (TextureSlot::BaseColor, ids[0]),
            (TextureSlot::Occlusion, ids[1]),
        ],
        ..MaterialData::default_material()
    });
    let mesh = scene.add_mesh(floor(material, 4.0, 3.0));
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    (p, scene)
}

#[test]
fn stacks_stream_their_layers_together() {
    let device = Arc::new(device());
    let (color_png, gray_png) = (image(1024), gray_image(1024));
    let views = [
        close_view(1.33, 1.33),
        close_view(-2.0, -1.5),
        close_view(0.5, -2.6),
        close_view(1.33, 1.33),
    ];
    let tails_only = |t: TextureAsset| {
        let mut t = t;
        if let Some(vt) = t.virtual_texture.as_mut() {
            vt.section = None;
        }
        t
    };
    let mut references = Vec::new();
    let mut tails = Vec::new();
    for (color, occlusion, out) in [
        (
            cook(&color_png, false),
            cook_linear(&gray_png, false),
            &mut references,
        ),
        (
            tails_only(cook(&color_png, true)),
            tails_only(cook_linear(&gray_png, true)),
            &mut tails,
        ),
    ] {
        let (mut p, mut scene) = layered_rig(&device, color, occlusion, None, false);
        for camera in &views {
            scene.camera = *camera;
            out.push(settled_frame(&mut p, &mut scene));
        }
    }
    let occlusion = cook_linear(&gray_png, true);
    assert_eq!(occlusion.format, fe_asset::texture::PixelFormat::Bc4);
    let (mut p, mut scene) = layered_rig(
        &device,
        cook(&color_png, true),
        occlusion,
        Some(16 * 18_496 + 1000),
        true,
    );
    for (view, camera) in views.iter().enumerate() {
        scene.camera = *camera;
        let (tail_mean, _) = difference(&references[view], &tails[view]);
        let mut converged = None;
        for frame in 0..64 {
            p.present_scene(&DrawList::default(), Some(&mut scene), SIZE)
                .expect("present");
            let image = p.capture().expect("capture").expect("frame");
            let renderer = p.scene_renderer().expect("scene");
            let feedback = renderer.virtual_textures().feedback();
            // One tile id space for both layers.
            assert!(
                feedback.tiles.iter().all(|&t| t < 84),
                "{:?}",
                feedback.tiles
            );
            let (mean, _) = difference(&references[view], &image);
            assert!(
                mean <= tail_mean + 0.5,
                "view {view} frame {frame}: mean difference {mean:.3}, the tails' {tail_mean:.3}"
            );
            if converged.is_none() && mean < 0.2 && vt_stats(&p).settled() {
                converged = Some(frame);
            }
            if converged.is_some_and(|c| frame >= c + 3) {
                break;
            }
        }
        assert!(converged.is_some(), "view {view} did not converge");
    }
    let stats = vt_stats(&p);
    eprintln!("stacked: {stats:?}");
    assert_eq!(stats.tiles, 84, "the stack's tiles count once");
    assert_eq!(stats.slots, 16);
    assert!(stats.evictions > 0);
    drop(p);
    assert_clean(&device);
}

/// Share of the frame's pixels the residency view paints green (resident) and dark red (only
/// the tail), among pixels that are not background.
fn residency_shares(image: &fe_platform::Image) -> (f64, f64) {
    let (mut green, mut tail, mut covered) = (0u32, 0u32, 0u32);
    for y in 0..image.height {
        for x in 0..image.width {
            let [r, g, b, _] = image.pixel(x, y);
            if [r, g, b] == [0, 0, 0] {
                continue;
            }
            covered += 1;
            // The frame is sRGB: green (0.2, 0.85, 0.3) is about (124, 238, 149), the tail's
            // dark red (0.45, 0.08, 0.08) about (177, 79, 79).
            if g > r + 40 && g > b + 40 {
                green += 1;
            } else if r > g + 60 && r > b + 60 && r < 210 && g < 120 {
                tail += 1;
            }
        }
    }
    let covered = f64::from(covered.max(1));
    (f64::from(green) / covered, f64::from(tail) / covered)
}

#[test]
fn the_residency_view_shows_stand_ins_until_tiles_stream_in() {
    let device = Arc::new(device());
    let (mut p, mut scene) = floor_rig(&device, cook(&image(1024), true), None);
    p.set_debug_view(fe_render::scene_gpu::DebugView::VtResidency);
    scene.camera = close_view(1.33, 1.33);
    p.present_scene(&DrawList::default(), Some(&mut scene), SIZE)
        .expect("present");
    let first = p.capture().expect("capture").expect("frame");
    let (green, tail) = residency_shares(&first);
    // Nothing has streamed yet: the tail stands in everywhere.
    assert!(
        tail > 0.9 && green < 0.05,
        "first frame: green {green:.2}, tail {tail:.2}"
    );
    let settled = settled_frame(&mut p, &mut scene);
    let (green, tail) = residency_shares(&settled);
    assert!(
        green > 0.95 && tail < 0.01,
        "settled: green {green:.2}, tail {tail:.2}"
    );
    drop(p);
    assert_clean(&device);
}

/// `Engine/Shaders/Compose` compiled from source.
fn compose_library() -> fe_asset::shader::ShaderLibrary {
    common::shader_library(
        "Engine/Shaders/Compose.hlsl",
        "Compose",
        &[(
            "compose",
            fe_shader::Stage::Compute,
            fe_asset::shader::ShaderStage::Compute,
        )],
    )
}

/// A compose program of one source: base color `tint` times texture slot 0, rough, dielectric.
fn tinted(tint: [f32; 4], texture: TextureId) -> fe_render::mesh::ComposeProgramData {
    let slot = fe_material::Image {
        width: 1,
        height: 1,
        texels: vec![[1.0; 4]],
    };
    let stack = fe_material::Stack {
        base: fe_material::Source::TextureSet {
            factors: fe_material::Factors {
                base_color: tint,
                metallic: 0.0,
                roughness: 1.0,
                emissive: [0.0; 3],
                height: 0.0,
            },
            textures: fe_material::SetTextures {
                base_color: Some(&slot),
                ..fe_material::SetTextures::default()
            },
            transform: fe_material::Transform::IDENTITY,
            hex: None,
        },
        layers: Vec::new(),
    };
    let program = stack.program();
    assert_eq!(program.textures.len(), 1);
    fe_render::mesh::ComposeProgramData {
        words: program.words,
        textures: vec![(texture, fe_asset::material::ComposeRead::Rgba)],
    }
}

/// The floor of [`render`] with `texture` (regular, 1024²) under base color factor `tint`, or,
/// with `composed`, under a composed stack of `tinted(tint)` over it: the presenter, the scene
/// and the stack.
fn compose_rig(
    device: &Arc<fe_rhi_d3d12::Device>,
    texture: TextureAsset,
    tint: [f32; 4],
    path: ScenePath,
    composed: bool,
) -> (GpuPresenter, Scene, Option<fe_render::scene::ComposedStack>) {
    let mut p: GpuPresenter = presenter(device, PresentTarget::Offscreen, SIZE);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    assert!(p.enable_compose(&compose_library()).expect("compose"));
    assert!(!p.enable_compose(&compose_library()).expect("unchanged"));
    p.set_scene_path(path).expect("path");
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.sun.direction = Vec3::Y;
    let id = scene.add_texture(texture);
    let (material, stack) = if composed {
        let stack = scene.add_composed_stack(1024, tinted(tint, id));
        (
            MaterialData {
                specular: 0.0,
                textures: stack.textures(),
                ..MaterialData::default_material()
            },
            Some(stack),
        )
    } else {
        (
            MaterialData {
                base_color: tint,
                specular: 0.0,
                textures: vec![(TextureSlot::BaseColor, id)],
                ..MaterialData::default_material()
            },
            None,
        )
    };
    let material = scene.add_material(material);
    let mesh = scene.add_mesh(floor(material, 4.0, 3.0));
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: Affine3A::from_rotation_translation(Quat::IDENTITY, Vec3::ZERO),
            color: [1.0; 3],
        },
    );
    (p, scene, stack)
}

/// Frames of [`VIEWS`] once streaming settles.
fn view_frames(p: &mut GpuPresenter, scene: &mut Scene) -> Vec<fe_platform::Image> {
    VIEWS
        .iter()
        .map(|&(eye, target)| {
            scene.camera = Camera {
                position: eye,
                target,
                near: 0.05,
                far: 50.0,
                ..Camera::default()
            };
            settled_frame(p, scene)
        })
        .collect()
}

/// Composed tiles match their reference (as [`resident_virtual_textures_render_like_regular_textures`]
/// does: anisotropy differs at grazing angles).
fn assert_matches(what: &str, expected: &[fe_platform::Image], actual: &[fe_platform::Image]) {
    for (view, (e, a)) in expected.iter().zip(actual).enumerate() {
        let (mean, worst) = difference(e, a);
        eprintln!("{what} view {view}: mean {mean:.3}, largest {worst}");
        let (max_mean, max_worst) = if view == 1 { (0.2, 8) } else { (1.5, 64) };
        assert!(
            mean < max_mean && worst <= max_worst,
            "{what} view {view}: mean difference {mean:.3}, largest {worst}"
        );
    }
}

#[test]
fn composed_stacks_compose_their_tiles_and_recompose_after_edits() {
    let device = Arc::new(device());
    let texture = cook(&image(1024), false);
    let white = [1.0; 4];
    let half = [0.5, 0.5, 0.5, 1.0];
    for path in [ScenePath::Visibility, ScenePath::Forward] {
        // The program reads the texture at the mip matching each level, so a stack of the
        // texture alone renders as the texture does.
        let (mut p, mut scene, _) = compose_rig(&device, texture.clone(), white, path, false);
        let expected = view_frames(&mut p, &mut scene);
        drop(p);
        let (mut p, mut scene, stack) = compose_rig(&device, texture.clone(), white, path, true);
        let actual = view_frames(&mut p, &mut scene);
        let stats = vt_stats(&p);
        eprintln!("{path:?} composed: {stats:?}");
        // 1024²: 84 tiles; its own pool of 225 slots (32 MiB of RGBA16F tiles).
        assert_eq!((stats.tiles, stats.slots), (84, 225));
        assert!(stats.resident > 4 && stats.composes >= u64::from(stats.resident));
        assert_eq!(stats.loads, 0, "composed tiles are not read");
        assert_matches(&format!("{path:?}"), &expected, &actual);
        if path == ScenePath::Forward {
            drop(p);
            continue;
        }
        // A live edit: resident tiles go stale, the views recompose what they see in place.
        let composes = stats.composes;
        scene.set_compose_program(stack.expect("composed").id, tinted(half, TextureId(0)));
        let edited = view_frames(&mut p, &mut scene);
        let stats = vt_stats(&p);
        eprintln!("edited: {stats:?}");
        assert!(stats.composes > composes);
        drop(p);
        let (mut p, mut scene, _) = compose_rig(&device, texture.clone(), half, path, false);
        let expected = view_frames(&mut p, &mut scene);
        drop(p);
        assert_matches("edited", &expected, &edited);
        let (dark, _) = difference(&actual[1], &edited[1]);
        assert!(dark > 4.0, "the edit shows: {dark:.3}");
    }
    assert_clean(&device);
}
