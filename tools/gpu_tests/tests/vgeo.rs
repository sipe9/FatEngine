//! Virtual geometry on the GPU (TESTING.md → Virtual geometry, M4.3): a sphere cooked with
//! `fe_vgeo_build` is drawn through the visibility buffer path with GPU LOD selection.
//! - The clusters the GPU selects equal the CPU reference cut (`VirtualGeometry::select_flat`
//!   in each instance's mesh space, plus the same frustum test) for several instances, scales
//!   and thresholds.
//! - The rendered cut looks like the full-resolution mesh drawn by the forward path.
//! - The LOD-level debug view shows finer levels near the camera than far from it.
//! - Streaming (M4.6): pages stream in from a cold start with the root clusters standing in and
//!   no holes in any frame; a small pool evicts and streams pages again.
//!
//! Every page streams (from memory here); the rig waits for streaming to settle.
//!
//! WARP, validation on.

#![cfg(windows)]

mod common;

use std::collections::BTreeSet;
use std::f32::consts::{PI, TAU};
use std::sync::Arc;

use common::{assert_clean, device, presenter, scene_library, visibility_library};
use fe_asset::vgeo::{LodView, VirtualGeometry, projected_error};
use fe_math::{Affine3A, Camera, Frustum, Quat, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::mesh::{MaterialId, MeshData, MeshId, Submesh};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::{DebugView, ScenePath};
use fe_render::types::{SceneVertex, VGEO_CLUSTER};
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;

const SIZE: (u32, u32) = (320, 180);

/// A UV sphere (radius 1, `rings` × `segments` quads) with normals, tangents and UVs, and its
/// cooked virtual geometry.
fn sphere_mesh(rings: u32, segments: u32) -> MeshData {
    let mut vertices = Vec::new();
    for i in 0..=rings {
        for j in 0..=segments {
            // Computed naively: the seam column (φ = 2π) and the bottom pole (θ = π) are not
            // bit-identical to their twins in f32. The cook's grid snapping welds them.
            let theta = PI * i as f32 / rings as f32;
            let phi = TAU * j as f32 / segments as f32;
            let p = [
                theta.sin() * phi.cos(),
                theta.cos(),
                theta.sin() * phi.sin(),
            ];
            vertices.push(SceneVertex {
                position: p,
                normal: p,
                tangent: [-phi.sin(), 0.0, phi.cos(), 1.0],
                uv: [j as f32 / segments as f32, i as f32 / rings as f32],
            });
        }
    }
    let v = |i: u32, j: u32| i * (segments + 1) + j;
    let mut indices = Vec::new();
    for i in 0..rings {
        for j in 0..segments {
            // Counter-clockwise seen from outside; the pole rows are one point, so their quads
            // are single triangles (no zero-area ones).
            if i != 0 {
                indices.extend([v(i, j), v(i, j + 1), v(i + 1, j + 1)]);
            }
            if i + 1 != rings {
                indices.extend([v(i, j), v(i + 1, j + 1), v(i + 1, j)]);
            }
        }
    }
    let positions: Vec<[f32; 3]> = vertices.iter().map(|v| v.position).collect();
    let normals: Vec<[f32; 3]> = vertices.iter().map(|v| v.normal).collect();
    let tangents: Vec<[f32; 4]> = vertices.iter().map(|v| v.tangent).collect();
    let uvs: Vec<[f32; 2]> = vertices.iter().map(|v| v.uv).collect();
    let materials = vec![0u32; indices.len() / 3];
    let cooked = fe_vgeo_build::cook::cook(
        &fe_vgeo_build::cook::SourceMesh {
            positions: &positions,
            normals: &normals,
            tangents: Some(&tangents),
            uv0: Some(&uvs),
            indices: &indices,
            materials: &materials,
        },
        &fe_vgeo_build::cook::CookSettings::default(),
    )
    .expect("cook");
    let index_count = indices.len() as u32;
    MeshData {
        name: "vgeo sphere".into(),
        vertices,
        // The full-resolution mesh: what the forward path draws, the reference.
        indices,
        submeshes: vec![Submesh {
            first_index: 0,
            index_count,
            material: MaterialId::DEFAULT,
        }],
        bounds: Sphere::new(Vec3::ZERO, 1.0),
        virtual_geometry: Some(Arc::new(cooked.vgeo)),
        page_source: None,
    }
}

/// Instances of the sphere: near, mid, far and scaled, plus one off screen.
fn instances(mesh: MeshId) -> Vec<(u64, InstanceDesc)> {
    let at = |x: f32, z: f32, scale: f32| InstanceDesc {
        mesh,
        transform: Affine3A::from_scale_rotation_translation(
            Vec3::splat(scale),
            Quat::from_rotation_y(x * 0.3),
            Vec3::new(x, 0.0, z),
        ),
        color: [0.8, 0.8, 0.8],
    };
    vec![
        (1, at(-1.2, 1.5, 1.0)),
        (2, at(1.6, -6.0, 1.0)),
        (3, at(-6.0, -40.0, 4.0)),
        (4, at(14.0, -120.0, 2.0)),
        (5, at(0.0, 50.0, 1.0)), // behind the camera
    ]
}

fn camera() -> Camera {
    Camera {
        position: Vec3::new(0.0, 0.6, 4.5),
        target: Vec3::new(0.0, 0.0, -10.0),
        far: 400.0,
        ..Camera::default()
    }
}

struct Rig {
    presenter: GpuPresenter,
    scene: Scene,
    instances: Vec<(u64, InstanceDesc)>,
    vgeo: Arc<VirtualGeometry>,
}

fn rig(device: &Arc<Device>, path: ScenePath) -> Rig {
    let mut presenter = presenter(device, PresentTarget::Offscreen, SIZE);
    presenter.enable_scene(&scene_library()).expect("scene");
    presenter
        .enable_visibility(&visibility_library())
        .expect("visibility");
    presenter.set_scene_path(path).expect("path");
    presenter.capture_scene_clusters(1 << 16).expect("capture");
    let mut scene = Scene::new();
    scene.background = [0.1, 0.1, 0.12];
    scene.camera = camera();
    let data = sphere_mesh(96, 192);
    let vgeo = Arc::clone(data.virtual_geometry.as_ref().expect("vgeo"));
    let mesh = scene.add_mesh(data);
    let instances = instances(mesh);
    for (key, desc) in &instances {
        scene.set(*key, desc);
    }
    Rig {
        presenter,
        scene,
        instances,
        vgeo,
    }
}

/// Presents frames until streaming has settled for a few frames (at most 64), so the last
/// frames' readbacks show the settled cut; the image.
fn frames(rig: &mut Rig) -> fe_platform::Image {
    let list = DrawList::default();
    let mut image = None;
    let mut settled = 0;
    for _ in 0..64 {
        rig.presenter
            .present_scene(&list, Some(&mut rig.scene), SIZE)
            .expect("present");
        image = rig.presenter.capture().expect("capture");
        settled = if streaming(rig).settled() {
            settled + 1
        } else {
            0
        };
        if settled >= 4 {
            break;
        }
    }
    image.expect("frame")
}

fn streaming(rig: &Rig) -> fe_render::vgeo_stream::StreamStats {
    rig.presenter.scene_renderer().expect("scene").streaming()
}

/// Background pixels surrounded by drawn ones (the background is the corner pixel's colour).
fn pinholes(image: &fe_platform::Image) -> Vec<(i32, i32)> {
    let bg = image.pixel(5, 5);
    let is_bg = |x: i32, y: i32| {
        x < 0
            || y < 0
            || x >= SIZE.0 as i32
            || y >= SIZE.1 as i32
            || image.pixel(x as u32, y as u32) == bg
    };
    let mut holes = Vec::new();
    for y in 0..SIZE.1 as i32 {
        for x in 0..SIZE.0 as i32 {
            if is_bg(x, y)
                && !is_bg(x - 1, y)
                && !is_bg(x + 1, y)
                && !is_bg(x, y - 1)
                && !is_bg(x, y + 1)
            {
                holes.push((x, y));
            }
        }
    }
    holes
}

/// Pixels that are not the background (the corner pixel's colour).
fn covered(image: &fe_platform::Image) -> usize {
    let bg = image.pixel(5, 5);
    image
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[..3] != bg[..3])
        .count()
}

