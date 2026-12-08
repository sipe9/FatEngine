//! GPU reference path tracer v1 (reference-validation.md level 3, D-024).
//!
//! Renders a triangle scene with `Engine/Shaders/Reference` (inline ray queries, next-event
//! estimation and BSDF sampling combined by MIS, Russian roulette) into a per-pixel running
//! mean and variance. The algorithm, random streams and light selection mirror `fe_ref`, the
//! CPU reference, which the GPU tracer must agree with (the CPU↔GPU agreement test).
//!
//! v1 takes its own scene description ([`ReferenceScene`]: world-space triangles, the
//! `fe_ref` materials, point, directional and sky lights) and renders synchronously. Reading
//! the real GPU scene and its material tables comes with the M3/M6 renderer.

use fe_asset::shader::{ShaderLibrary, ShaderStage};
use fe_gpu_types::bytes_of;
use fe_math::Camera;
use fe_rhi::{BufferAccess, BufferView, MemoryKind, QueueKind, Result, RhiError};
use fe_rhi_d3d12::{BlasTriangles, Buffer, ComputePipeline, Device, TlasInstance};

use crate::types::{RefEmissive, RefFrame, RefLight, RefMaterial, RefPass};

/// Shader library of the tracer.
pub const REFERENCE_LIBRARY: &str = "Engine/Shaders/Reference";
const ENTRY: &str = "trace_pixels";
const GROUP: u32 = 8;
const TIMEOUT_MS: u32 = 120_000;

/// Surface materials (the `fe_ref` set).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MaterialModel {
    /// Ideal diffuse; albedo = `base_color`.
    Lambert,
    /// GGX metallic-roughness (`fe_ref::Material::Standard`).
    Standard { metallic: f32, roughness: f32 },
    /// Reflects nothing.
    Black,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReferenceMaterial {
    pub model: MaterialModel,
    pub base_color: [f32; 3],
    /// Emitted radiance (zero: not an emitter).
    pub emission: [f32; 3],
    /// Emits from both faces, not just the counter-clockwise front face.
    pub two_sided: bool,
}

/// A scene for the reference tracer: world-space triangles (counter-clockwise front faces).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReferenceScene {
    pub positions: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
    /// Material index per triangle.
    pub triangle_materials: Vec<u32>,
    pub materials: Vec<ReferenceMaterial>,
    /// (position, radiant intensity).
    pub point_lights: Vec<([f32; 3], [f32; 3])>,
    /// (unit direction towards the light, irradiance).
    pub directional_lights: Vec<([f32; 3], [f32; 3])>,
    /// Uniform sky radiance.
    pub sky: Option<[f32; 3]>,
}

/// How light is gathered (`fe_ref::Strategy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    Mis,
    LightOnly,
    BsdfOnly,
}

/// Light paths that count, by surface interactions (`fe_ref::Contributions`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contributions {
    pub emitted: bool,
    pub direct: bool,
    pub indirect: bool,
}

impl Contributions {
    pub const ALL: Contributions = Contributions {
        emitted: true,
        direct: true,
        indirect: true,
    };
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReferenceSettings {
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub seed: u64,
    pub max_depth: u32,
    pub roulette_depth: u32,
    pub strategy: Strategy,
    pub contributions: Contributions,
    /// Sample pixel centers only (otherwise uniformly over the pixel).
    pub pixel_center: bool,
    /// Samples per dispatch (bounded GPU work per submission).
    pub samples_per_dispatch: u32,
}

impl Default for ReferenceSettings {
    fn default() -> Self {
        ReferenceSettings {
            width: 128,
            height: 128,
            samples: 64,
            seed: 1,
            max_depth: 32,
            roulette_depth: 5,
            strategy: Strategy::Mis,
            contributions: Contributions::ALL,
            pixel_center: false,
            samples_per_dispatch: 4,
        }
    }
}

/// A rendered image: per-pixel mean radiance and the variance of that mean.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceImage {
    pub width: u32,
    pub height: u32,
    pub mean: Vec<[f32; 3]>,
    pub variance: Vec<[f32; 3]>,
    pub invalid_samples: u64,
}

impl ReferenceImage {
    pub fn pixel(&self, x: u32, y: u32) -> [f32; 3] {
        self.mean[(y * self.width + x) as usize]
    }

    fn to_exr(&self, values: &[[f32; 3]]) -> fe_platform::exr::ImageF32 {
        let data = values
            .iter()
            .flat_map(|v| [v[0], v[1], v[2], 1.0])
            .collect();
        fe_platform::exr::ImageF32::rgba(self.width, self.height, data)
    }

