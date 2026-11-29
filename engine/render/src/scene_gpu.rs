//! The GPU scene (renderer.md: GPU scene; M2.7): persistent instance buffer with delta
//! (scatter) upload, frustum culling on the GPU into one indirect draw per mesh, and the
//! instanced draw. Per-frame CPU work is constant: it does not depend on how many instances the
//! scene holds, only on how many changed.
//!
//! Frame passes (render graph):
//! `scene-clear` (new buffer only) → `scene-upload` (if changes) → `cull-reset` → `cull` →
//! `scene` (background + `ExecuteIndirect` into the linear HDR `scene color`) →
//! `scene-resolve` (scene color → sRGB frame; the tonemapper's place, M6) → `scene-stats`
//! (visible counts for readback).

use fe_asset::shader::{ShaderLibrary, ShaderStage};
use fe_gpu_types::{GpuType, bytes_of};
use fe_math::Frustum;
use fe_rhi::{
    BufferAccess, BufferView, CompareOp, CullMode, DepthState, Format, MemoryKind, QueueKind,
    Result, RhiError, TextureUsage,
};
use fe_rhi_d3d12::{
    Buffer, CommandSignature, ComputePipeline, Descriptor, Device, GraphicsPipeline,
    GraphicsPipelineDesc, GraphicsShaders, UploadRing,
};

use crate::graph::{BufferUse, RenderGraph, ResourceId, TextureUse};
use crate::mesh::builtin_meshes;
use crate::scene::Scene;
use crate::types::{
    DrawArgs, GpuInstance, GpuMesh, InstanceUpdate, SceneFrame, SceneParams, SceneVertex,
};

/// Shader library of the GPU scene.
pub const SCENE_LIBRARY: &str = "Engine/Shaders/Scene";
/// Upload memory for instance updates and frame constants (all frames in flight).
const RING_BYTES: u64 = 16 * 1024 * 1024;
/// Most instance updates uploaded per frame; the rest follow in later frames.
pub const MAX_UPDATES_PER_FRAME: usize = (RING_BYTES / 4) as usize / InstanceUpdate::SIZE;
/// Format of the linear HDR scene color target.
pub const SCENE_COLOR_FORMAT: Format = Format::Rgba16Float;
/// Smallest instance buffer (slots).
const MIN_CAPACITY: u32 = 1024;
const GROUP: u32 = 64;

fn invalid(message: String) -> RhiError {
    RhiError::Api {
        call: "scene",
        code: 0,
        message,
    }
}

fn entry<'a>(library: &'a ShaderLibrary, name: &str, stage: ShaderStage) -> Result<&'a [u8]> {
    let e = library
        .entry(name, 0)
        .ok_or_else(|| invalid(format!("{SCENE_LIBRARY} has no entry '{name}'")))?;
    if e.stage != stage {
        return Err(invalid(format!(
            "{SCENE_LIBRARY} entry '{name}' is not a {stage:?} shader"
        )));
    }
    Ok(&e.bytecode)
}

#[derive(Debug)]
struct Pipelines {
    clear: ComputePipeline,
    scatter: ComputePipeline,
    cull_reset: ComputePipeline,
    cull: ComputePipeline,
    draw: GraphicsPipeline,
    background: GraphicsPipeline,
    resolve: GraphicsPipeline,
    digest: [u8; 32],
}

