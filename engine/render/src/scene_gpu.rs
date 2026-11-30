//! The GPU scene (renderer.md: GPU scene; M2.7, M3.4): meshes, materials and textures on the
//! GPU, a persistent instance buffer with delta (scatter) upload, frustum culling on the GPU
//! into one indexed indirect draw per submesh, and the instanced draw. Per-frame CPU work does
//! not depend on how many instances the scene holds, only on how many changed (plus the small
//! per-draw and per-material tables).
//!
//! - **Geometry:** one vertex buffer (pulled in the vertex shader) and one `u32` index buffer
//!   hold every mesh. Meshes added to the [`Scene`] are appended and the buffers rebuilt before
//!   the next frame (streaming arrives with M3.5).
//! - **Draws:** every submesh is a draw with its own material. Culling appends each visible
//!   instance to every draw of its mesh, into a list sized by that mesh's live instances, so
//!   memory follows the instances, not draws × capacity.
//! - **Materials and textures:** textures are uploaded with all their mips and read bindless;
//!   the material table holds their descriptor indices.
//! - **Tables in GPU memory:** the draw and material tables live in GPU buffers that are
//!   re-uploaded (copied from the upload ring) only when they change; shaders read them per
//!   instance, vertex and pixel, which must not go over PCIe.
//!
//! Frame passes (render graph):
//! `scene-tables` (if changed) → `scene-clear` (new buffer only) → `scene-upload` (if changes)
//! → `cull-reset` → then one of two paths ([`ScenePath`]):
//! - **forward:** `cull` → `scene` (background + `ExecuteIndirect` into the linear HDR
//!   `scene color`);
//! - **visibility buffer** (M4.2, `Engine/Shaders/Visibility`): `vis-clear` → `cull-clusters`
//!   (a regular mesh's chunks into the visible cluster list, a virtual mesh's instance into the
//!   selection list) → `vinstance-args` → `select-clusters` (M4.3: the LOD cut of each virtual
//!   instance) → `cluster-args` → `vis-raster` (mesh shaders; a 64-bit atomic max of depth and
//!   cluster/triangle per pixel) → `vis-shade` (compute: rebuilds each pixel's triangle and
//!   shades it, or a [`DebugView`]);
//!
//! then `scene-resolve` (scene color → sRGB frame; the tonemapper's place, M6) →
//! `scene-stats` (visible counts for readback).

use fe_asset::material::TextureSlot;
use fe_asset::shader::{ShaderLibrary, ShaderStage};
use fe_asset::texture::{PixelFormat, TextureAsset};
use fe_gpu_types::{GpuType, bytes_of};
use fe_math::Frustum;
use fe_rhi::{
    AddressMode, BufferAccess, BufferView, CompareOp, CullMode, DepthState, Filter, Format,
    IndexFormat, MemoryKind, QueueKind, Result, RhiError, TextureLayout, TextureUsage,
};
use fe_rhi_d3d12::{
    Buffer, CommandSignature, ComputePipeline, Descriptor, Device, FOOTPRINT_ALIGNMENT,
    GraphicsPipeline, GraphicsPipelineDesc, GraphicsShaders, Texture, UploadRing,
};

use crate::graph::{BufferUse, RenderGraph, ResourceId, TextureUse};
use crate::mesh::{MaterialData, MeshData};
use crate::scene::Scene;
use crate::types::{
    CHUNK_TRIANGLES, DrawArgs, GpuChunk, GpuDraw, GpuInstance, GpuMaterial, GpuMesh, GpuVCluster,
    InstanceUpdate, MAX_VISIBLE_CLUSTERS, NO_TEXTURE, SceneFrame, SceneParams, SceneVertex,
    VisCluster, VisParams,
};

/// Shader library of the GPU scene.
pub const SCENE_LIBRARY: &str = "Engine/Shaders/Scene";
/// Shader library of the visibility buffer path.
pub const VISIBILITY_LIBRARY: &str = "Engine/Shaders/Visibility";
/// Format of the visibility buffer: 64 bits per pixel (`RWTexture2D<uint64_t>`).
pub const VIS_FORMAT: Format = Format::Rg32Uint;

/// How the scene is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScenePath {
    /// Indexed indirect draws, shaded in the pixel shader (M2.7, M3.4).
    #[default]
    Forward,
    /// Clusters rasterized into a visibility buffer, shaded in compute (M4.2).
    Visibility,
}

impl ScenePath {
    pub fn as_str(self) -> &'static str {
        match self {
            ScenePath::Forward => "forward",
            ScenePath::Visibility => "visibility",
        }
    }
}

/// Debug views of the visibility path (`--vgeo-debug`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugView {
    #[default]
    Off,
    /// A colour per cluster (chunks and virtual geometry clusters).
    Clusters,
    /// A colour per DAG level (chunks are level 0).
    Levels,
    /// A colour per triangle.
    Triangles,
}

impl std::str::FromStr for DebugView {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<DebugView, String> {
        match s {
            "off" => Ok(DebugView::Off),
            "clusters" => Ok(DebugView::Clusters),
            "levels" => Ok(DebugView::Levels),
            "triangles" => Ok(DebugView::Triangles),
            other => Err(format!(
                "debug view is off, clusters, levels or triangles, not '{other}'"
            )),
        }
    }
}

/// The default LOD threshold: a cluster's error projected to the screen, in pixels.
pub const DEFAULT_LOD_THRESHOLD: f32 = 1.0;

impl std::str::FromStr for ScenePath {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<ScenePath, String> {
        match s {
            "forward" => Ok(ScenePath::Forward),
            "visibility" => Ok(ScenePath::Visibility),
            other => Err(format!(
                "scene path is forward or visibility, not '{other}'"
            )),
        }
    }
}
/// Upload memory for instance updates, per-frame tables and frame constants (all frames in
/// flight).
const RING_BYTES: u64 = 16 * 1024 * 1024;
/// Most instance updates uploaded per frame; the rest follow in later frames.
pub const MAX_UPDATES_PER_FRAME: usize = (RING_BYTES / 4) as usize / InstanceUpdate::SIZE;
/// Format of the linear HDR scene color target.
pub const SCENE_COLOR_FORMAT: Format = Format::Rgba16Float;
/// Smallest instance buffer (slots).
const MIN_CAPACITY: u32 = 1024;
const GROUP: u32 = 64;
/// How long a synchronous upload (meshes, textures) may take.
const UPLOAD_TIMEOUT_MS: u32 = 30_000;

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
        .ok_or_else(|| invalid(format!("{} has no entry '{name}'", library.name)))?;
    if e.stage != stage {
        return Err(invalid(format!(
            "{} entry '{name}' is not a {stage:?} shader",
            library.name
        )));
    }
    Ok(&e.bytecode)
}