/// The clusters the CPU reference selects, as `(instance key, cluster)`, and the ones too close
/// to the threshold to tell (float rounding may decide them either way).
/// `(instance key, cluster)` pairs.
type Selection = BTreeSet<(u64, u32)>;

fn cpu_selection(rig: &Rig, tau: f32) -> (Selection, Selection) {
    let camera = rig.scene.camera;
    let aspect = SIZE.0 as f32 / SIZE.1 as f32;
    let frustum = Frustum::from_view_projection(&camera.view_projection(aspect));
    let pixels_per_unit = SIZE.1 as f32 / (2.0 * (camera.fov_y * 0.5).tan());
    let mut selected = BTreeSet::new();
    let mut ambiguous = BTreeSet::new();
    for (key, desc) in &rig.instances {
        let scale = desc.transform.matrix3.x_axis.length();
        let to_mesh = desc.transform.inverse();
        let view = LodView {
            position: to_mesh.transform_point3(camera.position).to_array(),
            projection_scale: pixels_per_unit,
        };
        let instance_bounds = Sphere::new(desc.transform.translation.into(), scale);
        if !frustum.intersects_sphere(&instance_bounds) {
            continue;
        }
        for c in rig.vgeo.select_flat(&view, tau) {
            let cluster = &rig.vgeo.clusters[c as usize];
            let b = cluster.bounds;
            let center = desc.transform.transform_point3(Vec3::new(b[0], b[1], b[2]));
            if frustum.intersects_sphere(&Sphere::new(center, b[3] * scale)) {
                selected.insert((*key, c));
            }
        }
        for (c, cluster) in rig.vgeo.clusters.iter().enumerate() {
            let near = |e: f32| e.is_finite() && (e - tau).abs() <= tau.max(1e-3) * 1e-3;
            if near(projected_error(&cluster.lod, &view))
                || near(projected_error(&cluster.parent_lod, &view))
            {
                ambiguous.insert((*key, c as u32));
            }
        }
    }
    (selected, ambiguous)
}