impl Pipelines {
    fn build(device: &Device, library: &ShaderLibrary, format: Format) -> Result<Pipelines> {
        let compute = |name: &str| {
            device.create_compute_pipeline(
                &format!("{SCENE_LIBRARY}:{name}"),
                entry(library, name, ShaderStage::Compute)?,
            )
        };
        let draw = device.create_graphics_pipeline(&GraphicsPipelineDesc {
            name: "Engine/Shaders/Scene:draw",
            shaders: GraphicsShaders::Vertex {
                vertex: entry(library, "vs", ShaderStage::Vertex)?,
                pixel: entry(library, "ps", ShaderStage::Pixel)?,
            },
            color_formats: &[SCENE_COLOR_FORMAT],
            blend: fe_rhi::BlendMode::Opaque,
            cull: CullMode::Back,
            depth: Some(DepthState::REVERSED),
        })?;
        let background = device.create_graphics_pipeline(&GraphicsPipelineDesc {
            name: "Engine/Shaders/Scene:background",
            shaders: GraphicsShaders::Vertex {
                vertex: entry(library, "background_vs", ShaderStage::Vertex)?,
                pixel: entry(library, "background_ps", ShaderStage::Pixel)?,
            },
            color_formats: &[SCENE_COLOR_FORMAT],
            blend: fe_rhi::BlendMode::Opaque,
            cull: CullMode::None,
            depth: Some(DepthState {
                format: Format::D32Float,
                write: false,
                compare: CompareOp::Always,
            }),
        })?;
        let resolve = device.create_graphics_pipeline(&GraphicsPipelineDesc {
            name: "Engine/Shaders/Scene:resolve",
            shaders: GraphicsShaders::Vertex {
                vertex: entry(library, "background_vs", ShaderStage::Vertex)?,
                pixel: entry(library, "resolve_ps", ShaderStage::Pixel)?,
            },
            color_formats: &[format],
            blend: fe_rhi::BlendMode::Opaque,
            cull: CullMode::None,
            depth: None,
        })?;
        Ok(Pipelines {
            resolve,
            clear: compute("clear")?,
            scatter: compute("scatter")?,
            cull_reset: compute("cull_reset")?,
            cull: compute("cull")?,
            draw,
            background,
            digest: library.digest,
        })
    }
}

/// What [`SceneRenderer::prepare`] uploaded for this frame.
#[derive(Debug, Clone, Copy)]
pub struct SceneFrameData {
    frame_constants: u64,
    update_first: u32,
    update_count: u32,
    clear: bool,
    slots: u32,
}

/// Draws a [`Scene`] through the render graph.
#[derive(Debug)]
pub struct SceneRenderer {
    pipelines: Pipelines,
    format: Format,
    signature: CommandSignature,
    vertices: Buffer,
    meshes: Buffer,
    mesh_count: u32,
    instances: Option<Buffer>,
    instances_state: BufferAccess,
    capacity: u32,
    ring: UploadRing,
    /// The ring viewed as `StructuredBuffer<InstanceUpdate>`.
    updates_srv: Descriptor,
    scratch: Vec<InstanceUpdate>,
    /// Per frame-in-flight slot: visible counts per mesh, read when the slot comes around.
    stats: Vec<(Buffer, bool)>,
    visible: u64,
}