/// The visibility buffer path's pipelines.
#[derive(Debug)]
struct VisPipelines {
    clear: ComputePipeline,
    cull: ComputePipeline,
    vinstance_args: ComputePipeline,
    select: ComputePipeline,
    args: ComputePipeline,
    raster: GraphicsPipeline,
    shade: ComputePipeline,
    signature: CommandSignature,
    dispatch: CommandSignature,
    digest: [u8; 32],
}

impl VisPipelines {
    fn build(device: &Device, library: &ShaderLibrary) -> Result<VisPipelines> {
        let compute = |name: &str| {
            device.create_compute_pipeline(
                &format!("{VISIBILITY_LIBRARY}:{name}"),
                entry(library, name, ShaderStage::Compute)?,
            )
        };
        let raster = device.create_graphics_pipeline(&GraphicsPipelineDesc {
            name: "Engine/Shaders/Visibility:raster",
            shaders: GraphicsShaders::Mesh {
                amplification: None,
                mesh: entry(library, "vis_ms", ShaderStage::Mesh)?,
                pixel: entry(library, "vis_ps", ShaderStage::Pixel)?,
            },
            color_formats: &[],
            blend: fe_rhi::BlendMode::Opaque,
            cull: CullMode::Back,
            depth: None,
        })?;
        Ok(VisPipelines {
            clear: compute("vis_clear")?,
            cull: compute("cull_clusters")?,
            vinstance_args: compute("vinstance_args")?,
            select: compute("select_clusters")?,
            args: compute("cluster_args")?,
            raster,
            shade: compute("vis_shade")?,
            signature: device.create_dispatch_mesh_signature("fe.scene.vis_dispatch")?,
            dispatch: device.create_dispatch_signature("fe.scene.vis_select_dispatch")?,
            digest: library.digest,
        })
    }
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

/// Every mesh of the scene, CPU copy and GPU buffers.
#[derive(Debug, Default)]
struct Geometry {
    vertices: Vec<SceneVertex>,
    indices: Vec<u32>,
    meshes: Vec<GpuMesh>,
    /// Draw templates (`visible_offset` is filled per frame).
    draws: Vec<GpuDraw>,
    /// Every submesh in runs of at most [`CHUNK_TRIANGLES`] triangles (visibility path).
    chunks: Vec<GpuChunk>,
    /// Every virtual geometry cluster, and every page (all resident until streaming, M4.6).
    vclusters: Vec<GpuVCluster>,
    pages: Vec<u8>,
    vertex_buffer: Option<Buffer>,
    index_buffer: Option<Buffer>,
    mesh_buffer: Option<Buffer>,
    chunk_buffer: Option<Buffer>,
    vcluster_buffer: Option<Buffer>,
    page_buffer: Option<Buffer>,
}

impl Geometry {
    /// Appends `meshes` and rebuilds the GPU buffers (waits for the upload).
    fn add(&mut self, device: &Device, meshes: Vec<MeshData>) -> Result<()> {
        if meshes.is_empty() {
            return Ok(());
        }
        fe_core::profile_scope!("upload meshes");
        for mesh in meshes {
            let mesh_index = self.meshes.len() as u32;
            let base_vertex = self.vertices.len() as u32;
            let first_index = self.indices.len() as u32;
            let first_chunk = self.chunks.len() as u32;
            for s in &mesh.submeshes {
                let triangles = s.index_count / 3;
                for start in (0..triangles).step_by(CHUNK_TRIANGLES as usize) {
                    self.chunks.push(GpuChunk {
                        first_index: first_index + s.first_index + start * 3,
                        triangle_count: (triangles - start).min(CHUNK_TRIANGLES),
                        base_vertex,
                        material: s.material.0,
                    });
                }
            }
            let first_vcluster = self.vclusters.len() as u32;
            if let Some(vgeo) = &mesh.virtual_geometry {
                // Pages land 4-byte aligned in one buffer; clusters point into it.
                let mut page_offsets = Vec::with_capacity(vgeo.pages.len());
                for page in &vgeo.pages {
                    page_offsets.push(self.pages.len() as u32);
                    self.pages.extend_from_slice(&page.bytes);
                    while !self.pages.len().is_multiple_of(4) {
                        self.pages.push(0);
                    }
                }
                for c in &vgeo.clusters {
                    let material = mesh
                        .submeshes
                        .get(c.material as usize)
                        .map_or(crate::mesh::MaterialId::DEFAULT, |s| s.material);
                    self.vclusters.push(GpuVCluster {
                        data_offset: page_offsets[c.page as usize] + c.offset,
                        vertex_count: c.vertex_count,
                        triangle_count: c.triangle_count,
                        attributes: c.attributes,
                        q_min: c.q_min,
                        q_bits: u32::from(c.q_bits[0])
                            | u32::from(c.q_bits[1]) << 8
                            | u32::from(c.q_bits[2]) << 16,
                        origin: vgeo.origin,
                        step: vgeo.step,
                        uv_min: c.uv_min,
                        uv_scale: c.uv_scale,
                        bounds: c.bounds,
                        lod: [
                            c.lod.center[0],
                            c.lod.center[1],
                            c.lod.center[2],
                            c.lod.radius,
                        ],
                        parent_lod: [
                            c.parent_lod.center[0],
                            c.parent_lod.center[1],
                            c.parent_lod.center[2],
                            c.parent_lod.radius,
                        ],
                        lod_error: c.lod.error,
                        parent_error: c.parent_lod.error,
                        material: material.0,
                        level: c.level,
                    });
                }
            }
            self.meshes.push(GpuMesh {
                first_draw: self.draws.len() as u32,
                draw_count: mesh.submeshes.len() as u32,
                first_chunk,
                chunk_count: self.chunks.len() as u32 - first_chunk,
                first_vcluster,
                vcluster_count: self.vclusters.len() as u32 - first_vcluster,
                reserved: [0; 2],
            });
            for s in &mesh.submeshes {
                self.draws.push(GpuDraw {
                    first_index: first_index + s.first_index,
                    index_count: s.index_count,
                    base_vertex,
                    material: s.material.0,
                    visible_offset: 0,
                    mesh: mesh_index,
                    reserved: [0; 2],
                });
            }
            self.vertices.extend(&mesh.vertices);
            self.indices.extend(&mesh.indices);
        }
        // The old buffers retire themselves once the GPU is done with them.
        self.vertex_buffer = Some(upload_static(
            device,
            bytes_of(&self.vertices),
            "fe.scene.vertices",
        )?);
        let index_bytes: Vec<u8> = self.indices.iter().flat_map(|i| i.to_le_bytes()).collect();
        self.index_buffer = Some(upload_static(device, &index_bytes, "fe.scene.indices")?);
        self.mesh_buffer = Some(upload_static(
            device,
            bytes_of(&self.meshes),
            "fe.scene.meshes",
        )?);
        self.chunk_buffer = Some(upload_static(
            device,
            bytes_of(&self.chunks),
            "fe.scene.chunks",
        )?);
        // Placeholders when no mesh is virtual: the passes always bind them, and a structured
        // view needs at least one element (a zero-element view crashes some drivers).
        let mut vcluster_bytes = bytes_of(&self.vclusters).to_vec();
        vcluster_bytes.resize(vcluster_bytes.len().max(GpuVCluster::SIZE), 0);
        self.vcluster_buffer = Some(upload_static(
            device,
            &vcluster_bytes,
            "fe.scene.vclusters",
        )?);
        self.page_buffer = Some(upload_static(device, &self.pages, "fe.scene.vgeo_pages")?);
        tracing::debug!(
            meshes = self.meshes.len(),
            draws = self.draws.len(),
            vertices = self.vertices.len(),
            indices = self.indices.len(),
            "scene geometry"
        );
        Ok(())
    }
}

/// A texture on the GPU and its bindless view.
#[derive(Debug)]
struct GpuTexture {
    #[allow(dead_code, reason = "kept alive while the view is used")]
    texture: Texture,
    srv: Descriptor,
}

/// A table the shaders read (draws, materials): a GPU buffer re-uploaded when its bytes change.
#[derive(Debug, Default)]
struct GpuTable {
    buffer: Option<Buffer>,
    state: Option<BufferAccess>,
    /// The bytes last uploaded.
    uploaded: Vec<u8>,
}

impl GpuTable {
    /// If `bytes` differ from what the buffer holds: stages them in the ring (growing the buffer
    /// if needed) and returns the ring range to copy.
    fn stage(
        &mut self,
        device: &Device,
        ring: &mut UploadRing,
        bytes: &[u8],
        name: &str,
    ) -> Result<Option<(u64, u64)>> {
        if self.buffer.is_some() && self.uploaded == bytes {
            return Ok(None);
        }
        let size = (bytes.len() as u64).max(16);
        if self.buffer.as_ref().is_none_or(|b| b.size() < size) {
            // The old buffer retires itself after the GPU is done with it.
            self.buffer =
                Some(device.create_buffer(size.next_power_of_two(), MemoryKind::Gpu, name)?);
            self.state = None;
        }
        let slice = ring.alloc(device, size, 16)?;
        slice.bytes[..bytes.len()].copy_from_slice(bytes);
        self.uploaded = bytes.to_vec();
        Ok(Some((slice.offset, size)))
    }