/// The GPU's selection of the last complete frame, as `(instance key, cluster)`.
fn gpu_selection(rig: &Rig) -> BTreeSet<(u64, u32)> {
    let renderer = rig.presenter.scene_renderer().expect("scene");
    // The scene's slots follow insertion: slot k holds the (k+1)-th instance set.
    let key_of = |slot: u32| rig.instances[slot as usize].0;
    let mut best = BTreeSet::new();
    for slot in 0..4 {
        let set: BTreeSet<(u64, u32)> = renderer
            .visible_clusters(slot)
            .iter()
            .filter(|v| v.chunk & VGEO_CLUSTER != 0)
            .map(|v| (key_of(v.instance), v.chunk & !VGEO_CLUSTER))
            .collect();
        if set.len() > best.len() {
            best = set;
        }
    }
    best
}

#[test]
fn gpu_lod_selection_matches_the_cpu_reference() {
    let device = Arc::new(device());
    let mut rig = rig(&device, ScenePath::Visibility);
    // The CPU reference is frustum and LOD only.
    rig.presenter.set_occlusion(false);
    for tau in [0.5, 1.0, 4.0, 32.0, f32::INFINITY] {
        rig.presenter.set_lod_threshold(tau);
        frames(&mut rig);
        let gpu = gpu_selection(&rig);
        let (cpu, ambiguous) = cpu_selection(&rig, tau);
        let only_gpu: Vec<_> = gpu
            .difference(&cpu)
            .filter(|k| !ambiguous.contains(k))
            .collect();
        let only_cpu: Vec<_> = cpu
            .difference(&gpu)
            .filter(|k| !ambiguous.contains(k))
            .collect();
        if std::env::var("FE_VGEO_DEBUG").is_ok() {
            let camera = rig.scene.camera;
            let ppu = SIZE.1 as f32 / (2.0 * (camera.fov_y * 0.5).tan());
            for &&(key, c) in only_gpu.iter().chain(&only_cpu).take(4) {
                let desc = &rig
                    .instances
                    .iter()
                    .find(|(k, _)| *k == key)
                    .expect("key")
                    .1;
                let scale = desc.transform.matrix3.x_axis.length();
                let view = LodView {
                    position: desc
                        .transform
                        .inverse()
                        .transform_point3(camera.position)
                        .to_array(),
                    projection_scale: ppu,
                };
                let cl = &rig.vgeo.clusters[c as usize];
                eprintln!(
                    "τ {tau} key {key} cluster {c} level {} own {} parent {} scale {scale}",
                    cl.level,
                    projected_error(&cl.lod, &view),
                    projected_error(&cl.parent_lod, &view)
                );
            }
        }
        assert!(
            only_gpu.is_empty() && only_cpu.is_empty(),
            "τ {tau}: {} selected by the GPU only {only_gpu:?}, {} by the CPU only {only_cpu:?} \
             (of {} CPU-selected)",
            only_gpu.len(),
            only_cpu.len(),
            cpu.len()
        );
        assert!(!cpu.is_empty(), "τ {tau}: something is drawn");
        assert!(
            !gpu.iter().any(|(key, _)| *key == 5),
            "the instance behind the camera is culled"
        );
        if tau.is_infinite() {
            let roots = rig
                .vgeo
                .clusters
                .iter()
                .filter(|c| c.group == u32::MAX)
                .count();
            let visible: BTreeSet<u64> = gpu.iter().map(|(k, _)| *k).collect();
            assert!(gpu.len() <= roots * visible.len(), "τ ∞ draws roots only");
        }
    }
    drop(rig);
    assert_clean(&device);
}

