//! Rendering `fe_ref` scenes with the GPU reference path tracer (`fe_render::reference`), for
//! the CPU↔GPU agreement test and `fe-ref render --gpu`.
//!
//! GPU v1 traces triangles only: [`tessellate`] turns spheres into icospheres, and the CPU
//! renders that same tessellation when the two are compared.

use std::collections::BTreeMap;
use std::path::Path;

use fe_asset::Guid;
use fe_asset::shader::{ShaderEntry, ShaderLibrary, ShaderStage};
use fe_math::glam::DVec3;
use fe_render::reference::{
    self as gpu, MaterialModel, ReferenceMaterial, ReferenceScene, ReferenceSettings,
    ReferenceTracer,
};
use fe_rhi::{AdapterSelect, DebugLevel, InstanceDesc};
use fe_rhi_d3d12::{Device, Instance};

use crate::bsdf::Material;
use crate::camera::Camera;
use crate::geometry::Shape;
use crate::render::{PixelFilter, Render, RenderSettings, Strategy};
use crate::scene::{Scene, SceneBuilder};

/// Triangles of an icosphere (counter-clockwise seen from outside).
pub fn icosphere(center: DVec3, radius: f64, subdivisions: u32) -> Vec<[DVec3; 3]> {
    let t = (1.0 + 5f64.sqrt()) / 2.0;
    let v = [
        [-1.0, t, 0.0],
        [1.0, t, 0.0],
        [-1.0, -t, 0.0],
        [1.0, -t, 0.0],
        [0.0, -1.0, t],
        [0.0, 1.0, t],
        [0.0, -1.0, -t],
        [0.0, 1.0, -t],
        [t, 0.0, -1.0],
        [t, 0.0, 1.0],
        [-t, 0.0, -1.0],
        [-t, 0.0, 1.0],
    ]
    .map(|p| DVec3::from(p).normalize());
    let faces = [
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    let mut tris: Vec<[DVec3; 3]> = faces.iter().map(|f| f.map(|i| v[i])).collect();
    for _ in 0..subdivisions {
        tris = tris
            .iter()
            .flat_map(|[a, b, c]| {
                let ab = ((*a + *b) * 0.5).normalize();
                let bc = ((*b + *c) * 0.5).normalize();
                let ca = ((*c + *a) * 0.5).normalize();
                [[*a, ab, ca], [ab, *b, bc], [ca, bc, *c], [ab, bc, ca]]
            })
            .collect();
    }
    tris.into_iter()
        .map(|t| {
            let outward = (t[1] - t[0]).cross(t[2] - t[0]).dot(t[0]) > 0.0;
            let t = if outward { t } else { [t[0], t[2], t[1]] };
            t.map(|p| center + p * radius)
        })
        .collect()
}

/// The scene with every sphere replaced by an icosphere (`subdivisions` = 3: 1280 triangles).
pub fn tessellate(scene: &Scene, subdivisions: u32) -> Scene {
    let mut b = SceneBuilder::new();
    for i in 0..scene.shape_count() {
        let material = *scene.material(i);
        let emission = scene.emission(i).copied();
        match *scene.shape(i) {
            Shape::Sphere { center, radius } => {
                for p in icosphere(center, radius, subdivisions) {
                    b.shape(Shape::Triangle { p }, material, emission);
                }
            }
            shape @ Shape::Triangle { .. } => {
                b.shape(shape, material, emission);
            }
        }
    }
    for light in scene.point_lights() {
        b.point_light(light.position, light.intensity);
    }
    for light in scene.directional_lights() {
        b.directional_light(light.direction, light.irradiance);
    }
    if let Some(sky) = scene.sky() {
        b.sky(sky);
    }
    b.build()
}

fn f32x3(v: DVec3) -> [f32; 3] {
    v.as_vec3().into()
}

/// The GPU tracer's form of a triangle-only scene (one material per shape).
pub fn reference_scene(scene: &Scene) -> Result<ReferenceScene, String> {
    let mut out = ReferenceScene::default();
    for i in 0..scene.shape_count() {
        let Shape::Triangle { p } = *scene.shape(i) else {
            return Err("the GPU tracer takes triangles only: tessellate spheres first".into());
        };
        let emission = scene.emission(i);
        let (model, base_color) = match *scene.material(i) {
            Material::Lambert { albedo } => (MaterialModel::Lambert, albedo),
            Material::Standard {
                base_color,
                metallic,
                roughness,
            } => (
                MaterialModel::Standard {
                    metallic: metallic as f32,
                    roughness: roughness as f32,
                },
                base_color,
            ),
            Material::Black => (MaterialModel::Black, DVec3::ZERO),
        };
        out.materials.push(ReferenceMaterial {
            model,
            base_color: f32x3(base_color),
            emission: emission.map_or([0.0; 3], |e| f32x3(e.radiance)),
            two_sided: emission.is_some_and(|e| e.two_sided),
        });
        let first = out.positions.len() as u32;
        out.positions.extend(p.map(f32x3));
        out.triangles.push([first, first + 1, first + 2]);
        out.triangle_materials.push(i as u32);
    }
    out.point_lights = scene
        .point_lights()
        .iter()
        .map(|l| (f32x3(l.position), f32x3(l.intensity)))
        .collect();
    out.directional_lights = scene
        .directional_lights()
        .iter()
        .map(|l| (f32x3(l.direction), f32x3(l.irradiance)))
        .collect();
    out.sky = scene.sky().map(f32x3);
    Ok(out)
}

pub fn engine_camera(camera: &Camera) -> fe_math::Camera {
    fe_math::Camera {
        position: camera.position.as_vec3(),
        target: camera.target.as_vec3(),
        up: camera.up.as_vec3(),
        fov_y: camera.fov_y as f32,
        ..fe_math::Camera::default()
    }
}

pub fn reference_settings(s: &RenderSettings) -> ReferenceSettings {
    ReferenceSettings {
        width: s.width,
        height: s.height,
        samples: s.samples,
        seed: s.seed,
        max_depth: s.max_depth,
        roulette_depth: s.roulette_depth,
        strategy: match s.strategy {
            Strategy::Mis => gpu::Strategy::Mis,
            Strategy::LightOnly => gpu::Strategy::LightOnly,
            Strategy::BsdfOnly => gpu::Strategy::BsdfOnly,
        },
        contributions: gpu::Contributions {
            emitted: s.contributions.emitted,
            direct: s.contributions.direct,
            indirect: s.contributions.indirect,
        },
        pixel_center: s.filter == PixelFilter::Center,
        samples_per_dispatch: 4,
    }
}

/// Compiles `Engine/Shaders/Reference` from the engine checkout this crate was built in.
pub fn compile_library() -> Result<ShaderLibrary, String> {
    let content = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content");
    let sources = fe_shader::resolve("Engine/Shaders/Reference.hlsl", |logical| {
        let rest = logical
            .strip_prefix("Engine/")
            .ok_or("not engine content")?;
        std::fs::read(content.join(rest)).map_err(|e| e.to_string())
    })
    .map_err(|e| format!("{e:?}"))?;
    let request = fe_shader::EntryRequest {
        entry: "trace_pixels".into(),
        stage: fe_shader::Stage::Compute,
        defines: BTreeMap::new(),
    };
    let compiled = fe_shader::Dxc::shared()
        .map_err(|e| format!("DXC: {e:?}"))?
        .compile(&sources, &request)
        .map_err(|e| e.to_string())?;
    Ok(ShaderLibrary {
        guid: Guid::from_u128(0x5ef),
        name: gpu::REFERENCE_LIBRARY.into(),
        compiler: "fe-ref".into(),
        features: Vec::new(),
        entries: vec![ShaderEntry {
            name: "trace_pixels".into(),
            function: "trace_pixels".into(),
            stage: ShaderStage::Compute,
            permutation: 0,
            bytecode: compiled.bytecode,
        }],
        digest: [0; 32],
    })
}

/// A device and the GPU tracer.
#[derive(Debug)]
pub struct GpuRenderer {
    pub device: Device,
    tracer: ReferenceTracer,
}

impl GpuRenderer {
    /// `warp`: the software rasterizer (CI); otherwise the first adapter meeting the baseline.
    pub fn new(warp: bool, library: &ShaderLibrary) -> Result<GpuRenderer, String> {
        let device = Instance::new(InstanceDesc {
            debug: DebugLevel::Off,
            dred: true,
        })
        .map_err(|e| format!("{e:?}"))?
        .create_device(if warp {
            AdapterSelect::Warp
        } else {
            AdapterSelect::Auto
        })
        .map_err(|e| format!("{e:?}"))?;
        let tracer = ReferenceTracer::new(&device, library).map_err(|e| format!("{e:?}"))?;
        Ok(GpuRenderer { device, tracer })
    }

    /// Renders a triangle-only scene; the result in the CPU tracer's form.
    pub fn render(
        &self,
        scene: &Scene,
        camera: &Camera,
        settings: &RenderSettings,
    ) -> Result<Render, String> {
        let gpu_scene = reference_scene(scene)?;
        let image = self
            .tracer
            .render(
                &self.device,
                &gpu_scene,
                &engine_camera(camera),
                &reference_settings(settings),
            )
            .map_err(|e| format!("{e:?}"))?;
        let v = |c: [f32; 3]| DVec3::new(f64::from(c[0]), f64::from(c[1]), f64::from(c[2]));
        Ok(Render {
            width: image.width,
            height: image.height,
            mean: image.mean.into_iter().map(v).collect(),
            variance: image.variance.into_iter().map(v).collect(),
            invalid_samples: image.invalid_samples,
        })
    }
}