    fn buffer(&self) -> &Buffer {
        self.buffer.as_ref().expect("staged before the first frame")
    }
}

const fn rhi_format(format: PixelFormat) -> Format {
    match format {
        PixelFormat::Rgba8 => Format::Rgba8Unorm,
        PixelFormat::Rgba8Srgb => Format::Rgba8UnormSrgb,
        PixelFormat::Bc4 => Format::Bc4Unorm,
        PixelFormat::Bc5 => Format::Bc5Unorm,
        PixelFormat::Bc7 => Format::Bc7Unorm,
        PixelFormat::Bc7Srgb => Format::Bc7UnormSrgb,
    }
}

/// Creates a texture with every mip of `asset` and uploads them (waits for the copy).
fn upload_texture(device: &Device, asset: &TextureAsset) -> Result<GpuTexture> {
    fe_core::profile_scope!("upload texture", asset.name);
    let format = rhi_format(asset.format);
    let texture = device.create_texture_mips(
        asset.width,
        asset.height,
        asset.mips.len() as u32,
        format,
        TextureUsage {
            sampled: true,
            ..TextureUsage::default()
        },
        &format!("fe.texture.{}", asset.name),
    )?;
    let mut footprints = Vec::with_capacity(asset.mips.len());
    let mut offset = 0u64;
    for mip in 0..asset.mips.len() as u32 {
        let fp = device.footprint_mip(&texture, mip).at(offset);
        offset = (offset + fp.total_bytes).next_multiple_of(FOOTPRINT_ALIGNMENT);
        footprints.push(fp);
    }
    let mut upload = device.create_buffer(
        offset,
        MemoryKind::Upload,
        &format!("fe.texture.{}.upload", asset.name),
    )?;
    {
        let bytes = upload.upload_mut();
        for (fp, data) in footprints.iter().zip(&asset.mips) {
            let row = fp.row_bytes as usize;
            if data.len() != row * fp.rows as usize {
                return Err(invalid(format!(
                    "texture '{}' mip {} has {} bytes, the GPU layout needs {}",
                    asset.name,
                    fp.mip,
                    data.len(),
                    row * fp.rows as usize
                )));
            }
            for (r, src) in data.chunks_exact(row).enumerate() {
                let at = (fp.offset() + (r as u64) * u64::from(fp.row_pitch)) as usize;
                bytes[at..at + row].copy_from_slice(src);
            }
        }
    }
    let mut cmd = device.command_list(QueueKind::Graphics)?;
    cmd.texture_barrier(&texture, texture.initial_layout(), TextureLayout::CopyDest);
    for fp in &footprints {
        cmd.copy_buffer_to_texture(&upload, fp, &texture);
    }
    cmd.texture_barrier(
        &texture,
        TextureLayout::CopyDest,
        TextureLayout::ShaderResource,
    );
    let done = device.submit(cmd)?;
    device.wait(QueueKind::Graphics, done, UPLOAD_TIMEOUT_MS)?;
    let srv = device.create_texture_srv(&texture)?;
    Ok(GpuTexture { texture, srv })
}

/// The GPU form of `material` (texture ids resolved to bindless views).
fn gpu_material(material: &MaterialData, textures: &[GpuTexture]) -> GpuMaterial {
    let texture = |slot: TextureSlot| {
        material
            .textures
            .iter()
            .find(|(s, _)| *s == slot)
            .and_then(|(_, id)| textures.get(id.0 as usize))
            .map_or(NO_TEXTURE, |t| t.srv.index())
    };
    GpuMaterial {
        base_color: material.base_color,
        emissive: [
            material.emissive[0],
            material.emissive[1],
            material.emissive[2],
            0.0,
        ],
        metallic: material.metallic,
        roughness: material.roughness,
        alpha_cutoff: material.alpha_cutoff,
        specular: material.specular,
        base_color_texture: texture(TextureSlot::BaseColor),
        normal_texture: texture(TextureSlot::Normal),
        metallic_roughness_texture: texture(TextureSlot::MetallicRoughness),
        roughness_texture: texture(TextureSlot::Roughness),
        metallic_texture: texture(TextureSlot::Metallic),
        occlusion_texture: texture(TextureSlot::Occlusion),
        emissive_texture: texture(TextureSlot::Emissive),
        reserved: 0,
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
    /// Entries of every draw's visible list together.
    visible_total: u32,
    /// Room in the visible cluster list: every live instance's chunks, and every cluster of
    /// every live virtual instance (visibility path).
    cluster_capacity: u32,
    /// Room in the virtual instance list: every live instance of a virtual mesh.
    vinstance_capacity: u32,
    /// Ring ranges of table updates this frame (draws, materials).
    draws_copy: Option<(u64, u64)>,
    materials_copy: Option<(u64, u64)>,
}

/// Draws a [`Scene`] through the render graph.
#[derive(Debug)]
pub struct SceneRenderer {
    pipelines: Pipelines,
    vis: Option<VisPipelines>,
    path: ScenePath,
    lod_threshold: f32,
    debug_view: DebugView,
    /// Tests: per frame slot, a readback of the visible cluster list (count first).
    cluster_readback: Option<Vec<Buffer>>,
    format: Format,
    signature: CommandSignature,
    geometry: Geometry,
    textures: Vec<GpuTexture>,
    materials: Vec<GpuMaterial>,
    materials_version: u64,
    sampler: Descriptor,
    instances: Option<Buffer>,
    instances_state: BufferAccess,
    capacity: u32,
    ring: UploadRing,
    /// The ring viewed as structured buffers of instance updates.
    updates_srv: Descriptor,
    scratch: Vec<InstanceUpdate>,
    draw_table: Vec<GpuDraw>,
    draws_gpu: GpuTable,
    materials_gpu: GpuTable,
    /// Table uploads so far (draws and materials counted separately).
    table_uploads: u64,
    /// Per frame-in-flight slot: visible counts per draw, read when the slot comes around.
    stats: Vec<(Buffer, bool)>,
    visible: u64,
}

impl SceneRenderer {
    /// Builds the pipelines and the per-frame resources. Meshes, materials and textures come
    /// from the [`Scene`] in [`SceneRenderer::prepare`].
    pub fn new(
        device: &Device,
        library: &ShaderLibrary,
        format: Format,
        frames_in_flight: usize,
    ) -> Result<SceneRenderer> {
        let pipelines = Pipelines::build(device, library, format)?;
        let signature = device.create_draw_indexed_signature(
            (std::mem::offset_of!(SceneParams, draw) / 4) as u32,
            "fe.scene.draw_signature",
        )?;
        let ring = UploadRing::new(device, RING_BYTES, "fe.scene.upload")?;
        let updates_srv = device.create_buffer_srv(
            ring.buffer(),
            BufferView::Structured {
                stride: InstanceUpdate::SIZE as u32,
            },
        )?;
        Ok(SceneRenderer {
            pipelines,
            vis: None,
            path: ScenePath::Forward,
            lod_threshold: DEFAULT_LOD_THRESHOLD,
            debug_view: DebugView::Off,
            cluster_readback: None,
            format,
            signature,
            geometry: Geometry::default(),
            textures: Vec::new(),
            materials: Vec::new(),
            materials_version: 0,
            sampler: device.create_sampler(Filter::Anisotropic, AddressMode::Wrap)?,
            instances: None,
            instances_state: BufferAccess::None,
            capacity: 0,
            ring,
            updates_srv,
            scratch: Vec::new(),
            draw_table: Vec::new(),
            draws_gpu: GpuTable::default(),
            materials_gpu: GpuTable::default(),
            table_uploads: 0,
            stats: (0..frames_in_flight.max(1))
                .map(|_| Ok((stats_buffer(device, 1)?, false)))
                .collect::<Result<Vec<_>>>()?,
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

    /// Adds the visibility buffer path's pipelines (`Engine/Shaders/Visibility`), or rebuilds
    /// them from a reloaded library; `Ok(false)` if unchanged.
    pub fn enable_visibility(&mut self, device: &Device, library: &ShaderLibrary) -> Result<bool> {
        if self
            .vis
            .as_ref()
            .is_some_and(|v| v.digest == library.digest)
        {
            return Ok(false);
        }
        self.vis = Some(VisPipelines::build(device, library)?);
        Ok(true)
    }

    /// Chooses how the scene is drawn. The visibility path needs
    /// [`SceneRenderer::enable_visibility`] first.
    pub fn set_path(&mut self, path: ScenePath) -> Result<()> {
        if path == ScenePath::Visibility && self.vis.is_none() {
            return Err(invalid(format!(
                "the visibility path needs {VISIBILITY_LIBRARY}"
            )));
        }
        self.path = path;
        Ok(())
    }

    /// How the scene is drawn.
    pub fn path(&self) -> ScenePath {
        self.path
    }

    /// The LOD threshold of virtual geometry: a cluster's error on screen, in pixels.
    pub fn set_lod_threshold(&mut self, pixels: f32) {
        self.lod_threshold = pixels.max(0.0);
    }

    pub fn set_debug_view(&mut self, view: DebugView) {
        self.debug_view = view;
    }

    /// Tests: copy the visible cluster list of every frame to a readback (see
    /// [`SceneRenderer::visible_clusters`]).
    pub fn capture_clusters(&mut self, device: &Device, max_clusters: u32) -> Result<()> {
        let size = 16 + u64::from(max_clusters.max(1)) * VisCluster::SIZE as u64;
        self.cluster_readback = Some(
            (0..self.stats.len())
                .map(|_| device.create_buffer(size, MemoryKind::Readback, "fe.scene.clusters"))
                .collect::<Result<_>>()?,
        );
        Ok(())
    }

    /// Tests: frame slot `slot`'s visible clusters (after the GPU finished it), as
    /// `(instance slot, chunk or virtual cluster with VGEO_CLUSTER)`.
    pub fn visible_clusters(&self, slot: usize) -> Vec<VisCluster> {
        let Some(buffers) = &self.cluster_readback else {
            return Vec::new();
        };
        let bytes = buffers[slot % buffers.len()].readback();
        let count = u32::from_le_bytes(bytes[0..4].try_into().expect("4 bytes")) as usize;
        let room = (bytes.len() - 16) / VisCluster::SIZE;
        (0..count.min(room))
            .map(|i| {
                let at = 16 + i * VisCluster::SIZE;
                let word =
                    |k: usize| u32::from_le_bytes(bytes[at + k..at + k + 4].try_into().expect("4"));
                VisCluster {
                    instance: word(0),
                    chunk: word(4),
                }
            })
            .collect()
    }

    /// Instances the GPU drew in the last frame read back (all draws).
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

    /// Draws (submeshes of every mesh).
    pub fn draw_count(&self) -> usize {
        self.geometry.draws.len()
    }

    /// The draw table of the last prepared frame: each draw's mesh, material and visible-list
    /// offset (tests).
    pub fn draw_table(&self) -> &[GpuDraw] {
        &self.draw_table
    }

    /// Draw and material table uploads so far: they happen only when a table changed.
    pub fn table_uploads(&self) -> u64 {
        self.table_uploads
    }

    /// Textures on the GPU.
    pub fn texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Readback of frame slot `slot`'s visible counts per draw (tests; valid once the GPU has
    /// finished that frame).
    pub fn visible_counts(&self, slot: usize) -> Vec<u32> {
        let buffer = &self.stats[slot % self.stats.len()].0;
        let bytes = buffer.readback();
        let draws = (bytes.len() / DrawArgs::SIZE).min(self.geometry.draws.len());
        (0..draws)
            .map(|d| {
                let at = d * DrawArgs::SIZE + 8;
                u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
            })
            .collect()
    }

    /// Copies `data` into the ring at an element boundary of `element` bytes; the index of its
    /// first element in the ring viewed as `StructuredBuffer<T>`.
    fn ring_elements(&mut self, device: &Device, data: &[u8], element: usize) -> Result<u32> {
        let element = element as u64;
        // Over-allocate one element and start at the next element boundary of the ring.
        let slice = self.ring.alloc(device, data.len() as u64 + element, 16)?;
        let pad = (element - slice.offset % element) % element;
        slice.bytes[pad as usize..pad as usize + data.len()].copy_from_slice(data);
        Ok(((slice.offset + pad) / element) as u32)
    }

    /// Before recording frame slot `slot` (whose previous GPU use has finished): uploads new
    /// meshes and textures, reads that slot's visible counts, grows the instance buffer if
    /// needed, and uploads pending changes (at most [`MAX_UPDATES_PER_FRAME`]), the draw and
    /// material tables and the frame constants.
    pub fn prepare(
        &mut self,
        device: &Device,
        scene: &mut Scene,
        size: (u32, u32),
        slot: usize,
    ) -> Result<SceneFrameData> {
        fe_core::profile_scope!("scene prepare");
        let draws_before = self.geometry.draws.len();
        self.geometry.add(device, scene.take_new_meshes())?;
        for asset in scene.take_new_textures() {
            let texture = upload_texture(device, &asset)?;
            self.textures.push(texture);
        }
        let (materials, version) = scene.materials();
        if version != self.materials_version {
            self.materials = materials
                .iter()
                .map(|m| gpu_material(m, &self.textures))
                .collect();
            self.materials_version = version;
        }

        let stats_slot = slot % self.stats.len();
        if self.geometry.draws.len() != draws_before {
            // More draws: bigger stats readbacks (their old counts no longer line up).
            for entry in &mut self.stats {
                *entry = (stats_buffer(device, self.geometry.draws.len())?, false);
            }
        }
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
            let bytes = bytes_of(&self.scratch).to_vec();
            (
                self.ring_elements(device, &bytes, InstanceUpdate::SIZE)?,
                self.scratch.len() as u32,
            )
        };
        fe_core::stat_set!("render.instance_updates", i64::from(update_count));
        fe_core::stat_set!("render.instances", scene.len() as i64);

        // Every draw's visible list has room for every live instance of its mesh.
        let counts = scene.mesh_instances();
        let mut visible_total = 0u32;
        self.draw_table.clear();
        for draw in &self.geometry.draws {
            self.draw_table.push(GpuDraw {
                visible_offset: visible_total,
                ..*draw
            });
            visible_total += counts.get(draw.mesh as usize).copied().unwrap_or(0);
        }
        let cluster_capacity = counts
            .iter()
            .zip(&self.geometry.meshes)
            .map(|(n, m)| {
                // A virtual instance draws at most every one of its clusters.
                let per = if m.vcluster_count > 0 {
                    m.vcluster_count
                } else {
                    m.chunk_count
                };
                u64::from(*n) * u64::from(per)
            })
            .sum::<u64>()
            .min(u64::from(MAX_VISIBLE_CLUSTERS)) as u32;
        let vinstance_capacity = counts
            .iter()
            .zip(&self.geometry.meshes)
            .filter(|(_, m)| m.vcluster_count > 0)
            .map(|(n, _)| *n)
            .sum::<u32>();
        let draws_copy = self.draws_gpu.stage(
            device,
            &mut self.ring,
            bytes_of(&self.draw_table),
            "fe.scene.draws",
        )?;
        let materials_copy = self.materials_gpu.stage(
            device,
            &mut self.ring,
            bytes_of(&self.materials),
            "fe.scene.materials",
        )?;
        self.table_uploads += u64::from(draws_copy.is_some()) + u64::from(materials_copy.is_some());

        let aspect = size.0 as f32 / size.1.max(1) as f32;
        let view_projection = scene.camera.view_projection(aspect);
        let inverse_view_projection = view_projection.inverse();
        let planes = Frustum::from_view_projection(&view_projection).to_arrays();
        let light = scene.light.normalize_or_zero();
        let eye = scene.camera.position;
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
            camera: [eye.x, eye.y, eye.z, 1.0],
            sampler: self.sampler.index(),
            reserved: [0; 3],
            inverse_view_projection: inverse_view_projection.transpose().to_cols_array_2d(),
            viewport: [
                size.0 as f32,
                size.1 as f32,
                1.0 / size.0.max(1) as f32,
                1.0 / size.1.max(1) as f32,
            ],
            vis: [
                needed,
                self.geometry.meshes.len() as u32,
                cluster_capacity,
                vinstance_capacity,
            ],
            lod: [
                size.1 as f32 / (2.0 * (scene.camera.fov_y * 0.5).tan()),
                self.lod_threshold,
                0.0,
                0.0,
            ],
            debug: [self.debug_view as u32, 0, 0, 0],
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
            visible_total,
            cluster_capacity,
            vinstance_capacity,
            draws_copy,
            materials_copy,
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
        let geometry = &self.geometry;
        let (Some(vertex_buffer), Some(index_buffer), Some(mesh_buffer)) = (
            geometry.vertex_buffer.as_ref(),
            geometry.index_buffer.as_ref(),
            geometry.mesh_buffer.as_ref(),
        ) else {
            unreachable!("prepare uploads the built-in meshes before the first frame");
        };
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
            mesh_buffer,
            BufferAccess::ShaderRead,
            BufferAccess::ShaderRead,
        );
        let vertices = graph.import_buffer(
            "vertices",
            vertex_buffer,
            BufferAccess::ShaderRead,
            BufferAccess::ShaderRead,
        );
        let indices = graph.import_buffer(
            "indices",
            index_buffer,
            BufferAccess::IndexBuffer,
            BufferAccess::IndexBuffer,
        );
        let index_bytes = (geometry.indices.len() * 4) as u32;
        let import_table = |table: &mut GpuTable| {
            table
                .state
                .replace(BufferAccess::ShaderRead)
                .unwrap_or(BufferAccess::None)
        };
        let draws_from = import_table(&mut self.draws_gpu);
        let materials_from = import_table(&mut self.materials_gpu);
        let draws = graph.import_buffer(
            "draws",
            self.draws_gpu.buffer(),
            draws_from,
            BufferAccess::ShaderRead,
        );
        let materials = graph.import_buffer(
            "materials",
            self.materials_gpu.buffer(),
            materials_from,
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
        let draw_count = geometry.draws.len() as u32;
        let mesh_count = geometry.meshes.len() as u32;
        let args = graph.create_buffer("draw args", u64::from(draw_count) * DrawArgs::SIZE as u64);
        let visible = graph.create_buffer(
            "visible instances",
            u64::from(frame.visible_total.max(1)) * 4,
        );
        let visibility = self.path == ScenePath::Visibility;
        let scene_color = graph.create_texture(
            "scene color",
            size.0,
            size.1,
            SCENE_COLOR_FORMAT,
            TextureUsage {
                render_target: !visibility,
                sampled: true,
                storage: visibility,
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
        const DRAW: BufferView = BufferView::Structured {
            stride: GpuDraw::SIZE as u32,
        };
        const MATERIAL: BufferView = BufferView::Structured {
            stride: GpuMaterial::SIZE as u32,
        };

        let capacity = self.capacity;
        let pipelines = &self.pipelines;
        let base = SceneParams {
            capacity,
            mesh_count,
            draw_count,
            slots: frame.slots,
            ..SceneParams::default()
        };
        let constants = |cmd: &mut fe_rhi_d3d12::CommandList, params: &SceneParams| {
            cmd.set_constants(params).map_err(|e| invalid(e.0))
        };
        let groups = |n: u32| n.div_ceil(GROUP).max(1);

        if frame.draws_copy.is_some() || frame.materials_copy.is_some() {
            let ring = self.ring.buffer();
            graph
                .add_pass("scene-tables")
                .buffer(draws, BufferUse::CopyDest)
                .buffer(materials, BufferUse::CopyDest)
                .execute(move |ctx| {
                    for (table, copy) in
                        [(draws, frame.draws_copy), (materials, frame.materials_copy)]
                    {
                        if let Some((offset, size)) = copy {
                            ctx.cmd.copy_buffer_region(
                                ctx.res.buffer(table),
                                0,
                                ring,
                                offset,
                                size,
                            );
                        }
                    }
                    Ok(())
                });
        }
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
            .buffer(draws, BufferUse::ShaderRead(DRAW))
            .buffer(args, BufferUse::Storage(ARGS))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&pipelines.cull_reset);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                constants(
                    ctx.cmd,
                    &SceneParams {
                        draws: ctx.res.buffer_srv(draws, DRAW),
                        args: ctx.res.buffer_uav(args, ARGS),
                        ..base
                    },
                )?;
                ctx.cmd.dispatch(groups(draw_count), 1, 1);
                Ok(())
            });
        if visibility {
            let vis = self.vis.as_ref().expect("set_path checks the pipelines");
            let chunk_buffer = geometry
                .chunk_buffer
                .as_ref()
                .expect("uploaded with the meshes");
            let chunks = graph.import_buffer(
                "chunks",
                chunk_buffer,
                BufferAccess::ShaderRead,
                BufferAccess::ShaderRead,
            );
            let vclusters = graph.import_buffer(
                "vgeo clusters",
                geometry
                    .vcluster_buffer
                    .as_ref()
                    .expect("uploaded with the meshes"),
                BufferAccess::ShaderRead,
                BufferAccess::ShaderRead,
            );
            let pages = graph.import_buffer(
                "vgeo pages",
                geometry
                    .page_buffer
                    .as_ref()
                    .expect("uploaded with the meshes"),
                BufferAccess::ShaderRead,
                BufferAccess::ShaderRead,
            );
            let readback = self
                .cluster_readback
                .as_ref()
                .map(|r| &r[slot % r.len()])
                .map(|b| {
                    graph.import_buffer(
                        "cluster readback",
                        b,
                        BufferAccess::CopyDest,
                        BufferAccess::CopyDest,
                    )
                });
            add_visibility_passes(
                graph,
                vis,
                VisInputs {
                    instances,
                    meshes,
                    vertices,
                    materials,
                    args,
                    chunks,
                    indices,
                    scene_color,
                    vclusters,
                    pages,
                    readback,
                },
                size,
                frame,
            );
        }
        if !visibility {
            graph
                .add_pass("cull")
                .buffer(instances, BufferUse::ShaderRead(INSTANCE))
                .buffer(meshes, BufferUse::ShaderRead(MESH))
                .buffer(draws, BufferUse::ShaderRead(DRAW))
                .buffer(args, BufferUse::Storage(ARGS))
                .buffer(visible, BufferUse::Storage(INDEX))
                .execute(move |ctx| {
                    ctx.cmd.set_compute_pipeline(&pipelines.cull);
                    ctx.cmd.set_frame_constants(frame.frame_constants);
                    constants(
                        ctx.cmd,
                        &SceneParams {
                            instances: ctx.res.buffer_srv(instances, INSTANCE),
                            meshes: ctx.res.buffer_srv(meshes, MESH),
                            draws: ctx.res.buffer_srv(draws, DRAW),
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
                .buffer(vertices, BufferUse::ShaderRead(VERTEX))
                .buffer(draws, BufferUse::ShaderRead(DRAW))
                .buffer(materials, BufferUse::ShaderRead(MATERIAL))
                .buffer(indices, BufferUse::Index)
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
                    ctx.cmd.set_index_buffer(
                        ctx.res.buffer(indices),
                        0,
                        index_bytes,
                        IndexFormat::U32,
                    );
                    constants(
                        ctx.cmd,
                        &SceneParams {
                            instances: ctx.res.buffer_srv(instances, INSTANCE),
                            vertices: ctx.res.buffer_srv(vertices, VERTEX),
                            draws: ctx.res.buffer_srv(draws, DRAW),
                            materials: ctx.res.buffer_srv(materials, MATERIAL),
                            visible: ctx.res.buffer_srv(visible, INDEX),
                            ..base
                        },
                    )?;
                    ctx.cmd
                        .draw_indirect(signature, draw_count, ctx.res.buffer(args), 0, None);
                    Ok(())
                });
        }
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
                    u64::from(draw_count) * DrawArgs::SIZE as u64,
                );
                Ok(())
            });
    }

    /// The command list that used this frame's uploads ends with `fence` (graphics queue).
    pub fn submitted(&mut self, fence: u64) {
        self.ring.submitted(QueueKind::Graphics, fence);
    }
}

/// Resources the visibility passes use.
struct VisInputs {
    instances: ResourceId,
    meshes: ResourceId,
    vertices: ResourceId,
    materials: ResourceId,
    args: ResourceId,
    chunks: ResourceId,
    indices: ResourceId,
    scene_color: ResourceId,
    vclusters: ResourceId,
    pages: ResourceId,
    readback: Option<ResourceId>,
}

/// The visibility buffer path: clear, cull into clusters, select virtual clusters, raster,
/// shade.
fn add_visibility_passes<'a>(
    graph: &mut RenderGraph<'a>,
    vis: &'a VisPipelines,
    r: VisInputs,
    size: (u32, u32),
    frame: SceneFrameData,
) {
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
    const U32: BufferView = BufferView::Structured { stride: 4 };
    const MATERIAL: BufferView = BufferView::Structured {
        stride: GpuMaterial::SIZE as u32,
    };
    const CHUNK: BufferView = BufferView::Structured {
        stride: GpuChunk::SIZE as u32,
    };
    const CLUSTER: BufferView = BufferView::Structured {
        stride: VisCluster::SIZE as u32,
    };
    const VCLUSTER: BufferView = BufferView::Structured {
        stride: GpuVCluster::SIZE as u32,
    };
    const RAW: BufferView = BufferView::Raw;
    let capacity = frame.cluster_capacity;
    let clusters = graph.create_buffer(
        "visible clusters",
        u64::from(capacity.max(1)) * VisCluster::SIZE as u64,
    );
    // Count, then the mesh dispatch's group counts (indirect arguments at byte 4).
    let count = graph.create_buffer("visible cluster count", 16);
    let total = graph.create_buffer("visible cluster total", 16);
    // Virtual instances: the count at element 0 (select-clusters reads it there, beside the
    // indirect arguments in `vcount`), the instance slots after it.
    let vinstances = graph.create_buffer(
        "virtual instances",
        u64::from(frame.vinstance_capacity + 1) * 4,
    );
    let vcount = graph.create_buffer("virtual instance count", 16);
    let vis_texture = graph.create_texture(
        "visibility",
        size.0,
        size.1,
        VIS_FORMAT,
        TextureUsage {
            sampled: true,
            storage: true,
            ..TextureUsage::default()
        },
    );
    let constants = |cmd: &mut fe_rhi_d3d12::CommandList, params: &VisParams| {
        cmd.set_constants(params).map_err(|e| invalid(e.0))
    };
    let tiles = (size.0.div_ceil(8), size.1.div_ceil(8));
    graph
        .add_pass("vis-clear")
        .texture(vis_texture, TextureUse::Storage)
        .buffer(count, BufferUse::Storage(U32))
        .buffer(vcount, BufferUse::Storage(U32))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.clear);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            constants(
                ctx.cmd,
                &VisParams {
                    vis: ctx.res.uav(vis_texture),
                    cluster_count: ctx.res.buffer_uav(count, U32),
                    vinstance_count: ctx.res.buffer_uav(vcount, U32),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd.dispatch(tiles.0, tiles.1, 1);
            Ok(())
        });
    graph
        .add_pass("cull-clusters")
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.meshes, BufferUse::ShaderRead(MESH))
        .buffer(r.args, BufferUse::Storage(ARGS))
        .buffer(count, BufferUse::Storage(U32))
        .buffer(clusters, BufferUse::Storage(CLUSTER))
        .buffer(vcount, BufferUse::Storage(U32))
        .buffer(vinstances, BufferUse::Storage(U32))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.cull);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            constants(
                ctx.cmd,
                &VisParams {
                    instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                    meshes: ctx.res.buffer_srv(r.meshes, MESH),
                    args: ctx.res.buffer_uav(r.args, ARGS),
                    cluster_count: ctx.res.buffer_uav(count, U32),
                    clusters: ctx.res.buffer_uav(clusters, CLUSTER),
                    vinstance_count: ctx.res.buffer_uav(vcount, U32),
                    vinstances: ctx.res.buffer_uav(vinstances, U32),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd.dispatch(frame.slots.div_ceil(GROUP).max(1), 1, 1);
            Ok(())
        });
    graph
        .add_pass("vinstance-args")
        .buffer(vcount, BufferUse::Storage(U32))
        .buffer(vinstances, BufferUse::Storage(U32))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.vinstance_args);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            constants(
                ctx.cmd,
                &VisParams {
                    vinstance_count: ctx.res.buffer_uav(vcount, U32),
                    vinstances: ctx.res.buffer_uav(vinstances, U32),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd.dispatch(1, 1, 1);
            Ok(())
        });
    graph
        .add_pass("select-clusters")
        .buffer(vcount, BufferUse::Indirect)
        .buffer(vinstances, BufferUse::ShaderRead(U32))
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.meshes, BufferUse::ShaderRead(MESH))
        .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
        .buffer(count, BufferUse::Storage(U32))
        .buffer(clusters, BufferUse::Storage(CLUSTER))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.select);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            constants(
                ctx.cmd,
                &VisParams {
                    vinstances: ctx.res.buffer_srv(vinstances, U32),
                    instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                    meshes: ctx.res.buffer_srv(r.meshes, MESH),
                    vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                    cluster_count: ctx.res.buffer_uav(count, U32),
                    clusters: ctx.res.buffer_uav(clusters, CLUSTER),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd
                .draw_indirect(&vis.dispatch, 1, ctx.res.buffer(vcount), 4, None);
            Ok(())
        });
    graph
        .add_pass("cluster-args")
        .buffer(count, BufferUse::Storage(U32))
        .buffer(total, BufferUse::Storage(U32))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.args);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            constants(
                ctx.cmd,
                &VisParams {
                    cluster_count: ctx.res.buffer_uav(count, U32),
                    cluster_total: ctx.res.buffer_uav(total, U32),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd.dispatch(1, 1, 1);
            Ok(())
        });
    graph
        .add_pass("vis-raster")
        .texture(vis_texture, TextureUse::Storage)
        .buffer(count, BufferUse::Indirect)
        .buffer(total, BufferUse::ShaderRead(U32))
        .buffer(clusters, BufferUse::ShaderRead(CLUSTER))
        .buffer(r.chunks, BufferUse::ShaderRead(CHUNK))
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.vertices, BufferUse::ShaderRead(VERTEX))
        .buffer(r.indices, BufferUse::ShaderRead(U32))
        .buffer(r.materials, BufferUse::ShaderRead(MATERIAL))
        .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
        .buffer(r.pages, BufferUse::ShaderRead(RAW))
        .execute(move |ctx| {
            ctx.cmd.begin_render_size(size);
            ctx.cmd.set_graphics_pipeline(&vis.raster);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            constants(
                ctx.cmd,
                &VisParams {
                    vis: ctx.res.uav(vis_texture),
                    cluster_total: ctx.res.buffer_srv(total, U32),
                    clusters: ctx.res.buffer_srv(clusters, CLUSTER),
                    chunks: ctx.res.buffer_srv(r.chunks, CHUNK),
                    instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                    vertices: ctx.res.buffer_srv(r.vertices, VERTEX),
                    indices: ctx.res.buffer_srv(r.indices, U32),
                    materials: ctx.res.buffer_srv(r.materials, MATERIAL),
                    vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                    pages: ctx.res.buffer_srv(r.pages, RAW),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd
                .draw_indirect(&vis.signature, 1, ctx.res.buffer(count), 4, None);
            Ok(())
        });
    graph
        .add_pass("vis-shade")
        .texture(vis_texture, TextureUse::Sampled)
        .texture(r.scene_color, TextureUse::Storage)
        .buffer(clusters, BufferUse::ShaderRead(CLUSTER))
        .buffer(r.chunks, BufferUse::ShaderRead(CHUNK))
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.vertices, BufferUse::ShaderRead(VERTEX))
        .buffer(r.indices, BufferUse::ShaderRead(U32))
        .buffer(r.materials, BufferUse::ShaderRead(MATERIAL))
        .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
        .buffer(r.pages, BufferUse::ShaderRead(RAW))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.shade);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            constants(
                ctx.cmd,
                &VisParams {
                    vis: ctx.res.srv(vis_texture),
                    scene_color: ctx.res.uav(r.scene_color),
                    clusters: ctx.res.buffer_srv(clusters, CLUSTER),
                    chunks: ctx.res.buffer_srv(r.chunks, CHUNK),
                    instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                    vertices: ctx.res.buffer_srv(r.vertices, VERTEX),
                    indices: ctx.res.buffer_srv(r.indices, U32),
                    materials: ctx.res.buffer_srv(r.materials, MATERIAL),
                    vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                    pages: ctx.res.buffer_srv(r.pages, RAW),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd.dispatch(tiles.0, tiles.1, 1);
            Ok(())
        });
    if let Some(readback) = r.readback {
        graph
            .add_pass("vis-readback")
            .buffer(total, BufferUse::CopySource)
            .buffer(clusters, BufferUse::CopySource)
            .buffer(readback, BufferUse::CopyDest)
            .execute(move |ctx| {
                let dest = ctx.res.buffer(readback);
                ctx.cmd
                    .copy_buffer_region(dest, 0, ctx.res.buffer(total), 0, 16);
                let room = dest.size() - 16;
                let list = ctx.res.buffer(clusters);
                ctx.cmd
                    .copy_buffer_region(dest, 16, list, 0, room.min(list.size()));
                Ok(())
            });
    }
}

/// A readback of `draws` draws' arguments.
fn stats_buffer(device: &Device, draws: usize) -> Result<Buffer> {
    device.create_buffer(
        (draws.max(1) * DrawArgs::SIZE) as u64,
        MemoryKind::Readback,
        "fe.scene.stats",
    )
}

/// A GPU buffer initialized with `bytes` (waits for the copy).
fn upload_static(device: &Device, bytes: &[u8], name: &str) -> Result<Buffer> {
    let size = (bytes.len() as u64).max(16);
    let buffer = device.create_buffer(size, MemoryKind::Gpu, name)?;
    let mut upload = device.create_buffer(size, MemoryKind::Upload, &format!("{name}.upload"))?;
    upload.upload_mut()[..bytes.len()].copy_from_slice(bytes);
    let mut cmd = device.command_list(QueueKind::Graphics)?;
    cmd.copy_buffer(&buffer, &upload, size);
    let done = device.submit(cmd)?;
    device.wait(QueueKind::Graphics, done, UPLOAD_TIMEOUT_MS)?;
    Ok(buffer)
}