#[test]
fn the_lod_cut_looks_like_the_full_mesh() {
    let device = Arc::new(device());
    let reference = frames(&mut rig(&device, ScenePath::Forward));
    let mut vis_rig = rig(&device, ScenePath::Visibility);
    vis_rig.presenter.set_lod_threshold(0.5);
    let vis = frames(&mut vis_rig);
    let selected = gpu_selection(&vis_rig).len();
    let source_clusters = vis_rig
        .vgeo
        .clusters
        .iter()
        .filter(|c| c.level == 0)
        .count();
    if let Ok(dir) = std::env::var("FE_TEST_DUMP_DIR") {
        let dir = std::path::Path::new(&dir);
        reference
            .save_png(&dir.join("vgeo-forward.png"))
            .expect("dump");
        vis.save_png(&dir.join("vgeo-visibility.png"))
            .expect("dump");
        vis_rig.presenter.set_debug_view(DebugView::Triangles);
        frames(&mut vis_rig)
            .save_png(&dir.join("vgeo-triangles.png"))
            .expect("dump");
        vis_rig.presenter.set_debug_view(DebugView::Off);
    }
    let mut differing = 0usize;
    for (a, b) in reference
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(vis.rgba.as_chunks::<4>().0)
    {
        let d = (0..3).map(|k| a[k].abs_diff(b[k])).max().unwrap_or(0);
        differing += usize::from(d > 12);
    }
    let pixels = SIZE.0 as usize * SIZE.1 as usize;
    assert!(
        differing * 100 <= pixels,
        "{differing} of {pixels} pixels differ by more than 12"
    );
    // Far instances draw coarse clusters: far fewer than every source cluster of each.
    assert!(
        selected < source_clusters * 4 / 2,
        "{selected} clusters drawn for 4 visible instances of {source_clusters} source clusters"
    );
    drop(vis_rig);
    assert_clean(&device);
}

