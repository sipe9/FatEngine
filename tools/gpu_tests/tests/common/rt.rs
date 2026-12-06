//! Scene-renderer helpers of the ray tracing and GI tests (M7.2, M7.3): presenters for the
//! ray traced views, frame captures, the reference on the scene, and engine scenes of `fe_ref`
//! scenes.

use std::sync::Arc;

use fe_math::glam::DVec3;
use fe_math::{Affine3A, Camera, Sphere, Vec3};
use fe_platform::DrawList;
use fe_ref::Material;
use fe_ref::geometry::Shape;
use fe_render::lighting::LocalLight;
use fe_render::mesh::{MaterialData, MaterialId, MeshData, MeshId, Submesh};
use fe_render::reference::ReferenceImage;
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::{DebugView, ScenePath, SceneReference};
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};
use fe_rhi_d3d12::Device;

use super::{presenter, scene_library, visibility_library};

pub fn rt_presenter(device: &Arc<Device>, size: (u32, u32), view: DebugView) -> GpuPresenter {
    let mut p = presenter(device, PresentTarget::Offscreen, size);
    p.enable_scene(&scene_library()).expect("scene");
    p.enable_visibility(&visibility_library())
        .expect("visibility");
    p.set_scene_path(ScenePath::Forward).expect("path");
    p.set_taa(false);
    p.set_debug_view(view);
    p
}

/// Every Rgba32Float/16F texture of the next frame whose capture file starts with one of
/// `names`, RGBA per pixel, in that order (each the presenter's size).
pub fn capture(p: &mut GpuPresenter, scene: &mut Scene, names: &[&str]) -> Vec<Vec<[f32; 4]>> {
    let size = p.size();
    capture_images(p, scene, names)
        .into_iter()
        .map(|(image_size, pixels)| {
            assert_eq!(image_size, size);
            pixels
        })
        .collect()
}

/// A captured texture: (width, height) and RGBA per texel.
pub type Image = ((u32, u32), Vec<[f32; 4]>);

/// As [`capture`], for textures of any size.
pub fn capture_images(p: &mut GpuPresenter, scene: &mut Scene, names: &[&str]) -> Vec<Image> {
    let dir = tempfile::tempdir().expect("dir");
    p.capture_gpu_frame(&DrawList::default(), Some(scene), dir.path())
        .expect("capture");
    let files: Vec<_> = std::fs::read_dir(dir.path())
        .expect("dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    names
        .iter()
        .map(|name| {
            let path = files
                .iter()
                .find(|p| {
                    let file = p.file_name().unwrap_or_default().to_string_lossy();
                    file.starts_with(name) && file.ends_with(".exr")
                })
                .unwrap_or_else(|| panic!("{name} in the capture"));
            let image = fe_platform::exr::load(path).expect("exr");
            let (width, height) = (image.width, image.height);
            let channel = |c: &str| image.channels.iter().position(|n| n == c);
            let rgba = ["R", "G", "B", "A"].map(channel);
            let pixels = (0..width * height)
                .map(|i| rgba.map(|c| c.map_or(0.0, |c| image.get(i % width, i / width, c))))
                .collect();
            ((width, height), pixels)
        })
        .collect()
}

pub fn run(p: &mut GpuPresenter, scene: &mut Scene, frames: u32) {
    let size = p.size();
    for _ in 0..frames {
        p.present_scene(&DrawList::default(), Some(scene), size)
            .expect("present");
    }
}

/// A box `half` metres either side of the origin, each face's texture coordinates over [0, 1].
pub fn cube(half: f32, material: MaterialId) -> MeshData {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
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
                p[axis] = sign * half;
                p[u] = a * half;
                p[v] = b * half;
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
        name: "box".into(),
        vertices,
        indices,
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 36,
            material,
        }],
        bounds: Sphere::new(Vec3::ZERO, half * 3f32.sqrt()),
        virtual_geometry: None,
        page_source: None,
    }
}