    /// Writes the mean as a linear `FLOAT` EXR.
    pub fn save_exr(&self, path: &std::path::Path) -> std::io::Result<()> {
        fe_platform::exr::save(
            path,
            &self.to_exr(&self.mean),
            fe_platform::exr::ExrPixel::Float,
        )
    }

    /// Writes the variance of the mean as a linear `FLOAT` EXR.
    pub fn save_variance_exr(&self, path: &std::path::Path) -> std::io::Result<()> {
        let image = self.to_exr(&self.variance);
        fe_platform::exr::save(path, &image, fe_platform::exr::ExrPixel::Float)
    }
}

fn invalid(message: String) -> RhiError {
    RhiError::Api {
        call: "reference",
        code: 0,
        message,
    }
}

fn luminance(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// The GPU reference path tracer.
#[derive(Debug)]
pub struct ReferenceTracer {
    pipeline: ComputePipeline,
}

/// An upload-heap buffer holding `bytes`, at least 256 bytes so that a view of an empty list
/// still holds one element of any stride used here.
fn upload(device: &Device, bytes: &[u8], name: &str) -> Result<Buffer> {
    let size = bytes.len().max(256) as u64;
    let mut buffer = device.create_buffer(size, MemoryKind::Upload, name)?;
    buffer.upload_mut()[..bytes.len()].copy_from_slice(bytes);
    Ok(buffer)
}

fn flat<T: fe_gpu_types::GpuStruct>(items: &[T]) -> Vec<u8> {
    bytes_of(items).to_vec()
}

impl ReferenceTracer {
    pub fn new(device: &Device, library: &ShaderLibrary) -> Result<ReferenceTracer> {
        let entry = library
            .entry(ENTRY, 0)
            .ok_or_else(|| invalid(format!("{REFERENCE_LIBRARY} has no entry '{ENTRY}'")))?;
        if entry.stage != ShaderStage::Compute {
            return Err(invalid(format!(
                "{REFERENCE_LIBRARY} '{ENTRY}' is not a compute shader"
            )));
        }
        Ok(ReferenceTracer {
            pipeline: device.create_compute_pipeline("reference.trace", &entry.bytecode)?,
        })
    }

    /// Renders `scene` through `camera` and waits for the result.
    pub fn render(
        &self,
        device: &Device,
        scene: &ReferenceScene,
        camera: &Camera,
        settings: &ReferenceSettings,
    ) -> Result<ReferenceImage> {
        if scene.triangles.is_empty() {
            return Err(invalid("the scene has no triangles".into()));
        }
        if scene.triangle_materials.len() != scene.triangles.len() {
            return Err(invalid(
                "one material index per triangle is required".into(),
            ));
        }
        let (width, height) = (settings.width.max(1), settings.height.max(1));
        let pixels = (width * height) as usize;

        // Scene buffers (upload heap: read by the BLAS build and by the shader).
        let positions: Vec<u8> = scene
            .positions
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let indices: Vec<u8> = scene
            .triangles
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let tri_materials: Vec<u8> = scene
            .triangle_materials
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let materials: Vec<RefMaterial> = scene
            .materials
            .iter()
            .map(|m| {
                let (kind, metallic, roughness) = match m.model {
                    MaterialModel::Lambert => (0, 0.0, 1.0),
                    MaterialModel::Standard {
                        metallic,
                        roughness,
                    } => (1, metallic, roughness),
                    MaterialModel::Black => (2, 0.0, 1.0),
                };
                RefMaterial {
                    base_color: m.base_color,
                    metallic,
                    emission: m.emission,
                    roughness,
                    kind,
                    two_sided: u32::from(m.two_sided),
                    pad0: 0,
                    pad1: 0,
                }
            })
            .collect();
        // Power CDF over emissive triangles (same weights as fe_ref).
        let mut emissive = Vec::new();
        let mut total = 0.0f32;
        for (t, tri) in scene.triangles.iter().enumerate() {
            let m = &scene.materials[scene.triangle_materials[t] as usize];
            if m.emission == [0.0; 3] {
                continue;
            }
            let p = tri.map(|i| fe_math::Vec3::from(scene.positions[i as usize]));
            let area = 0.5 * (p[1] - p[0]).cross(p[2] - p[0]).length();
            let sides = if m.two_sided { 2.0 } else { 1.0 };
            let weight = area * luminance(m.emission).max(1e-12) * sides;
            total += weight;
            emissive.push(RefEmissive {
                triangle_index: t as u32,
                cdf: total,
                weight,
                pad: 0,
            });
        }
        let lights: Vec<RefLight> = scene
            .point_lights
            .iter()
            .chain(&scene.directional_lights)
            .map(|(vector, value)| RefLight {
                vector: *vector,
                pad0: 0.0,
                value: *value,
                pad1: 0.0,
            })
            .collect();

        let positions_buf = upload(device, &positions, "reference.positions")?;
        let indices_buf = upload(device, &indices, "reference.indices")?;
        let tri_materials_buf = upload(device, &tri_materials, "reference.triangle_materials")?;
        let materials_buf = upload(device, &flat(&materials), "reference.materials")?;
        let emissive_buf = upload(device, &flat(&emissive), "reference.emissive")?;
        let lights_buf = upload(device, &flat(&lights), "reference.lights")?;

        // Acceleration structures: one BLAS of every triangle, one identity instance.
        let geometry = [BlasTriangles {
            vertices: &positions_buf,
            vertex_offset: 0,
            vertex_count: scene.positions.len() as u32,
            vertex_stride: 12,
            indices: Some((&indices_buf, (scene.triangles.len() * 3) as u32)),
            index_offset: 0,
            opaque: true,
        }];
        let blas_sizes = device.blas_sizes(&geometry)?;
        let tlas_sizes = device.tlas_sizes(1)?;
        let blas =
            device.create_acceleration_structure_buffer(blas_sizes.result, "reference.blas")?;
        let tlas =
            device.create_acceleration_structure_buffer(tlas_sizes.result, "reference.tlas")?;
        let blas_scratch = device.create_buffer(
            blas_sizes.scratch.max(16),
            MemoryKind::Gpu,
            "reference.blas.scratch",
        )?;
        let tlas_scratch = device.create_buffer(
            tlas_sizes.scratch.max(16),
            MemoryKind::Gpu,
            "reference.tlas.scratch",
        )?;
        let instance = TlasInstance {
            transform: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ],
            id: 0,
            mask: 0xFF,
            non_opaque: false,
            blas: blas.gpu_address(),
        };
        let instances = upload(device, &instance.to_bytes(), "reference.instances")?;

        // Accumulators, zeroed.
        let accum_size = (pixels * 16) as u64;
        let mean = device.create_buffer(accum_size, MemoryKind::Gpu, "reference.mean")?;
        let m2 = device.create_buffer(accum_size, MemoryKind::Gpu, "reference.m2")?;
        let zeros = upload(device, &vec![0u8; pixels * 16], "reference.zeros")?;

        // Descriptors.
        let structured = |stride| BufferView::Structured { stride };
        let tlas_srv = device.create_acceleration_structure_srv(&tlas)?;
        let positions_srv = device.create_buffer_srv(&positions_buf, structured(12))?;
        let indices_srv = device.create_buffer_srv(&indices_buf, structured(12))?;
        let tri_materials_srv = device.create_buffer_srv(&tri_materials_buf, structured(4))?;
        let materials_srv = device.create_buffer_srv(&materials_buf, structured(48))?;
        let emissive_srv = device.create_buffer_srv(&emissive_buf, structured(16))?;
        let lights_srv = device.create_buffer_srv(&lights_buf, structured(32))?;
        let mean_uav = device.create_buffer_uav(&mean, structured(16))?;
        let m2_uav = device.create_buffer_uav(&m2, structured(16))?;

        // Per-render constants (root CBV, 256-byte aligned upload memory).
        let forward = (camera.target - camera.position).normalize();
        let right = forward.cross(camera.up).normalize();
        let up = right.cross(forward);
        let half_h = (camera.fov_y * 0.5).tan();
        let half_w = half_h * width as f32 / height as f32;
        let strategy = match settings.strategy {
            Strategy::Mis => 0,
            Strategy::LightOnly => 1,
            Strategy::BsdfOnly => 2,
        };
        let c = settings.contributions;
        let flags = strategy
            | u32::from(c.emitted) << 2
            | u32::from(c.direct) << 3
            | u32::from(c.indirect) << 4
            | u32::from(settings.pixel_center) << 5
            | u32::from(scene.sky.is_some()) << 6;
        let frame = RefFrame {
            origin: camera.position.into(),
            max_depth: settings.max_depth,
            forward: forward.into(),
            roulette_depth: settings.roulette_depth,
            right: (right * half_w).into(),
            flags,
            up: (up * half_h).into(),
            seed_lo: settings.seed as u32,
            sky: scene.sky.unwrap_or([0.0; 3]),
            seed_hi: (settings.seed >> 32) as u32,
            emissive_count: emissive.len() as u32,
            point_count: scene.point_lights.len() as u32,
            directional_count: scene.directional_lights.len() as u32,
            emissive_total: total,
        };
        let mut frame_bytes = bytes_of(std::slice::from_ref(&frame)).to_vec();
        frame_bytes.resize(256, 0);
        let frame_buf = upload(device, &frame_bytes, "reference.frame")?;

        let mut pass = RefPass {
            first_sample: 0,
            sample_count: 0,
            width,
            height,
            tlas: tlas_srv.index(),
            positions: positions_srv.index(),
            indices: indices_srv.index(),
            triangle_materials: tri_materials_srv.index(),
            materials: materials_srv.index(),
            emissive: emissive_srv.index(),
            lights: lights_srv.index(),
            mean: mean_uav.index(),
            m2: m2_uav.index(),
        };

        // Build, then accumulate in bounded submissions.
        let mut list = device.command_list(QueueKind::Compute)?;
        list.begin_event("reference: build");
        list.copy_buffer(&mean, &zeros, accum_size);
        list.copy_buffer(&m2, &zeros, accum_size);
        list.buffer_barrier(&mean, BufferAccess::CopyDest, BufferAccess::UnorderedAccess);
        list.buffer_barrier(&m2, BufferAccess::CopyDest, BufferAccess::UnorderedAccess);
        list.build_blas(&geometry, &blas_scratch, &blas);
        list.buffer_barrier(
            &blas,
            BufferAccess::AccelerationStructureWrite,
            BufferAccess::AccelerationStructureRead,
        );
        list.build_tlas(instances.gpu_address(), 1, &tlas_scratch, &tlas);
        list.buffer_barrier(
            &tlas,
            BufferAccess::AccelerationStructureWrite,
            BufferAccess::AccelerationStructureRead,
        );
        list.end_event();
        let done = device.submit(list)?;
        device.wait(QueueKind::Compute, done, TIMEOUT_MS)?;

        let per_dispatch = settings.samples_per_dispatch.max(1);
        let groups = (width.div_ceil(GROUP), height.div_ceil(GROUP));
        let mut first = 0;
        while first < settings.samples.max(1) {
            let count = per_dispatch.min(settings.samples.max(1) - first);
            pass.first_sample = first;
            pass.sample_count = count;
            let mut list = device.command_list(QueueKind::Compute)?;
            list.begin_event("reference: trace");
            list.set_compute_pipeline(&self.pipeline);
            list.set_frame_constants(frame_buf.gpu_address());
            list.set_constants(&pass)
                .map_err(|e| invalid(format!("root constants: {e:?}")))?;
            list.dispatch(groups.0, groups.1, 1);
            list.buffer_barrier(
                &mean,
                BufferAccess::UnorderedAccess,
                BufferAccess::UnorderedAccess,
            );
            list.buffer_barrier(
                &m2,
                BufferAccess::UnorderedAccess,
                BufferAccess::UnorderedAccess,
            );
            list.end_event();
            let done = device.submit(list)?;
            device.wait(QueueKind::Compute, done, TIMEOUT_MS)?;
            first += count;
        }

        // Read back.
        let mean_rb =
            device.create_buffer(accum_size, MemoryKind::Readback, "reference.mean.readback")?;
        let m2_rb =
            device.create_buffer(accum_size, MemoryKind::Readback, "reference.m2.readback")?;
        let mut list = device.command_list(QueueKind::Compute)?;
        list.buffer_barrier(
            &mean,
            BufferAccess::UnorderedAccess,
            BufferAccess::CopySource,
        );
        list.buffer_barrier(&m2, BufferAccess::UnorderedAccess, BufferAccess::CopySource);
        list.copy_buffer(&mean_rb, &mean, accum_size);
        list.copy_buffer(&m2_rb, &m2, accum_size);
        let done = device.submit(list)?;
        device.wait(QueueKind::Compute, done, TIMEOUT_MS)?;

        let floats = |b: &Buffer| -> Vec<f32> {
            b.readback()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|w| f32::from_le_bytes(*w))
                .collect()
        };
        let (mean_v, m2_v) = (floats(&mean_rb), floats(&m2_rb));
        let mut image = ReferenceImage {
            width,
            height,
            mean: Vec::with_capacity(pixels),
            variance: Vec::with_capacity(pixels),
            invalid_samples: 0,
        };
        for p in 0..pixels {
            let m = &mean_v[p * 4..p * 4 + 4];
            let s = &m2_v[p * 4..p * 4 + 4];
            let n = m[3];
            image.mean.push([m[0], m[1], m[2]]);
            let denom = if n > 1.0 {
                (n - 1.0) * n
            } else {
                f32::INFINITY
            };
            image
                .variance
                .push([s[0] / denom, s[1] / denom, s[2] / denom]);
            image.invalid_samples += s[3] as u64;
        }
        Ok(image)
    }
}