/// The DAG level a level-view pixel shows: the nearest colour of Visibility.hlsl's
/// `level_color` palette by hue (shading scales the colour).
fn level_at(image: &fe_platform::Image, (x, y): (u32, u32)) -> usize {
    const PALETTE: [[f32; 3]; 8] = [
        [0.9, 0.2, 0.2],
        [0.95, 0.6, 0.15],
        [0.9, 0.9, 0.2],
        [0.3, 0.85, 0.3],
        [0.2, 0.8, 0.85],
        [0.25, 0.4, 0.95],
        [0.65, 0.3, 0.9],
        [0.9, 0.9, 0.9],
    ];
    let [r, g, b, _] = image.pixel(x, y);
    let c = [f32::from(r), f32::from(g), f32::from(b)];
    let max = c.iter().copied().fold(1.0, f32::max);
    let c = c.map(|v| v / max);
    let distance = |k: usize| {
        let m = PALETTE[k].iter().copied().fold(0.0, f32::max);
        (0..3)
            .map(|a| (PALETTE[k][a] / m - c[a]).powi(2))
            .sum::<f32>()
    };
    (0..PALETTE.len())
        .min_by(|&i, &j| distance(i).total_cmp(&distance(j)))
        .unwrap_or(0)
}

#[test]
fn the_level_view_shows_coarser_levels_far_away() {
    let device = Arc::new(device());
    let mut rig = rig(&device, ScenePath::Visibility);
    rig.presenter.set_debug_view(DebugView::Levels);
    let image = frames(&mut rig);
    if let Ok(dir) = std::env::var("FE_TEST_DUMP_DIR") {
        image
            .save_png(&std::path::Path::new(&dir).join("vgeo-levels.png"))
            .expect("dump");
    }
    // Project the near and the far instance's centres.
    let camera = rig.scene.camera;
    let vp = camera.view_projection(SIZE.0 as f32 / SIZE.1 as f32);
    let pixel = |p: Vec3| {
        let c = vp * p.extend(1.0);
        let ndc = c.truncate() / c.w;
        (
            ((ndc.x * 0.5 + 0.5) * SIZE.0 as f32) as u32,
            ((0.5 - ndc.y * 0.5) * SIZE.1 as f32) as u32,
        )
    };
    let near_pixel = pixel(rig.instances[0].1.transform.translation.into());
    let near = level_at(&image, near_pixel);
    let mid = level_at(
        &image,
        pixel(rig.instances[1].1.transform.translation.into()),
    );
    assert!(
        near < mid,
        "the near sphere draws a finer level ({near}) than the farther one ({mid})"
    );
    // A tighter threshold refines the near sphere.
    rig.presenter.set_lod_threshold(0.05);
    let finer = level_at(&frames(&mut rig), near_pixel);
    assert!(
        finer < near,
        "τ 0.05 px: level {finer}, τ 1 px: level {near}"
    );
    drop(rig);
    assert_clean(&device);
}

/// No pinholes: no background pixel is surrounded by drawn ones, at any threshold (cuts that
/// mix levels meet exactly, and the naive seam is welded).
#[test]
fn lod_cuts_have_no_pinholes() {
    let device = Arc::new(device());
    let mut rig = rig(&device, ScenePath::Visibility);
    rig.presenter.set_debug_view(DebugView::Triangles);
    for tau in [0.0f32, 0.25, 0.5, 1.0, 2.0, 8.0] {
        rig.presenter.set_lod_threshold(tau);
        let holes = pinholes(&frames(&mut rig));
        assert!(holes.is_empty(), "τ {tau}: pinholes at {holes:?}");
    }
    drop(rig);
    assert_clean(&device);
}

/// A field of virtual spheres and built-in meshes, from a few metres to far away, for the
/// software raster tests (replaces the default instances).
fn raster_field(rig: &mut Rig) {
    for (key, _) in rig.instances.clone() {
        rig.scene.remove(key);
    }
    let sphere = rig.instances[0].1.mesh;
    let builtins = [
        fe_render::mesh::BuiltinMesh::Cube.id(),
        fe_render::mesh::BuiltinMesh::Sphere.id(),
    ];
    let mut instances = Vec::new();
    let mut key = 100u64;
    for row in 0..8 {
        for x in -5..=5 {
            let mesh = match (x + row) % 4 {
                0 => builtins[0],
                1 => builtins[1],
                _ => sphere,
            };
            let z = -2.0 - row as f32 * row as f32 * 3.0;
            let desc = InstanceDesc {
                mesh,
                transform: Affine3A::from_scale_rotation_translation(
                    Vec3::splat(0.6 + row as f32 * 0.2),
                    Quat::from_rotation_y(x as f32 * 0.7 + row as f32),
                    Vec3::new(
                        x as f32 * (1.5 + row as f32),
                        (row % 3) as f32 * 0.5 - 0.5,
                        z,
                    ),
                ),
                color: [0.7, 0.75, 0.8],
            };
            rig.scene.set(key, &desc);
            instances.push((key, desc));
            key += 1;
        }
    }
    rig.instances = instances;
}