/// A box with half extents `half` around the origin, faces outwards.
pub fn slab(half: Vec3, material: MaterialId) -> MeshData {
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

pub fn lambert(scene: &mut Scene, color: [f32; 3]) -> MaterialId {
    scene.add_material(MaterialData {
        base_color: [color[0], color[1], color[2], 1.0],
        metallic: 0.0,
        roughness: 1.0,
        specular: 0.0,
        ..MaterialData::default_material()
    })
}

pub fn put(scene: &mut Scene, key: u64, mesh: MeshId, transform: Affine3A) {
    scene.set(
        key,
        &InstanceDesc {
            mesh,
            transform,
            color: [1.0; 3],
        },
    );
}

/// The reference on the scene: its mean (pre-exposed) and the variance of the mean per pixel,
/// after `samples` samples per pixel.
pub fn scene_reference(
    p: &mut GpuPresenter,
    scene: &mut Scene,
    settings: SceneReference,
) -> ReferenceImage {
    p.set_scene_reference(settings);
    let mut frames = 0;
    while p.reference_samples() < settings.max_samples {
        run(p, scene, 1);
        frames += 1;
        assert!(frames < 400, "the reference keeps starting over");
    }
    let images = capture(p, scene, &["rt_reference_mean", "rt_reference_m2"]);
    let (mean, m2) = (&images[0], &images[1]);
    let (width, height) = p.size();
    ReferenceImage {
        width,
        height,
        mean: mean.iter().map(|m| [m[0], m[1], m[2]]).collect(),
        variance: mean
            .iter()
            .zip(m2)
            .map(|(m, q)| {
                let n = m[3].max(2.0);
                [0, 1, 2].map(|c| q[c] / (n * (n - 1.0)))
            })
            .collect(),
        invalid_samples: m2.iter().map(|q| q[3] as u64).sum(),
    }
}

/// The engine's scene of a (tessellated) `fe_ref` scene: its triangles with flat normals, a
/// submesh per material (emitters with their radiance as emissive), its lights (point lights casting shadows, a hard sun), its sky;
/// exposure 1, black background.
pub fn engine_scene(cpu: &fe_ref::Scene, camera: Camera) -> Scene {
    engine_scene_at(cpu, camera, Vec3::ZERO)
}

/// As [`engine_scene`], its geometry and lights moved by `offset` (not the camera).
pub fn engine_scene_at(cpu: &fe_ref::Scene, camera: Camera, offset: Vec3) -> Scene {
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.exposure = 1.0;
    scene.camera = camera;
    scene.sun.illuminance = 0.0;
    scene.sky = [0.0; 3];
    let mut groups: Vec<(String, Vec<[Vec3; 3]>, MaterialData)> = Vec::new();
    for i in 0..cpu.shape_count() {
        let Shape::Triangle { p } = *cpu.shape(i) else {
            panic!("tessellated");
        };
        let material = cpu.material(i);
        let emission = cpu.emission(i).map(|e| e.radiance);
        let key = format!("{material:?} {emission:?}");
        let f = |v: DVec3| [v.x as f32, v.y as f32, v.z as f32];
        let mut data = match *material {
            Material::Lambert { albedo } => {
                let a = f(albedo);
                MaterialData {
                    base_color: [a[0], a[1], a[2], 1.0],
                    metallic: 0.0,
                    roughness: 1.0,
                    specular: 0.0,
                    ..MaterialData::default_material()
                }
            }
            Material::Standard {
                base_color,
                metallic,
                roughness,
            } => {
                let b = f(base_color);
                MaterialData {
                    base_color: [b[0], b[1], b[2], 1.0],
                    metallic: metallic as f32,
                    roughness: roughness as f32,
                    specular: 1.0,
                    ..MaterialData::default_material()
                }
            }
            Material::Black => MaterialData {
                base_color: [0.0, 0.0, 0.0, 1.0],
                specular: 0.0,
                ..MaterialData::default_material()
            },
        };
        // Emitters keep their radiance (the engine's emissive term, exposure 1).
        if let Some(radiance) = emission {
            data.emissive = f(radiance);
        }
        let triangle = p.map(|v| v.as_vec3());
        match groups.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.1.push(triangle),
            None => groups.push((key, vec![triangle], data)),
        }
    }
    let mut vertices = Vec::new();
    let mut submeshes = Vec::new();
    for (_, triangles, data) in groups {
        let material = scene.add_material(data);
        let first = vertices.len() as u32;
        for t in &triangles {
            let n = (t[1] - t[0]).cross(t[2] - t[0]).normalize();
            for p in t {
                vertices.push(SceneVertex {
                    position: p.to_array(),
                    normal: n.to_array(),
                    tangent: [1.0, 0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                });
            }
        }
        submeshes.push(Submesh {
            first_index: first,
            index_count: vertices.len() as u32 - first,
            material,
        });
    }
    let count = vertices.len() as u32;
    let center = vertices
        .iter()
        .map(|v| Vec3::from(v.position))
        .sum::<Vec3>()
        / count as f32;
    let radius = vertices
        .iter()
        .map(|v| Vec3::from(v.position).distance(center))
        .fold(0.0, f32::max);
    let mesh = scene.add_mesh(MeshData {
        name: "reference".into(),
        vertices,
        indices: (0..count).collect(),
        submeshes,
        bounds: Sphere::new(center, radius * 1.01),
        virtual_geometry: None,
        page_source: None,
    });
    put(&mut scene, 1, mesh, Affine3A::from_translation(offset));
    for light in cpu.point_lights() {
        let i = light.intensity.as_vec3();
        let peak = i.max_element();
        scene.lights.push(LocalLight {
            color: (i / peak).to_array(),
            shadows: true,
            ..LocalLight::point(
                light.position.as_vec3() + offset,
                peak * 4.0 * std::f32::consts::PI,
                0.0,
            )
        });
    }
    if let Some(sun) = cpu.directional_lights().first() {
        scene.sun.direction = sun.direction.as_vec3();
        scene.sun.illuminance = sun.irradiance.x as f32;
        scene.sun.angular_diameter = 0.0;
    }
    if let Some(sky) = cpu.sky() {
        scene.sky = [sky.x as f32, sky.y as f32, sky.z as f32];
    }
    scene
}

/// χ² per value of `a` against `b` over the pixels both cover (not their silhouettes), and the
/// ratio of their sums.
pub fn compare(a: &ReferenceImage, b: &ReferenceImage) -> (f64, f64, usize) {
    let (w, h) = (a.width as usize, a.height as usize);
    let lit = |i: usize| a.mean[i].iter().any(|c| *c > 0.0) && b.mean[i].iter().any(|c| *c > 0.0);
    let (mut chi2, mut count, mut sum_a, mut sum_b) = (0.0f64, 0usize, 0.0f64, 0.0f64);
    for i in 0..w * h {
        let (x, y) = (i % w, i / w);
        if x == 0 || y == 0 || x + 1 == w || y + 1 == h {
            continue;
        }
        if ![i, i - 1, i + 1, i - w, i + w].into_iter().all(lit) {
            continue;
        }
        for c in 0..3 {
            let (va, vb) = (f64::from(a.mean[i][c]), f64::from(b.mean[i][c]));
            let var = f64::from(a.variance[i][c]) + f64::from(b.variance[i][c]) + 1e-12;
            chi2 += (va - vb).powi(2) / var;
            count += 1;
            sum_a += va;
            sum_b += vb;
        }
    }
    (chi2 / count.max(1) as f64, sum_a / sum_b, count / 3)
}

/// A box `half` metres either side of the origin whose faces look in (normals and winding).
pub fn inward_box(half: f32, material: MaterialId) -> MeshData {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for axis in 0..3 {
        for sign in [-1.0f32, 1.0] {
            // The face at `sign · half` along `axis`, its normal towards the centre.
            let mut n = Vec3::ZERO;
            n[axis] = -sign;
            let (u, v) = {
                let mut u = Vec3::ZERO;
                u[(axis + 1) % 3] = 1.0;
                let mut v = Vec3::ZERO;
                v[(axis + 2) % 3] = 1.0;
                (u, v)
            };
            let centre = -n * half;
            let first = vertices.len() as u32;
            for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                vertices.push(SceneVertex {
                    position: (centre + (u * a + v * b) * half).to_array(),
                    normal: n.to_array(),
                    tangent: [u.x, u.y, u.z, 1.0],
                    uv: [(a + 1.0) * 0.5, (b + 1.0) * 0.5],
                });
            }
            // Counter-clockwise seen from the normal's side.
            let ccw = u.cross(v).dot(n) > 0.0;
            let quad = if ccw {
                [0, 1, 2, 0, 2, 3]
            } else {
                [0, 2, 1, 0, 3, 2]
            };
            indices.extend(quad.map(|i| first + i));
        }
    }
    let count = indices.len() as u32;
    MeshData {
        name: "inward box".into(),
        vertices,
        indices,
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: count,
            material,
        }],
        bounds: Sphere::new(Vec3::ZERO, half * 3f32.sqrt() * 1.01),
        virtual_geometry: None,
        page_source: None,
    }
}

/// Mean of `values` over `block` × `block` pixel blocks that `keep` keeps entirely.
pub fn blocks(values: &[f32], keep: &[bool], (w, h): (u32, u32), block: u32) -> Vec<Option<f64>> {
    let mut out = Vec::new();
    for by in 0..h / block {
        for bx in 0..w / block {
            let mut sum = 0.0f64;
            let mut all = true;
            for y in by * block..(by + 1) * block {
                for x in bx * block..(bx + 1) * block {
                    let i = (y * w + x) as usize;
                    all &= keep[i];
                    sum += f64::from(values[i]);
                }
            }
            out.push(all.then(|| sum / f64::from(block * block)));
        }
    }
    out
}