impl SceneRenderer {
    /// Builds the pipelines and uploads the built-in meshes (waits for the upload).
    pub fn new(
        device: &Device,
        library: &ShaderLibrary,
        format: Format,
        frames_in_flight: usize,
    ) -> Result<SceneRenderer> {
        let pipelines = Pipelines::build(device, library, format)?;
        let signature = device.create_draw_signature(
            (std::mem::offset_of!(SceneParams, draw) / 4) as u32,
            "fe.scene.draw_signature",
        )?;
        let mut vertices: Vec<SceneVertex> = Vec::new();
        let mut meshes: Vec<GpuMesh> = Vec::new();
        for mesh in builtin_meshes() {
            meshes.push(GpuMesh {
                first_vertex: vertices.len() as u32,
                vertex_count: mesh.vertices.len() as u32,
                reserved: [0; 2],
            });
            vertices.extend(&mesh.vertices);
        }
        let vertices = upload_static(device, bytes_of(&vertices), "fe.scene.vertices")?;
        let meshes_buffer = upload_static(device, bytes_of(&meshes), "fe.scene.meshes")?;
        let stats = (0..frames_in_flight.max(1))
            .map(|i| {
                Ok((
                    device.create_buffer(
                        (meshes.len() * DrawArgs::SIZE) as u64,
                        MemoryKind::Readback,
                        &format!("fe.scene.stats{i}"),
                    )?,
                    false,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let ring = UploadRing::new(device, RING_BYTES, "fe.scene.upload")?;
        let updates_srv = device.create_buffer_srv(
            ring.buffer(),
            BufferView::Structured {
                stride: InstanceUpdate::SIZE as u32,
            },
        )?;
        Ok(SceneRenderer {
            pipelines,
            format,
            signature,
            vertices,
            meshes: meshes_buffer,
            mesh_count: meshes.len() as u32,
            instances: None,
            instances_state: BufferAccess::None,
            capacity: 0,
            ring,
            updates_srv,
            scratch: Vec::new(),
            stats,
            visible: 0,
        })
    }

    /// Rebuilds the pipelines from a reloaded library; `Ok(false)` if unchanged.
    pub fn reload(&mut self, device: &Device, library: &ShaderLibrary) -> Result<bool> {
        if library.digest == self.pipelines.digest {
            return Ok(false);
        }
        self.pipelines = Pipelines::build(device, library, self.format)?;
        Ok(true)
    }

    /// Instances the GPU drew in the last frame read back (all meshes).
    pub fn visible_instances(&self) -> u64 {
        self.visible
    }

    /// Instance slots of the GPU buffer.
    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    /// The instance buffer (tests read it back), if created.
    pub fn instance_buffer(&self) -> Option<&Buffer> {
        self.instances.as_ref()
    }

    /// Readback of frame slot `slot`'s visible counts per mesh (tests; valid once the GPU has
    /// finished that frame).
    pub fn visible_counts(&self, slot: usize) -> Vec<u32> {
        let bytes = self.stats[slot % self.stats.len()].0.readback();
        (0..self.mesh_count as usize)
            .map(|m| {
                let at = m * DrawArgs::SIZE + 8;
                u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
            })
            .collect()
    }

    /// Before recording frame slot `slot` (whose previous GPU use has finished): reads that
    /// slot's visible counts, grows the instance buffer if needed, uploads pending changes
    /// (at most [`MAX_UPDATES_PER_FRAME`]) and the frame constants.
    pub fn prepare(
        &mut self,
        device: &Device,
        scene: &mut Scene,
        size: (u32, u32),
        slot: usize,
    ) -> Result<SceneFrameData> {
        fe_core::profile_scope!("scene prepare");
        let stats_slot = slot % self.stats.len();
        if std::mem::replace(&mut self.stats[stats_slot].1, false) {
            self.visible = self
                .visible_counts(stats_slot)
                .iter()
                .map(|&n| u64::from(n))
                .sum();
            fe_core::stat_set!("render.visible_instances", self.visible as i64);
        }

        let needed = scene.slot_count() as u32;
        let mut clear = false;
        if needed > self.capacity || self.instances.is_none() {
            let capacity = needed.max(MIN_CAPACITY).next_power_of_two();
            // The old buffer retires itself after the GPU is done with it.
            self.instances = Some(device.create_buffer(
                u64::from(capacity) * GpuInstance::SIZE as u64,
                MemoryKind::Gpu,
                "fe.scene.instances",
            )?);
            self.instances_state = BufferAccess::None;
            self.capacity = capacity;
            scene.mark_all_dirty();
            clear = true;
            tracing::debug!(capacity, "scene instance buffer");
        }

        self.scratch.clear();
        scene.take_updates(MAX_UPDATES_PER_FRAME, &mut self.scratch);
        let (update_first, update_count) = if self.scratch.is_empty() {
            (0, 0)
        } else {
            let bytes = bytes_of(&self.scratch);
            // Elements are 112 bytes (not a power of two): over-allocate one and start at the
            // next element boundary of the ring.
            let element = InstanceUpdate::SIZE as u64;
            let slice = self.ring.alloc(device, bytes.len() as u64 + element, 16)?;
            let pad = (element - slice.offset % element) % element;
            slice.bytes[pad as usize..pad as usize + bytes.len()].copy_from_slice(bytes);
            (
                ((slice.offset + pad) / element) as u32,
                self.scratch.len() as u32,
            )
        };
        fe_core::stat_set!("render.instance_updates", i64::from(update_count));
        fe_core::stat_set!("render.instances", scene.len() as i64);

        let aspect = size.0 as f32 / size.1.max(1) as f32;
        let view_projection = scene.camera.view_projection(aspect);
        let planes = Frustum::from_view_projection(&view_projection).to_arrays();
        let light = scene.light.normalize_or_zero();
        let frame = SceneFrame {
            view_projection: view_projection.transpose().to_cols_array_2d(),
            plane0: planes[0],
            plane1: planes[1],
            plane2: planes[2],
            plane3: planes[3],
            plane4: planes[4],
            plane5: planes[5],
            light: [light.x, light.y, light.z, 0.25],
            background: [
                scene.background[0],
                scene.background[1],
                scene.background[2],
                1.0,
            ],
        };
        let bytes = bytes_of(std::slice::from_ref(&frame));
        let slice = self.ring.alloc(device, bytes.len() as u64, 256)?;
        slice.bytes.copy_from_slice(bytes);
        Ok(SceneFrameData {
            frame_constants: slice.gpu_address,
            update_first,
            update_count,
            clear,
            slots: needed,
        })
    }

    /// Adds the scene's passes to `graph`, drawing into `target` (a render target of this
    /// renderer's format, sized `size`). `slot` is the frame-in-flight slot of
    /// [`SceneRenderer::prepare`].
    pub fn add_passes<'a>(
        &'a mut self,
        graph: &mut RenderGraph<'a>,
        target: ResourceId,
        size: (u32, u32),
        frame: SceneFrameData,
        slot: usize,
    ) {
        let instances_buffer = self.instances.as_ref().expect("prepared");
        let instances = graph.import_buffer(
            "instances",
            instances_buffer,
            self.instances_state,
            BufferAccess::ShaderRead,
        );
        self.instances_state = BufferAccess::ShaderRead;
        let meshes = graph.import_buffer(
            "meshes",
            &self.meshes,
            BufferAccess::ShaderRead,
            BufferAccess::ShaderRead,
        );
        let vertices = graph.import_buffer(
            "vertices",
            &self.vertices,
            BufferAccess::ShaderRead,
            BufferAccess::ShaderRead,
        );
        let stats_slot = slot % self.stats.len();
        self.stats[stats_slot].1 = true;
        let stats = graph.import_buffer(
            "scene stats",
            &self.stats[stats_slot].0,
            BufferAccess::CopyDest,
            BufferAccess::CopyDest,
        );
        let args = graph.create_buffer(
            "draw args",
            u64::from(self.mesh_count) * DrawArgs::SIZE as u64,
        );
        let visible = graph.create_buffer(
            "visible instances",
            u64::from(self.mesh_count) * u64::from(self.capacity) * 4,
        );
        let scene_color = graph.create_texture(
            "scene color",
            size.0,
            size.1,
            SCENE_COLOR_FORMAT,
            TextureUsage {
                render_target: true,
                sampled: true,
                ..TextureUsage::default()
            },
        );
        let depth = graph.create_texture(
            "depth",
            size.0,
            size.1,
            Format::D32Float,
            TextureUsage {
                depth_stencil: true,
                ..TextureUsage::default()
            },
        );

        const INSTANCE: BufferView = BufferView::Structured {
            stride: GpuInstance::SIZE as u32,
        };
        const MESH: BufferView = BufferView::Structured {
            stride: GpuMesh::SIZE as u32,
        };
        const VERTEX: BufferView = BufferView::Structured {
            stride: SceneVertex::SIZE as u32,
        };
        const ARGS: BufferView = BufferView::Structured {
            stride: DrawArgs::SIZE as u32,
        };
        const INDEX: BufferView = BufferView::Structured { stride: 4 };

        let (capacity, mesh_count) = (self.capacity, self.mesh_count);
        let pipelines = &self.pipelines;
        let base = SceneParams {
            capacity,
            mesh_count,
            slots: frame.slots,
            ..SceneParams::default()
        };
        let constants = |cmd: &mut fe_rhi_d3d12::CommandList, params: &SceneParams| {
            cmd.set_constants(params).map_err(|e| invalid(e.0))
        };
        let groups = |n: u32| n.div_ceil(GROUP).max(1);

        if frame.clear {
            graph
                .add_pass("scene-clear")
                .buffer(instances, BufferUse::Storage(INSTANCE))
                .execute(move |ctx| {
                    ctx.cmd.set_compute_pipeline(&pipelines.clear);
                    constants(
                        ctx.cmd,
                        &SceneParams {
                            instances: ctx.res.buffer_uav(instances, INSTANCE),
                            ..base
                        },
                    )?;
                    ctx.cmd.dispatch(groups(capacity), 1, 1);
                    Ok(())
                });
        }
        if frame.update_count > 0 {
            let updates = self.updates_srv.index();
            graph
                .add_pass("scene-upload")
                .buffer(instances, BufferUse::Storage(INSTANCE))
                .execute(move |ctx| {
                    ctx.cmd.set_compute_pipeline(&pipelines.scatter);
                    constants(
                        ctx.cmd,
                        &SceneParams {
                            instances: ctx.res.buffer_uav(instances, INSTANCE),
                            updates,
                            update_first: frame.update_first,
                            update_count: frame.update_count,
                            ..base
                        },
                    )?;
                    ctx.cmd.dispatch(groups(frame.update_count), 1, 1);
                    Ok(())
                });
        }
        graph
            .add_pass("cull-reset")
            .buffer(meshes, BufferUse::ShaderRead(MESH))
            .buffer(args, BufferUse::Storage(ARGS))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&pipelines.cull_reset);
                constants(
                    ctx.cmd,
                    &SceneParams {
                        meshes: ctx.res.buffer_srv(meshes, MESH),
                        args: ctx.res.buffer_uav(args, ARGS),
                        ..base
                    },
                )?;
                ctx.cmd.dispatch(groups(mesh_count), 1, 1);
                Ok(())
            });
        graph
            .add_pass("cull")
            .buffer(instances, BufferUse::ShaderRead(INSTANCE))
            .buffer(args, BufferUse::Storage(ARGS))
            .buffer(visible, BufferUse::Storage(INDEX))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&pipelines.cull);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                constants(
                    ctx.cmd,
                    &SceneParams {
                        instances: ctx.res.buffer_srv(instances, INSTANCE),
                        args: ctx.res.buffer_uav(args, ARGS),
                        visible: ctx.res.buffer_uav(visible, INDEX),
                        ..base
                    },
                )?;
                ctx.cmd.dispatch(groups(frame.slots), 1, 1);
                Ok(())
            });
        let signature = &self.signature;
        graph
            .add_pass("scene")
            .texture(scene_color, TextureUse::RenderTarget)
            .texture(depth, TextureUse::DepthWrite)
            .buffer(instances, BufferUse::ShaderRead(INSTANCE))
            .buffer(meshes, BufferUse::ShaderRead(MESH))
            .buffer(vertices, BufferUse::ShaderRead(VERTEX))
            .buffer(visible, BufferUse::ShaderRead(INDEX))
            .buffer(args, BufferUse::Indirect)
            .execute(move |ctx| {
                ctx.cmd.begin_render_depth(
                    &[ctx.res.rtv(scene_color)],
                    None,
                    Some(ctx.res.dsv(depth)),
                    Some(fe_rhi::DEPTH_CLEAR),
                );
                ctx.cmd.set_graphics_pipeline(&pipelines.background);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                ctx.cmd.draw(3, 1);
                ctx.cmd.set_graphics_pipeline(&pipelines.draw);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                constants(
                    ctx.cmd,
                    &SceneParams {
                        instances: ctx.res.buffer_srv(instances, INSTANCE),
                        meshes: ctx.res.buffer_srv(meshes, MESH),
                        vertices: ctx.res.buffer_srv(vertices, VERTEX),
                        visible: ctx.res.buffer_srv(visible, INDEX),
                        ..base
                    },
                )?;
                ctx.cmd
                    .draw_indirect(signature, mesh_count, ctx.res.buffer(args), 0, None);
                Ok(())
            });
        graph
            .add_pass("scene-resolve")
            .texture(scene_color, TextureUse::Sampled)
            .texture(target, TextureUse::RenderTarget)
            .execute(move |ctx| {
                ctx.cmd.begin_render(&[ctx.res.rtv(target)], None);
                ctx.cmd.set_graphics_pipeline(&pipelines.resolve);
                constants(
                    ctx.cmd,
                    &SceneParams {
                        scene_color: ctx.res.srv(scene_color),
                        ..base
                    },
                )?;
                ctx.cmd.draw(3, 1);
                Ok(())
            });
        graph
            .add_pass("scene-stats")
            .buffer(args, BufferUse::CopySource)
            .buffer(stats, BufferUse::CopyDest)
            .execute(move |ctx| {
                ctx.cmd.copy_buffer(
                    ctx.res.buffer(stats),
                    ctx.res.buffer(args),
                    u64::from(mesh_count) * DrawArgs::SIZE as u64,
                );
                Ok(())
            });
    }

    /// The command list that used this frame's uploads ends with `fence` (graphics queue).
    pub fn submitted(&mut self, fence: u64) {
        self.ring.submitted(QueueKind::Graphics, fence);
    }
}

/// A GPU buffer initialized with `bytes` (waits for the copy).
fn upload_static(device: &Device, bytes: &[u8], name: &str) -> Result<Buffer> {
    let buffer = device.create_buffer(bytes.len() as u64, MemoryKind::Gpu, name)?;
    let mut upload = device.create_buffer(
        bytes.len() as u64,
        MemoryKind::Upload,
        &format!("{name}.upload"),
    )?;
    upload.upload_mut()[..bytes.len()].copy_from_slice(bytes);
    let mut cmd = device.command_list(QueueKind::Graphics)?;
    cmd.copy_buffer(&buffer, &upload, bytes.len() as u64);
    let done = device.submit(cmd)?;
    device.wait(QueueKind::Graphics, done, 10_000)?;
    Ok(buffer)
}