/// The latest complete frame's clusters per rasterizer, `(hardware, software)`.
fn raster_split(rig: &Rig) -> (u32, u32) {
    let renderer = rig.presenter.scene_renderer().expect("scene");
    (0..4)
        .map(|slot| renderer.raster_split(slot))
        .max_by_key(|(h, s)| h + s)
        .unwrap_or((0, 0))
}

/// Raster parity: the same clusters drawn by the software rasterizer (every cluster up to the
/// largest threshold) and by the hardware one (software raster off) cover the same pixels with
/// the same triangles, up to a few edge pixels where snapping or depth rounding differs.
#[test]
fn software_raster_matches_the_hardware() {
    let device = Arc::new(device());
    let mut rig = rig(&device, ScenePath::Visibility);
    raster_field(&mut rig);
    rig.presenter.set_debug_view(DebugView::Triangles);
    rig.presenter
        .set_software_raster(fe_render::scene_gpu::MAX_SOFTWARE_RASTER);
    let software = frames(&mut rig);
    let (hw_split, sw_split) = raster_split(&rig);
    rig.presenter.set_software_raster(0.0);
    rig.presenter.set_occlusion(false);
    let hardware = frames(&mut rig);
    let (_, sw_off) = raster_split(&rig);
    if let Ok(dir) = std::env::var("FE_TEST_DUMP_DIR") {
        let dir = std::path::Path::new(&dir);
        software.save_png(&dir.join("raster-sw.png")).expect("dump");
        hardware.save_png(&dir.join("raster-hw.png")).expect("dump");
        rig.presenter
            .set_software_raster(fe_render::scene_gpu::DEFAULT_SOFTWARE_RASTER);
        rig.presenter.set_debug_view(DebugView::Raster);
        frames(&mut rig)
            .save_png(&dir.join("raster-view.png"))
            .expect("dump");
    }
    assert!(
        sw_split > 100 && hw_split > 0,
        "both rasterizers draw: {hw_split} hardware, {sw_split} software clusters"
    );
    assert_eq!(sw_off, 0, "software raster off draws nothing in software");
    let bg = hardware.pixel(0, 0);
    let mut covered = 0usize;
    let mut differing = 0usize;
    for (a, b) in software
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(hardware.rgba.as_chunks::<4>().0)
    {
        covered += usize::from(a[..3] != bg[..3] || b[..3] != bg[..3]);
        differing += usize::from((0..3).any(|k| a[k].abs_diff(b[k]) > 2));
    }
    eprintln!("raster parity: {differing} of {covered} covered pixels differ");
    assert!(covered > 2000, "the field covers {covered} pixels");
    assert!(
        differing * 200 <= covered,
        "{differing} of {covered} covered pixels differ between the rasterizers"
    );
    drop(rig);
    assert_clean(&device);
}

/// Streaming from a cold start: the first frame draws the root clusters (no page is resident
/// yet) and covers what the settled frame does; pages stream in over the next frames; no frame
/// has a hole.
#[test]
fn streaming_converges_without_holes() {
    let device = Arc::new(device());
    let mut rig = rig(&device, ScenePath::Visibility);
    rig.presenter.set_debug_view(DebugView::Triangles);
    let list = DrawList::default();
    let mut coverage = Vec::new();
    let mut first_resident = None;
    let mut settled = None;
    for frame in 0..40 {
        rig.presenter
            .present_scene(&list, Some(&mut rig.scene), SIZE)
            .expect("present");
        let image = rig.presenter.capture().expect("capture").expect("frame");
        let holes = pinholes(&image);
        assert!(holes.is_empty(), "frame {frame}: pinholes at {holes:?}");
        coverage.push(covered(&image));
        let stats = streaming(&rig);
        first_resident.get_or_insert(stats.resident);
        if settled.is_none() && stats.settled() && stats.loads > 0 {
            settled = Some(frame);
        }
    }
    let stats = streaming(&rig);
    assert_eq!(
        first_resident,
        Some(0),
        "the first frame has no streamed page"
    );
    assert!(stats.loads > 0 && stats.failures == 0, "{stats:?}");
    assert!(
        settled.is_some_and(|f| f < 20),
        "settled at frame {settled:?}: {stats:?}"
    );
    let last = *coverage.last().expect("frames");
    for (frame, c) in coverage.iter().enumerate() {
        assert!(
            c.abs_diff(last) * 25 <= last,
            "frame {frame} covers {c} pixels, the settled frame {last}"
        );
    }
    drop(rig);
    assert_clean(&device);
}

/// A pool that holds only one sphere's pages: looking from one sphere to the other evicts the
/// first one's pages and streams the second's, and looking back streams the first's again.
/// The budget is never exceeded and no view has holes.
#[test]
fn a_small_page_pool_evicts_and_streams_again() {
    let device = Arc::new(device());
    let mut rig = rig(&device, ScenePath::Visibility);
    rig.presenter.set_debug_view(DebugView::Triangles);
    for (key, _) in rig.instances.clone() {
        rig.scene.remove(key);
    }
    let first = rig.instances[0].1.mesh;
    let second = rig.scene.add_mesh(sphere_mesh(64, 128));
    let at = |mesh, x: f32| InstanceDesc {
        mesh,
        transform: Affine3A::from_translation(Vec3::new(x, 0.0, 0.0)),
        color: [0.8, 0.8, 0.8],
    };
    rig.scene.set(1, &at(first, -50.0));
    rig.scene.set(2, &at(second, 50.0));
    let look = |rig: &mut Rig, x: f32| {
        rig.scene.camera = Camera {
            position: Vec3::new(x, 0.4, 2.6),
            target: Vec3::new(x, 0.0, -10.0),
            far: 400.0,
            ..Camera::default()
        };
        let image = frames(rig);
        let holes = pinholes(&image);
        assert!(holes.is_empty(), "looking at x {x}: pinholes at {holes:?}");
        streaming(rig)
    };
    // With room for everything: what each view needs.
    let a = look(&mut rig, -50.0).resident;
    let both = look(&mut rig, 50.0).resident;
    let b = both - a;
    assert!(a > 0 && b > 0, "each view streams pages: {a}, {b}");
    // Room for the larger of the two only.
    let slots = a.max(b);
    rig.presenter
        .set_page_pool(u64::from(slots) * fe_asset::vgeo::PAGE_SIZE as u64);
    let s1 = look(&mut rig, -50.0);
    let s2 = look(&mut rig, 50.0);
    let s3 = look(&mut rig, -50.0);
    for s in [s1, s2, s3] {
        assert!(s.resident <= slots && s.slots == slots, "{s:?}");
        assert!(s.settled() && s.failures == 0, "{s:?}");
    }
    assert!(s2.evictions > s1.evictions, "{s1:?} → {s2:?}");
    assert!(
        s3.loads > s2.loads,
        "streams the first sphere again: {s2:?} → {s3:?}"
    );
    drop(rig);
    assert_clean(&device);
}

/// Two-pass occlusion: a wall hides a field of virtual spheres and built-in meshes. While the
/// camera slides past the wall's edge, frame after frame, the image with occlusion culling
/// equals the image without (nothing visible is ever culled, disocclusions included), and the
/// culled frame draws far fewer clusters.
#[test]
fn occlusion_culling_never_hides_what_is_visible() {
    let device = Arc::new(device());
    let make = |occlusion: bool| {
        let mut rig = rig(&device, ScenePath::Visibility);
        rig.presenter.set_occlusion(occlusion);
        // Remove the default instances; build the occlusion scene.
        for (key, _) in rig.instances.clone() {
            rig.scene.remove(key);
        }
        let sphere = rig.instances[0].1.mesh;
        let mut instances = Vec::new();
        let mut key = 100u64;
        for x in -6..=6 {
            for z in 0..6 {
                let desc = InstanceDesc {
                    mesh: if (x + z) % 3 == 0 {
                        fe_render::mesh::BuiltinMesh::Cube.id()
                    } else {
                        sphere
                    },
                    transform: Affine3A::from_scale_rotation_translation(
                        Vec3::splat(0.8),
                        Quat::IDENTITY,
                        Vec3::new(x as f32 * 2.0, 0.0, -10.0 - z as f32 * 2.5),
                    ),
                    color: [0.7, 0.75, 0.8],
                };
                rig.scene.set(key, &desc);
                instances.push((key, desc));
                key += 1;
            }
        }
        // The wall: a big flat cube between the camera and the field.
        let wall = InstanceDesc {
            mesh: fe_render::mesh::BuiltinMesh::Cube.id(),
            transform: Affine3A::from_scale_rotation_translation(
                Vec3::new(9.0, 6.0, 0.4),
                Quat::IDENTITY,
                Vec3::new(-3.0, 0.0, -6.0),
            ),
            color: [0.9, 0.5, 0.3],
        };
        rig.scene.set(1, &wall);
        rig.instances = instances;
        rig
    };
    let mut culled = make(true);
    let mut reference = make(false);
    let list = DrawList::default();
    let camera = |step: i32| Camera {
        position: Vec3::new(-6.0 + step as f32 * 1.4, 0.5, 2.0),
        target: Vec3::new(-6.0 + step as f32 * 1.4, 0.0, -20.0),
        far: 400.0,
        ..Camera::default()
    };
    // Occluded instances request no pages: they stream in once revealed, drawing coarser
    // stand-ins for a few frames. Stream everything along the path first, so both rigs hold
    // the same pages and the images can be compared exactly.
    culled.presenter.set_occlusion(false);
    for step in 0..10 {
        culled.scene.camera = camera(step);
        reference.scene.camera = camera(step);
        frames(&mut culled);
        frames(&mut reference);
    }
    culled.presenter.set_occlusion(true);
    let mut fewer = false;
    for step in 0..10 {
        // Slide sideways past the wall's edge: newly revealed spheres must appear at once.
        let camera = camera(step);
        culled.scene.camera = camera;
        reference.scene.camera = camera;
        culled
            .presenter
            .present_scene(&list, Some(&mut culled.scene), SIZE)
            .expect("present");
        reference
            .presenter
            .present_scene(&list, Some(&mut reference.scene), SIZE)
            .expect("present");
        let a = culled.presenter.capture().expect("capture").expect("frame");
        let b = reference
            .presenter
            .capture()
            .expect("capture")
            .expect("frame");
        let differing = a
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.rgba.as_chunks::<4>().0)
            .filter(|(p, q)| (0..3).any(|k| p[k].abs_diff(q[k]) > 2))
            .count();
        if let Ok(dir) = std::env::var("FE_TEST_DUMP_DIR") {
            a.save_png(&std::path::Path::new(&dir).join(format!("occlusion-{step}.png")))
                .expect("dump");
        }
        assert_eq!(
            differing, 0,
            "step {step}: occlusion culling changed {differing} pixels"
        );
        if step >= 2 {
            // Readbacks of earlier frames are complete: compare what was drawn.
            let slot = (step as usize + 2) % 3;
            let drawn = culled
                .presenter
                .scene_renderer()
                .expect("scene")
                .visible_clusters(slot)
                .len();
            let all = reference
                .presenter
                .scene_renderer()
                .expect("scene")
                .visible_clusters(slot)
                .len();
            fewer |= drawn * 2 < all;
        }
    }
    assert!(fewer, "occlusion culling dropped clusters behind the wall");
    drop(culled);
    drop(reference);
    assert_clean(&device);
}
