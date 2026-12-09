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
//! → `cull-reset` → `light-cull` (M6.3) → with an atmosphere (M6.7), `sky-luts` (when it
//! changed) and `sky` (the tables shading and the background read) → then one of two paths
//! ([`ScenePath`]):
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
use fe_asset::vgeo::PAGE_SIZE;
use fe_gpu_types::{GpuType, bytes_of};
use fe_math::Frustum;
use fe_rhi::{
    AddressMode, BufferAccess, BufferView, CompareOp, CullMode, DepthState, Filter, Format,
    IndexFormat, MemoryKind, QueueKind, Result, RhiError, TextureLayout, TextureUsage,
};
use fe_rhi_d3d12::{
    Buffer, CommandSignature, ComputePipeline, Descriptor, Device, FOOTPRINT_ALIGNMENT,
    GraphicsPipeline, GraphicsPipelineDesc, GraphicsShaders, RenderTargetView, Texture, UploadRing,
};
use std::sync::Arc;

use crate::graph::{BufferUse, RenderGraph, ResourceId, TextureUse};
use crate::mesh::{MaterialData, MeshData, NewTexture};
use crate::scene::Scene;
use crate::types::{
    ATMOSPHERE_FOG, ATMOSPHERE_ON, AtmosphereParams, CHUNK_TRIANGLES, CLUSTER_SLICES, CLUSTER_TILE,
    ClearParams, CompositeParams, CullParams, DebugLineParams, DrawArgs, DrawParams,
    ExposureParams, GI_CACHE, GI_DEBUG, GI_HISTORY, GI_ON, GI_RESTART, GpuBvhNode, GpuCacheEntry,
    GpuChunk, GpuDebugLine, GpuDraw, GpuGiCascade, GpuInstance, GpuLight, GpuMaterial,
    GpuMaterialInstance, GpuMesh, GpuMotion, GpuProbe, GpuScreenProbe, GpuShadowView, GpuVCluster,
    GpuVirtualTexture, InstanceUpdate, LIGHTING_ENERGY_COMPENSATION, LightCullParams,
    MATERIAL_FLAG_MASKED, MATERIAL_PROGRAM_COAT, MATERIAL_PROGRAM_STANDARD, MATERIAL_PROGRAM_UNLIT,
    MATERIAL_TABLE_HEADER, MAX_HZB_LEVELS, MAX_SHADOW_VIEWS, MAX_VISIBLE_CLUSTERS, NO_TEXTURE,
    RT_LIGHT_GRID_CELLS, RT_LIGHT_GRID_CLAMPED, RT_REFERENCE_PIXEL_CENTER, ResolveParams, RtParams,
    SCREEN_PROBES_HISTORY, SCREEN_PROBES_ON, SHADING_BINS, SHADOW_VIEW_RESET, ScatterParams,
    SceneFrame, SceneVertex, SelectParams, ShadowParams, StabilityParams, TaaParams, VSM_LEVELS,
    VSM_PAGE, VSM_PAGES, VT_TEXTURE_FLAG, VisCluster, VisParams,
};
use fe_asset::material::ShadingModel;

/// Shader library of the GPU scene.
pub const SCENE_LIBRARY: &str = "Engine/Shaders/Scene";
/// Shader library of the visibility buffer path.
pub const VISIBILITY_LIBRARY: &str = "Engine/Shaders/Visibility";
/// The shader library of virtual shadow maps (M6.4).
pub const SHADOWS_LIBRARY: &str = "Engine/Shaders/Shadows";
/// The compose kernel's library (D-031): composed virtual texture tiles.
pub const COMPOSE_LIBRARY: &str = "Engine/Shaders/Compose";
/// The shader library of debug lines ([`crate::debug`]).
pub const DEBUG_LIBRARY: &str = "Engine/Shaders/Debug";
/// How much nearer than a surface, as a fraction of its depth, a debug line must be to show as
/// in front of it (lines on a surface, such as a box's edges, stay solid).
const DEBUG_DEPTH_BIAS: f32 = 0.004;

/// The shader library of tools' selection: picking and outlines (editor viewports).
pub const SELECT_LIBRARY: &str = "Engine/Shaders/Select";
/// The selection outline's colour (sRGB, the editor's accent) and width in pixels.
const OUTLINE_COLOR: [f32; 4] = [1.0, 0.769, 0.0, 1.0];
const OUTLINE_WIDTH: f32 = 2.0;
/// How much of the outline's colour tints hovered surfaces (selected ones get only the outline).
const OUTLINE_FILL: f32 = 0.12;
/// The outline's alpha scale around hovered instances.
const OUTLINE_HOVER: f32 = 0.5;
/// Picks answered per frame (more wait for the next).
pub const MAX_PICKS: usize = 4;
/// Physical pages of the sun's shadow atlas by default (64 MiB of depth).
pub const DEFAULT_SHADOW_POOL: u32 = 1024;

/// Physical shadow pages for a render size unless set (`set_shadow_pool`): pages needed grow
/// with the pixels (about 170 per megapixel with soft shadows, which mark four levels), so twice
/// that, in steps of 256, from [`DEFAULT_SHADOW_POOL`] up to 4,096 (256 MiB): 1,024 at 1080p,
/// 1,280 at 1440p, 2,560 at 4K.
pub fn auto_shadow_pool(size: (u32, u32)) -> u32 {
    let pixels = u64::from(size.0) * u64::from(size.1);
    let pages = (pixels * 300 / 1_000_000) as u32;
    pages.next_multiple_of(256).clamp(DEFAULT_SHADOW_POOL, 4096)
}
/// Pages across the shadow atlas.
const VSM_ATLAS_ACROSS: u32 = 32;
/// Shadow raster items (chunk or virtual cluster, page) a frame can hold.
const VSM_ITEMS: u32 = 1 << 20;
/// (caster, page) pairs a frame can hold.
const VSM_PAIRS: u32 = 1 << 18;
/// Width of the finest clipmap level, in metres (texels of 1 mm).
const VSM_LEVEL0: f32 = 16.0;
/// Half the depth range of the shadow map along the light, in metres around its depth origin.
const VSM_DEPTH_RANGE: f32 = 1000.0;
/// The depth origin follows the camera in steps of this many metres along the light (cached
/// pages hold depth relative to it, so a step renders every page again).
const VSM_DEPTH_STEP: f32 = VSM_DEPTH_RANGE / 4.0;
/// Page table entries: the sun's clipmap, then every local shadow view's pages (6 mips of a
/// 32 × 32-page map: 1,365 pages).
const VSM_TABLE_ENTRIES: u32 = VSM_LEVELS * VSM_PAGES * VSM_PAGES + MAX_SHADOW_VIEWS * 1365;
/// `ShadowParams::flags`: forget every cached page.
pub const SHADOW_RESET: u32 = 1;
/// Geometry streaming has not settled: pages rendered now may draw coarser stand-ins.
pub const SHADOW_PROVISIONAL: u32 = 2;
/// Render the provisional pages again.
pub const SHADOW_REFRESH: u32 = 4;
/// Screen-space contact shadows (M6.6): the ray length towards the light in metres, and the
/// thickness assumed behind each depth sample.
const CONTACT_LENGTH: f32 = 0.3;
const CONTACT_THICKNESS: f32 = 0.2;
/// While streaming keeps installing pages, provisional shadow pages are refreshed this often.
const SHADOW_REFRESH_FRAMES: u32 = 8;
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
    /// Which rasterizer drew each pixel: blue for the hardware (mesh shader), orange for the
    /// software one (compute).
    Raster,
    /// Virtual textures (M5.6): the level the first virtual texture a pixel samples wants
    /// (the level colours; white: the tail; gray: no virtual texture).
    VtMip,
    /// Virtual textures: whether that level is resident (green), or how many levels coarser
    /// the stand-in is (yellow 1, orange 2, red 3+; dark red: only the tail).
    VtResidency,
    /// Clustered lights (M6.3): local lights in each pixel's froxel, blue (few) through green,
    /// yellow and red (512) to white.
    LightCount,
    /// Sun shadows (M6.4): the clipmap level each pixel samples (the level colours), darkened
    /// where the sun is shadowed.
    ShadowLevels,
    /// Ray tracing (M7.1): a primary ray per pixel through the scene's TLAS, a colour per
    /// instance, triangle edges darker; both scene paths. Turns ray tracing on.
    RayTraced,
    /// Hit shading (M7.2): a primary ray per pixel shaded as ray hits are (materials at the
    /// pixel's footprint, virtual textures from their mip tail, shadow rays for the sun and the
    /// local lights within the light budget, the sky). Turns ray tracing on.
    RtShading,
    /// The reference path tracer on the scene (M7.2, [`SceneReference`]): samples accumulate
    /// while nothing changes. Turns ray tracing on.
    Reference,
    /// Probe GI (M7.3): the probes' irradiance on white diffuse surfaces (the raster's
    /// geometry, no direct light). Turns probe GI on (with the default settings if none are
    /// set).
    Gi,
    /// Screen probes (GI v2 step 2; with `--gi-screen-probes on`): each probe a dot by its
    /// history (red: started this frame, orange: under 8 frames, yellow: under 24, green:
    /// older), and each pixel by the light its gather found: gray where the four probes around
    /// it fit, magenta where the ring around them was needed, blue where the world cache fills
    /// in.
    ScreenProbes,
}

impl DebugView {
    /// The views that trace rays instead of showing the raster (no TAA).
    pub fn ray_traced(self) -> bool {
        matches!(
            self,
            DebugView::RayTraced | DebugView::RtShading | DebugView::Reference
        )
    }
}

/// Settings of the reference path tracer on the scene (M7.2, [`DebugView::Reference`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneReference {
    /// Samples per pixel added each frame.
    pub samples_per_frame: u32,
    /// Stop adding samples at this many (0: never).
    pub max_samples: u32,
    /// Path vertices at most (1: direct light only).
    pub max_depth: u32,
    /// Russian roulette from this bounce on.
    pub roulette_depth: u32,
    pub seed: u32,
    /// Primary rays through pixel centres (to compare with the raster), not over the pixel.
    pub pixel_center: bool,
}

impl Default for SceneReference {
    fn default() -> Self {
        SceneReference {
            samples_per_frame: 1,
            max_samples: 0,
            max_depth: 32,
            roulette_depth: 5,
            seed: 0,
            pixel_center: false,
        }
    }
}

/// The default local light budget of hit shading: shadow rays for the strongest lights at a
/// hit (one more stands for the rest).
pub const DEFAULT_RT_LIGHT_BUDGET: u32 = 4;
/// The largest local light budget (RtHit.hlsli's `RT_MAX_LIGHT_BUDGET`).
pub const MAX_RT_LIGHT_BUDGET: u32 = 8;

impl std::str::FromStr for DebugView {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<DebugView, String> {
        match s {
            "off" => Ok(DebugView::Off),
            "clusters" => Ok(DebugView::Clusters),
            "levels" => Ok(DebugView::Levels),
            "triangles" => Ok(DebugView::Triangles),
            "raster" => Ok(DebugView::Raster),
            "vt-mip" => Ok(DebugView::VtMip),
            "vt-residency" => Ok(DebugView::VtResidency),
            "light-count" => Ok(DebugView::LightCount),
            "shadow-levels" => Ok(DebugView::ShadowLevels),
            "rt" => Ok(DebugView::RayTraced),
            "rt-shading" => Ok(DebugView::RtShading),
            "reference" => Ok(DebugView::Reference),
            "gi" => Ok(DebugView::Gi),
            "screen-probes" => Ok(DebugView::ScreenProbes),
            other => Err(format!(
                "debug view is off, clusters, levels, triangles, raster, vt-mip, \
                 vt-residency, light-count, shadow-levels, rt, rt-shading, reference, gi or \
                 screen-probes, not '{other}'"
            )),
        }
    }
}

/// The default LOD threshold: a cluster's error projected to the screen, in pixels.
pub const DEFAULT_LOD_THRESHOLD: f32 = 1.0;
/// The default GPU page pool budget for streamed virtual geometry pages (bytes).
pub const DEFAULT_PAGE_POOL: u64 = 256 << 20;
/// Streamed pages installed per frame at most (2 MiB of uploads).
pub const MAX_PAGE_INSTALLS: usize = 16;
/// Pages a frame's request list holds (the rest are requested again next frame).
pub const PAGE_REQUESTS: u32 = 16 * 1024;
/// Upload memory for streamed pages (every frame in flight).
const PAGE_RING_BYTES: u64 = 8 * 1024 * 1024;

/// The default software raster threshold: clusters at most this many pixels wide and high on
/// screen are rasterized in compute.
pub const DEFAULT_SOFTWARE_RASTER: f32 = 32.0;
/// The largest software raster threshold (the rasterizer's edge functions stay within 32 bits).
pub const MAX_SOFTWARE_RASTER: f32 = 64.0;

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

/// Debug lines (`Engine/Shaders/Debug`) over the resolved frame.
#[derive(Debug)]
struct DebugPipelines {
    lines: GraphicsPipeline,
    digest: [u8; 32],
}

impl DebugPipelines {
    fn build(device: &Device, library: &ShaderLibrary, format: Format) -> Result<DebugPipelines> {
        Ok(DebugPipelines {
            lines: device.create_graphics_pipeline(&GraphicsPipelineDesc {
                name: "Engine/Shaders/Debug:lines",
                shaders: GraphicsShaders::Vertex {
                    vertex: entry(library, "lines_vs", ShaderStage::Vertex)?,
                    pixel: entry(library, "lines_ps", ShaderStage::Pixel)?,
                },
                color_formats: &[format],
                blend: fe_rhi::BlendMode::Alpha,
                cull: CullMode::None,
                depth: None,
            })?,
            digest: library.digest,
        })
    }
}

/// This frame's debug lines in the upload ring.
#[derive(Debug, Clone, Copy)]
struct DebugLinesFrame {
    first: u32,
    count: u32,
    /// TAA's jitter in clip space units, taken back off the frame's view-projection.
    jitter: [f32; 2],
    near: f32,
}

/// Tools' selection (`Engine/Shaders/Select`): the pick and the outline over the frame.
#[derive(Debug)]
struct SelectPipelines {
    pick: ComputePipeline,
    outline: GraphicsPipeline,
    digest: [u8; 32],
}

impl SelectPipelines {
    fn build(device: &Device, library: &ShaderLibrary, format: Format) -> Result<SelectPipelines> {
        Ok(SelectPipelines {
            pick: device.create_compute_pipeline(
                &format!("{SELECT_LIBRARY}:pick"),
                entry(library, "pick", ShaderStage::Compute)?,
            )?,
            outline: device.create_graphics_pipeline(&GraphicsPipelineDesc {
                name: "Engine/Shaders/Select:outline",
                shaders: GraphicsShaders::Vertex {
                    vertex: entry(library, "outline_vs", ShaderStage::Vertex)?,
                    pixel: entry(library, "outline_ps", ShaderStage::Pixel)?,
                },
                color_formats: &[format],
                blend: fe_rhi::BlendMode::Alpha,
                cull: CullMode::None,
                depth: None,
            })?,
            digest: library.digest,
        })
    }
}

/// What a pick ([`SceneRenderer::request_pick`]) found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Picked {
    /// The request's tag.
    pub tag: u32,
    /// The instance under the pixel (its key), if any.
    pub key: Option<u64>,
    /// Its reversed depth (1 at the near plane, towards 0 far away; 0: nothing).
    pub depth: f32,
}

/// Virtual shadow maps' pipelines (`Engine/Shaders/Shadows`, M6.4–M6.5).
#[derive(Debug)]
struct ShadowPipelines {
    update: ComputePipeline,
    invalidate: ComputePipeline,
    mark: ComputePipeline,
    /// Volumetric fog (M7.8): the pages the froxels need.
    mark_fog: ComputePipeline,
    allocate_a: ComputePipeline,
    allocate_b: ComputePipeline,
    allocate_c: ComputePipeline,
    render_args: ComputePipeline,
    cull: ComputePipeline,
    pair_args: ComputePipeline,
    expand: ComputePipeline,
    args: ComputePipeline,
    /// Clears the pages to render (depth test off).
    clear: GraphicsPipeline,
    render: GraphicsPipeline,
    digest: [u8; 32],
}

impl ShadowPipelines {
    fn build(device: &Device, library: &ShaderLibrary) -> Result<ShadowPipelines> {
        let compute = |name: &str| {
            device.create_compute_pipeline(
                &format!("{SHADOWS_LIBRARY}:{name}"),
                entry(library, name, ShaderStage::Compute)?,
            )
        };
        let mesh = |name: &str, mesh: &str, compare: CompareOp| {
            device.create_graphics_pipeline(&GraphicsPipelineDesc {
                name,
                shaders: GraphicsShaders::Mesh {
                    amplification: None,
                    mesh: entry(library, mesh, ShaderStage::Mesh)?,
                    pixel: entry(library, "vsm_ps", ShaderStage::Pixel)?,
                },
                color_formats: &[],
                blend: fe_rhi::BlendMode::Opaque,
                // Casters of either facing: open meshes cast too.
                cull: CullMode::None,
                depth: Some(DepthState {
                    format: Format::D32Float,
                    write: true,
                    compare,
                }),
            })
        };
        Ok(ShadowPipelines {
            update: compute("vsm_update")?,
            invalidate: compute("vsm_invalidate")?,
            mark: compute("vsm_mark")?,
            mark_fog: compute("vsm_mark_fog")?,
            allocate_a: compute("vsm_allocate_a")?,
            allocate_b: compute("vsm_allocate_b")?,
            allocate_c: compute("vsm_allocate_c")?,
            render_args: compute("vsm_render_args")?,
            cull: compute("vsm_cull")?,
            pair_args: compute("vsm_pair_args")?,
            expand: compute("vsm_expand")?,
            args: compute("vsm_args")?,
            clear: mesh(
                "Engine/Shaders/Shadows:clear",
                "vsm_clear_ms",
                CompareOp::Always,
            )?,
            // Reversed depth, as the scene's: nearer the sun is larger.
            render: mesh(
                "Engine/Shaders/Shadows:render",
                "vsm_ms",
                CompareOp::Greater,
            )?,
            digest: library.digest,
        })
    }
}

/// The sun's shadow pages kept across frames (M6.5): the page table, a record per physical
/// page, the depth atlas, and the buffer the scatter upload writes moved bounds into.
#[derive(Debug)]
struct ShadowCache {
    pool: u32,
    table: Buffer,
    slots: Buffer,
    atlas: Texture,
    dsv: fe_rhi_d3d12::DepthStencilView,
    moved: Buffer,
    /// Where the buffers and the atlas were left (new ones start without contents).
    buffer_state: BufferAccess,
    atlas_layout: TextureLayout,
    moved_state: BufferAccess,
    /// What the cached pages were rendered for (the light's direction and the depth origin):
    /// anything else, and they are forgotten.
    key: Option<([u32; 3], i32)>,
    /// The renderer frame that last drew shadows (a gap: instances may have moved unseen).
    last_frame: Option<u32>,
    /// Pages were rendered while streaming was unsettled, and streaming installed pages since
    /// the last refresh.
    provisional: bool,
    installs: bool,
    /// Each local shadow view's record when its pages were rendered (M6.5).
    view_keys: Vec<Option<Vec<u8>>>,
}

impl ShadowCache {
    fn new(device: &Device, pool: u32) -> Result<ShadowCache> {
        let virtual_pages = VSM_TABLE_ENTRIES;
        let atlas = device.create_texture(
            VSM_ATLAS_ACROSS * VSM_PAGE,
            pool.div_ceil(VSM_ATLAS_ACROSS) * VSM_PAGE,
            Format::D32Float,
            TextureUsage {
                depth_stencil: true,
                sampled: true,
                ..TextureUsage::default()
            },
            "fe.scene.vsm_atlas",
        )?;
        Ok(ShadowCache {
            pool,
            table: device.create_buffer(
                u64::from(virtual_pages) * 4,
                MemoryKind::Gpu,
                "fe.scene.vsm_page_table",
            )?,
            slots: device.create_buffer(
                u64::from(pool) * 16,
                MemoryKind::Gpu,
                "fe.scene.vsm_slots",
            )?,
            dsv: device.create_depth_stencil_view(&atlas)?,
            atlas,
            moved: device.create_buffer(
                (MAX_UPDATES_PER_FRAME as u64 * 2).max(1) * 16,
                MemoryKind::Gpu,
                "fe.scene.vsm_moved",
            )?,
            buffer_state: BufferAccess::None,
            atlas_layout: TextureLayout::Undefined,
            moved_state: BufferAccess::None,
            key: None,
            last_frame: None,
            provisional: false,
            installs: false,
            view_keys: Vec::new(),
        })
    }
}

/// The visibility buffer path's pipelines.
#[derive(Debug)]
struct VisPipelines {
    clear: ComputePipeline,
    cull: ComputePipeline,
    vinstance_args: ComputePipeline,
    select: ComputePipeline,
    retest: ComputePipeline,
    occlusion_args: ComputePipeline,
    hzb: ComputePipeline,
    args: ComputePipeline,
    raster: GraphicsPipeline,
    software: ComputePipeline,
    /// Shading without bins: every pixel in one dispatch (the standard program or the
    /// background), while every material is on the standard program.
    shade_all: ComputePipeline,
    /// Shading bins (D-031): classification, the bins' dispatch arguments, and each bin's
    /// kernel (background, standard, unlit, standard-coat).
    classify: ComputePipeline,
    bin_args: ComputePipeline,
    shade: [ComputePipeline; SHADING_BINS as usize],
    /// The probes' light at each pixel before shading (M7.9).
    gi_gather: ComputePipeline,
    /// Screen probe placement (GI v2 step 2).
    screen_probe_place: ComputePipeline,
    /// GTAO (M7.6): the half-resolution horizons and their blur.
    gtao_depth: ComputePipeline,
    gtao: ComputePipeline,
    gtao_blur: ComputePipeline,
    /// Volumetric fog (M7.8): the froxels' medium and light, their integration, and the fog
    /// applied to the scene colour.
    fog_ambient: ComputePipeline,
    fog_inject: ComputePipeline,
    fog_integrate: ComputePipeline,
    fog_apply: ComputePipeline,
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
            retest: compute("retest_clusters")?,
            occlusion_args: compute("occlusion_args")?,
            hzb: compute("hzb_build")?,
            args: compute("cluster_args")?,
            raster,
            software: compute("vis_sw")?,
            shade_all: compute("vis_shade")?,
            classify: compute("vis_classify")?,
            bin_args: compute("vis_bin_args")?,
            shade: [
                compute("vis_shade_background")?,
                compute("vis_shade_standard")?,
                compute("vis_shade_unlit")?,
                compute("vis_shade_coat")?,
            ],
            gi_gather: compute("vis_gi_gather")?,
            screen_probe_place: compute("vis_screen_probe_place")?,
            gtao_depth: compute("vis_gtao_depth")?,
            gtao: compute("vis_gtao")?,
            gtao_blur: compute("vis_gtao_blur")?,
            fog_ambient: compute("fog_ambient_update")?,
            fog_inject: compute("fog_inject")?,
            fog_integrate: compute("fog_integrate")?,
            fog_apply: compute("fog_apply")?,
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
    light_cull_reset: ComputePipeline,
    light_cull: ComputePipeline,
    /// Temporal antialiasing (M6.8).
    taa_resolve: ComputePipeline,
    /// The temporal instability metric (GI v2 step 0).
    stability_measure: ComputePipeline,
    /// The RT debug view (M7.1), hit shading's view and the reference on the scene (M7.2).
    rt_debug: ComputePipeline,
    rt_shading: ComputePipeline,
    rt_reference: ComputePipeline,
    /// Probe GI (M7.3): tracing the probes' rays, updating their irradiance and visibility.
    gi_schedule: ComputePipeline,
    gi_trace: ComputePipeline,
    gi_irradiance: ComputePipeline,
    gi_visibility: ComputePipeline,
    /// The world radiance cache (GI v2 step 1): clearing the table, emptying the update list,
    /// sweeping, placing and listing, updating the listed entries and committing the updates,
    /// the warm rays.
    cache_clear: ComputePipeline,
    cache_reset: ComputePipeline,
    cache_maintain: ComputePipeline,
    cache_cut: ComputePipeline,
    cache_relist: ComputePipeline,
    cache_update: ComputePipeline,
    cache_commit: ComputePipeline,
    cache_warm: ComputePipeline,
    /// Screen probes (GI v2 step 2): history, rays, blend and irradiance.
    screen_probe_trace: ComputePipeline,
    screen_probe_filter: ComputePipeline,
    /// RT reflections (M7.7): the rays, the temporal and spatial denoisers, the composite.
    rt_reflect: ComputePipeline,
    reflect_temporal: ComputePipeline,
    reflect_spatial: ComputePipeline,
    reflect_composite: ComputePipeline,
    /// The exposure histogram (M6.8).
    exposure_clear: ComputePipeline,
    exposure_histogram: ComputePipeline,
    /// The atmosphere's lookup tables (M6.7).
    atmosphere_transmittance: ComputePipeline,
    atmosphere_multiscatter: ComputePipeline,
    atmosphere_sky_view: ComputePipeline,
    atmosphere_aerial: ComputePipeline,
    atmosphere_environment: ComputePipeline,
    atmosphere_irradiance: ComputePipeline,
    draw: GraphicsPipeline,
    background: GraphicsPipeline,
    /// The forward path with TAA (M6.12): the same, also writing the velocity.
    draw_motion: GraphicsPipeline,
    background_motion: GraphicsPipeline,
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
        let draw_pipeline = |name: &str, pixel: &str, color_formats: &[Format]| {
            device.create_graphics_pipeline(&GraphicsPipelineDesc {
                name,
                shaders: GraphicsShaders::Vertex {
                    vertex: entry(library, "vs", ShaderStage::Vertex)?,
                    pixel: entry(library, pixel, ShaderStage::Pixel)?,
                },
                color_formats,
                blend: fe_rhi::BlendMode::Opaque,
                cull: CullMode::Back,
                depth: Some(DepthState::REVERSED),
            })
        };
        let background_pipeline = |name: &str, pixel: &str, color_formats: &[Format]| {
            device.create_graphics_pipeline(&GraphicsPipelineDesc {
                name,
                shaders: GraphicsShaders::Vertex {
                    vertex: entry(library, "background_vs", ShaderStage::Vertex)?,
                    pixel: entry(library, pixel, ShaderStage::Pixel)?,
                },
                color_formats,
                blend: fe_rhi::BlendMode::Opaque,
                cull: CullMode::None,
                depth: Some(DepthState {
                    format: Format::D32Float,
                    write: false,
                    compare: CompareOp::Always,
                }),
            })
        };
        let with_velocity = [SCENE_COLOR_FORMAT, Format::Rgba16Float];
        let draw = draw_pipeline("Engine/Shaders/Scene:draw", "ps", &[SCENE_COLOR_FORMAT])?;
        let draw_motion = draw_pipeline(
            "Engine/Shaders/Scene:draw_motion",
            "ps_motion",
            &with_velocity,
        )?;
        let background = background_pipeline(
            "Engine/Shaders/Scene:background",
            "background_ps",
            &[SCENE_COLOR_FORMAT],
        )?;
        let background_motion = background_pipeline(
            "Engine/Shaders/Scene:background_motion",
            "background_motion_ps",
            &with_velocity,
        )?;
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
            light_cull_reset: compute("light_cull_reset")?,
            light_cull: compute("light_cull")?,
            taa_resolve: compute("taa_resolve")?,
            stability_measure: compute("stability_measure")?,
            rt_debug: compute("rt_debug")?,
            rt_shading: compute("rt_shading")?,
            rt_reference: compute("rt_reference")?,
            gi_schedule: compute("gi_schedule")?,
            gi_trace: compute("gi_trace")?,
            gi_irradiance: compute("gi_irradiance")?,
            gi_visibility: compute("gi_visibility")?,
            cache_clear: compute("cache_clear")?,
            cache_reset: compute("cache_reset")?,
            cache_maintain: compute("cache_maintain")?,
            cache_cut: compute("cache_cut")?,
            cache_relist: compute("cache_relist")?,
            cache_update: compute("cache_update")?,
            cache_commit: compute("cache_commit")?,
            cache_warm: compute("cache_warm")?,
            screen_probe_trace: compute("screen_probe_trace")?,
            screen_probe_filter: compute("screen_probe_filter")?,
            rt_reflect: compute("rt_reflect")?,
            reflect_temporal: compute("reflect_temporal")?,
            reflect_spatial: compute("reflect_spatial")?,
            reflect_composite: compute("reflect_composite")?,
            exposure_clear: compute("exposure_clear")?,
            exposure_histogram: compute("exposure_histogram")?,
            atmosphere_transmittance: compute("atmosphere_transmittance")?,
            atmosphere_multiscatter: compute("atmosphere_multiscatter")?,
            atmosphere_sky_view: compute("atmosphere_sky_view")?,
            atmosphere_aerial: compute("atmosphere_aerial")?,
            atmosphere_environment: compute("atmosphere_environment")?,
            atmosphere_irradiance: compute("atmosphere_irradiance")?,
            draw,
            background,
            draw_motion,
            background_motion,
            digest: library.digest,
        })
    }
}

/// Clustered light lists (M6.3): froxel records and the light index list, sized for one render
/// size, kept across frames (shading reads them through bindless views in the frame constants).
#[derive(Debug)]
struct Clusters {
    size: (u32, u32),
    tiles: (u32, u32),
    capacity: u32,
    records: Buffer,
    indices: Buffer,
    counter: Buffer,
    records_srv: Descriptor,
    indices_srv: Descriptor,
    records_uav: Descriptor,
    indices_uav: Descriptor,
    counter_uav: Descriptor,
    state: BufferAccess,
}

impl Clusters {
    fn new(device: &Device, size: (u32, u32)) -> Result<Clusters> {
        let tiles = (
            size.0.div_ceil(CLUSTER_TILE).max(1),
            size.1.div_ceil(CLUSTER_TILE).max(1),
        );
        let froxels = tiles.0 * tiles.1 * CLUSTER_SLICES;
        // Room for 16 lights per froxel on average (at least 64k entries).
        let capacity = (froxels * 16).max(65_536);
        let records = device.create_buffer(
            u64::from(froxels) * 8,
            MemoryKind::Gpu,
            "fe.scene.light_records",
        )?;
        let indices = device.create_buffer(
            u64::from(capacity) * 4,
            MemoryKind::Gpu,
            "fe.scene.light_indices",
        )?;
        let counter = device.create_buffer(16, MemoryKind::Gpu, "fe.scene.light_counter")?;
        let pair = BufferView::Structured { stride: 8 };
        Ok(Clusters {
            size,
            tiles,
            capacity,
            records_srv: device.create_buffer_srv(&records, pair)?,
            indices_srv: device.create_buffer_srv(&indices, U32)?,
            records_uav: device.create_buffer_uav(&records, pair)?,
            indices_uav: device.create_buffer_uav(&indices, U32)?,
            counter_uav: device.create_buffer_uav(&counter, U32)?,
            records,
            indices,
            counter,
            state: BufferAccess::None,
        })
    }
}

/// The `i`-th element (from 1) of the Halton sequence in `base`, in [0, 1).
fn halton(mut i: u32, base: u32) -> f32 {
    let (mut f, mut r) = (1.0f32, 0.0f32);
    while i > 0 {
        f /= base as f32;
        r += f * (i % base) as f32;
        i /= base;
    }
    r
}

/// Sub-pixel jitter offsets per frame (Halton 2, 3).
const TAA_SAMPLES: u32 = 8;

/// One frame of the temporal instability metric (see [`SceneRenderer::set_stability_metric`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StabilitySample {
    /// The renderer frame it measured (its frame index).
    pub frame: u32,
    /// The mean change of the measured pixels from the previous frame reprojected, on a
    /// display-like scale (the pre-exposed luminance `l` as `l / (1 + l)`) times 255.
    pub change: f64,
    /// The share of the output's pixels measured (the rest had no previous position on the
    /// screen).
    pub measured: f64,
}

/// Pixels a group of the instability metric covers along each axis.
const STABILITY_GROUP: u32 = 16;

/// A frame slot's readback of the instability metric: the per-group sums of the frame that
/// wrote it (`frame`), and how many groups and output pixels it had.
#[derive(Debug, Default)]
struct StabilityReadback {
    buffer: Option<Buffer>,
    frame: Option<u32>,
    groups: u32,
    pixels: u64,
}

/// Temporal antialiasing state (M6.8): the velocity texture (render size), two history textures
/// (output size; one read, the other written, alternating), and what the history holds.
#[derive(Debug)]
struct Taa {
    render: (u32, u32),
    output: (u32, u32),
    /// Made for the forward path (its velocity a render target).
    forward: bool,
    velocity: Texture,
    velocity_uav: Descriptor,
    /// The forward path writes the velocity as a render target (M6.12).
    velocity_rtv: Option<RenderTargetView>,
    velocity_layout: TextureLayout,
    history: [Texture; 2],
    history_layout: [TextureLayout; 2],
    /// The history written last frame.
    current: usize,
    /// The history holds a frame of this scene at these sizes.
    valid: bool,
    /// The previous frame's exposure and jitter (the history is pre-exposed).
    exposure: f32,
    jitter: [f32; 2],
    /// Frames drawn with TAA (the jitter sequence).
    frames: u32,
}

impl Taa {
    fn new(device: &Device, render: (u32, u32), output: (u32, u32), forward: bool) -> Result<Taa> {
        let storage = TextureUsage {
            storage: true,
            sampled: true,
            ..TextureUsage::default()
        };
        // Written by vis_shade (storage) or as the forward path's second render target (M6.12;
        // only then a render target, which D3D12 wants cleared before any other use).
        let velocity = device.create_texture(
            render.0,
            render.1,
            Format::Rgba16Float,
            TextureUsage {
                render_target: forward,
                ..storage
            },
            "fe.scene.velocity",
        )?;
        let history = [0, 1].map(|i| {
            device.create_texture(
                output.0,
                output.1,
                SCENE_COLOR_FORMAT,
                storage,
                &format!("fe.scene.taa_history{i}"),
            )
        });
        let [a, b] = history;
        Ok(Taa {
            render,
            output,
            forward,
            velocity_uav: device.create_texture_uav(&velocity)?,
            velocity_rtv: if forward {
                Some(device.create_render_target_view(&velocity)?)
            } else {
                None
            },
            velocity_layout: TextureLayout::Undefined,
            velocity,
            history: [a?, b?],
            history_layout: [TextureLayout::Undefined; 2],
            current: 0,
            valid: false,
            exposure: 1.0,
            jitter: [0.0; 2],
            frames: 0,
        })
    }
}

/// GTAO's textures (M7.6, [`crate::gtao`]): the raw and the blurred visibility at half the
/// render size (visibility in x, view depth in y; 0: background), the reversed depth its taps
/// read (M7.9), their views and layouts.
#[derive(Debug)]
struct GtaoTextures {
    size: (u32, u32),
    raw: Texture,
    blurred: Texture,
    depth: Texture,
    raw_uav: Descriptor,
    blurred_uav: Descriptor,
    blurred_srv: Descriptor,
    depth_uav: Descriptor,
    depth_srv: Descriptor,
    /// Raw, blurred, depth.
    layouts: [TextureLayout; 3],
}

impl GtaoTextures {
    fn new(device: &Device, size: (u32, u32)) -> Result<GtaoTextures> {
        let usage = TextureUsage {
            storage: true,
            sampled: true,
            ..TextureUsage::default()
        };
        let raw = device.create_texture(
            size.0,
            size.1,
            Format::Rgba16Float,
            usage,
            "fe.scene.gtao_raw",
        )?;
        let blurred =
            device.create_texture(size.0, size.1, Format::Rgba16Float, usage, "fe.scene.gtao")?;
        let depth = device.create_texture(
            size.0,
            size.1,
            Format::R32Float,
            usage,
            "fe.scene.gtao_depth",
        )?;
        Ok(GtaoTextures {
            size,
            raw_uav: device.create_texture_uav(&raw)?,
            blurred_uav: device.create_texture_uav(&blurred)?,
            blurred_srv: device.create_texture_srv(&blurred)?,
            depth_uav: device.create_texture_uav(&depth)?,
            depth_srv: device.create_texture_srv(&depth)?,
            raw,
            blurred,
            depth,
            layouts: [TextureLayout::Undefined; 3],
        })
    }
}

/// The probes' light gathered for shading (M7.9, `vis_gi_gather`): the diffuse lobe's irradiance
/// with the clipmap's coverage, the specular lobe's with the view depth it was gathered at, and
/// the normal it was gathered at, at half the render size; their views and layouts. With screen
/// probes the diffuse light also keeps a per-pixel history (light, frames, normal, depth): two
/// textures, one read and the other written, alternating.
#[derive(Debug)]
struct GiGatherTextures {
    size: (u32, u32),
    diffuse: Texture,
    specular: Texture,
    normal: Texture,
    diffuse_srv: Descriptor,
    specular_srv: Descriptor,
    normal_srv: Descriptor,
    diffuse_uav: Descriptor,
    specular_uav: Descriptor,
    normal_uav: Descriptor,
    /// Diffuse, specular, normal.
    layouts: [TextureLayout; 3],
    history: [Texture; 2],
    history_srv: [Descriptor; 2],
    history_uav: [Descriptor; 2],
    history_layouts: [TextureLayout; 2],
    /// The history this frame writes (the other is last frame's).
    history_write: usize,
    /// Whether the other history holds last frame's (not before the first frame).
    history_valid: bool,
}

impl GiGatherTextures {
    fn new(device: &Device, size: (u32, u32)) -> Result<GiGatherTextures> {
        let usage = TextureUsage {
            storage: true,
            sampled: true,
            ..TextureUsage::default()
        };
        let diffuse = device.create_texture(
            size.0,
            size.1,
            Format::Rgba16Float,
            usage,
            "fe.scene.gi_gather_diffuse",
        )?;
        let specular = device.create_texture(
            size.0,
            size.1,
            Format::Rgba16Float,
            usage,
            "fe.scene.gi_gather_specular",
        )?;
        let normal = device.create_texture(
            size.0,
            size.1,
            Format::R32Uint,
            usage,
            "fe.scene.gi_gather_normal",
        )?;
        let history = [
            device.create_texture(
                size.0,
                size.1,
                Format::Rgba32Uint,
                usage,
                "fe.scene.gi_gather_history0",
            )?,
            device.create_texture(
                size.0,
                size.1,
                Format::Rgba32Uint,
                usage,
                "fe.scene.gi_gather_history1",
            )?,
        ];
        Ok(GiGatherTextures {
            history_srv: [
                device.create_texture_srv(&history[0])?,
                device.create_texture_srv(&history[1])?,
            ],
            history_uav: [
                device.create_texture_uav(&history[0])?,
                device.create_texture_uav(&history[1])?,
            ],
            history,
            history_layouts: [TextureLayout::Undefined; 2],
            history_write: 0,
            history_valid: false,
            size,
            diffuse_srv: device.create_texture_srv(&diffuse)?,
            specular_srv: device.create_texture_srv(&specular)?,
            normal_srv: device.create_texture_srv(&normal)?,
            diffuse_uav: device.create_texture_uav(&diffuse)?,
            specular_uav: device.create_texture_uav(&specular)?,
            normal_uav: device.create_texture_uav(&normal)?,
            diffuse,
            specular,
            normal,
            layouts: [TextureLayout::Undefined; 3],
        })
    }
}

/// The shading bins' buffers (D-031, `vis_classify` in `Visibility.hlsl`), kept across frames
/// and sized by the render size's 8 x 8 tiles: per bin, its dispatch's group counts and its tile
/// count (`uint4`); and the tile lists, the bins' counts (`uint4` each) then each bin's list,
/// room for every tile.
#[derive(Debug)]
struct ShadingBins {
    tiles_per_bin: u32,
    bins: Buffer,
    bins_uav: Descriptor,
    bins_state: BufferAccess,
    tiles: Buffer,
    tiles_uav: Descriptor,
    tiles_state: BufferAccess,
}

impl ShadingBins {
    fn new(device: &Device, tiles_per_bin: u32) -> Result<ShadingBins> {
        let bins = device.create_buffer(
            u64::from(SHADING_BINS) * 16,
            MemoryKind::Gpu,
            "fe.scene.shading_bins",
        )?;
        let tiles = device.create_buffer(
            u64::from(SHADING_BINS) * (1 + u64::from(tiles_per_bin)) * 16,
            MemoryKind::Gpu,
            "fe.scene.shading_bin_tiles",
        )?;
        Ok(ShadingBins {
            tiles_per_bin,
            bins_uav: device.create_buffer_uav(&bins, U32)?,
            bins,
            bins_state: BufferAccess::None,
            tiles_uav: device.create_buffer_uav(&tiles, F32X4)?,
            tiles,
            tiles_state: BufferAccess::None,
        })
    }
}

/// RT reflections' textures (M7.7, [`crate::reflections`]), kept across frames: the surfaces
/// shading hands over and their weights (full resolution), the rays' results, two histories and
/// their depths (one read, the other written, alternating) and the denoised result (half
/// resolution), with their UAVs and layouts.
#[derive(Debug)]
struct ReflectionTextures {
    size: (u32, u32),
    textures: Vec<Texture>,
    uavs: Vec<Descriptor>,
    layouts: Vec<TextureLayout>,
    /// The history written last frame (0 or 1).
    current: usize,
    /// The history holds a frame of this view, and the exposure it was made at.
    valid: bool,
    exposure: f32,
    frames: u32,
}

impl ReflectionTextures {
    /// Texture indices: surfaces, weights, rays, histories (2), the histories' view depths and
    /// luminance second moments (2), denoised.
    const SURFACE: usize = 0;
    const WEIGHT: usize = 1;
    const RAYS: usize = 2;
    const HISTORY: usize = 3;
    const DEPTH: usize = 5;
    const DENOISED: usize = 7;
    const NAMES: [&'static str; 8] = [
        "reflect surface",
        "reflect weight",
        "reflect rays",
        "reflect history 0",
        "reflect history 1",
        "reflect moments 0",
        "reflect moments 1",
        "reflect denoised",
    ];

    fn new(device: &Device, size: (u32, u32)) -> Result<ReflectionTextures> {
        let usage = TextureUsage {
            storage: true,
            sampled: true,
            ..TextureUsage::default()
        };
        let half = crate::gtao::half_size(size);
        let specs = [
            (size, Format::Rgba32Float),
            (size, Format::Rgba32Float),
            (half, Format::Rgba16Float),
            (half, Format::Rgba16Float),
            (half, Format::Rgba16Float),
            (half, Format::Rgba16Float),
            (half, Format::Rgba16Float),
            (half, Format::Rgba16Float),
        ];
        let mut textures = Vec::new();
        let mut uavs = Vec::new();
        for (i, ((w, h), format)) in specs.into_iter().enumerate() {
            let name = format!("fe.scene.{}", Self::NAMES[i].replace(' ', "_"));
            let texture = device.create_texture(w, h, format, usage, &name)?;
            uavs.push(device.create_texture_uav(&texture)?);
            textures.push(texture);
        }
        Ok(ReflectionTextures {
            size,
            textures,
            uavs,
            layouts: vec![TextureLayout::Undefined; specs.len()],
            current: 0,
            valid: false,
            exposure: 1.0,
            frames: 0,
        })
    }
}

/// RT reflections' textures in this frame's graph (M7.7), indexed as [`ReflectionTextures`].
#[derive(Clone, Copy)]
struct ReflectionResources {
    surface: ResourceId,
    weight: ResourceId,
    rays: ResourceId,
    history_read: ResourceId,
    history_write: ResourceId,
    depth_read: ResourceId,
    depth_write: ResourceId,
    denoised: ResourceId,
}

/// Volumetric fog's textures (M7.8, [`crate::fog`]), kept across frames: two froxel histories
/// (one read, the other written, alternating; light scattered towards the camera and extinction,
/// per metre, not exposed) and the integrated volume, with their UAVs and layouts.
#[derive(Debug)]
struct FogTextures {
    grid: crate::fog::FogGrid,
    textures: Vec<Texture>,
    uavs: Vec<Descriptor>,
    /// The integrated volume's SRV (shading samples it).
    integrated_srv: Descriptor,
    layouts: Vec<TextureLayout>,
    /// The history written last frame (0 or 1).
    current: usize,
    /// The history holds a frame of this view.
    valid: bool,
    /// The medium the history holds (it starts over when this changes).
    medium: Option<crate::atmosphere::HeightFog>,
    /// Frames drawn (the sample jitter's index).
    frames: u32,
}

impl FogTextures {
    /// Texture indices: the histories (2), the integrated volume, the ambient light's coarse
    /// grid.
    const HISTORY: usize = 0;
    const INTEGRATED: usize = 2;
    const AMBIENT: usize = 3;
    const NAMES: [&'static str; 4] = [
        "fog froxels 0",
        "fog froxels 1",
        "fog volume",
        "fog ambient",
    ];

    fn new(device: &Device, grid: crate::fog::FogGrid) -> Result<FogTextures> {
        let usage = TextureUsage {
            storage: true,
            sampled: true,
            ..TextureUsage::default()
        };
        let mut textures = Vec::new();
        let mut uavs = Vec::new();
        for (i, name) in Self::NAMES.into_iter().enumerate() {
            let (w, h) = if i == Self::AMBIENT {
                grid.ambient().atlas_size()
            } else {
                grid.atlas_size()
            };
            let name = format!("fe.scene.{}", name.replace(' ', "_"));
            let texture = device.create_texture(w, h, Format::Rgba16Float, usage, &name)?;
            uavs.push(device.create_texture_uav(&texture)?);
            textures.push(texture);
        }
        Ok(FogTextures {
            grid,
            integrated_srv: device.create_texture_srv(&textures[Self::INTEGRATED])?,
            textures,
            uavs,
            layouts: vec![TextureLayout::Undefined; Self::NAMES.len()],
            current: 0,
            valid: false,
            medium: None,
            frames: 0,
        })
    }
}

/// Volumetric fog's textures in this frame's graph (M7.8), and the froxel grid (across, down,
/// slices).
#[derive(Clone, Copy)]
struct FogResources {
    history_read: ResourceId,
    history_write: ResourceId,
    integrated: ResourceId,
    ambient: ResourceId,
    grid: (u32, u32, u32),
}

/// The instances' previous transforms (M6.8, motion vectors): a [`GpuMotion`] per instance slot,
/// written by the scatter upload for instances that moved.
#[derive(Debug)]
struct MotionBuffer {
    buffer: Buffer,
    srv: Descriptor,
    state: BufferAccess,
}

/// The atmosphere's lookup tables (M6.7, [`crate::atmosphere`]): one buffer of `float4`, kept
/// across frames, and what its transmittance and multiple scattering tables were made for.
#[derive(Debug)]
struct AtmosphereLuts {
    buffer: Buffer,
    srv: Descriptor,
    state: BufferAccess,
    key: Option<Vec<u32>>,
}

impl AtmosphereLuts {
    fn new(device: &Device) -> Result<AtmosphereLuts> {
        let buffer = device.create_buffer(
            u64::from(crate::atmosphere::LUT_ELEMENTS) * 16,
            MemoryKind::Gpu,
            "fe.scene.atmosphere_luts",
        )?;
        Ok(AtmosphereLuts {
            srv: device.create_buffer_srv(&buffer, F32X4)?,
            buffer,
            state: BufferAccess::None,
            key: None,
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
    /// Every virtual geometry cluster, and every root page (the page buffer's root area; the
    /// pool of streamed pages follows it from `pool_base`).
    vclusters: Vec<GpuVCluster>,
    pages: Vec<u8>,
    pool_base: u32,
    /// Page residency and streaming (M4.6).
    stream: crate::vgeo_stream::Streamer,
    /// Per global page, the frame that last touched it (selection writes it).
    page_stamps: Option<Buffer>,
    /// Every virtual mesh's BVH (global indices) and its leaves' cluster lists.
    bvh_nodes: Vec<GpuBvhNode>,
    bvh_clusters: Vec<u32>,
    /// Every mesh as its BLAS is built (M7.1; virtual geometry: the proxy mesh).
    rt_meshes: Vec<crate::rt_scene::RtMesh>,
    vertex_buffer: Option<Buffer>,
    index_buffer: Option<Buffer>,
    /// The index buffer as `StructuredBuffer<uint>` (ray hits fetch their triangles, M7.2).
    index_srv: Option<Descriptor>,
    mesh_buffer: Option<Buffer>,
    chunk_buffer: Option<Buffer>,
    vcluster_buffer: Option<Buffer>,
    page_buffer: Option<Buffer>,
    bvh_node_buffer: Option<Buffer>,
    bvh_cluster_buffer: Option<Buffer>,
}

impl Geometry {
    /// Appends `meshes` and rebuilds the GPU buffers (waits for the upload); the page pool gets
    /// at most `pool_slots` slots.
    fn add(&mut self, device: &Device, meshes: Vec<MeshData>, pool_slots: u32) -> Result<()> {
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
            let first_bvh_node = self.bvh_nodes.len() as u32;
            let mut bvh_frontier = 0u32;
            if let Some(vgeo) = &mesh.virtual_geometry {
                let first_leaf_cluster = self.bvh_clusters.len() as u32;
                self.bvh_clusters
                    .extend(vgeo.bvh_clusters.iter().map(|c| first_vcluster + c));
                for node in &vgeo.bvh {
                    let leaf = node.is_leaf();
                    self.bvh_nodes.push(GpuBvhNode {
                        bounds: node.bounds,
                        lod: [
                            node.lod.center[0],
                            node.lod.center[1],
                            node.lod.center[2],
                            node.lod.radius,
                        ],
                        lod_error: node.lod.error,
                        first_cluster: if leaf {
                            first_leaf_cluster + node.first_cluster
                        } else {
                            0
                        },
                        cluster_count: node.cluster_count,
                        reserved: 0,
                        children: node.children.map(|c| {
                            if c == fe_asset::vgeo::NONE {
                                u32::MAX
                            } else {
                                first_bvh_node + c
                            }
                        }),
                    });
                }
                bvh_frontier = widest_level(&vgeo.bvh);
                // Root pages land 4-byte aligned in the root area; the page table points at
                // them, and at pool slots for streamed pages.
                let mut root_offsets = Vec::with_capacity(vgeo.root_pages as usize);
                for page in vgeo.pages.iter().take(vgeo.root_pages as usize) {
                    root_offsets.push(self.pages.len() as u32);
                    self.pages.extend_from_slice(&page.bytes);
                    while !self.pages.len().is_multiple_of(4) {
                        self.pages.push(0);
                    }
                }
                let source: Option<Arc<dyn fe_asset::vgeo::PageSource>> = match &mesh.page_source {
                    Some(source) => Some(Arc::clone(&source.0)),
                    None if vgeo.streamed.is_empty() => {
                        Some(Arc::new(fe_asset::vgeo::InlinePages(Arc::clone(vgeo))))
                    }
                    None => {
                        tracing::warn!(
                            mesh = mesh.name,
                            "virtual mesh without a page source: only its root pages draw"
                        );
                        None
                    }
                };
                let (first_page, first_group) = self.stream.add_mesh(vgeo, source, &root_offsets);
                // The group that produced each cluster.
                let mut producer = vec![u32::MAX; vgeo.clusters.len()];
                for (g, group) in vgeo.groups.iter().enumerate() {
                    for c in &group.children {
                        producer[*c as usize] = first_group + g as u32;
                    }
                }
                for (index, c) in vgeo.clusters.iter().enumerate() {
                    let material = mesh
                        .submeshes
                        .get(c.material as usize)
                        .map_or(crate::mesh::MaterialId::DEFAULT, |s| s.material);
                    self.vclusters.push(GpuVCluster {
                        data_offset: c.offset,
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
                        page: first_page + c.page,
                        group: if c.group == fe_asset::vgeo::NONE {
                            u32::MAX
                        } else {
                            first_group + c.group
                        },
                        producer: producer[index],
                        reserved: 0,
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
                first_bvh_node,
                bvh_frontier,
            });
            self.rt_meshes.push(crate::rt_scene::RtMesh {
                base_vertex,
                vertex_count: mesh.vertices.len() as u32,
                submeshes: mesh
                    .submeshes
                    .iter()
                    .map(|s| (first_index + s.first_index, s.index_count))
                    .collect(),
                materials: mesh.submeshes.iter().map(|s| s.material.0).collect(),
                opaque: Vec::new(),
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
        let index_buffer = upload_static(device, &index_bytes, "fe.scene.indices")?;
        self.index_srv =
            Some(device.create_buffer_srv(&index_buffer, BufferView::Structured { stride: 4 })?);
        self.index_buffer = Some(index_buffer);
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
        self.resize_pool(device, pool_slots)?;
        self.page_stamps = Some(upload_static(
            device,
            &vec![0u8; self.stream.page_count().max(1) as usize * 4],
            "fe.scene.vgeo_page_stamps",
        )?);
        let mut node_bytes = bytes_of(&self.bvh_nodes).to_vec();
        node_bytes.resize(node_bytes.len().max(GpuBvhNode::SIZE), 0);
        self.bvh_node_buffer = Some(upload_static(device, &node_bytes, "fe.scene.bvh_nodes")?);
        let cluster_bytes: Vec<u8> = self
            .bvh_clusters
            .iter()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        self.bvh_cluster_buffer = Some(upload_static(
            device,
            &cluster_bytes,
            "fe.scene.bvh_clusters",
        )?);
        tracing::debug!(
            meshes = self.meshes.len(),
            draws = self.draws.len(),
            vertices = self.vertices.len(),
            indices = self.indices.len(),
            streamed_pages = self.stream.streamed_pages(),
            "scene geometry"
        );
        Ok(())
    }

    /// Rebuilds the page buffer: the root pages, then a pool of at most `slots` streamed pages
    /// (no more than there are streamed pages). Every streamed page starts over.
    fn resize_pool(&mut self, device: &Device, slots: u32) -> Result<()> {
        let slots = slots.min(self.stream.streamed_pages());
        self.pool_base = self.pages.len().next_multiple_of(16) as u32;
        let size = u64::from(self.pool_base) + u64::from(slots) * PAGE_SIZE as u64;
        self.page_buffer = Some(upload_static_sized(
            device,
            &self.pages,
            size,
            "fe.scene.vgeo_pages",
        )?);
        self.stream.reset_pool(slots);
        tracing::debug!(
            slots,
            root_bytes = self.pages.len(),
            "virtual geometry page pool"
        );
        Ok(())
    }
}

/// A texture uploaded with its bindless view.
#[derive(Debug)]
struct UploadedTexture {
    texture: Texture,
    srv: Descriptor,
}

/// A scene texture: what materials put in their texture fields (a bindless SRV, or
/// `VT_TEXTURE_FLAG` | a virtual texture), and the regular texture it keeps alive.
#[derive(Debug)]
struct GpuTexture {
    shader_index: u32,
    #[allow(dead_code, reason = "kept alive while the view is used")]
    resource: Option<UploadedTexture>,
    /// A normal map's roughness companion (M6.2).
    roughness: Option<UploadedTexture>,
    /// Size of mip 0 in texels.
    size: (u32, u32),
}

/// A table the shaders read (draws, materials): a GPU buffer re-uploaded when its bytes change.
#[derive(Debug, Default)]
struct GpuTable {
    buffer: Option<Buffer>,
    state: Option<BufferAccess>,
    /// The bytes last uploaded.
    uploaded: Vec<u8>,
    /// A view of the current buffer for shaders that read it outside the graph's views
    /// (virtual texture tables, through the frame constants).
    srv: Option<Descriptor>,
}

/// A staged table upload: `size` bytes from the ring at `src` to the table at `dst`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TableCopy {
    dst: u64,
    src: u64,
    size: u64,
}

impl GpuTable {
    /// If `bytes` differ from what the buffer holds: stages them in the ring (growing the buffer
    /// if needed) and returns the copy. When the buffer keeps its size, only the span from the
    /// first to the last changed byte (16-byte aligned) is staged, so changing one material
    /// uploads its block rather than the table.
    fn stage(
        &mut self,
        device: &Device,
        ring: &mut UploadRing,
        bytes: &[u8],
        name: &str,
    ) -> Result<Option<TableCopy>> {
        if self.buffer.is_some() && self.uploaded == bytes {
            return Ok(None);
        }
        let size = (bytes.len() as u64).max(16);
        let mut span = 0..bytes.len();
        if self.buffer.as_ref().is_none_or(|b| b.size() < size) {
            // The old buffer retires itself after the GPU is done with it.
            self.buffer =
                Some(device.create_buffer(size.next_power_of_two(), MemoryKind::Gpu, name)?);
            self.state = None;
            self.srv = None;
        } else if self.uploaded.len() == bytes.len() {
            let first = bytes
                .iter()
                .zip(&self.uploaded)
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            let last = bytes
                .iter()
                .zip(&self.uploaded)
                .rposition(|(a, b)| a != b)
                .map_or(bytes.len(), |i| i + 1);
            span = first / 16 * 16..last.next_multiple_of(16).min(bytes.len());
        }
        let copy_size = if span.start == 0 && span.end == bytes.len() {
            size
        } else {
            (span.end - span.start) as u64
        };
        let slice = ring.alloc(device, copy_size, 16)?;
        slice.bytes[..span.end - span.start].copy_from_slice(&bytes[span.clone()]);
        self.uploaded = bytes.to_vec();
        Ok(Some(TableCopy {
            dst: span.start as u64,
            src: slice.offset,
            size: copy_size,
        }))
    }

    fn buffer(&self) -> &Buffer {
        self.buffer.as_ref().expect("staged before the first frame")
    }

    /// A persistent shader view of the buffer as `view` (made again when the buffer grows).
    fn srv(&mut self, device: &Device, view: BufferView) -> Result<u32> {
        if self.srv.is_none() {
            self.srv = Some(device.create_buffer_srv(self.buffer(), view)?);
        }
        Ok(self.srv.as_ref().expect("just made").index())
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

/// Creates a texture with every mip of `asset` and uploads them (waits for the copy). A
/// virtual texture uploads its mip tail (the levels it keeps resident).
fn upload_texture(device: &Device, asset: &TextureAsset) -> Result<UploadedTexture> {
    upload_mips(
        device,
        &asset.name,
        asset.format,
        asset.tail_extent(),
        &asset.mips,
    )
}

/// A normal map's roughness companion as a texture of its own.
fn upload_roughness(device: &Device, asset: &TextureAsset) -> Result<Option<UploadedTexture>> {
    match &asset.roughness {
        Some(c) if asset.virtual_texture.is_none() => Ok(Some(upload_mips(
            device,
            &format!("{}.roughness", asset.name),
            c.format,
            (c.width, c.height),
            &c.mips,
        )?)),
        _ => Ok(None),
    }
}

/// A sampled texture with `mips` (mip 0 first, `size` texels) in `format`; waits for the copy.
fn upload_mips(
    device: &Device,
    name: &str,
    format: PixelFormat,
    (width, height): (u32, u32),
    mips: &[Vec<u8>],
) -> Result<UploadedTexture> {
    fe_core::profile_scope!("upload texture", name);
    let format = rhi_format(format);
    let texture = device.create_texture_mips(
        width,
        height,
        mips.len() as u32,
        format,
        TextureUsage {
            sampled: true,
            ..TextureUsage::default()
        },
        &format!("fe.texture.{name}"),
    )?;
    let mut footprints = Vec::with_capacity(mips.len());
    let mut offset = 0u64;
    for mip in 0..mips.len() as u32 {
        let fp = device.footprint_mip(&texture, mip).at(offset);
        offset = (offset + fp.total_bytes).next_multiple_of(FOOTPRINT_ALIGNMENT);
        footprints.push(fp);
    }
    let mut upload = device.create_buffer(
        offset,
        MemoryKind::Upload,
        &format!("fe.texture.{name}.upload"),
    )?;
    {
        let bytes = upload.upload_mut();
        for (fp, data) in footprints.iter().zip(mips) {
            let row = fp.row_bytes as usize;
            if data.len() != row * fp.rows as usize {
                return Err(invalid(format!(
                    "texture '{name}' mip {} has {} bytes, the GPU layout needs {}",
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
    Ok(UploadedTexture { texture, srv })
}

/// The GPU form of `material` (texture ids resolved to bindless views).
fn gpu_material(material: &MaterialData, textures: &[GpuTexture]) -> GpuMaterial {
    let normal = material
        .textures
        .iter()
        .find(|(s, _)| *s == TextureSlot::Normal)
        .and_then(|(_, id)| textures.get(id.0 as usize));
    let texture = |slot: TextureSlot| {
        material
            .textures
            .iter()
            .find(|(s, _)| *s == slot)
            .and_then(|(_, id)| textures.get(id.0 as usize))
            .map_or(NO_TEXTURE, |t| t.shader_index)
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
        normal_roughness_texture: normal
            .and_then(|t| t.roughness.as_ref())
            .map_or(NO_TEXTURE, |r| r.srv.index()),
        normal_size: normal.map_or([0.0; 2], |t| [t.size.0 as f32, t.size.1 as f32]),
        coat: material.coat.clamp(0.0, 1.0),
        coat_roughness: material.coat_roughness,
    }
}

/// The material table (D-031) as the shaders read it: a [`MATERIAL_TABLE_HEADER`] (the remap
/// region's offset), a [`GpuMaterialInstance`] row per material (`rows` reserved, so adding
/// materials rarely moves the blocks), a [`GpuMaterial`] parameter block per material, then
/// the instances' material remaps (`(from, to)` pairs, [`Scene::material_remaps`]). Kept
/// between frames and rebuilt only for the materials that changed.
#[derive(Debug, Default)]
struct MaterialTable {
    /// Every material's parameter block (also read on the CPU: ray tracing opacity).
    blocks: Vec<GpuMaterial>,
    bytes: Vec<u8>,
    rows: usize,
    /// Textures on the GPU when the table was last built (a material's views may change when
    /// textures arrive).
    textures: usize,
    /// The scene's material version the table holds.
    version: u64,
    /// The programs the rows use: bit `p` for program `p`, bit 31 for any beyond.
    programs: u32,
}

impl MaterialTable {
    /// Whether any row uses a program other than the standard one (so shading needs bins).
    fn mixed_programs(&self) -> bool {
        self.programs & !(1 << MATERIAL_PROGRAM_STANDARD) != 0
    }

    /// Brings the table up to the scene's `materials` and `remaps` at `version`, rebuilding
    /// the materials whose stamp is newer than the table (all of them when the row reserve
    /// grows or textures arrived). `true` if anything changed.
    fn update(
        &mut self,
        materials: &[MaterialData],
        stamps: &[u64],
        remaps: &[[u32; 2]],
        version: u64,
        textures: &[GpuTexture],
    ) -> bool {
        if version == self.version && textures.len() == self.textures {
            return false;
        }
        let rows = materials.len().next_power_of_two().max(64);
        let all = rows != self.rows || textures.len() != self.textures;
        let blocks_at = MATERIAL_TABLE_HEADER + rows * GpuMaterialInstance::SIZE;
        let remaps_at = blocks_at + materials.len() * GpuMaterial::SIZE;
        self.bytes.resize(remaps_at + size_of_val(remaps), 0);
        self.bytes[..4].copy_from_slice(&(remaps_at as u32).to_le_bytes());
        // Rewritten whole: a few bytes, and the upload sends only what changed.
        for (pair, out) in remaps
            .iter()
            .flatten()
            .zip(self.bytes[remaps_at..].as_chunks_mut::<4>().0)
        {
            *out = pair.to_le_bytes();
        }
        self.blocks.truncate(materials.len());
        for (i, material) in materials.iter().enumerate() {
            let new = i >= self.blocks.len();
            if !(all || new || stamps[i] > self.version) {
                continue;
            }
            let block = gpu_material(material, textures);
            let masked = if block.alpha_cutoff > 0.0 {
                MATERIAL_FLAG_MASKED
            } else {
                0
            };
            let program = match material.shading {
                ShadingModel::Standard if material.coat > 0.0 => MATERIAL_PROGRAM_COAT,
                ShadingModel::Standard => MATERIAL_PROGRAM_STANDARD,
                ShadingModel::Unlit => MATERIAL_PROGRAM_UNLIT,
            };
            let row = GpuMaterialInstance {
                program: program | masked,
                params: (blocks_at + i * GpuMaterial::SIZE) as u32,
            };
            let at = MATERIAL_TABLE_HEADER + i * GpuMaterialInstance::SIZE;
            self.bytes[at..at + GpuMaterialInstance::SIZE]
                .copy_from_slice(bytes_of(std::slice::from_ref(&row)));
            let at = blocks_at + i * GpuMaterial::SIZE;
            self.bytes[at..at + GpuMaterial::SIZE]
                .copy_from_slice(bytes_of(std::slice::from_ref(&block)));
            if new {
                self.blocks.push(block);
            } else {
                self.blocks[i] = block;
            }
        }
        // The programs the rows use (one bit each, the last for any beyond).
        let programs = (0..materials.len()).fold(0u32, |mask, i| {
            let at = MATERIAL_TABLE_HEADER + i * GpuMaterialInstance::SIZE;
            let program = u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap()) & 0xFFFF;
            mask | 1 << program.min(31)
        });
        self.programs = programs;
        self.rows = rows;
        self.textures = textures.len();
        self.version = version;
        true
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
    /// Two-pass occlusion this frame.
    occlusion: bool,
    /// Render size.
    size: (u32, u32),
    /// Ring ranges of table updates this frame (draws, materials).
    draws_copy: Option<TableCopy>,
    materials_copy: Option<TableCopy>,
    /// Ring ranges of the virtual texture tables' updates (records, page table).
    vt_records_copy: Option<TableCopy>,
    vt_pages_copy: Option<TableCopy>,
    /// Sun shadows this frame (visibility path, pipelines, a sun) and their physical pages.
    shadows: bool,
    shadow_pool: u32,
    /// The shadow cache's flags this frame (`SHADOW_*`) and the frame number pages age by.
    shadow_flags: u32,
    shadow_frame: u32,
    /// Ring ranges of the streaming tables' updates (page table, group residency).
    page_table_copy: Option<TableCopy>,
    group_resident_copy: Option<TableCopy>,
    /// An atmosphere this frame (M6.7), and whether its transmittance and multiple scattering
    /// tables are made again.
    atmosphere: bool,
    atmosphere_tables: bool,
    /// Auto exposure measures this frame (M6.8).
    auto_exposure: bool,
    /// TAA this frame (M6.8; visibility path), and the output size it resolves to (the render
    /// size is `size`).
    taa: bool,
    output: (u32, u32),
    /// Ray tracing this frame (M7.1): the scene's acceleration structures are updated.
    ray_tracing: bool,
    /// Probe GI this frame (M7.3): shading reads the probes.
    gi: bool,
    /// The probes are traced and updated this frame (not while held, see
    /// [`SceneRenderer::hold_gi`]).
    gi_update: bool,
    /// The probes' light gathered for shading this frame (M7.9; visibility path with GI).
    gi_gather: bool,
    /// The world radiance cache this frame (GI v2 step 1, in place of the probes): cleared,
    /// maintained and updated (not while held), and its update list's capacity.
    cache: Option<CacheFrame>,
    /// The screen probes this frame (GI v2 step 2; with the cache, visibility path).
    screen: Option<ScreenFrame>,
    /// GTAO this frame (M7.6; visibility path).
    gtao: bool,
    /// RT reflections this frame (M7.7; visibility path, ray tracing).
    reflections: bool,
    /// Volumetric fog this frame (M7.8; visibility path): froxels across, down, slices.
    fog: Option<(u32, u32, u32)>,
    /// Instances marked selected or hovered: the outline draws (visibility path, select
    /// pipelines).
    outline: bool,
    /// The scene's debug lines (with the debug pipelines).
    debug_lines: Option<DebugLinesFrame>,
}

/// Draws a [`Scene`] through the render graph.
#[derive(Debug)]
pub struct SceneRenderer {
    pipelines: Pipelines,
    vis: Option<VisPipelines>,
    path: ScenePath,
    lod_threshold: f32,
    /// Software raster threshold in pixels (0: off).
    software_raster: f32,
    debug_view: DebugView,
    /// Tests: per frame slot, a readback of the visible cluster list (the ranges first, then
    /// the hardware region, then the software region).
    cluster_readback: Option<Vec<Buffer>>,
    occlusion: bool,
    /// The hierarchical depth buffer (every level), kept across frames.
    hzb: Option<Hzb>,
    /// The previous frame's view-projection, if a frame was drawn.
    prev_view_projection: Option<fe_math::Mat4>,
    format: Format,
    signature: CommandSignature,
    geometry: Geometry,
    textures: Vec<GpuTexture>,
    /// The material table (D-031) as last built from the scene.
    material_table: MaterialTable,
    sampler: Descriptor,
    instances: Option<Buffer>,
    instances_state: BufferAccess,
    capacity: u32,
    ring: UploadRing,
    /// The ring viewed as structured buffers of instance updates.
    updates_srv: Descriptor,
    /// The ring viewed as structured buffers of local lights (M6.1).
    lights_srv: Descriptor,
    /// The ring viewed as structured buffers of debug lines.
    debug_lines_srv: Descriptor,
    /// Local shadow views (M6.5) over the upload ring.
    views_srv: Descriptor,
    /// The ring as `uint` words (the light grid for ray hits, M7.2).
    words_srv: Descriptor,
    /// The BRDF lookup table and its view.
    #[allow(dead_code, reason = "kept alive while the view is used")]
    dfg: Buffer,
    dfg_srv: Descriptor,
    /// Multiple-scattering energy compensation (on by default; tests compare single scattering
    /// with the reference path tracer).
    energy_compensation: bool,
    /// Clustered light lists for the current render size.
    clusters: Option<Clusters>,
    /// Virtual shadow maps for the sun (M6.4): pipelines, on/off, physical pages.
    shadow_pipelines: Option<ShadowPipelines>,
    shadows: bool,
    /// This frame's physical shadow pages: the set pool, or one sized for the render size.
    shadow_pool: u32,
    shadow_pool_set: Option<u32>,
    /// Shadow pages kept across frames (M6.5), and whether caching is on (off: every page
    /// needed renders every frame).
    shadow_cache: Option<ShadowCache>,
    shadow_caching: bool,
    /// Which shadowed local lights hold the frame's shadow views (M6.11).
    shadow_views: crate::shadow_views::ShadowViews,
    /// Soft shadows from light sizes (M6.6; off: hard shadows whatever the sizes) and
    /// screen-space contact shadows.
    soft_shadows: bool,
    contact_shadows: bool,
    /// Renderer frames, for the shadow cache's page ages.
    frame_index: u32,
    /// Geometry streaming this frame: settled, and pages installed.
    stream_settled: bool,
    stream_installed: bool,
    scratch: Vec<InstanceUpdate>,
    draw_table: Vec<GpuDraw>,
    draws_gpu: GpuTable,
    materials_gpu: GpuTable,
    /// Virtual textures (M5): atlases and page tables, and the two tables on the GPU.
    vtex: crate::vtex::VirtualTextures,
    vt_records_gpu: GpuTable,
    vt_pages_gpu: GpuTable,
    /// Table uploads so far (draws and materials counted separately).
    table_uploads: u64,
    /// Bytes of those uploads.
    table_upload_bytes: u64,
    /// Per frame-in-flight slot: visible counts per draw, read when the slot comes around.
    stats: Vec<(Buffer, bool)>,
    visible: u64,
    /// Streaming (M4.6): the pool budget, the page uploads (ring) and this frame's copies into
    /// the pool (ring offset, page buffer offset, bytes), the streaming tables, the frame
    /// number, and per frame slot the page request readback and the frame that wrote it.
    page_pool: u64,
    page_ring: UploadRing,
    page_copies: Vec<(u64, u64, u64)>,
    page_table_gpu: GpuTable,
    group_resident_gpu: GpuTable,
    page_stamps_state: BufferAccess,
    stream_frame: u32,
    request_readback: Vec<(Buffer, Option<u32>)>,
    /// Virtual texture feedback: a stamp per tile of every virtual texture (and how many tiles
    /// it covers), its state, and per frame slot the request readback and the frame that wrote
    /// it.
    vt_stamps: Option<(Buffer, u32)>,
    vt_stamps_state: BufferAccess,
    vt_readback: Vec<(Buffer, Option<u32>)>,
    /// The virtual texture feedback frame number (tile stamps; never 0).
    vt_frame: u32,
    /// Four zero bytes: clears the tile request count.
    vt_zero: Buffer,
    /// The atmosphere's lookup tables, once a scene has an atmosphere (M6.7).
    atmosphere: Option<AtmosphereLuts>,
    /// The resolve pass's tone curve (M6.8).
    tonemapper: crate::exposure::Tonemapper,
    /// Auto exposure: per frame slot the histogram readback and whether a frame wrote it; the
    /// adapted exposure (none before the first measurement); this frame's exposure.
    exposure_readback: Vec<(Buffer, bool)>,
    adapted_exposure: Option<f32>,
    /// The temporal instability metric (GI v2 step 0): on or off, per frame slot its readback,
    /// and the frames measured and not yet taken.
    stability: bool,
    stability_readback: Vec<StabilityReadback>,
    stability_samples: Vec<StabilitySample>,
    /// Tools' selection (`Engine/Shaders/Select`), once enabled: its pipelines; the pixels
    /// asked for (output pixels) with their tags, not drawn yet; per frame slot, the picks'
    /// readback and the tags a frame wrote there; the picks read and not yet taken.
    select: Option<SelectPipelines>,
    /// Debug lines ([`SceneRenderer::enable_debug_lines`]).
    debug_lines: Option<DebugPipelines>,
    /// The compose kernel ([`SceneRenderer::enable_compose`]) and its library's digest.
    compose: Option<(ComputePipeline, [u8; 32])>,
    pick_requests: Vec<((u32, u32), u32)>,
    pick_readback: Vec<(Buffer, Vec<u32>)>,
    picked: Vec<Picked>,
    exposure: f32,
    /// Temporal antialiasing (M6.8): on/off, the render scale it upscales from, its state; the
    /// instances' previous transforms.
    taa_enabled: bool,
    render_scale: f32,
    taa: Option<Taa>,
    motion: Option<MotionBuffer>,
    /// The shading bins' buffers (visibility path, while materials use more than one program
    /// or bins are forced).
    shading_bins: Option<ShadingBins>,
    /// Tests: shade in bins even when every material is on the standard program.
    force_shading_bins: bool,
    /// The display output (M6.8): HDR makes the resolve pass write scRGB.
    display: crate::exposure::DisplayOutput,
    /// Ray tracing (M7.1): on/off (the RT debug view turns it on too), the acceleration
    /// structures.
    ray_tracing: bool,
    rt: crate::rt_scene::RtScene,
    /// Hit shading's local light budget (M7.2).
    rt_light_budget: u32,
    /// The reference path tracer on the scene (M7.2): its settings and accumulation.
    reference_settings: SceneReference,
    reference: Option<ReferenceAccumulation>,
    /// Probe GI (M7.3): its settings (none: off), the probes on the GPU, where the grid is and
    /// how many updates it has had, the probes' sampler, the updates so far (the rays'
    /// rotation and random numbers).
    gi_settings: Option<crate::gi::GiSettings>,
    gi: Option<ProbeVolume>,
    /// The world radiance cache (GI v2 step 1): its settings (none: off; on, in place of the
    /// probes) and its table on the GPU.
    cache_settings: Option<crate::radiance_cache::CacheSettings>,
    cache: Option<CacheTable>,
    /// The screen probes (GI v2 step 2): their settings (none: off; on with the cache, on the
    /// visibility path) and their buffers on the GPU.
    screen_settings: Option<crate::screen_probes::ScreenProbeSettings>,
    screen: Option<ScreenProbeBuffers>,
    gi_state: crate::gi::GiState,
    gi_sampler: Descriptor,
    gi_updates: u32,
    /// The probes keep their light rather than update (see [`SceneRenderer::hold_gi`]).
    gi_held: bool,
    /// The upload ring viewed as cascade records (M7.5).
    gi_cascades_srv: Descriptor,
    /// The probes' light gathered for shading (M7.9; visibility path with probe GI).
    gi_gather: Option<GiGatherTextures>,
    /// The last frame's distant light (the probes and the fog start over when it jumps).
    distant_light: Option<crate::lighting::DistantLight>,
    /// GTAO (M7.6): its settings (none: off) and its textures.
    gtao_settings: Option<crate::gtao::GtaoSettings>,
    gtao: Option<GtaoTextures>,
    /// RT reflections (M7.7): their settings (none: off) and their textures.
    reflection_settings: Option<crate::reflections::ReflectionSettings>,
    reflections: Option<ReflectionTextures>,
    /// Volumetric fog (M7.8): its settings (none: off) and its textures.
    fog_settings: Option<crate::fog::VolumetricFogSettings>,
    fog: Option<FogTextures>,
}

/// Probe GI's frame constants (M7.3; `SceneFrame::gi*`), all zero with it off.
#[derive(Debug, Clone, Copy, Default)]
struct GiConstants {
    gi: [u32; 4],
    origin: [f32; 4],
    probes: [u32; 4],
    update: [u32; 4],
    params: [f32; 4],
    rotation: [[f32; 4]; 3],
    history: [u32; 4],
    cascades: [u32; 4],
}

/// The world radiance cache's frame constants (GI v2 step 1; `SceneFrame::gi_cache*`), all zero
/// with it off.
#[derive(Debug, Clone, Copy, Default)]
struct CacheConstants {
    cache: [u32; 4],
    grid: [f32; 4],
    table: [u32; 4],
    work: [u32; 4],
}

/// The world radiance cache's frame (GI v2 step 1): whether the table is cleared first and
/// maintained and updated (not while held), and the dispatch sizes.
#[derive(Debug, Clone, Copy)]
struct CacheFrame {
    clear: bool,
    update: bool,
    slots: u32,
    update_budget: u32,
    warm_rays: u32,
}

/// The world radiance cache's table on the GPU (GI v2 step 1, `RadianceCache.hlsli`): the slots'
/// key fingerprints, their entries ([`GpuCacheEntry`]) and claims (64-bit, for placing new
/// entries deterministically), the update list and the updates' results, with their UAVs and
/// access; the cache's frame number.
#[derive(Debug)]
struct CacheTable {
    settings: crate::radiance_cache::CacheSettings,
    keys: Buffer,
    entries: Buffer,
    list: Buffer,
    claims: Buffer,
    results: Buffer,
    keys_uav: Descriptor,
    entries_uav: Descriptor,
    list_uav: Descriptor,
    claims_uav: Descriptor,
    results_uav: Descriptor,
    /// Keys, entries, list, claims, results.
    access: [BufferAccess; 5],
    /// The table has been cleared (it starts uninitialised).
    cleared: bool,
    frame: u32,
}

impl CacheTable {
    fn new(device: &Device, settings: crate::radiance_cache::CacheSettings) -> Result<CacheTable> {
        let slots = u64::from(settings.slots());
        let keys = device.create_buffer(slots * 4, MemoryKind::Gpu, "fe.scene.gi_cache_keys")?;
        let entries = device.create_buffer(
            slots * GpuCacheEntry::SIZE as u64,
            MemoryKind::Gpu,
            "fe.scene.gi_cache_entries",
        )?;
        let list = device.create_buffer(
            (u64::from(settings.update_budget) + CACHE_LIST_HEADER) * 4,
            MemoryKind::Gpu,
            "fe.scene.gi_cache_list",
        )?;
        let claims =
            device.create_buffer(slots * 8, MemoryKind::Gpu, "fe.scene.gi_cache_claims")?;
        let results = device.create_buffer(
            u64::from(settings.update_budget.max(1)) * 16,
            MemoryKind::Gpu,
            "fe.scene.gi_cache_results",
        )?;
        Ok(CacheTable {
            settings,
            keys_uav: device.create_buffer_uav(&keys, U32)?,
            entries_uav: device.create_buffer_uav(&entries, CACHE_ENTRY)?,
            list_uav: device.create_buffer_uav(&list, U32)?,
            claims_uav: device.create_buffer_uav(&claims, U64)?,
            results_uav: device.create_buffer_uav(&results, F32X4)?,
            keys,
            entries,
            list,
            claims,
            results,
            access: [BufferAccess::None; 5],
            cleared: false,
            frame: 0,
        })
    }
}

/// The screen probes' frame constants (GI v2 step 2; `SceneFrame::gi_screen*`), all zero with
/// them off.
#[derive(Debug, Clone, Copy, Default)]
struct ScreenConstants {
    screen: [u32; 4],
    grid: [u32; 4],
    directions: [u32; 4],
    params: [f32; 4],
}

/// The screen probes' frame (GI v2 step 2): the tiles, whether they are placed and traced (not
/// while held: the gather reads the last ones) and which of the buffer pairs is this frame's.
#[derive(Debug, Clone, Copy)]
struct ScreenFrame {
    tiles: (u32, u32),
    trace: bool,
    current: usize,
}

/// The screen probes on the GPU (GI v2 step 2, `ScreenProbes.hlsli`): two of each of the probes
/// ([`GpuScreenProbe`] per tile), their cells (`float4` per probe x 64) and the cells' mean
/// directions (`uint` per probe x 64), this frame's and last frame's in turn, and the irradiance
/// (`float4` per probe x 36), with their UAVs and access.
#[derive(Debug)]
struct ScreenProbeBuffers {
    tiles: (u32, u32),
    probes: [Buffer; 2],
    cells: [Buffer; 2],
    directions: [Buffer; 2],
    irradiance: Buffer,
    probes_uav: [Descriptor; 2],
    cells_uav: [Descriptor; 2],
    directions_uav: [Descriptor; 2],
    irradiance_uav: Descriptor,
    /// Probes 0 and 1, cells 0 and 1, directions 0 and 1, the irradiance.
    access: [BufferAccess; 7],
    /// The pair the last traced frame wrote.
    current: usize,
    /// A frame has traced them (the pair holds probes).
    traced: bool,
    /// Traced frames, for the rays' sequence.
    frame: u32,
}

impl ScreenProbeBuffers {
    fn new(device: &Device, tiles: (u32, u32)) -> Result<ScreenProbeBuffers> {
        use crate::screen_probes::{CELLS, IRRADIANCE_TEXELS};
        let count = u64::from(tiles.0) * u64::from(tiles.1);
        let probe =
            |name| device.create_buffer(count * GpuScreenProbe::SIZE as u64, MemoryKind::Gpu, name);
        let cell =
            |name| device.create_buffer(count * u64::from(CELLS) * 16, MemoryKind::Gpu, name);
        let probes = [
            probe("fe.scene.gi_screen_probes_0")?,
            probe("fe.scene.gi_screen_probes_1")?,
        ];
        let cells = [
            cell("fe.scene.gi_screen_cells_0")?,
            cell("fe.scene.gi_screen_cells_1")?,
        ];
        let direction =
            |name| device.create_buffer(count * u64::from(CELLS) * 4, MemoryKind::Gpu, name);
        let directions = [
            direction("fe.scene.gi_screen_directions_0")?,
            direction("fe.scene.gi_screen_directions_1")?,
        ];
        let irradiance = device.create_buffer(
            count * u64::from(IRRADIANCE_TEXELS) * 16,
            MemoryKind::Gpu,
            "fe.scene.gi_screen_irradiance",
        )?;
        Ok(ScreenProbeBuffers {
            tiles,
            probes_uav: [
                device.create_buffer_uav(&probes[0], SCREEN_PROBE)?,
                device.create_buffer_uav(&probes[1], SCREEN_PROBE)?,
            ],
            cells_uav: [
                device.create_buffer_uav(&cells[0], F32X4)?,
                device.create_buffer_uav(&cells[1], F32X4)?,
            ],
            directions_uav: [
                device.create_buffer_uav(&directions[0], U32)?,
                device.create_buffer_uav(&directions[1], U32)?,
            ],
            irradiance_uav: device.create_buffer_uav(&irradiance, F32X4)?,
            probes,
            cells,
            directions,
            irradiance,
            access: [BufferAccess::None; 7],
            current: 0,
            traced: false,
            frame: 0,
        })
    }
}

/// The probes of probe GI on the GPU (M7.3, `fe_render::gi`): the irradiance and visibility
/// atlases (half floats), the rays texture (a row of rays per probe: radiance and distance) and
/// the irradiance texels' history for the adaptive hysteresis (M7.4: drift and noise, two halves
/// in a word, laid out as the irradiance atlas), with their views and layouts.
#[derive(Debug)]
struct ProbeVolume {
    settings: crate::gi::GiSettings,
    irradiance: Texture,
    visibility: Texture,
    rays: Texture,
    history: Texture,
    irradiance_srv: Descriptor,
    visibility_srv: Descriptor,
    irradiance_uav: Descriptor,
    visibility_uav: Descriptor,
    rays_uav: Descriptor,
    history_uav: Descriptor,
    /// Irradiance, visibility, rays, history.
    layouts: [TextureLayout; 4],
    /// Every probe's state (M7.5, `GpuProbe`), kept across frames, and its views and access.
    probes: Buffer,
    probes_srv: Descriptor,
    probes_uav: Descriptor,
    probes_state: BufferAccess,
}

impl ProbeVolume {
    fn new(device: &Device, settings: crate::gi::GiSettings) -> Result<ProbeVolume> {
        let usage = TextureUsage {
            storage: true,
            sampled: true,
            ..TextureUsage::default()
        };
        let texture = |(w, h): (u32, u32), name: &str| {
            device.create_texture(w, h, Format::Rgba16Float, usage, name)
        };
        let irradiance = texture(settings.irradiance_size(), "fe.scene.gi_irradiance")?;
        let visibility = texture(settings.visibility_size(), "fe.scene.gi_visibility")?;
        let rays = texture((settings.rays, settings.total_probes()), "fe.scene.gi_rays")?;
        // Probe states start zeroed: a stored cell of (0, 0, 0) with no updates, so a probe
        // there starts with a running mean as a fresh one does.
        let probes = upload_static(
            device,
            &vec![0u8; settings.total_probes() as usize * GpuProbe::SIZE],
            "fe.scene.gi_probes",
        )?;
        let probe_view = BufferView::Structured {
            stride: GpuProbe::SIZE as u32,
        };
        let (w, h) = settings.irradiance_size();
        let history = device.create_texture(
            w,
            h,
            Format::R32Uint,
            TextureUsage {
                storage: true,
                ..TextureUsage::default()
            },
            "fe.scene.gi_history",
        )?;
        Ok(ProbeVolume {
            settings,
            irradiance_srv: device.create_texture_srv(&irradiance)?,
            visibility_srv: device.create_texture_srv(&visibility)?,
            irradiance_uav: device.create_texture_uav(&irradiance)?,
            visibility_uav: device.create_texture_uav(&visibility)?,
            rays_uav: device.create_texture_uav(&rays)?,
            history_uav: device.create_texture_uav(&history)?,
            irradiance,
            visibility,
            rays,
            history,
            layouts: [TextureLayout::Undefined; 4],
            probes_srv: device.create_buffer_srv(&probes, probe_view)?,
            probes_uav: device.create_buffer_uav(&probes, probe_view)?,
            probes,
            probes_state: BufferAccess::ShaderRead,
        })
    }
}

/// The reference path tracer's accumulation (M7.2): running mean and Welford sums per pixel at
/// the render size, what they hold (a hash of the view, lights and settings), and the sample
/// count. Samples are stored divided by the exposure they were taken at, so the mean survives
/// exposure changes but for the primary hits' display-referred emissive, which follows the
/// exposure of its samples.
#[derive(Debug)]
struct ReferenceAccumulation {
    size: (u32, u32),
    mean: Texture,
    m2: Texture,
    mean_uav: Descriptor,
    m2_uav: Descriptor,
    layouts: [TextureLayout; 2],
    key: u64,
    samples: u32,
    /// Samples this frame adds (the pass runs only with a TLAS).
    adding: u32,
}

impl ReferenceAccumulation {
    fn new(device: &Device, size: (u32, u32)) -> Result<ReferenceAccumulation> {
        let usage = TextureUsage {
            storage: true,
            sampled: true,
            ..TextureUsage::default()
        };
        let mean = device.create_texture(
            size.0,
            size.1,
            Format::Rgba32Float,
            usage,
            "fe.scene.reference_mean",
        )?;
        let m2 = device.create_texture(
            size.0,
            size.1,
            Format::Rgba32Float,
            usage,
            "fe.scene.reference_m2",
        )?;
        Ok(ReferenceAccumulation {
            size,
            mean_uav: device.create_texture_uav(&mean)?,
            m2_uav: device.create_texture_uav(&m2)?,
            mean,
            m2,
            layouts: [TextureLayout::Undefined; 2],
            key: 0,
            samples: 0,
            adding: 0,
        })
    }
}

/// What the reference's accumulation depends on (M7.2): the view, the sun, sky, atmosphere and
/// fog, the local lights (not which shadow views they got), the materials, the TLAS (its
/// instances and builds) and the settings (not the sample counts).
fn reference_key(
    frame: &SceneFrame,
    lights: &[GpuLight],
    settings: &SceneReference,
    materials_version: u64,
    rt: crate::rt_scene::RtStats,
) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut floats = |values: &[f32]| values.iter().for_each(|v| h.write_u32(v.to_bits()));
    for row in &frame.view_projection {
        floats(row);
    }
    for v in [
        &frame.viewport,
        &frame.background,
        &frame.sun_illuminance,
        &frame.sky,
        &frame.soft,
        &frame.atmosphere_rayleigh,
        &frame.atmosphere_mie,
        &frame.atmosphere_ozone,
        &frame.atmosphere_planet,
        &frame.atmosphere_ground,
        &frame.atmosphere_camera,
        &frame.atmosphere_sun,
        &frame.fog,
        &frame.fog_albedo,
    ] {
        floats(v);
    }
    floats(&frame.sun_direction[..3]);
    h.write_u32(frame.atmosphere[1]);
    for light in lights {
        let light = GpuLight {
            shadow: 0,
            ..*light
        };
        h.write(bytes_of(std::slice::from_ref(&light)));
    }
    for v in [
        settings.max_depth,
        settings.roulette_depth,
        settings.seed,
        u32::from(settings.pixel_center),
        frame.rt[1],
    ] {
        h.write_u32(v);
    }
    h.write_u64(materials_version);
    h.write_u64(rt.tlas_builds);
    h.finish()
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
            (std::mem::offset_of!(DrawParams, draw) / 4) as u32,
            "fe.scene.draw_signature",
        )?;
        let ring = UploadRing::new(device, RING_BYTES, "fe.scene.upload")?;
        let gi_cascades_srv = device.create_buffer_srv(
            ring.buffer(),
            BufferView::Structured {
                stride: GpuGiCascade::SIZE as u32,
            },
        )?;
        let lights_srv = device.create_buffer_srv(
            ring.buffer(),
            BufferView::Structured {
                stride: GpuLight::SIZE as u32,
            },
        )?;
        let debug_lines_srv = device.create_buffer_srv(
            ring.buffer(),
            BufferView::Structured {
                stride: GpuDebugLine::SIZE as u32,
            },
        )?;
        let views_srv = device.create_buffer_srv(
            ring.buffer(),
            BufferView::Structured {
                stride: GpuShadowView::SIZE as u32,
            },
        )?;
        let dfg_bytes: Vec<u8> = crate::lighting::dfg_table()
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let dfg = upload_static(device, &dfg_bytes, "fe.scene.dfg")?;
        let dfg_srv = device.create_buffer_srv(&dfg, BufferView::Structured { stride: 16 })?;
        let words_srv =
            device.create_buffer_srv(ring.buffer(), BufferView::Structured { stride: 4 })?;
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
            software_raster: DEFAULT_SOFTWARE_RASTER,
            debug_view: DebugView::Off,
            cluster_readback: None,
            occlusion: true,
            hzb: None,
            prev_view_projection: None,
            format,
            signature,
            geometry: Geometry::default(),
            textures: Vec::new(),
            material_table: MaterialTable::default(),
            sampler: device.create_sampler(Filter::Anisotropic, AddressMode::Wrap)?,
            instances: None,
            instances_state: BufferAccess::None,
            capacity: 0,
            ring,
            updates_srv,
            words_srv,
            lights_srv,
            debug_lines_srv,
            views_srv,
            dfg,
            dfg_srv,
            energy_compensation: true,
            clusters: None,
            shadow_pipelines: None,
            shadows: true,
            shadow_pool: DEFAULT_SHADOW_POOL,
            shadow_pool_set: None,
            shadow_cache: None,
            shadow_caching: true,
            shadow_views: crate::shadow_views::ShadowViews::new(),
            soft_shadows: true,
            contact_shadows: true,
            frame_index: 0,
            stream_settled: true,
            stream_installed: false,
            scratch: Vec::new(),
            draw_table: Vec::new(),
            draws_gpu: GpuTable::default(),
            materials_gpu: GpuTable::default(),
            vtex: crate::vtex::VirtualTextures::default(),
            vt_records_gpu: GpuTable::default(),
            vt_pages_gpu: GpuTable::default(),
            table_uploads: 0,
            table_upload_bytes: 0,
            stats: (0..frames_in_flight.max(1))
                .map(|_| Ok((stats_buffer(device, 1)?, false)))
                .collect::<Result<Vec<_>>>()?,
            visible: 0,
            page_pool: DEFAULT_PAGE_POOL,
            page_ring: UploadRing::new(device, PAGE_RING_BYTES, "fe.scene.vgeo_page_upload")?,
            page_copies: Vec::new(),
            page_table_gpu: GpuTable::default(),
            group_resident_gpu: GpuTable::default(),
            page_stamps_state: BufferAccess::None,
            stream_frame: 0,
            request_readback: (0..frames_in_flight.max(1))
                .map(|_| {
                    let size = u64::from(PAGE_REQUESTS + 1) * 4;
                    Ok((
                        device.create_buffer(
                            size,
                            MemoryKind::Readback,
                            "fe.scene.page_requests",
                        )?,
                        None,
                    ))
                })
                .collect::<Result<Vec<_>>>()?,
            vt_stamps: None,
            vt_stamps_state: BufferAccess::None,
            vt_frame: 0,
            vt_zero: {
                let mut zero = device.create_buffer(16, MemoryKind::Upload, "fe.scene.vt_zero")?;
                zero.upload_mut().fill(0);
                zero
            },
            vt_readback: (0..frames_in_flight.max(1))
                .map(|_| {
                    let size = u64::from(crate::vtex::VT_REQUESTS + 1) * 4;
                    Ok((
                        device.create_buffer(size, MemoryKind::Readback, "fe.scene.vt_requests")?,
                        None,
                    ))
                })
                .collect::<Result<Vec<_>>>()?,
            atmosphere: None,
            tonemapper: crate::exposure::Tonemapper::None,
            exposure_readback: (0..frames_in_flight.max(1))
                .map(|_| {
                    Ok((
                        device.create_buffer(
                            u64::from(crate::exposure::HISTOGRAM_BINS) * 8,
                            MemoryKind::Readback,
                            "fe.scene.exposure_histogram",
                        )?,
                        false,
                    ))
                })
                .collect::<Result<Vec<_>>>()?,
            adapted_exposure: None,
            stability: false,
            stability_readback: (0..frames_in_flight.max(1))
                .map(|_| StabilityReadback::default())
                .collect(),
            stability_samples: Vec::new(),
            select: None,
            compose: None,
            debug_lines: None,
            pick_requests: Vec::new(),
            pick_readback: Vec::new(),
            picked: Vec::new(),
            exposure: crate::lighting::default_exposure(),
            taa_enabled: false,
            render_scale: 1.0,
            taa: None,
            motion: None,
            shading_bins: None,
            force_shading_bins: false,
            display: crate::exposure::DisplayOutput::default(),
            ray_tracing: false,
            rt: crate::rt_scene::RtScene::new(device, frames_in_flight)?,
            rt_light_budget: DEFAULT_RT_LIGHT_BUDGET,
            reference_settings: SceneReference::default(),
            reference: None,
            gi_settings: None,
            gi: None,
            cache_settings: None,
            cache: None,
            screen_settings: None,
            screen: None,
            gi_state: crate::gi::GiState::default(),
            gi_sampler: device.create_sampler(Filter::Linear, AddressMode::Clamp)?,
            gi_updates: 0,
            gi_held: false,
            gi_cascades_srv,
            gi_gather: None,
            distant_light: None,
            gtao_settings: None,
            gtao: None,
            reflection_settings: None,
            reflections: None,
            fog_settings: None,
            fog: None,
        })
    }

    /// The display output the resolve pass maps to (set by the presenter, M6.8).
    pub fn set_display(&mut self, display: crate::exposure::DisplayOutput) {
        self.display = display;
    }

    /// Temporal antialiasing (off by default; both scene paths since M6.12): jittered frames
    /// accumulated through motion vectors.
    pub fn set_taa(&mut self, enabled: bool) {
        self.taa_enabled = enabled;
    }

    /// With TAA, the scene renders at this fraction of the output size (0.5 to 1; 1 by default)
    /// and TAA upscales it.
    pub fn set_render_scale(&mut self, scale: f32) {
        self.render_scale = scale.clamp(0.5, 1.0);
    }

    /// The last prepared frame's TAA jitter in render pixels (x right, y down; zero without
    /// TAA): the scene shows the point at `pixel centre − jitter`.
    pub fn taa_jitter(&self) -> [f32; 2] {
        self.taa.as_ref().map_or([0.0; 2], |t| t.jitter)
    }

    /// The size the scene renders at for an output of `output` pixels.
    pub fn render_size(&self, output: (u32, u32)) -> (u32, u32) {
        if self.taa_enabled && self.render_scale < 1.0 {
            (
                ((output.0 as f32 * self.render_scale).round() as u32).max(1),
                ((output.1 as f32 * self.render_scale).round() as u32).max(1),
            )
        } else {
            output
        }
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

    /// Software raster in the visibility path: clusters at most `pixels` wide and high on screen
    /// (up to [`MAX_SOFTWARE_RASTER`]) are rasterized in compute, the rest by mesh shaders; 0
    /// turns it off. [`DEFAULT_SOFTWARE_RASTER`] by default.
    pub fn set_software_raster(&mut self, pixels: f32) {
        self.software_raster = pixels.clamp(0.0, MAX_SOFTWARE_RASTER);
    }

    /// Adds virtual shadow maps for the sun (`Engine/Shaders/Shadows`), or rebuilds them from a
    /// reloaded library; `Ok(false)` if unchanged. Shadows draw in the visibility path.
    pub fn enable_shadows(&mut self, device: &Device, library: &ShaderLibrary) -> Result<bool> {
        if self
            .shadow_pipelines
            .as_ref()
            .is_some_and(|p| p.digest == library.digest)
        {
            return Ok(false);
        }
        self.shadow_pipelines = Some(ShadowPipelines::build(device, library)?);
        Ok(true)
    }

    /// Adds debug lines (`Engine/Shaders/Debug`): [`Scene::debug`] is drawn over the frame.
    /// Rebuilds them from a reloaded library; `Ok(false)` if unchanged.
    pub fn enable_debug_lines(&mut self, device: &Device, library: &ShaderLibrary) -> Result<bool> {
        if self
            .debug_lines
            .as_ref()
            .is_some_and(|p| p.digest == library.digest)
        {
            return Ok(false);
        }
        self.debug_lines = Some(DebugPipelines::build(device, library, self.format)?);
        Ok(true)
    }

    /// Adds tools' selection (`Engine/Shaders/Select`): [`SceneRenderer::request_pick`] and the
    /// outline of instances marked selected or hovered ([`Scene::set_selected`],
    /// [`Scene::set_hovered`]), in the visibility path.
    /// Rebuilds it from a reloaded library; `Ok(false)` if unchanged.
    pub fn enable_selection(&mut self, device: &Device, library: &ShaderLibrary) -> Result<bool> {
        if self
            .select
            .as_ref()
            .is_some_and(|p| p.digest == library.digest)
        {
            return Ok(false);
        }
        self.select = Some(SelectPipelines::build(device, library, self.format)?);
        if self.pick_readback.is_empty() {
            self.pick_readback = (0..self.exposure_readback.len())
                .map(|_| {
                    Ok((
                        device.create_buffer(
                            MAX_PICKS as u64 * 8,
                            MemoryKind::Readback,
                            "fe.scene.pick",
                        )?,
                        Vec::new(),
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
        }
        Ok(true)
    }

    /// Asks what is at `pixel` (output pixels, from the top left) in the next frame drawn; the
    /// answer, with `tag`, comes from [`SceneRenderer::take_picks`] once that frame's slot comes
    /// around again. A frame answers up to [`MAX_PICKS`]; the rest wait. Without selection
    /// enabled, or outside the visibility path, nothing is found (answered at once).
    pub fn request_pick(&mut self, pixel: (u32, u32), tag: u32) {
        if self.select.is_some() && self.path == ScenePath::Visibility {
            self.pick_requests.push((pixel, tag));
        } else {
            self.picked.push(Picked {
                tag,
                key: None,
                depth: 0.0,
            });
        }
    }

    /// The answers that came in since the last call, in the order asked.
    pub fn take_picks(&mut self) -> Vec<Picked> {
        std::mem::take(&mut self.picked)
    }

    /// Whether a pick was asked for and not answered yet.
    pub fn pick_pending(&self) -> bool {
        !self.pick_requests.is_empty() || self.pick_readback.iter().any(|r| !r.1.is_empty())
    }

    /// The pick frame slot `slot` read back, now that its frame finished.
    fn read_pick(&mut self, scene: &Scene, slot: usize) {
        let Some(readback) = self
            .pick_readback
            .get_mut(slot % self.exposure_readback.len())
        else {
            return;
        };
        let tags = std::mem::take(&mut readback.1);
        if tags.is_empty() {
            return;
        }
        let bytes = readback.0.readback();
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().expect("4"));
        for (i, tag) in tags.into_iter().enumerate() {
            let (instance, depth) = (word(i * 2), word(i * 2 + 1));
            self.picked.push(Picked {
                tag,
                key: (instance != u32::MAX)
                    .then(|| scene.key_at(instance))
                    .flatten(),
                depth: f32::from_bits(depth),
            });
        }
    }

    /// Sun shadows (on by default, once [`SceneRenderer::enable_shadows`] added them).
    pub fn set_shadows(&mut self, enabled: bool) {
        self.shadows = enabled;
    }

    /// Shadow page caching (on by default): pages keep their contents across frames and only
    /// new or invalidated ones render. Off renders every page needed every frame.
    pub fn set_shadow_cache(&mut self, enabled: bool) {
        self.shadow_caching = enabled;
    }

    /// Soft shadows (on by default): penumbrae from the sun's angular size and local lights'
    /// radii. Off: hard shadows whatever the light sizes.
    pub fn set_soft_shadows(&mut self, enabled: bool) {
        self.soft_shadows = enabled;
    }

    /// Screen-space contact shadows (on by default, visibility path): a short ray march through
    /// the depth towards the sun and shadowed local lights, for detail below a shadow texel.
    pub fn set_contact_shadows(&mut self, enabled: bool) {
        self.contact_shadows = enabled;
    }

    /// Physical pages of the shadow atlas (128 × 128 texels of depth each, 64 KiB); by default
    /// sized for the render size ([`auto_shadow_pool`]). A pool too small for a frame drops its
    /// finest pages first (shadows blur rather than break).
    pub fn set_shadow_pool(&mut self, pages: u32) {
        self.shadow_pool_set = Some(pages.clamp(16, 8192));
    }

    /// Multiple-scattering energy compensation in shading (on by default).
    /// The resolve pass's tone curve ([`Tonemapper::None`](crate::exposure::Tonemapper) by
    /// default; debug views always skip it).
    pub fn set_tonemapper(&mut self, tonemapper: crate::exposure::Tonemapper) {
        self.tonemapper = tonemapper;
    }

    /// The exposure multiplier the last prepared frame used (the scene's, or auto exposure's).
    pub fn exposure(&self) -> f32 {
        self.exposure
    }

    /// Measures the temporal instability metric each frame (GI v2 step 0,
    /// `docs/research/gi-v2-design.md`): how much the picture changes by itself, each frame
    /// against the previous one reprojected through the motion vectors. Needs TAA (its velocity
    /// and history); frames without them are not measured. Off by default.
    pub fn set_stability_metric(&mut self, on: bool) {
        self.stability = on;
        if !on {
            self.stability_samples.clear();
        }
    }

    /// The frames measured since the last call, oldest first (they arrive a few frames late,
    /// when their frame slot comes around again).
    pub fn take_stability(&mut self) -> Vec<StabilitySample> {
        std::mem::take(&mut self.stability_samples)
    }

    /// The number of the frame last prepared (wraps); [`StabilitySample::frame`] names frames
    /// by it.
    pub fn frame_index(&self) -> u32 {
        self.frame_index
    }

    /// Frame slot `slot`'s instability sums, read back now that its frame finished; and its
    /// readback made big enough for an output of `output` pixels.
    fn read_stability(&mut self, device: &Device, output: (u32, u32), slot: usize) -> Result<()> {
        let count = self.stability_readback.len();
        let readback = &mut self.stability_readback[slot % count];
        if let (Some(frame), Some(buffer)) = (readback.frame.take(), readback.buffer.as_ref()) {
            let bytes = buffer.readback();
            let (mut change, mut measured) = (0.0f64, 0.0f64);
            for group in bytes
                .as_chunks::<16>()
                .0
                .iter()
                .take(readback.groups as usize)
            {
                change += f64::from(f32::from_le_bytes([group[0], group[1], group[2], group[3]]));
                measured += f64::from(f32::from_le_bytes([group[4], group[5], group[6], group[7]]));
            }
            if measured > 0.0 {
                self.stability_samples.push(StabilitySample {
                    frame,
                    change: change / measured * 255.0,
                    measured: measured / readback.pixels.max(1) as f64,
                });
            }
        }
        if self.stability {
            let groups = output.0.div_ceil(STABILITY_GROUP) * output.1.div_ceil(STABILITY_GROUP);
            let bytes = u64::from(groups) * 16;
            if readback.buffer.as_ref().is_none_or(|b| b.size() < bytes) {
                readback.buffer = Some(device.create_buffer(
                    bytes,
                    MemoryKind::Readback,
                    "fe.scene.stability",
                )?);
            }
        }
        Ok(())
    }

    /// The frame's exposure: the scene's, or with auto exposure, adapted towards what frame slot
    /// `slot`'s histogram (written a few frames ago) asks for.
    fn update_exposure(&mut self, scene: &Scene, slot: usize) -> bool {
        let auto = scene
            .auto_exposure
            .filter(crate::exposure::AutoExposure::is_valid);
        let readback = slot % self.exposure_readback.len();
        let measured = std::mem::take(&mut self.exposure_readback[readback].1);
        let Some(auto) = auto else {
            self.adapted_exposure = None;
            self.exposure = scene.exposure.max(0.0);
            return false;
        };
        if measured {
            let bytes = self.exposure_readback[readback].0.readback();
            let words: Vec<u32> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|w| u32::from_le_bytes(*w))
                .collect();
            // Luminance: the shader divides by the exposure each frame was written with.
            let bins = crate::exposure::HISTOGRAM_BINS as usize;
            if let Some(average) = auto.average_luminance(&words[..bins], &words[bins..2 * bins]) {
                let target = auto.target(average);
                self.adapted_exposure = Some(match self.adapted_exposure {
                    Some(current) => auto.adapt(current, target),
                    // The first measurement is taken as it is.
                    None => target,
                });
            }
        }
        self.exposure = self
            .adapted_exposure
            .unwrap_or_else(|| scene.exposure.max(0.0));
        fe_core::stat_set!(
            "render.exposure_ev100_x100",
            (crate::exposure::ev100_from_exposure(self.exposure) * 100.0) as i64
        );
        true
    }

    pub fn set_energy_compensation(&mut self, enabled: bool) {
        self.energy_compensation = enabled;
    }

    pub fn set_debug_view(&mut self, view: DebugView) {
        self.debug_view = view;
    }

    /// Ray tracing the scene (M7.1, off by default): a BLAS per mesh and a TLAS of the instances
    /// near the camera, updated every frame (`DebugView::RayTraced` turns it on too).
    pub fn set_ray_tracing(&mut self, enabled: bool) {
        self.ray_tracing = enabled;
    }

    /// The BLAS memory budget in bytes ([`crate::rt_scene::DEFAULT_BLAS_BUDGET`] by default).
    pub fn set_rt_blas_budget(&mut self, bytes: u64) {
        self.rt.set_blas_budget(bytes);
    }

    /// The TLAS instance budget ([`crate::rt_scene::DEFAULT_INSTANCE_BUDGET`] by default).
    pub fn set_rt_instance_budget(&mut self, instances: u32) {
        self.rt.set_instance_budget(instances);
    }

    /// Ray tracing statistics (M7.1).
    pub fn rt_stats(&self) -> crate::rt_scene::RtStats {
        self.rt.stats()
    }

    /// Hit shading's local light budget (M7.2; [`DEFAULT_RT_LIGHT_BUDGET`], at most
    /// [`MAX_RT_LIGHT_BUDGET`]): shadow rays for the strongest shadowed lights at a hit, and one
    /// more for a light picked from the rest in proportion to its light.
    pub fn set_rt_light_budget(&mut self, lights: u32) {
        self.rt_light_budget = lights.min(MAX_RT_LIGHT_BUDGET);
    }

    /// The reference path tracer's settings (M7.2, [`DebugView::Reference`]); a change starts
    /// the accumulation over.
    pub fn set_scene_reference(&mut self, settings: SceneReference) {
        self.reference_settings = settings;
    }

    /// Samples per pixel the reference has accumulated (M7.2; 0 outside its view).
    pub fn reference_samples(&self) -> u32 {
        match &self.reference {
            Some(r) if self.debug_view == DebugView::Reference => r.samples,
            _ => 0,
        }
    }

    /// Probe GI (M7.3, [`crate::gi`]): its settings, or `None` to turn it off (the default).
    /// New settings start the probes over. Turns ray tracing on.
    pub fn set_gi(&mut self, settings: Option<crate::gi::GiSettings>) {
        let settings = settings.map(crate::gi::GiSettings::validated);
        if settings != self.gi_settings {
            self.gi_settings = settings;
            self.gi_state = crate::gi::GiState::default();
        }
    }

    /// The world radiance cache (GI v2 step 1, [`crate::radiance_cache`]): its settings, or
    /// `None` to turn it off (the default). On, it lights shading in place of probe GI (whose
    /// settings are kept for when it goes off). New settings start it over. Turns ray tracing
    /// on.
    pub fn set_radiance_cache(&mut self, settings: Option<crate::radiance_cache::CacheSettings>) {
        self.cache_settings = settings.map(crate::radiance_cache::CacheSettings::validated);
    }

    /// The world radiance cache's settings, if on.
    pub fn radiance_cache(&self) -> Option<crate::radiance_cache::CacheSettings> {
        self.cache_settings
    }

    /// The screen probes (GI v2 step 2, [`crate::screen_probes`]): their settings, or `None` to
    /// turn them off (the default). They light the visibility path's gather on top of the world
    /// radiance cache, so they need it on ([`Self::set_radiance_cache`]); without it, or on the
    /// forward path, they wait.
    pub fn set_screen_probes(
        &mut self,
        settings: Option<crate::screen_probes::ScreenProbeSettings>,
    ) {
        self.screen_settings = settings.map(crate::screen_probes::ScreenProbeSettings::validated);
    }

    /// The screen probes' settings, if on.
    pub fn screen_probes(&self) -> Option<crate::screen_probes::ScreenProbeSettings> {
        self.screen_settings
    }

    /// Holds the probes' light as it is (`true`) rather than update it every frame: a still
    /// view with nothing changing shows the same light each frame instead of the updates'
    /// noise (the editor's viewports, redrawn for an outline). The probes still update while
    /// they have had no update yet, when the camera takes their grid elsewhere and when the
    /// distant light jumps; the caller lets go when anything else changes.
    pub fn hold_gi(&mut self, hold: bool) {
        self.gi_held = hold;
    }

    /// Ground-truth ambient occlusion (M7.6, [`crate::gtao`]; the visibility path): its
    /// settings, or `None` to turn it off (the default). It occludes the ambient light, the sky's
    /// or the probes'.
    pub fn set_gtao(&mut self, settings: Option<crate::gtao::GtaoSettings>) {
        self.gtao_settings = settings.map(crate::gtao::GtaoSettings::validated);
    }

    /// GTAO's settings, if on.
    pub fn gtao(&self) -> Option<crate::gtao::GtaoSettings> {
        self.gtao_settings
    }

    /// RT reflections (M7.7, [`crate::reflections`]; the visibility path, without debug
    /// views): their settings, or `None` to turn them off (the default). Turns ray tracing on.
    pub fn set_reflections(&mut self, settings: Option<crate::reflections::ReflectionSettings>) {
        let settings = settings.map(crate::reflections::ReflectionSettings::validated);
        if settings != self.reflection_settings {
            self.reflection_settings = settings;
            if let Some(r) = self.reflections.as_mut() {
                r.valid = false;
            }
        }
    }

    /// RT reflections' settings, if on.
    pub fn reflections(&self) -> Option<crate::reflections::ReflectionSettings> {
        self.reflection_settings
    }

    /// Volumetric fog (M7.8, [`crate::fog`]; the visibility path without debug views, for a
    /// scene with height fog): its settings, or `None` for the analytic height fog alone (the
    /// default).
    pub fn set_volumetric_fog(&mut self, settings: Option<crate::fog::VolumetricFogSettings>) {
        let settings = settings.map(crate::fog::VolumetricFogSettings::validated);
        if settings != self.fog_settings {
            self.fog_settings = settings;
            if let Some(f) = self.fog.as_mut() {
                f.valid = false;
            }
        }
    }

    /// Volumetric fog's settings, if on.
    pub fn volumetric_fog(&self) -> Option<crate::fog::VolumetricFogSettings> {
        self.fog_settings
    }

    /// Probe GI's settings this frame: the set ones, or the defaults under the GI debug view.
    fn gi_active(&self) -> Option<crate::gi::GiSettings> {
        if self.cache_settings.is_some() {
            return None;
        }
        self.gi_settings
            .or_else(|| (self.debug_view == DebugView::Gi).then(crate::gi::GiSettings::default))
    }

    /// Updates of the probes since they last started over (M7.3; 0 with probe GI off).
    pub fn gi_updates(&self) -> u32 {
        if self.gi_active().is_some() {
            self.gi_state.updates
        } else {
            0
        }
    }

    fn ray_tracing_on(&self) -> bool {
        self.ray_tracing
            || self.debug_view.ray_traced()
            || self.gi_active().is_some()
            || self.cache_settings.is_some()
            || self.reflection_settings.is_some()
    }

    /// The GPU page pool budget for streamed virtual geometry pages, in bytes
    /// ([`DEFAULT_PAGE_POOL`] by default). Changing it starts streaming over.
    pub fn set_page_pool(&mut self, bytes: u64) {
        self.page_pool = bytes;
    }

    /// Virtual geometry streaming counters (as of the last prepared frame).
    pub fn streaming(&self) -> crate::vgeo_stream::StreamStats {
        self.geometry.stream.stats()
    }

    /// The scene's virtual textures (M5).
    pub fn virtual_textures(&self) -> &crate::vtex::VirtualTextures {
        &self.vtex
    }

    /// The physical cache budget of each virtual texture format, in bytes (atlases made after
    /// the call; set it before content loads).
    pub fn set_vt_cache(&mut self, bytes: u64) {
        self.vtex.set_cache_per_format(bytes);
    }

    /// The physical cache budget of each composed layer's atlas, in bytes (atlases made after
    /// the call).
    pub fn set_compose_cache(&mut self, bytes: u64) {
        self.vtex.set_compose_cache_per_layer(bytes);
    }

    /// Adds the compose kernel (`Engine/Shaders/Compose`), which composes the tiles of
    /// composed stacks ([`Scene::add_composed_stack`]; without it they draw nothing), or
    /// rebuilds it from a reloaded library; `Ok(false)` if unchanged.
    pub fn enable_compose(&mut self, device: &Device, library: &ShaderLibrary) -> Result<bool> {
        if self
            .compose
            .as_ref()
            .is_some_and(|(_, digest)| *digest == library.digest)
        {
            return Ok(false);
        }
        let pipeline = device.create_compute_pipeline(
            &format!("{COMPOSE_LIBRARY}:compose"),
            entry(library, "compose", ShaderStage::Compute)?,
        )?;
        self.compose = Some((pipeline, library.digest));
        Ok(true)
    }

    /// Tests: shade the visibility path in bins (D-031) even when every material is on the
    /// standard program, which otherwise shades every pixel in one dispatch.
    pub fn set_force_shading_bins(&mut self, on: bool) {
        self.force_shading_bins = on;
    }

    /// Two-pass HZB occlusion culling in the visibility path (on by default).
    pub fn set_occlusion(&mut self, enabled: bool) {
        self.occlusion = enabled;
        if !enabled {
            self.hzb = None;
        }
    }

    /// Tests: how many of frame slot `slot`'s visible clusters the first pass drew (the rest
    /// became visible in the second).
    pub fn first_pass_clusters(&self, slot: usize) -> u32 {
        let ranges = self.cluster_ranges(slot);
        ranges[1] + ranges[3]
    }

    /// Tests: frame slot `slot`'s visible clusters per rasterizer: `(hardware, software)`.
    pub fn raster_split(&self, slot: usize) -> (u32, u32) {
        let ranges = self.cluster_ranges(slot);
        (ranges[0], ranges[2])
    }

    /// The cluster list ranges of a readback: hardware end and pass-2 start, software end and
    /// pass-2 start.
    fn cluster_ranges(&self, slot: usize) -> [u32; 4] {
        let Some(buffers) = &self.cluster_readback else {
            return [0; 4];
        };
        let bytes = buffers[slot % buffers.len()].readback();
        std::array::from_fn(|k| {
            u32::from_le_bytes(bytes[k * 4..k * 4 + 4].try_into().expect("4 bytes"))
        })
    }

    /// Tests: copy the visible cluster list of every frame to a readback (see
    /// [`SceneRenderer::visible_clusters`]), up to `max_clusters` per rasterizer.
    pub fn capture_clusters(&mut self, device: &Device, max_clusters: u32) -> Result<()> {
        let size = 16 + 2 * u64::from(max_clusters.max(1)) * VisCluster::SIZE as u64;
        self.cluster_readback = Some(
            (0..self.stats.len())
                .map(|_| device.create_buffer(size, MemoryKind::Readback, "fe.scene.clusters"))
                .collect::<Result<_>>()?,
        );
        Ok(())
    }

    /// Tests: frame slot `slot`'s visible clusters (after the GPU finished it), as
    /// `(instance slot, chunk or virtual cluster with VGEO_CLUSTER)`: the hardware rasterizer's,
    /// then the software one's.
    pub fn visible_clusters(&self, slot: usize) -> Vec<VisCluster> {
        let Some(buffers) = &self.cluster_readback else {
            return Vec::new();
        };
        let bytes = buffers[slot % buffers.len()].readback();
        let ranges = self.cluster_ranges(slot);
        let room = (bytes.len() - 16) / 2 / VisCluster::SIZE;
        let region = |start: usize, count: u32| {
            (0..(count as usize).min(room)).map(move |i| {
                let at = start + i * VisCluster::SIZE;
                let word =
                    |k: usize| u32::from_le_bytes(bytes[at + k..at + k + 4].try_into().expect("4"));
                VisCluster {
                    instance: word(0),
                    chunk: word(4),
                }
            })
        };
        region(16, ranges[0])
            .chain(region(16 + room * VisCluster::SIZE, ranges[2]))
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

    /// Bytes of the draw and material table uploads so far (only the changed span of a table
    /// that kept its size is uploaded).
    pub fn table_upload_bytes(&self) -> u64 {
        self.table_upload_bytes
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
        output: (u32, u32),
        slot: usize,
    ) -> Result<SceneFrameData> {
        fe_core::profile_scope!("scene prepare");
        // Everything renders at the render size; TAA resolves to the output size.
        let size = self.render_size(output);
        let draws_before = self.geometry.draws.len();
        let pool_slots = (self.page_pool / PAGE_SIZE as u64).min(u64::from(u32::MAX)) as u32;
        self.geometry
            .add(device, scene.take_new_meshes(), pool_slots)?;
        if self.geometry.page_buffer.is_some()
            && self.geometry.stream.slots() != pool_slots.min(self.geometry.stream.streamed_pages())
        {
            self.geometry.resize_pool(device, pool_slots)?;
        }
        // Streaming runs with the visibility path only (the forward path draws proxies): its
        // uploads and tables are consumed by that path's passes.
        let streaming = self.path == ScenePath::Visibility;
        self.stream_settled = true;
        self.stream_installed = false;
        if streaming {
            self.stream_pages(device, slot)?;
        }
        for data in scene.take_new_textures() {
            let data = match data {
                NewTexture::Cooked(data) => data,
                NewTexture::Composed { stack, layer, size } => {
                    let index = self.vtex.add_composed(device, stack, layer, size)?;
                    self.textures.push(GpuTexture {
                        shader_index: VT_TEXTURE_FLAG | index,
                        resource: None,
                        roughness: None,
                        size: (size, size),
                    });
                    continue;
                }
            };
            let uploaded = upload_texture(device, &data.asset)?;
            let texture = if data.asset.virtual_texture.is_some() {
                // The upload is the mip tail; the virtual texture keeps it.
                let index = self.vtex.add(
                    device,
                    &data.asset,
                    data.tiles.as_ref(),
                    data.stack,
                    uploaded.texture,
                    uploaded.srv,
                )?;
                GpuTexture {
                    shader_index: VT_TEXTURE_FLAG | index,
                    resource: None,
                    roughness: None,
                    size: (data.asset.width, data.asset.height),
                }
            } else {
                GpuTexture {
                    shader_index: uploaded.srv.index(),
                    resource: Some(uploaded),
                    roughness: upload_roughness(device, &data.asset)?,
                    size: (data.asset.width, data.asset.height),
                }
            };
            self.textures.push(texture);
        }
        // A feedback stamp per tile of every virtual texture (made again, zeroed, when textures
        // add tiles; zero is never a frame number).
        let tiles = self.vtex.tile_total().max(1);
        if self.vt_stamps.as_ref().is_none_or(|(_, n)| *n < tiles) {
            let buffer = upload_static(
                device,
                &vec![0u8; tiles as usize * 4],
                "fe.scene.vt_tile_stamps",
            )?;
            self.vt_stamps = Some((buffer, tiles));
            self.vt_stamps_state = BufferAccess::None;
        }
        self.vt_frame = self.vt_frame.wrapping_add(1).max(1);
        self.read_vt_feedback(slot);
        for (key, program) in scene.take_compose_programs() {
            // Program slots name regular textures (the kernel loads them).
            let textures: Option<Vec<u32>> = program
                .textures
                .iter()
                .map(|&(id, read)| {
                    let flags = match read {
                        fe_asset::material::ComposeRead::Rgba => 0,
                        fe_asset::material::ComposeRead::Gray => crate::types::MAT_TEXTURE_GRAY,
                        fe_asset::material::ComposeRead::NormalMap => {
                            crate::types::MAT_TEXTURE_NORMAL_MAP
                        }
                    };
                    self.textures
                        .get(id.0 as usize)
                        .map(|t| t.shader_index)
                        .filter(|index| index & VT_TEXTURE_FLAG == 0)
                        .map(|index| index | flags)
                })
                .collect();
            let result = match textures {
                Some(textures) => {
                    self.vtex
                        .set_compose_program(device, key, &program.words, &textures)
                }
                None => Err(invalid(format!(
                    "composed stack {key}: a program texture is unknown or virtual"
                ))),
            };
            if let Err(e) = result {
                tracing::error!("composed stack {key} keeps its program: {e}");
            }
        }
        self.vtex
            .update(device, self.compose.as_ref().map(|(p, _)| p))?;
        let (materials, version) = scene.materials();
        let materials_changed = self.material_table.update(
            materials,
            scene.material_stamps(),
            scene.material_remaps(),
            version,
            &self.textures,
        );
        // Ray tracing (M7.2): submeshes of alpha-tested materials are not opaque in their BLAS;
        // a mesh whose flags change builds its BLAS again.
        if materials_changed || self.geometry.draws.len() != draws_before {
            for (mesh, rt_mesh) in self.geometry.rt_meshes.iter_mut().enumerate() {
                let opaque: Vec<bool> = rt_mesh
                    .materials
                    .iter()
                    .map(|&m| {
                        self.material_table
                            .blocks
                            .get(m as usize)
                            .is_none_or(|m| m.alpha_cutoff <= 0.0)
                    })
                    .collect();
                if opaque != rt_mesh.opaque {
                    let decided = !rt_mesh.opaque.is_empty();
                    rt_mesh.opaque = opaque;
                    if decided {
                        self.rt.invalidate(mesh as u32);
                    }
                }
            }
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
            // Previous transforms, zeroed (frame 0 is never drawn: no motion).
            let buffer = upload_static(
                device,
                &vec![0u8; capacity as usize * GpuMotion::SIZE],
                "fe.scene.motion",
            )?;
            self.motion = Some(MotionBuffer {
                srv: device.create_buffer_srv(
                    &buffer,
                    BufferView::Structured {
                        stride: GpuMotion::SIZE as u32,
                    },
                )?,
                buffer,
                state: BufferAccess::ShaderRead,
            });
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
            // Each rasterizer's region has this much room; payloads address both.
            .min(u64::from(MAX_VISIBLE_CLUSTERS / 2)) as u32;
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
        // The material table is compared only when it changed (it can be large: a block per
        // material instance).
        let materials_copy = if materials_changed || self.materials_gpu.buffer.is_none() {
            self.materials_gpu.stage(
                device,
                &mut self.ring,
                &self.material_table.bytes,
                "fe.scene.materials",
            )?
        } else {
            None
        };
        self.table_uploads += u64::from(draws_copy.is_some()) + u64::from(materials_copy.is_some());
        self.table_upload_bytes += [draws_copy, materials_copy]
            .iter()
            .flatten()
            .map(|c| c.size)
            .sum::<u64>();
        let vt_records_copy = self.vt_records_gpu.stage(
            device,
            &mut self.ring,
            bytes_of(&self.vtex.records()),
            "fe.scene.vt_records",
        )?;
        let vt_pages_copy = self.vt_pages_gpu.stage(
            device,
            &mut self.ring,
            &u32_bytes(&self.vtex.page_table()),
            "fe.scene.vt_pages",
        )?;
        let vt_tables = [
            self.vt_records_gpu.srv(
                device,
                BufferView::Structured {
                    stride: GpuVirtualTexture::SIZE as u32,
                },
            )?,
            self.vt_pages_gpu
                .srv(device, BufferView::Structured { stride: 4 })?,
            self.vt_frame,
        ];
        let (page_table_copy, group_resident_copy) = if streaming {
            let mut page_table = self.geometry.stream.page_table(self.geometry.pool_base);
            page_table.resize(page_table.len().max(1), crate::vgeo_stream::NOT_RESIDENT);
            let mut group_resident = self.geometry.stream.group_resident().to_vec();
            group_resident.resize(group_resident.len().max(1), 0);
            (
                self.page_table_gpu.stage(
                    device,
                    &mut self.ring,
                    &u32_bytes(&page_table),
                    "fe.scene.vgeo_page_table",
                )?,
                self.group_resident_gpu.stage(
                    device,
                    &mut self.ring,
                    &u32_bytes(&group_resident),
                    "fe.scene.vgeo_group_resident",
                )?,
            )
        } else {
            (None, None)
        };

        let auto_exposure = self.update_exposure(scene, slot);
        self.read_pick(scene, slot);
        self.read_stability(device, output, slot)?;
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        // Shading bins (D-031), when materials use more than one program: room for every tile
        // in every bin. With one program, classification would cost more than it saves (it
        // reads the whole visibility buffer), so every pixel is shaded in one dispatch.
        if self.path == ScenePath::Visibility
            && (self.force_shading_bins || self.material_table.mixed_programs())
        {
            let tiles = size.0.div_ceil(8) * size.1.div_ceil(8);
            if self
                .shading_bins
                .as_ref()
                .is_none_or(|b| b.tiles_per_bin != tiles)
            {
                self.shading_bins = Some(ShadingBins::new(device, tiles)?);
            }
        } else {
            self.shading_bins = None;
        }
        // TAA (M6.8): a sub-pixel jitter of the projection each frame.
        let taa_on = self.taa_enabled && !self.debug_view.ray_traced();
        if !taa_on {
            self.taa = None;
        } else if self.taa.as_ref().is_none_or(|t| {
            t.render != size || t.output != output || t.forward != (self.path == ScenePath::Forward)
        }) {
            self.taa = Some(Taa::new(
                device,
                size,
                output,
                self.path == ScenePath::Forward,
            )?);
        }
        let (jitter, previous_jitter, history_valid, exposure_ratio) = match self.taa.as_mut() {
            Some(t) => {
                t.frames = t.frames.wrapping_add(1);
                let i = t.frames % TAA_SAMPLES + 1;
                let jitter = [halton(i, 2) - 0.5, halton(i, 3) - 0.5];
                let previous = std::mem::replace(&mut t.jitter, jitter);
                let valid = t.valid && !clear;
                let ratio = self.exposure / t.exposure.max(1e-30);
                t.exposure = self.exposure;
                t.valid = true;
                (jitter, previous, valid, ratio)
            }
            None => ([0.0; 2], [0.0; 2], false, 1.0),
        };
        let view_projection = fe_math::Mat4::from_cols(
            fe_math::Vec4::X,
            fe_math::Vec4::Y,
            fe_math::Vec4::Z,
            fe_math::Vec4::new(
                2.0 * jitter[0] / size.0 as f32,
                -2.0 * jitter[1] / size.1 as f32,
                0.0,
                1.0,
            ),
        ) * scene.camera.view_projection(aspect);
        let inverse_view_projection = view_projection.inverse();
        // The HZB: kept across frames at this size; it holds the previous frame's depth if it
        // was built last frame (occlusion on, visibility path) at the same size.
        let hzb_levels = hzb_levels(size);
        let mut hzb_offsets = [[0u32; 4]; 4];
        let mut elements = 0u32;
        for (level, (w, h)) in hzb_levels.iter().enumerate() {
            hzb_offsets[level / 4][level % 4] = elements;
            elements += w * h;
        }
        let visibility_occlusion = self.occlusion && self.path == ScenePath::Visibility;
        let hzb_previous =
            visibility_occlusion && self.hzb.as_ref().is_some_and(|h| h.size == size && h.built);
        if visibility_occlusion && self.hzb.as_ref().is_none_or(|h| h.size != size) {
            self.hzb = Some(Hzb {
                buffer: device.create_buffer(
                    u64::from(elements.max(1)) * 4,
                    MemoryKind::Gpu,
                    "fe.scene.hzb",
                )?,
                state: BufferAccess::None,
                size,
                built: false,
            });
        }
        let planes = Frustum::from_view_projection(&view_projection).to_arrays();
        if self.clusters.as_ref().is_none_or(|c| c.size != size) {
            self.clusters = Some(Clusters::new(device, size)?);
        }
        let cluster_views = self.clusters.as_ref().map_or([0; 4], |c| {
            [
                c.records_srv.index(),
                c.indices_srv.index(),
                c.tiles.0,
                c.tiles.1,
            ]
        });
        let forward =
            (scene.camera.target - scene.camera.position).normalize_or(fe_math::Vec3::NEG_Z);
        let right = forward
            .cross(scene.camera.up)
            .normalize_or(fe_math::Vec3::X);
        let up = right.cross(forward);
        let tan_y = (scene.camera.fov_y * 0.5).tan();
        let tan_x = tan_y * aspect;
        let near = scene.camera.near.max(1e-4);
        let far = scene.camera.far.max(near * 1.01);
        let sun = scene.sun.direction.normalize_or_zero();
        // The sun's illuminance outside the atmosphere (tinted), and where it lights the scene:
        // through the atmosphere from the camera (M6.7), or as it is.
        let sun_top = scene.sun.color.map(|c| c * scene.sun.illuminance.max(0.0));
        let mut sun_lux = sun_top;
        let atmosphere = scene
            .atmosphere
            .filter(crate::atmosphere::Atmosphere::is_valid);
        let fog = scene.fog.filter(|f| f.is_valid() && f.density > 0.0);
        let mut atmosphere_flags = if fog.is_some() { ATMOSPHERE_FOG } else { 0 };
        let fog = fog.unwrap_or_default();
        let mut atmosphere_tables = false;
        let mut atmosphere_camera = [0.0f32; 4];
        if let Some(a) = &atmosphere {
            let luts = match self.atmosphere.take() {
                Some(luts) => luts,
                None => AtmosphereLuts::new(device)?,
            };
            let luts = self.atmosphere.insert(luts);
            let key = a.table_key();
            atmosphere_tables = luts.key.as_ref() != Some(&key);
            luts.key = Some(key);
            atmosphere_flags |= ATMOSPHERE_ON;
            let t = a.sun_transmittance(scene.camera.position, sun);
            sun_lux = std::array::from_fn(|i| sun_top[i] * t[i]);
            let p = a.planet_position(scene.camera.position);
            atmosphere_camera = [p.x as f32, p.y as f32, p.z as f32, 1e-3];
        }
        // Whether the distant light jumped since the last frame (a cut to another time of
        // day): the probes and the fog's froxels start over rather than fade the old light out.
        let distant = crate::lighting::DistantLight {
            sun_lux,
            sun_direction: sun.to_array(),
            sky: scene.sky,
        };
        let light_jumped = self
            .distant_light
            .replace(distant)
            .is_some_and(|l| l.changed_abruptly(&distant));
        // The sun's light space: z the direction light travels.
        let shadow_path =
            self.shadows && self.shadow_pipelines.is_some() && self.path == ScenePath::Visibility;
        let sun_shadows =
            shadow_path && sun_lux.iter().any(|c| *c > 0.0) && sun != fe_math::Vec3::ZERO;
        // Local lights, and the shadow views of the shadowed lights that matter most (M6.11).
        let mut lights: Vec<GpuLight> = scene.lights.iter().map(|l| l.gpu()).collect();
        if !self.soft_shadows {
            for light in &mut lights {
                light.radius = 0.0;
            }
        }
        let mut views: Vec<GpuShadowView> = Vec::new();
        if shadow_path {
            let frustum = Frustum::from_view_projection(&view_projection);
            let assignment =
                self.shadow_views
                    .assign(&scene.lights, scene.camera.position, &frustum);
            for (gpu, first) in lights.iter_mut().zip(assignment.first) {
                gpu.shadow = first;
            }
            views = assignment.views;
        } else {
            self.shadow_views.clear();
        }
        let shadows = sun_shadows || !views.is_empty();
        let light_z = -sun;
        let reference = if light_z.y.abs() > 0.99 {
            fe_math::Vec3::X
        } else {
            fe_math::Vec3::Y
        };
        let light_x = light_z.cross(reference).normalize_or(fe_math::Vec3::X);
        let light_y = light_x.cross(light_z);
        let eye_light = [
            scene.camera.position.dot(light_x),
            scene.camera.position.dot(light_y),
            scene.camera.position.dot(light_z),
        ];
        self.shadow_pool = self
            .shadow_pool_set
            .unwrap_or_else(|| auto_shadow_pool(size));
        let atlas_rows = self.shadow_pool.div_ceil(VSM_ATLAS_ACROSS);
        self.frame_index = self.frame_index.wrapping_add(1);
        let depth_step = (eye_light[2] / VSM_DEPTH_STEP).round();
        let depth_origin = depth_step * VSM_DEPTH_STEP;
        let shadow_flags = if shadows {
            self.shadow_flags(device, light_z, depth_step as i32, clear, &mut views)?
        } else {
            0
        };
        let first_view = if views.is_empty() {
            0
        } else {
            self.ring_elements(device, bytes_of(&views), GpuShadowView::SIZE)?
        };
        let first_light = if lights.is_empty() {
            0
        } else {
            self.ring_elements(device, bytes_of(&lights), GpuLight::SIZE)?
        };
        let ray_tracing = self.ray_tracing_on();
        if ray_tracing {
            let (Some(vertices), Some(indices)) = (
                self.geometry.vertex_buffer.as_ref(),
                self.geometry.index_buffer.as_ref(),
            ) else {
                unreachable!("prepare uploads the built-in meshes before the first frame");
            };
            self.rt.prepare(
                device,
                scene,
                &self.scratch,
                &self.geometry.rt_meshes,
                vertices,
                indices,
                slot,
            )?;
        } else {
            self.rt.pause();
        }
        // Local lights for ray hits (M7.2): the lights near each point.
        let (light_grid, light_grid_first) = if ray_tracing && !lights.is_empty() {
            let grid = crate::rt_lights::light_grid(&lights, scene.camera.position);
            let bytes: Vec<u8> = grid.words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let first = self.ring_elements(device, &bytes, 4)?;
            (grid, first)
        } else {
            (crate::rt_lights::LightGrid::default(), 0)
        };
        let index_view = self.geometry.index_srv.as_ref().map_or(0, |d| d.index());
        let rt = match self.rt.tlas_view() {
            Some((view, count)) if ray_tracing => [view, count, index_view, self.rt_light_budget],
            _ => [u32::MAX, 0, index_view, self.rt_light_budget],
        };
        // Probe GI (M7.3): the probes for this frame's settings, placed around the camera (a new
        // place, or new settings, start them over). After their first update the probe rays' hits
        // read them (M7.4: a bounce more each frame).
        let gi_settings = self.gi_active();
        let gi_on = gi_settings.is_some();
        let mut gi_update = gi_on;
        let mut gi_constants = GiConstants::default();
        if let Some(settings) = gi_settings {
            let volume = match self.gi.take() {
                Some(v) if v.settings == settings => v,
                _ => {
                    self.gi_state = crate::gi::GiState::default();
                    ProbeVolume::new(device, settings)?
                }
            };
            let volume = self.gi.insert(volume);
            // The cascades around the camera (the grids scroll: the probes keep their slots).
            let origins = self.gi_state.origins.clone();
            let records: Vec<GpuGiCascade> = self
                .gi_state
                .place(scene.camera.position, &settings)
                .iter()
                .enumerate()
                .map(|(k, origin)| GpuGiCascade {
                    origin: origin.to_array(),
                    spacing: settings.cascade_spacing(k as u32),
                    first_probe: k as u32 * settings.probe_count(),
                    period: settings.period(k as u32),
                    reserved: [0; 2],
                })
                .collect();
            let (probes_srv, probes_uav) = (volume.probes_srv.index(), volume.probes_uav.index());
            let (irradiance_srv, visibility_srv) =
                (volume.irradiance_srv.index(), volume.visibility_srv.index());
            let (rays_uav, irradiance_uav, visibility_uav, history_uav) = (
                volume.rays_uav.index(),
                volume.irradiance_uav.index(),
                volume.visibility_uav.index(),
                volume.history_uav.index(),
            );
            let first_cascade =
                self.ring_elements(device, bytes_of(&records), GpuGiCascade::SIZE)?;
            gi_update = !(self.gi_held
                && self.gi_state.updates > 0
                && !light_jumped
                && origins == self.gi_state.origins);
            let rotation = crate::gi::ray_rotation(self.gi_updates);
            let row = |i: usize| {
                let r = rotation.row(i);
                [r.x, r.y, r.z, 0.0]
            };
            gi_constants = GiConstants {
                gi: [
                    irradiance_srv,
                    visibility_srv,
                    self.gi_sampler.index(),
                    GI_ON
                        | if self.debug_view == DebugView::Gi {
                            GI_DEBUG
                        } else {
                            0
                        }
                        | if light_jumped {
                            // Every probe starts over, and the rays' hits read none of the old
                            // probes' light.
                            GI_RESTART
                        } else if self.gi_state.updates > 0 {
                            GI_HISTORY
                        } else {
                            0
                        },
                ],
                // The finest cascade's spacing (the per-cascade origins are in the records).
                origin: [0.0, 0.0, 0.0, settings.spacing],
                probes: [
                    settings.probes[0],
                    settings.probes[1],
                    settings.probes[2],
                    settings.rays,
                ],
                update: [rays_uav, irradiance_uav, visibility_uav, self.gi_updates],
                params: [
                    settings.hysteresis,
                    // Misses' distance in spacings (each cascade scales it by its spacing).
                    3f32.sqrt() * 1.5,
                    crate::gi::NORMAL_BIAS,
                    crate::gi::VIEW_BIAS,
                ],
                rotation: [row(0), row(1), row(2)],
                history: [history_uav, probes_uav, 0, 0],
                cascades: [
                    self.gi_cascades_srv.index(),
                    first_cascade,
                    settings.cascades,
                    probes_srv,
                ],
            };
            if gi_update {
                self.gi_state.updates = self.gi_state.updates.saturating_add(1);
                self.gi_updates = self.gi_updates.wrapping_add(1);
            }
        } else {
            self.gi = None;
        }
        // The world radiance cache (GI v2 step 1): in place of the probes. A new table (new
        // settings) is cleared before its first use, and so is one whose light jumped.
        let mut cache_constants = CacheConstants::default();
        let mut cache_frame = None;
        if let Some(settings) = self.cache_settings {
            let table = match self.cache.take() {
                Some(t) if t.settings == settings => t,
                _ => CacheTable::new(device, settings)?,
            };
            let table = self.cache.insert(table);
            let clear = !table.cleared || light_jumped;
            table.cleared = true;
            let update = clear || !self.gi_held;
            if update {
                table.frame = table.frame.wrapping_add(1);
            }
            let rotation = crate::gi::ray_rotation(table.frame);
            let row = |i: usize| {
                let r = rotation.row(i);
                [r.x, r.y, r.z, 0.0]
            };
            gi_constants.gi = [
                0,
                0,
                0,
                GI_ON
                    | GI_CACHE
                    | GI_HISTORY
                    | if self.debug_view == DebugView::Gi {
                        GI_DEBUG
                    } else {
                        0
                    },
            ];
            gi_constants.rotation = [row(0), row(1), row(2)];
            cache_constants = CacheConstants {
                cache: [
                    table.keys_uav.index(),
                    table.entries_uav.index(),
                    table.list_uav.index(),
                    table.claims_uav.index(),
                ],
                grid: [settings.cell, settings.near, 0.0, 0.0],
                table: [settings.slots() - 1, table.frame, settings.update_budget, 0],
                work: [
                    settings.warm_rays,
                    settings.max_updates,
                    settings.stale_frames,
                    table.results_uav.index(),
                ],
            };
            cache_frame = Some(CacheFrame {
                clear,
                update,
                slots: settings.slots(),
                update_budget: settings.update_budget,
                warm_rays: settings.warm_rays,
            });
        } else {
            self.cache = None;
        }
        // The screen probes (GI v2 step 2): on top of the cache, on the visibility path. Held,
        // they keep the last traced frame's probes (once there is one) for the gather.
        let mut screen_constants = ScreenConstants::default();
        let mut screen_frame = None;
        match self.screen_settings {
            Some(settings) if cache_frame.is_some() && self.path == ScenePath::Visibility => {
                let tiles = crate::screen_probes::tiles(size);
                let buffers = match self.screen.take() {
                    Some(b) if b.tiles == tiles => b,
                    _ => ScreenProbeBuffers::new(device, tiles)?,
                };
                let b = self.screen.insert(buffers);
                let trace = !self.gi_held || !b.traced;
                let history = trace && b.traced && !light_jumped;
                if trace {
                    b.current ^= 1;
                    b.frame = b.frame.wrapping_add(1);
                    b.traced = true;
                }
                let (c, o) = (b.current, 1 - b.current);
                let flags = SCREEN_PROBES_ON
                    | if history { SCREEN_PROBES_HISTORY } else { 0 }
                    | (b.frame << 8);
                screen_constants = ScreenConstants {
                    screen: [
                        b.probes_uav[c].index(),
                        b.probes_uav[o].index(),
                        b.cells_uav[c].index(),
                        b.cells_uav[o].index(),
                    ],
                    grid: [tiles.0, tiles.1, b.irradiance_uav.index(), flags],
                    directions: [
                        b.directions_uav[c].index(),
                        b.directions_uav[o].index(),
                        0,
                        0,
                    ],
                    params: [
                        settings.cell_factor(scene.camera.fov_y, size.1),
                        settings.max_history as f32,
                        settings.prior,
                        0.0,
                    ],
                };
                screen_frame = Some(ScreenFrame {
                    tiles,
                    trace,
                    current: c,
                });
            }
            _ => self.screen = None,
        }
        let gi_on = gi_on || cache_frame.is_some();
        // The probes' light for shading (M7.9): on the visibility path, gathered at half the
        // render size before shading reads it.
        let (gi_gather, gi_gather_normal) = if gi_on && self.path == ScenePath::Visibility {
            let half = crate::gtao::half_size(size);
            if self.gi_gather.as_ref().is_none_or(|t| t.size != half) {
                self.gi_gather = Some(GiGatherTextures::new(device, half)?);
            }
            let t = self.gi_gather.as_ref().expect("made above");
            (
                [
                    t.diffuse_srv.index(),
                    t.specular_srv.index(),
                    t.diffuse_uav.index(),
                    t.specular_uav.index(),
                ],
                [
                    t.normal_srv.index(),
                    t.normal_uav.index(),
                    if t.history_valid {
                        t.history_srv[1 - t.history_write].index()
                    } else {
                        u32::MAX
                    },
                    t.history_uav[t.history_write].index(),
                ],
            )
        } else {
            self.gi_gather = None;
            ([0; 4], [0; 4])
        };
        // GTAO (M7.6): on the visibility path, at half the render size; its noise advances each
        // frame with TAA.
        let gtao_settings = self
            .gtao_settings
            .filter(|_| self.path == ScenePath::Visibility && !self.debug_view.ray_traced());
        let (ao, ao_params, ao_depth) = match gtao_settings {
            Some(settings) => {
                let half = crate::gtao::half_size(size);
                if self.gtao.as_ref().is_none_or(|t| t.size != half) {
                    self.gtao = Some(GtaoTextures::new(device, half)?);
                }
                let t = self.gtao.as_ref().expect("made above");
                let noise = self.taa.as_ref().map_or(0, |t| t.frames & 0xff_ffff);
                (
                    [
                        t.blurred_srv.index(),
                        t.raw_uav.index(),
                        t.blurred_uav.index(),
                        crate::types::GTAO_ON | (noise << 8),
                    ],
                    [
                        settings.radius,
                        settings.max_screen_radius * size.1 as f32,
                        settings.slices as f32,
                        settings.steps as f32,
                    ],
                    [t.depth_srv.index(), t.depth_uav.index(), 0, 0],
                )
            }
            None => {
                self.gtao = None;
                ([0; 4], [0.0; 4], [0; 4])
            }
        };
        // RT reflections (M7.7): on the visibility path without debug views, through the TLAS;
        // the history alternates, and is valid while the view's size stays and nothing clears.
        let reflection_settings = self.reflection_settings.filter(|_| {
            self.path == ScenePath::Visibility && self.debug_view == DebugView::Off && ray_tracing
        });
        let (reflect, reflect_history, reflect_params, reflect_output) = match reflection_settings {
            Some(settings) => {
                if self.reflections.as_ref().is_none_or(|r| r.size != size) {
                    self.reflections = Some(ReflectionTextures::new(device, size)?);
                }
                let r = self.reflections.as_mut().expect("made above");
                let (read, write) = (r.current, 1 - r.current);
                let valid = r.valid && !clear;
                let ratio = self.exposure / r.exposure.max(1e-30);
                r.exposure = self.exposure;
                r.frames = r.frames.wrapping_add(1);
                let uav = |i: usize| r.uavs[i].index();
                let flags = crate::types::REFLECT_ON
                    | if valid {
                        crate::types::REFLECT_HISTORY
                    } else {
                        0
                    }
                    | ((r.frames & 0xff_ffff) << 8);
                // This frame writes `write`, which the next one reads.
                r.current = write;
                r.valid = true;
                (
                    [
                        uav(ReflectionTextures::SURFACE),
                        uav(ReflectionTextures::WEIGHT),
                        uav(ReflectionTextures::RAYS),
                        flags,
                    ],
                    [
                        uav(ReflectionTextures::HISTORY + read),
                        uav(ReflectionTextures::HISTORY + write),
                        uav(ReflectionTextures::DEPTH + read),
                        uav(ReflectionTextures::DEPTH + write),
                    ],
                    [
                        settings.max_roughness,
                        settings.fade_from,
                        ratio,
                        settings.max_frames as f32,
                    ],
                    [uav(ReflectionTextures::DENOISED), 0, 0, 0],
                )
            }
            None => {
                self.reflections = None;
                ([0; 4], [0; 4], [0.0; 4], [0; 4])
            }
        };
        // Volumetric fog (M7.8): on the visibility path without debug views, for a scene with
        // height fog; the froxel history alternates, and is valid while the grid and the
        // settings stay, nothing clears, the distant light changes only gradually and the
        // medium not at all.
        let fog_settings = self.fog_settings.filter(|_| {
            self.path == ScenePath::Visibility
                && self.debug_view == DebugView::Off
                && atmosphere_flags & ATMOSPHERE_FOG != 0
        });
        let (fog_volume, fog_grid, fog_params, fog_jitter, fog_lookup, fog_frame) =
            match fog_settings {
                Some(settings) => {
                    let grid = settings.grid(size);
                    if self.fog.as_ref().is_none_or(|f| f.grid != grid) {
                        self.fog = Some(FogTextures::new(device, grid)?);
                    }
                    let f = self.fog.as_mut().expect("made above");
                    let (read, write) = (f.current, 1 - f.current);
                    let same_medium = f.medium.replace(fog) == Some(fog);
                    let valid = f.valid && !clear && !light_jumped && same_medium;
                    f.frames = f.frames.wrapping_add(1);
                    let jitter = crate::fog::jitter(f.frames);
                    let uav = |i: usize| f.uavs[i].index();
                    let flags = crate::types::FOG_VOLUME_ON
                        | if valid {
                            crate::types::FOG_VOLUME_HISTORY
                        } else {
                            0
                        };
                    // This frame writes `write`, which the next one reads.
                    f.current = write;
                    f.valid = true;
                    (
                        [
                            uav(FogTextures::HISTORY + read),
                            uav(FogTextures::HISTORY + write),
                            uav(FogTextures::INTEGRATED),
                            flags,
                        ],
                        [grid.tiles.0, grid.tiles.1, grid.slices, settings.tile],
                        [
                            grid.distance,
                            if valid { settings.history } else { 0.0 },
                            0.0,
                            0.0,
                        ],
                        [jitter[0], jitter[1], jitter[2], 0.0],
                        [
                            f.integrated_srv.index(),
                            self.gi_sampler.index(),
                            uav(FogTextures::AMBIENT),
                            0,
                        ],
                        Some((grid.tiles.0, grid.tiles.1, grid.slices)),
                    )
                }
                None => {
                    self.fog = None;
                    ([0; 4], [0; 4], [0.0; 4], [0.0; 4], [0; 4], None)
                }
            };
        let eye = scene.camera.position;
        let mut frame = SceneFrame {
            view_projection: view_projection.transpose().to_cols_array_2d(),
            plane0: planes[0],
            plane1: planes[1],
            plane2: planes[2],
            plane3: planes[3],
            plane4: planes[4],
            plane5: planes[5],
            sun_direction: [sun.x, sun.y, sun.z, self.exposure],
            background: [
                scene.background[0],
                scene.background[1],
                scene.background[2],
                1.0,
            ],
            camera: [eye.x, eye.y, eye.z, 1.0],
            sampler: self.sampler.index(),
            vt: vt_tables,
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
                self.software_raster,
                0.0,
            ],
            // The ray traced views show their own texture; the raster shades as usual (auto
            // exposure measures it).
            // So does the GI view (the shading pass draws it from the frame's GI flags).
            debug: [
                if self.debug_view.ray_traced() || self.debug_view == DebugView::Gi {
                    0
                } else {
                    self.debug_view as u32
                },
                self.stream_frame,
                PAGE_REQUESTS,
                0,
            ],
            prev_view_projection: self
                .prev_view_projection
                .unwrap_or(view_projection)
                .transpose()
                .to_cols_array_2d(),
            hzb: [
                hzb_levels[0].0,
                hzb_levels[0].1,
                hzb_levels.len() as u32,
                u32::from(self.occlusion) | (u32::from(hzb_previous) << 1),
            ],
            hzb_offsets0: hzb_offsets[0],
            hzb_offsets1: hzb_offsets[1],
            hzb_offsets2: hzb_offsets[2],
            hzb_offsets3: hzb_offsets[3],
            sun_illuminance: [sun_lux[0], sun_lux[1], sun_lux[2], 0.0],
            sky: [scene.sky[0], scene.sky[1], scene.sky[2], 0.0],
            lights: [
                lights.len() as u32,
                self.lights_srv.index(),
                first_light,
                if self.energy_compensation {
                    LIGHTING_ENERGY_COMPENSATION
                } else {
                    0
                },
            ],
            dfg: [self.dfg_srv.index(), crate::lighting::DFG_SIZE as u32, 0, 0],
            view_right: [right.x, right.y, right.z, tan_x],
            view_up: [up.x, up.y, up.z, tan_y],
            view_forward: [forward.x, forward.y, forward.z, 0.0],
            clusters: cluster_views,
            cluster_depth: [near, CLUSTER_SLICES as f32 / (far / near).ln(), far, 0.0],
            vsm: [
                u32::from(sun_shadows),
                atlas_rows * VSM_PAGE,
                self.shadow_pool,
                VSM_ATLAS_ACROSS,
            ],
            vsm_x: [light_x.x, light_x.y, light_x.z, VSM_LEVEL0],
            vsm_y: [light_y.x, light_y.y, light_y.z, VSM_DEPTH_RANGE],
            vsm_z: [light_z.x, light_z.y, light_z.z, eye_light[2] - depth_origin],
            vsm_camera: [eye_light[0], eye_light[1], eye_light[2], 0.0],
            vsm_local: [self.views_srv.index(), views.len() as u32, first_view, 0],
            soft: [
                if self.soft_shadows {
                    (scene.sun.angular_diameter.max(0.0) * 0.5).tan()
                } else {
                    0.0
                },
                // Part of shadows: `--shadows off` turns them off too (they need no shadow maps).
                if self.contact_shadows && self.shadows && self.path == ScenePath::Visibility {
                    CONTACT_LENGTH
                } else {
                    0.0
                },
                CONTACT_THICKNESS,
                f32::from(u8::from(self.soft_shadows)),
            ],
            atmosphere: [
                self.atmosphere.as_ref().map_or(0, |l| l.srv.index()),
                atmosphere_flags,
                0,
                0,
            ],
            atmosphere_rayleigh: atmosphere.map_or([0.0; 4], |a| {
                let r = a.rayleigh_scattering;
                [r[0], r[1], r[2], a.rayleigh_scale_height]
            }),
            atmosphere_mie: atmosphere.map_or([0.0; 4], |a| {
                [
                    a.mie_scattering,
                    a.mie_absorption,
                    a.mie_scale_height,
                    a.mie_anisotropy,
                ]
            }),
            atmosphere_ozone: atmosphere.map_or([0.0; 4], |a| {
                let o = a.ozone_absorption;
                [o[0], o[1], o[2], a.ozone_center]
            }),
            atmosphere_planet: atmosphere.map_or([0.0; 4], |a| {
                [a.bottom_radius, a.top_radius, a.ozone_width * 0.5, 0.0]
            }),
            atmosphere_ground: atmosphere.map_or([0.0; 4], |a| {
                let g = a.ground_albedo;
                [g[0], g[1], g[2], 0.0]
            }),
            atmosphere_camera,
            atmosphere_sun: [
                sun_top[0],
                sun_top[1],
                sun_top[2],
                if scene.sun.angular_diameter > 0.0 {
                    (scene.sun.angular_diameter * 0.5).cos()
                } else {
                    1.0
                },
            ],
            fog: [fog.density, fog.height, fog.falloff, fog.anisotropy],
            fog_albedo: [fog.albedo[0], fog.albedo[1], fog.albedo[2], 0.0],
            jitter: [jitter[0], jitter[1], previous_jitter[0], previous_jitter[1]],
            taa: [
                output.0 as f32,
                output.1 as f32,
                f32::from(u8::from(history_valid)),
                exposure_ratio,
            ],
            motion: match (&self.taa, &self.motion) {
                (Some(t), Some(m)) => [m.srv.index(), t.velocity_uav.index(), self.frame_index, 0],
                _ => [0; 4],
            },
            display: [
                f32::from(u8::from(
                    self.display.mode != crate::exposure::HdrOutput::Off,
                )),
                self.display.paper_white,
                self.display.peak,
                if self.display.mode == crate::exposure::HdrOutput::Off {
                    1.0
                } else {
                    crate::exposure::hdr_curve_scale(self.tonemapper, &self.display)
                },
            ],
            rt,
            rt_reference: [0; 4],
            rt_settings: [0; 4],
            rt_light_origin: [
                light_grid.origin[0],
                light_grid.origin[1],
                light_grid.origin[2],
                0.0,
            ],
            rt_light_cell: [
                light_grid.cell[0],
                light_grid.cell[1],
                light_grid.cell[2],
                0.0,
            ],
            rt_light_grid: [
                self.words_srv.index(),
                light_grid_first,
                light_grid.global,
                (u32::from(light_grid.has_cells()) * RT_LIGHT_GRID_CELLS)
                    | (u32::from(light_grid.clamped) * RT_LIGHT_GRID_CLAMPED),
            ],
            gi: gi_constants.gi,
            gi_origin: gi_constants.origin,
            gi_probes: gi_constants.probes,
            gi_update: gi_constants.update,
            gi_params: gi_constants.params,
            gi_rotation0: gi_constants.rotation[0],
            gi_rotation1: gi_constants.rotation[1],
            gi_rotation2: gi_constants.rotation[2],
            gi_history: gi_constants.history,
            gi_cascades: gi_constants.cascades,
            gi_gather,
            gi_gather_normal,
            gi_cache: cache_constants.cache,
            gi_cache_grid: cache_constants.grid,
            gi_cache_table: cache_constants.table,
            gi_cache_work: cache_constants.work,
            gi_screen: screen_constants.screen,
            gi_screen_grid: screen_constants.grid,
            gi_screen_directions: screen_constants.directions,
            gi_screen_params: screen_constants.params,
            ao,
            ao_params,
            ao_depth,
            reflect,
            reflect_history,
            reflect_params,
            reflect_output,
            fog_volume,
            fog_grid,
            fog_params,
            fog_jitter,
            fog_lookup,
            bins: self.shading_bins.as_ref().map_or([0; 4], |b| {
                [
                    b.bins_uav.index(),
                    b.tiles_uav.index(),
                    b.tiles_per_bin,
                    SHADING_BINS,
                ]
            }),
        };
        // The reference on the scene (M7.2): accumulates while the view, lights and settings
        // stay, nothing moves and no BLAS or TLAS is built.
        if self.debug_view == DebugView::Reference {
            let settings = self.reference_settings;
            let accumulation = match self.reference.take() {
                Some(r) if r.size == size => r,
                _ => ReferenceAccumulation::new(device, size)?,
            };
            let accumulation = self.reference.insert(accumulation);
            let key = reference_key(
                &frame,
                &lights,
                &settings,
                self.material_table.version,
                self.rt.stats(),
            );
            if key != accumulation.key || update_count > 0 {
                accumulation.key = key;
                accumulation.samples = 0;
            }
            let room = if settings.max_samples == 0 {
                u32::MAX
            } else {
                settings.max_samples.saturating_sub(accumulation.samples)
            };
            accumulation.adding = if frame.rt[0] == u32::MAX {
                0
            } else {
                settings.samples_per_frame.max(1).min(room)
            };
            frame.rt_reference = [
                accumulation.mean_uav.index(),
                accumulation.m2_uav.index(),
                accumulation.samples,
                accumulation.adding,
            ];
            frame.rt_settings = [
                settings.max_depth.max(1),
                settings.roulette_depth,
                settings.seed,
                if settings.pixel_center {
                    RT_REFERENCE_PIXEL_CENTER
                } else {
                    0
                },
            ];
            accumulation.samples += accumulation.adding;
        } else {
            self.reference = None;
        }
        self.prev_view_projection = Some(view_projection);
        let bytes = bytes_of(std::slice::from_ref(&frame));
        let slice = self.ring.alloc(device, bytes.len() as u64, 256)?;
        slice.bytes.copy_from_slice(bytes);
        let frame_constants = slice.gpu_address;
        // Debug lines: projected without TAA's jitter, onto the resolved frame.
        let debug_lines = if self.debug_lines.is_some() && !scene.debug.is_empty() {
            let lines = scene.debug.lines();
            let first = self.ring_elements(device, bytes_of(lines), GpuDebugLine::SIZE)?;
            Some(DebugLinesFrame {
                first,
                count: lines.len() as u32,
                jitter: [
                    2.0 * jitter[0] / size.0 as f32,
                    -2.0 * jitter[1] / size.1 as f32,
                ],
                near: scene.camera.near,
            })
        } else {
            None
        };
        Ok(SceneFrameData {
            frame_constants,
            update_first,
            update_count,
            clear,
            slots: needed,
            visible_total,
            cluster_capacity,
            vinstance_capacity,
            occlusion: visibility_occlusion,
            size,
            draws_copy,
            materials_copy,
            vt_records_copy,
            vt_pages_copy,
            page_table_copy,
            group_resident_copy,
            shadows,
            shadow_pool: self.shadow_pool,
            shadow_flags,
            shadow_frame: self.frame_index,
            atmosphere: atmosphere.is_some(),
            atmosphere_tables,
            auto_exposure,
            taa: self.taa.is_some(),
            output,
            ray_tracing,
            gi: gi_on,
            gi_update,
            gi_gather: self.gi_gather.is_some(),
            cache: cache_frame,
            screen: screen_frame,
            gtao: gtao_settings.is_some(),
            reflections: reflection_settings.is_some(),
            fog: fog_frame,
            outline: scene.selected_count() + scene.hovered_count() > 0,
            debug_lines,
        })
    }

    /// The shadow cache for this frame (created or resized as needed) and its flags: reset when
    /// the cached pages no longer match (another light direction or depth origin, caching off,
    /// a frame without shadows, a new instance buffer), provisional while streaming is
    /// unsettled, refresh once it settles (or every few frames while pages keep arriving).
    fn shadow_flags(
        &mut self,
        device: &Device,
        light_z: fe_math::Vec3,
        depth_step: i32,
        clear: bool,
        views: &mut [GpuShadowView],
    ) -> Result<u32> {
        if self
            .shadow_cache
            .as_ref()
            .is_none_or(|c| c.pool != self.shadow_pool)
        {
            self.shadow_cache = Some(ShadowCache::new(device, self.shadow_pool)?);
        }
        let frame = self.frame_index;
        let (settled, installed, caching) = (
            self.stream_settled,
            self.stream_installed,
            self.shadow_caching,
        );
        let cache = self.shadow_cache.as_mut().expect("created");
        let key = (light_z.to_array().map(f32::to_bits), depth_step);
        let reset = !caching
            || clear
            || cache.key != Some(key)
            || cache.last_frame != Some(frame.wrapping_sub(1));
        cache.key = Some(key);
        cache.last_frame = Some(frame);
        let mut flags = 0;
        if reset {
            flags |= SHADOW_RESET;
            cache.provisional = false;
            cache.installs = false;
        }
        // A local view whose light moved or turned (or that is new at its index) forgets its
        // pages; views past this frame's count are forgotten by `vsm_update`.
        cache.view_keys.resize(views.len(), None);
        for (view, key) in views.iter_mut().zip(cache.view_keys.iter_mut()) {
            let new = Some(bytes_of(std::slice::from_ref(view)).to_vec());
            if *key != new {
                view.flags |= SHADOW_VIEW_RESET;
                *key = new;
            }
        }
        cache.installs |= installed;
        if cache.provisional
            && (settled || (cache.installs && frame.is_multiple_of(SHADOW_REFRESH_FRAMES)))
        {
            flags |= SHADOW_REFRESH;
            cache.provisional = false;
            cache.installs = false;
        }
        if !settled {
            flags |= SHADOW_PROVISIONAL;
            cache.provisional = true;
        }
        Ok(flags)
    }

    /// Streaming for frame slot `slot`: that slot's page requests (written a few frames ago),
    /// then reads, installs and their uploads.
    /// Virtual texture feedback for frame slot `slot`: that slot's tile requests (written a few
    /// frames ago).
    fn read_vt_feedback(&mut self, slot: usize) {
        let readback = slot % self.vt_readback.len();
        if let Some(frame) = self.vt_readback[readback].1.take() {
            let bytes = self.vt_readback[readback].0.readback();
            let word =
                |k: usize| u32::from_le_bytes(bytes[k * 4..k * 4 + 4].try_into().expect("4"));
            let stored = word(0).min(crate::vtex::VT_REQUESTS) as usize;
            let words: Vec<u32> = (0..=stored).map(word).collect();
            self.vtex.take_requests(frame, &words);
        }
    }

    fn stream_pages(&mut self, device: &Device, slot: usize) -> Result<()> {
        let readback = slot % self.request_readback.len();
        if let Some(frame) = self.request_readback[readback].1.take() {
            let bytes = self.request_readback[readback].0.readback();
            let word =
                |k: usize| u32::from_le_bytes(bytes[k * 4..k * 4 + 4].try_into().expect("4"));
            let count = word(0).min(PAGE_REQUESTS) as usize;
            let pages: Vec<u32> = (1..=count).map(word).collect();
            self.geometry.stream.requests(frame, &pages);
        }
        self.stream_frame = self.stream_frame.wrapping_add(1).max(1);
        self.geometry.stream.begin_frame(self.stream_frame);
        self.page_copies.clear();
        for install in self.geometry.stream.update(MAX_PAGE_INSTALLS) {
            let size = install.bytes.len() as u64;
            let slice = self.page_ring.alloc(device, size.max(4), 16)?;
            slice.bytes[..install.bytes.len()].copy_from_slice(&install.bytes);
            let dest =
                u64::from(self.geometry.pool_base) + u64::from(install.slot) * PAGE_SIZE as u64;
            self.page_copies
                .push((slice.offset, dest, size.next_multiple_of(4)));
        }
        let stats = self.geometry.stream.stats();
        self.stream_settled = stats.settled();
        self.stream_installed = !self.page_copies.is_empty();
        fe_core::stat_set!("render.vgeo_pages_resident", i64::from(stats.resident));
        fe_core::stat_set!("render.vgeo_pages_missing", i64::from(stats.missing));
        fe_core::stat_set!("render.vgeo_page_loads", stats.loads as i64);
        fe_core::stat_set!("render.vgeo_page_evictions", stats.evictions as i64);
        Ok(())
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
        // `size` is the output (the target's size, as prepared); the scene renders at the
        // frame's render size, and TAA resolves to the output.
        debug_assert_eq!(size, frame.output, "add_passes gets the size prepare got");
        let output = size;
        let size = frame.size;
        let geometry = &self.geometry;
        let (Some(vertex_buffer), Some(index_buffer), Some(mesh_buffer)) = (
            geometry.vertex_buffer.as_ref(),
            geometry.index_buffer.as_ref(),
            geometry.mesh_buffer.as_ref(),
        ) else {
            unreachable!("prepare uploads the built-in meshes before the first frame");
        };
        // Ray tracing (M7.1): compactions, BLAS builds and the TLAS.
        let tlas = if frame.ray_tracing {
            self.rt
                .add_pass(graph, &geometry.rt_meshes, vertex_buffer, index_buffer)
        } else {
            None
        };
        // The shadow cache (M6.5): imported before the scatter upload, which writes the moved
        // bounds its invalidation reads.
        let shadow_inputs = match (&self.shadow_pipelines, self.shadow_cache.as_mut()) {
            (Some(pipelines), Some(cache)) if frame.shadows => {
                let state =
                    std::mem::replace(&mut cache.buffer_state, BufferAccess::UnorderedAccess);
                let table = graph.import_buffer(
                    "vsm page table",
                    &cache.table,
                    state,
                    BufferAccess::UnorderedAccess,
                );
                let slots = graph.import_buffer(
                    "vsm slots",
                    &cache.slots,
                    state,
                    BufferAccess::UnorderedAccess,
                );
                let layout =
                    std::mem::replace(&mut cache.atlas_layout, TextureLayout::ShaderResource);
                let atlas = graph.import_depth_texture(
                    "vsm atlas",
                    &cache.atlas,
                    &cache.dsv,
                    layout,
                    TextureLayout::ShaderResource,
                );
                let moved = (frame.update_count > 0).then(|| {
                    let state = std::mem::replace(&mut cache.moved_state, BufferAccess::ShaderRead);
                    graph.import_buffer("vsm moved", &cache.moved, state, BufferAccess::ShaderRead)
                });
                Some(ShadowInputs {
                    pipelines,
                    table,
                    slots,
                    atlas,
                    moved,
                })
            }
            _ => None,
        };
        let moved = shadow_inputs.and_then(|s| s.moved);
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
        // Virtual texture tables: read through the frame constants by every pass that samples
        // materials, which declare them so the graph orders the copies before the reads.
        let vt_records_from = import_table(&mut self.vt_records_gpu);
        let vt_pages_from = import_table(&mut self.vt_pages_gpu);
        let vt = VtTables {
            records: graph.import_buffer(
                "vt records",
                self.vt_records_gpu.buffer(),
                vt_records_from,
                BufferAccess::ShaderRead,
            ),
            pages: graph.import_buffer(
                "vt page table",
                self.vt_pages_gpu.buffer(),
                vt_pages_from,
                BufferAccess::ShaderRead,
            ),
        };
        // Virtual texture feedback (M5.3, both paths since M5.4): the shading pass's tile
        // requests, read back when this frame slot comes around again.
        let vt_feedback = VtFeedback {
            stamps: graph.import_buffer(
                "vt tile stamps",
                &self.vt_stamps.as_ref().expect("made in prepare").0,
                std::mem::replace(&mut self.vt_stamps_state, BufferAccess::UnorderedAccess),
                BufferAccess::UnorderedAccess,
            ),
            requests: graph.create_buffer(
                "vt tile requests",
                u64::from(crate::vtex::VT_REQUESTS + 1) * 4,
            ),
            readback: {
                let vt_slot = slot % self.vt_readback.len();
                self.vt_readback[vt_slot].1 = Some(self.vt_frame);
                graph.import_buffer(
                    "vt tile request readback",
                    &self.vt_readback[vt_slot].0,
                    BufferAccess::CopyDest,
                    BufferAccess::CopyDest,
                )
            },
        };
        {
            let zero = &self.vt_zero;
            graph
                .add_pass("vt-clear")
                .buffer(vt_feedback.requests, BufferUse::CopyDest)
                .execute(move |ctx| {
                    ctx.cmd
                        .copy_buffer_region(ctx.res.buffer(vt_feedback.requests), 0, zero, 0, 4);
                    Ok(())
                });
        }
        if frame.vt_records_copy.is_some() || frame.vt_pages_copy.is_some() {
            let ring = self.ring.buffer();
            graph
                .add_pass("vt-tables")
                .buffer(vt.records, BufferUse::CopyDest)
                .buffer(vt.pages, BufferUse::CopyDest)
                .execute(move |ctx| {
                    for (table, copy) in [
                        (vt.records, frame.vt_records_copy),
                        (vt.pages, frame.vt_pages_copy),
                    ] {
                        if let Some(c) = copy {
                            ctx.cmd.copy_buffer_region(
                                ctx.res.buffer(table),
                                c.dst,
                                ring,
                                c.src,
                                c.size,
                            );
                        }
                    }
                    Ok(())
                });
        }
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
        const MATERIAL: BufferView = BufferView::Raw;

        let capacity = self.capacity;
        let pipelines = &self.pipelines;
        let slots = frame.slots;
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
                        if let Some(c) = copy {
                            ctx.cmd.copy_buffer_region(
                                ctx.res.buffer(table),
                                c.dst,
                                ring,
                                c.src,
                                c.size,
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
                        &ClearParams {
                            instances: ctx.res.buffer_uav(instances, INSTANCE),
                            capacity,
                        },
                    )?;
                    ctx.cmd.dispatch(groups(capacity), 1, 1);
                    Ok(())
                });
        }
        // Motion vectors (M6.8): the previous transforms the scatter upload writes and shading
        // reads, with TAA.
        let motion = match self.motion.as_mut() {
            Some(m) if frame.taa => {
                let from = std::mem::replace(&mut m.state, BufferAccess::ShaderRead);
                Some(graph.import_buffer("motion", &m.buffer, from, BufferAccess::ShaderRead))
            }
            _ => None,
        };
        // TAA's textures: the velocity shading writes, the history it reads and the one it
        // writes (alternating).
        let taa_textures = match self.taa.as_mut() {
            Some(t) if frame.taa => {
                let from = std::mem::replace(&mut t.velocity_layout, TextureLayout::ShaderResource);
                let velocity = graph.import_texture(
                    "velocity",
                    &t.velocity,
                    t.velocity_rtv.as_ref(),
                    from,
                    TextureLayout::ShaderResource,
                );
                let (read, write) = (t.current, 1 - t.current);
                t.current = write;
                let [first, second] = &mut t.history_layout;
                let (read_layout, write_layout) = if read == 0 {
                    (first, second)
                } else {
                    (second, first)
                };
                let history = graph.import_texture(
                    "taa history",
                    &t.history[read],
                    None,
                    std::mem::replace(read_layout, TextureLayout::ShaderResource),
                    TextureLayout::ShaderResource,
                );
                let next = graph.import_texture(
                    "taa color",
                    &t.history[write],
                    None,
                    std::mem::replace(write_layout, TextureLayout::ShaderResource),
                    TextureLayout::ShaderResource,
                );
                Some((velocity, history, next))
            }
            _ => None,
        };
        let velocity = taa_textures.map(|(v, _, _)| v);
        if frame.update_count > 0 {
            let updates = self.updates_srv.index();
            let mut upload = graph
                .add_pass("scene-upload")
                .buffer(instances, BufferUse::Storage(INSTANCE));
            if let Some(moved) = moved {
                upload = upload.buffer(moved, BufferUse::Storage(F32X4));
            }
            if let Some(motion) = motion {
                upload = upload.buffer(motion, BufferUse::Storage(MOTION));
            }
            upload.execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&pipelines.scatter);
                constants(
                    ctx.cmd,
                    &ScatterParams {
                        instances: ctx.res.buffer_uav(instances, INSTANCE),
                        updates,
                        update_first: frame.update_first,
                        update_count: frame.update_count,
                        moved: moved.map_or(0, |m| ctx.res.buffer_uav(m, F32X4)),
                        motion: motion.map_or(0, |m| ctx.res.buffer_uav(m, MOTION)),
                        motion_frame: frame.shadow_frame,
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
                    &CullParams {
                        draws: ctx.res.buffer_srv(draws, DRAW),
                        draw_count,
                        args: ctx.res.buffer_uav(args, ARGS),
                        ..CullParams::default()
                    },
                )?;
                ctx.cmd.dispatch(groups(draw_count), 1, 1);
                Ok(())
            });
        // Clustered light lists (M6.3): every frame, before either path shades.
        let clusters = self.clusters.as_mut().expect("prepared");
        // New buffers start with no access; afterwards the lists end each frame readable and the
        // counter writable.
        let from = std::mem::replace(&mut clusters.state, BufferAccess::ShaderRead);
        let light_records = graph.import_buffer(
            "light records",
            &clusters.records,
            from,
            BufferAccess::ShaderRead,
        );
        let light_indices = graph.import_buffer(
            "light indices",
            &clusters.indices,
            from,
            BufferAccess::ShaderRead,
        );
        let light_counter = graph.import_buffer(
            "light counter",
            &clusters.counter,
            if from == BufferAccess::None {
                BufferAccess::None
            } else {
                BufferAccess::UnorderedAccess
            },
            BufferAccess::UnorderedAccess,
        );
        let light_params = LightCullParams {
            records: clusters.records_uav.index(),
            indices: clusters.indices_uav.index(),
            counter: clusters.counter_uav.index(),
            capacity: clusters.capacity,
        };
        let light_tiles = clusters.tiles;
        graph
            .add_pass("light-cull")
            .buffer(light_records, BufferUse::Storage(U32))
            .buffer(light_indices, BufferUse::Storage(U32))
            .buffer(light_counter, BufferUse::Storage(U32))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&pipelines.light_cull_reset);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                constants(ctx.cmd, &light_params)?;
                ctx.cmd.dispatch(1, 1, 1);
                ctx.cmd.buffer_barrier(
                    ctx.res.buffer(light_counter),
                    BufferAccess::UnorderedAccess,
                    BufferAccess::UnorderedAccess,
                );
                ctx.cmd.set_compute_pipeline(&pipelines.light_cull);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                constants(ctx.cmd, &light_params)?;
                ctx.cmd.dispatch(light_tiles.0, light_tiles.1, 1);
                Ok(())
            });
        // Sky and atmosphere (M6.7): the tables shading and the background read.
        let atmosphere = match self.atmosphere.as_mut() {
            Some(luts) if frame.atmosphere => {
                let from = std::mem::replace(&mut luts.state, BufferAccess::ShaderRead);
                let id = graph.import_buffer(
                    "atmosphere luts",
                    &luts.buffer,
                    from,
                    BufferAccess::ShaderRead,
                );
                add_atmosphere_passes(graph, pipelines, id, frame);
                Some(id)
            }
            _ => None,
        };
        // RT reflections (M7.7): every texture kept across frames, the history this frame reads
        // and the one it writes.
        let reflections = match self.reflections.as_mut() {
            Some(r) if frame.reflections => {
                let write = r.current;
                let read = 1 - write;
                let mut ids = Vec::with_capacity(r.textures.len());
                for i in 0..r.textures.len() {
                    let from = std::mem::replace(&mut r.layouts[i], TextureLayout::UnorderedAccess);
                    ids.push(graph.import_texture(
                        ReflectionTextures::NAMES[i],
                        &r.textures[i],
                        None,
                        from,
                        TextureLayout::UnorderedAccess,
                    ));
                }
                Some(ReflectionResources {
                    surface: ids[ReflectionTextures::SURFACE],
                    weight: ids[ReflectionTextures::WEIGHT],
                    rays: ids[ReflectionTextures::RAYS],
                    history_read: ids[ReflectionTextures::HISTORY + read],
                    history_write: ids[ReflectionTextures::HISTORY + write],
                    depth_read: ids[ReflectionTextures::DEPTH + read],
                    depth_write: ids[ReflectionTextures::DEPTH + write],
                    denoised: ids[ReflectionTextures::DENOISED],
                })
            }
            _ => None,
        };
        // Volumetric fog (M7.8): the froxel histories (the one this frame reads and the one it
        // writes) and the integrated volume shading reads.
        let fog = match (self.fog.as_mut(), frame.fog) {
            (Some(f), Some(grid)) => {
                let write = f.current;
                let read = 1 - write;
                let mut ids = Vec::with_capacity(f.textures.len());
                for i in 0..f.textures.len() {
                    let from = std::mem::replace(&mut f.layouts[i], TextureLayout::UnorderedAccess);
                    ids.push(graph.import_texture(
                        FogTextures::NAMES[i],
                        &f.textures[i],
                        None,
                        from,
                        TextureLayout::UnorderedAccess,
                    ));
                }
                Some(FogResources {
                    history_read: ids[FogTextures::HISTORY + read],
                    history_write: ids[FogTextures::HISTORY + write],
                    integrated: ids[FogTextures::INTEGRATED],
                    ambient: ids[FogTextures::AMBIENT],
                    grid,
                })
            }
            _ => None,
        };
        // The probes' light for shading (M7.9): gathered before shading reads it.
        let gi_gather = match self.gi_gather.as_mut() {
            Some(t) if frame.gi_gather => {
                let [diffuse_from, specular_from, normal_from] =
                    std::mem::replace(&mut t.layouts, [TextureLayout::ShaderResource; 3]);
                let diffuse = graph.import_texture(
                    "gi gather diffuse",
                    &t.diffuse,
                    None,
                    diffuse_from,
                    TextureLayout::ShaderResource,
                );
                let specular = graph.import_texture(
                    "gi gather specular",
                    &t.specular,
                    None,
                    specular_from,
                    TextureLayout::ShaderResource,
                );
                let normal = graph.import_texture(
                    "gi gather normal",
                    &t.normal,
                    None,
                    normal_from,
                    TextureLayout::ShaderResource,
                );
                let (write, read) = (t.history_write, 1 - t.history_write);
                let [from0, from1] =
                    std::mem::replace(&mut t.history_layouts, [TextureLayout::ShaderResource; 2]);
                let from = [from0, from1];
                let history_read = graph.import_texture(
                    "gi gather history (last frame's)",
                    &t.history[read],
                    None,
                    from[read],
                    TextureLayout::ShaderResource,
                );
                let history_write = graph.import_texture(
                    "gi gather history",
                    &t.history[write],
                    None,
                    from[write],
                    TextureLayout::ShaderResource,
                );
                t.history_write = read;
                t.history_valid = true;
                Some(GiGatherIds {
                    diffuse,
                    specular,
                    normal,
                    history_read,
                    history_write,
                })
            }
            _ => None,
        };
        // GTAO (M7.6): its raw and blurred textures, written before shading reads them.
        let gtao = match self.gtao.as_mut() {
            Some(t) if frame.gtao => {
                let [raw_from, blurred_from, depth_from] = std::mem::replace(
                    &mut t.layouts,
                    [
                        TextureLayout::UnorderedAccess,
                        TextureLayout::ShaderResource,
                        TextureLayout::ShaderResource,
                    ],
                );
                let depth = graph.import_texture(
                    "gtao depth",
                    &t.depth,
                    None,
                    depth_from,
                    TextureLayout::ShaderResource,
                );
                let raw = graph.import_texture(
                    "gtao raw",
                    &t.raw,
                    None,
                    raw_from,
                    TextureLayout::UnorderedAccess,
                );
                let blurred = graph.import_texture(
                    "gtao",
                    &t.blurred,
                    None,
                    blurred_from,
                    TextureLayout::ShaderResource,
                );
                Some((depth, raw, blurred))
            }
            _ => None,
        };
        // Probe GI (M7.3): trace the probes' rays (hit shading through the TLAS, the sky on
        // misses), then update their irradiance and visibility, before shading reads them.
        let gi = match self.gi.as_mut() {
            Some(volume) if frame.gi => {
                let [irradiance_from, visibility_from, rays_from, history_from] = std::mem::replace(
                    &mut volume.layouts,
                    [
                        TextureLayout::ShaderResource,
                        TextureLayout::ShaderResource,
                        TextureLayout::UnorderedAccess,
                        TextureLayout::UnorderedAccess,
                    ],
                );
                let irradiance = graph.import_texture(
                    "gi irradiance",
                    &volume.irradiance,
                    None,
                    irradiance_from,
                    TextureLayout::ShaderResource,
                );
                let visibility = graph.import_texture(
                    "gi visibility",
                    &volume.visibility,
                    None,
                    visibility_from,
                    TextureLayout::ShaderResource,
                );
                let rays = graph.import_texture(
                    "gi rays",
                    &volume.rays,
                    None,
                    rays_from,
                    TextureLayout::UnorderedAccess,
                );
                let history = graph.import_texture(
                    "gi history",
                    &volume.history,
                    None,
                    history_from,
                    TextureLayout::UnorderedAccess,
                );
                let probe_states = graph.import_buffer(
                    "gi probes",
                    &volume.probes,
                    std::mem::replace(&mut volume.probes_state, BufferAccess::ShaderRead),
                    BufferAccess::ShaderRead,
                );
                let probes = volume.settings.total_probes();
                let rays_per_probe = volume.settings.rays;
                // Which probes update this frame (M7.5): every unscheduled probe's groups return
                // at once in the passes after. Held, none do: shading reads the probes as they are.
                if frame.gi_update {
                    graph
                        .add_pass("gi-schedule")
                        .buffer(probe_states, BufferUse::Storage(GI_PROBE))
                        .execute(move |ctx| {
                            ctx.cmd.set_compute_pipeline(&pipelines.gi_schedule);
                            ctx.cmd.set_frame_constants(frame.frame_constants);
                            ctx.cmd.dispatch(probes.div_ceil(64), 1, 1);
                            Ok(())
                        });
                    let mut trace = graph
                        .add_pass("gi-trace")
                        .texture(rays, TextureUse::Storage)
                        .buffer(probe_states, BufferUse::ShaderRead(GI_PROBE))
                        .buffer(instances, BufferUse::ShaderRead(INSTANCE))
                        .buffer(meshes, BufferUse::ShaderRead(MESH))
                        .buffer(vertices, BufferUse::ShaderRead(VERTEX))
                        .buffer(indices, BufferUse::ShaderRead(INDEX))
                        .buffer(draws, BufferUse::ShaderRead(DRAW))
                        .buffer(materials, BufferUse::ShaderRead(MATERIAL))
                        .virtual_textures(vt);
                    if let Some(tlas) = tlas {
                        trace = trace.buffer(tlas, BufferUse::AccelerationStructure);
                    }
                    if let Some(atmosphere) = atmosphere {
                        trace = trace.buffer(atmosphere, BufferUse::ShaderRead(F32X4));
                    }
                    trace.execute(move |ctx| {
                        ctx.cmd.set_compute_pipeline(&pipelines.gi_trace);
                        ctx.cmd.set_frame_constants(frame.frame_constants);
                        constants(
                            ctx.cmd,
                            &RtParams {
                                instances: ctx.res.buffer_srv(instances, INSTANCE),
                                meshes: ctx.res.buffer_srv(meshes, MESH),
                                vertices: ctx.res.buffer_srv(vertices, VERTEX),
                                draws: ctx.res.buffer_srv(draws, DRAW),
                                materials: ctx.res.buffer_srv(materials, MATERIAL),
                                output: 0,
                            },
                        )?;
                        ctx.cmd.dispatch(rays_per_probe.div_ceil(64), probes, 1);
                        Ok(())
                    });
                    for (name, atlas, pipeline) in [
                        ("gi-irradiance", irradiance, &pipelines.gi_irradiance),
                        ("gi-visibility", visibility, &pipelines.gi_visibility),
                    ] {
                        let mut pass = graph
                            .add_pass(name)
                            .texture(rays, TextureUse::Storage)
                            .texture(atlas, TextureUse::Storage)
                            .buffer(probe_states, BufferUse::Storage(GI_PROBE));
                        if name == "gi-irradiance" {
                            pass = pass.texture(history, TextureUse::Storage);
                        }
                        pass.execute(move |ctx| {
                            ctx.cmd.set_compute_pipeline(pipeline);
                            ctx.cmd.set_frame_constants(frame.frame_constants);
                            ctx.cmd.dispatch(probes, 1, 1);
                            Ok(())
                        });
                    }
                }
                Some(GiResources::Probes {
                    irradiance,
                    visibility,
                    probes: probe_states,
                })
            }
            _ => None,
        };
        // The world radiance cache (GI v2 step 1): cleared when new, then each frame (not while
        // held) the update list emptied, stale entries swept and entries listed, the listed
        // entries updated and the warm rays traced, before shading reads it.
        let gi = match (self.cache.as_mut(), frame.cache) {
            (Some(table), Some(cf)) => {
                let [
                    keys_from,
                    entries_from,
                    list_from,
                    claims_from,
                    results_from,
                ] = std::mem::replace(&mut table.access, [BufferAccess::UnorderedAccess; 5]);
                let keys = graph.import_buffer(
                    "gi cache keys",
                    &table.keys,
                    keys_from,
                    BufferAccess::UnorderedAccess,
                );
                let entries = graph.import_buffer(
                    "gi cache entries",
                    &table.entries,
                    entries_from,
                    BufferAccess::UnorderedAccess,
                );
                let list = graph.import_buffer(
                    "gi cache list",
                    &table.list,
                    list_from,
                    BufferAccess::UnorderedAccess,
                );
                let claims = graph.import_buffer(
                    "gi cache claims",
                    &table.claims,
                    claims_from,
                    BufferAccess::UnorderedAccess,
                );
                let results = graph.import_buffer(
                    "gi cache results",
                    &table.results,
                    results_from,
                    BufferAccess::UnorderedAccess,
                );
                // The passes on the table alone.
                let mut table_passes = Vec::new();
                if cf.clear {
                    table_passes.push((
                        "gi-cache-clear",
                        &pipelines.cache_clear,
                        cf.slots.div_ceil(64),
                    ));
                }
                if cf.update {
                    table_passes.push(("gi-cache-reset", &pipelines.cache_reset, 1));
                    table_passes.push((
                        "gi-cache-maintain",
                        &pipelines.cache_maintain,
                        cf.slots.div_ceil(64),
                    ));
                    // An overflowed list listed again by bucket (the same set every run).
                    table_passes.push(("gi-cache-cut", &pipelines.cache_cut, 1));
                    table_passes.push((
                        "gi-cache-relist",
                        &pipelines.cache_relist,
                        cf.slots.div_ceil(64),
                    ));
                }
                for (name, pipeline, groups) in table_passes {
                    graph
                        .add_pass(name)
                        .buffer(keys, BufferUse::Storage(U32))
                        .buffer(entries, BufferUse::Storage(CACHE_ENTRY))
                        .buffer(list, BufferUse::Storage(U32))
                        .buffer(claims, BufferUse::Storage(U64))
                        .execute(move |ctx| {
                            ctx.cmd.set_compute_pipeline(pipeline);
                            ctx.cmd.set_frame_constants(frame.frame_constants);
                            ctx.cmd.dispatch(groups, 1, 1);
                            Ok(())
                        });
                }
                if cf.update {
                    // A group of 64 threads updates 8 entries (8 rays each); the commit writes
                    // the updates into the entries before the warm rays read them.
                    for (name, pipeline, groups, rays) in [
                        (
                            "gi-cache-update",
                            &pipelines.cache_update,
                            cf.update_budget.div_ceil(8),
                            true,
                        ),
                        (
                            "gi-cache-commit",
                            &pipelines.cache_commit,
                            cf.update_budget.div_ceil(64),
                            false,
                        ),
                        (
                            "gi-cache-warm",
                            &pipelines.cache_warm,
                            cf.warm_rays.div_ceil(64),
                            true,
                        ),
                    ] {
                        if !rays {
                            graph
                                .add_pass(name)
                                .buffer(entries, BufferUse::Storage(CACHE_ENTRY))
                                .buffer(list, BufferUse::Storage(U32))
                                .buffer(results, BufferUse::Storage(F32X4))
                                .execute(move |ctx| {
                                    ctx.cmd.set_compute_pipeline(pipeline);
                                    ctx.cmd.set_frame_constants(frame.frame_constants);
                                    ctx.cmd.dispatch(groups, 1, 1);
                                    Ok(())
                                });
                            continue;
                        }
                        let mut pass = graph
                            .add_pass(name)
                            .buffer(keys, BufferUse::Storage(U32))
                            .buffer(entries, BufferUse::Storage(CACHE_ENTRY))
                            .buffer(list, BufferUse::Storage(U32))
                            .buffer(claims, BufferUse::Storage(U64))
                            .buffer(results, BufferUse::Storage(F32X4))
                            .buffer(instances, BufferUse::ShaderRead(INSTANCE))
                            .buffer(meshes, BufferUse::ShaderRead(MESH))
                            .buffer(vertices, BufferUse::ShaderRead(VERTEX))
                            .buffer(indices, BufferUse::ShaderRead(INDEX))
                            .buffer(draws, BufferUse::ShaderRead(DRAW))
                            .buffer(materials, BufferUse::ShaderRead(MATERIAL))
                            .virtual_textures(vt);
                        if let Some(tlas) = tlas {
                            pass = pass.buffer(tlas, BufferUse::AccelerationStructure);
                        }
                        if let Some(atmosphere) = atmosphere {
                            pass = pass.buffer(atmosphere, BufferUse::ShaderRead(F32X4));
                        }
                        pass.execute(move |ctx| {
                            ctx.cmd.set_compute_pipeline(pipeline);
                            ctx.cmd.set_frame_constants(frame.frame_constants);
                            constants(
                                ctx.cmd,
                                &RtParams {
                                    instances: ctx.res.buffer_srv(instances, INSTANCE),
                                    meshes: ctx.res.buffer_srv(meshes, MESH),
                                    vertices: ctx.res.buffer_srv(vertices, VERTEX),
                                    draws: ctx.res.buffer_srv(draws, DRAW),
                                    materials: ctx.res.buffer_srv(materials, MATERIAL),
                                    output: 0,
                                },
                            )?;
                            ctx.cmd.dispatch(groups, 1, 1);
                            Ok(())
                        });
                    }
                }
                Some(GiResources::Cache {
                    keys,
                    entries,
                    claims,
                })
            }
            _ => gi,
        };
        // The screen probes (GI v2 step 2): placed, traced and gathered in the visibility passes.
        let screen_inputs = match (self.screen.as_mut(), frame.screen) {
            (Some(b), Some(sf)) => {
                let from = std::mem::replace(&mut b.access, [BufferAccess::UnorderedAccess; 7]);
                let import = |graph: &mut RenderGraph<'a>, name, buffer, from| {
                    graph.import_buffer(name, buffer, from, BufferAccess::UnorderedAccess)
                };
                let (c, o) = (sf.current, 1 - sf.current);
                let probes = [
                    import(graph, "gi screen probes 0", &b.probes[0], from[0]),
                    import(graph, "gi screen probes 1", &b.probes[1], from[1]),
                ];
                let cells = [
                    import(graph, "gi screen cells 0", &b.cells[0], from[2]),
                    import(graph, "gi screen cells 1", &b.cells[1], from[3]),
                ];
                let directions = [
                    import(graph, "gi screen directions 0", &b.directions[0], from[4]),
                    import(graph, "gi screen directions 1", &b.directions[1], from[5]),
                ];
                let irradiance = import(graph, "gi screen irradiance", &b.irradiance, from[6]);
                Some(ScreenProbeInputs {
                    trace_pipeline: &pipelines.screen_probe_trace,
                    filter_pipeline: &pipelines.screen_probe_filter,
                    probes: [probes[c], probes[o]],
                    cells: [cells[c], cells[o]],
                    directions: [directions[c], directions[o]],
                    irradiance,
                    tiles: sf.tiles,
                    trace: sf.trace,
                    tlas,
                    draws,
                })
            }
            _ => None,
        };
        // The visibility buffer and the visible cluster list, for the selection passes.
        let mut vis_outputs: Option<VisOutputs> = None;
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
            let page_table_from = import_table(&mut self.page_table_gpu);
            let group_resident_from = import_table(&mut self.group_resident_gpu);
            let page_table = graph.import_buffer(
                "vgeo page table",
                self.page_table_gpu.buffer(),
                page_table_from,
                BufferAccess::ShaderRead,
            );
            let group_resident = graph.import_buffer(
                "vgeo group residency",
                self.group_resident_gpu.buffer(),
                group_resident_from,
                BufferAccess::ShaderRead,
            );
            let page_stamps = graph.import_buffer(
                "vgeo page stamps",
                geometry
                    .page_stamps
                    .as_ref()
                    .expect("uploaded with the meshes"),
                std::mem::replace(&mut self.page_stamps_state, BufferAccess::UnorderedAccess),
                BufferAccess::UnorderedAccess,
            );
            let page_requests =
                graph.create_buffer("vgeo page requests", u64::from(PAGE_REQUESTS + 1) * 4);
            let request_slot = slot % self.request_readback.len();
            self.request_readback[request_slot].1 = Some(self.stream_frame);
            let request_readback = graph.import_buffer(
                "vgeo page request readback",
                &self.request_readback[request_slot].0,
                BufferAccess::CopyDest,
                BufferAccess::CopyDest,
            );
            let page_copies = std::mem::take(&mut self.page_copies);
            if !page_copies.is_empty()
                || frame.page_table_copy.is_some()
                || frame.group_resident_copy.is_some()
            {
                let ring = self.ring.buffer();
                let page_ring = self.page_ring.buffer();
                graph
                    .add_pass("vgeo-stream")
                    .buffer(pages, BufferUse::CopyDest)
                    .buffer(page_table, BufferUse::CopyDest)
                    .buffer(group_resident, BufferUse::CopyDest)
                    .execute(move |ctx| {
                        for &(from, to, size) in &page_copies {
                            ctx.cmd.copy_buffer_region(
                                ctx.res.buffer(pages),
                                to,
                                page_ring,
                                from,
                                size,
                            );
                        }
                        for (table, copy) in [
                            (page_table, frame.page_table_copy),
                            (group_resident, frame.group_resident_copy),
                        ] {
                            if let Some(c) = copy {
                                ctx.cmd.copy_buffer_region(
                                    ctx.res.buffer(table),
                                    c.dst,
                                    ring,
                                    c.src,
                                    c.size,
                                );
                            }
                        }
                        Ok(())
                    });
            }
            let bvh_nodes = graph.import_buffer(
                "bvh nodes",
                geometry
                    .bvh_node_buffer
                    .as_ref()
                    .expect("uploaded with the meshes"),
                BufferAccess::ShaderRead,
                BufferAccess::ShaderRead,
            );
            let bvh_clusters = graph.import_buffer(
                "bvh clusters",
                geometry
                    .bvh_cluster_buffer
                    .as_ref()
                    .expect("uploaded with the meshes"),
                BufferAccess::ShaderRead,
                BufferAccess::ShaderRead,
            );
            let hzb = self.hzb.as_mut().filter(|_| frame.occlusion).map(|h| {
                let from = std::mem::replace(&mut h.state, BufferAccess::ShaderRead);
                h.built = true;
                graph.import_buffer("hzb", &h.buffer, from, BufferAccess::ShaderRead)
            });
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
            let bins = self.shading_bins.as_mut().map(|shading_bins| {
                (
                    graph.import_buffer(
                        "shading bins",
                        &shading_bins.bins,
                        std::mem::replace(
                            &mut shading_bins.bins_state,
                            BufferAccess::IndirectArgument,
                        ),
                        BufferAccess::IndirectArgument,
                    ),
                    graph.import_buffer(
                        "shading bin tiles",
                        &shading_bins.tiles,
                        std::mem::replace(
                            &mut shading_bins.tiles_state,
                            BufferAccess::UnorderedAccess,
                        ),
                        BufferAccess::UnorderedAccess,
                    ),
                )
            });
            let outputs = add_visibility_passes(
                graph,
                vis,
                VisInputs {
                    light_records,
                    light_indices,
                    instances,
                    meshes,
                    vertices,
                    materials,
                    vt,
                    args,
                    chunks,
                    indices,
                    scene_color,
                    vclusters,
                    pages,
                    readback,
                    bvh_nodes,
                    bvh_clusters,
                    hzb,
                    page_table,
                    group_resident,
                    page_stamps,
                    page_requests,
                    request_readback,
                    vt_stamps: vt_feedback.stamps,
                    vt_requests: vt_feedback.requests,
                    atmosphere,
                    motion: motion.zip(velocity),
                    gi,
                    gi_gather,
                    gtao,
                    reflections: reflections.map(|r| (r.surface, r.weight)),
                    fog,
                    bins,
                },
                size,
                frame,
                shadow_inputs,
                screen_inputs,
            );
            vis_outputs = Some(outputs);
            let vis_buffer = outputs.vis;
            // RT reflections (M7.7): rays from the surfaces shading handed over, hit-shaded
            // through the TLAS, denoised, then added to the scene colour.
            if let Some(rr) = reflections {
                let half = crate::gtao::half_size(size);
                let half_groups = (half.0.div_ceil(8), half.1.div_ceil(8));
                let mut trace = graph
                    .add_pass("rt-reflect")
                    .texture(rr.surface, TextureUse::Storage)
                    .texture(rr.weight, TextureUse::Storage)
                    .texture(rr.rays, TextureUse::Storage)
                    .buffer(instances, BufferUse::ShaderRead(INSTANCE))
                    .buffer(meshes, BufferUse::ShaderRead(MESH))
                    .buffer(vertices, BufferUse::ShaderRead(VERTEX))
                    .buffer(indices, BufferUse::ShaderRead(INDEX))
                    .buffer(draws, BufferUse::ShaderRead(DRAW))
                    .buffer(materials, BufferUse::ShaderRead(MATERIAL))
                    .virtual_textures(vt);
                if let Some(tlas) = tlas {
                    trace = trace.buffer(tlas, BufferUse::AccelerationStructure);
                }
                if let Some(atmosphere) = atmosphere {
                    trace = trace.buffer(atmosphere, BufferUse::ShaderRead(F32X4));
                }
                if let Some(g) = gi {
                    trace = g.declare(trace);
                }
                trace.execute(move |ctx| {
                    ctx.cmd.set_compute_pipeline(&pipelines.rt_reflect);
                    ctx.cmd.set_frame_constants(frame.frame_constants);
                    constants(
                        ctx.cmd,
                        &RtParams {
                            instances: ctx.res.buffer_srv(instances, INSTANCE),
                            meshes: ctx.res.buffer_srv(meshes, MESH),
                            vertices: ctx.res.buffer_srv(vertices, VERTEX),
                            draws: ctx.res.buffer_srv(draws, DRAW),
                            materials: ctx.res.buffer_srv(materials, MATERIAL),
                            output: 0,
                        },
                    )?;
                    ctx.cmd.dispatch(half_groups.0, half_groups.1, 1);
                    Ok(())
                });
                graph
                    .add_pass("reflect-temporal")
                    .texture(rr.surface, TextureUse::Storage)
                    .texture(rr.rays, TextureUse::Storage)
                    .texture(rr.history_read, TextureUse::Storage)
                    .texture(rr.history_write, TextureUse::Storage)
                    .texture(rr.depth_read, TextureUse::Storage)
                    .texture(rr.depth_write, TextureUse::Storage)
                    .execute(move |ctx| {
                        ctx.cmd.set_compute_pipeline(&pipelines.reflect_temporal);
                        ctx.cmd.set_frame_constants(frame.frame_constants);
                        ctx.cmd.dispatch(half_groups.0, half_groups.1, 1);
                        Ok(())
                    });
                graph
                    .add_pass("reflect-spatial")
                    .texture(rr.surface, TextureUse::Storage)
                    .texture(rr.history_write, TextureUse::Storage)
                    .texture(rr.denoised, TextureUse::Storage)
                    .execute(move |ctx| {
                        ctx.cmd.set_compute_pipeline(&pipelines.reflect_spatial);
                        ctx.cmd.set_frame_constants(frame.frame_constants);
                        ctx.cmd.dispatch(half_groups.0, half_groups.1, 1);
                        Ok(())
                    });
                graph
                    .add_pass("reflect-composite")
                    .texture(rr.surface, TextureUse::Storage)
                    .texture(rr.weight, TextureUse::Storage)
                    .texture(rr.denoised, TextureUse::Storage)
                    .texture(scene_color, TextureUse::Storage)
                    .execute(move |ctx| {
                        ctx.cmd.set_compute_pipeline(&pipelines.reflect_composite);
                        ctx.cmd.set_frame_constants(frame.frame_constants);
                        constants(
                            ctx.cmd,
                            &CompositeParams {
                                scene_color: ctx.res.uav(scene_color),
                            },
                        )?;
                        ctx.cmd.dispatch(size.0.div_ceil(8), size.1.div_ceil(8), 1);
                        Ok(())
                    });
            }
            // Volumetric fog (M7.8): every pixel, reflections included, behind the fog in front
            // of it (the volume, then the height fog past it).
            if let Some(f) = fog {
                graph
                    .add_pass("fog-apply")
                    .texture(vis_buffer, TextureUse::Sampled)
                    .texture(f.integrated, TextureUse::Sampled)
                    .texture(scene_color, TextureUse::Storage)
                    .execute(move |ctx| {
                        ctx.cmd.set_compute_pipeline(&vis.fog_apply);
                        ctx.cmd.set_frame_constants(frame.frame_constants);
                        set_vis_constants(
                            ctx.cmd,
                            &VisParams {
                                vis: ctx.res.srv(vis_buffer),
                                scene_color: ctx.res.uav(scene_color),
                                ..VisParams::default()
                            },
                        )?;
                        ctx.cmd.dispatch(size.0.div_ceil(8), size.1.div_ceil(8), 1);
                        Ok(())
                    });
            }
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
                        &CullParams {
                            draws: ctx.res.buffer_srv(draws, DRAW),
                            draw_count,
                            args: ctx.res.buffer_uav(args, ARGS),
                            instances: ctx.res.buffer_srv(instances, INSTANCE),
                            slots,
                            meshes: ctx.res.buffer_srv(meshes, MESH),
                            mesh_count,
                            visible: ctx.res.buffer_uav(visible, INDEX),
                        },
                    )?;
                    ctx.cmd.dispatch(groups(frame.slots), 1, 1);
                    Ok(())
                });
            let signature = &self.signature;
            let mut scene_pass = graph.add_pass("scene");
            if let Some(atmosphere) = atmosphere {
                scene_pass = scene_pass.buffer(atmosphere, BufferUse::ShaderRead(F32X4));
            }
            if let Some(g) = gi {
                scene_pass = g.declare(scene_pass);
            }
            // With TAA (M6.12): the velocity as a second render target, from the previous
            // transforms.
            let motion_targets = motion.zip(velocity);
            if let Some((motion, velocity)) = motion_targets {
                scene_pass = scene_pass
                    .buffer(motion, BufferUse::ShaderRead(MOTION))
                    .texture(velocity, TextureUse::RenderTarget);
            }
            let (draw_pipeline, background_pipeline) = if motion_targets.is_some() {
                (&pipelines.draw_motion, &pipelines.background_motion)
            } else {
                (&pipelines.draw, &pipelines.background)
            };
            scene_pass
                .texture(scene_color, TextureUse::RenderTarget)
                .texture(depth, TextureUse::DepthWrite)
                .buffer(light_records, BufferUse::ShaderRead(U32))
                .buffer(light_indices, BufferUse::ShaderRead(U32))
                .buffer(instances, BufferUse::ShaderRead(INSTANCE))
                .buffer(vertices, BufferUse::ShaderRead(VERTEX))
                .buffer(draws, BufferUse::ShaderRead(DRAW))
                .buffer(materials, BufferUse::ShaderRead(MATERIAL))
                .virtual_textures(vt)
                .buffer(vt_feedback.stamps, BufferUse::Storage(U32))
                .buffer(vt_feedback.requests, BufferUse::Storage(U32))
                .buffer(indices, BufferUse::Index)
                .buffer(visible, BufferUse::ShaderRead(INDEX))
                .buffer(args, BufferUse::Indirect)
                .execute(move |ctx| {
                    // The background covers every pixel of both targets: no clear.
                    let mut targets = vec![ctx.res.rtv(scene_color)];
                    if let Some((_, velocity)) = motion_targets {
                        targets.push(ctx.res.rtv(velocity));
                    }
                    ctx.cmd.begin_render_depth(
                        &targets,
                        None,
                        Some(ctx.res.dsv(depth)),
                        Some(fe_rhi::DEPTH_CLEAR),
                    );
                    ctx.cmd.set_graphics_pipeline(background_pipeline);
                    ctx.cmd.set_frame_constants(frame.frame_constants);
                    ctx.cmd.draw(3, 1);
                    ctx.cmd.set_graphics_pipeline(draw_pipeline);
                    ctx.cmd.set_frame_constants(frame.frame_constants);
                    ctx.cmd.set_index_buffer(
                        ctx.res.buffer(indices),
                        0,
                        index_bytes,
                        IndexFormat::U32,
                    );
                    constants(
                        ctx.cmd,
                        &DrawParams {
                            instances: ctx.res.buffer_srv(instances, INSTANCE),
                            vertices: ctx.res.buffer_srv(vertices, VERTEX),
                            visible: ctx.res.buffer_srv(visible, INDEX),
                            draws: ctx.res.buffer_srv(draws, DRAW),
                            materials: ctx.res.buffer_srv(materials, MATERIAL),
                            vt_stamps: ctx.res.buffer_uav(vt_feedback.stamps, U32),
                            vt_requests: ctx.res.buffer_uav(vt_feedback.requests, U32),
                            draw: 0,
                        },
                    )?;
                    ctx.cmd
                        .draw_indirect(signature, draw_count, ctx.res.buffer(args), 0, None);
                    Ok(())
                });
        }
        // The ray traced views (M7.1, M7.2): primary rays through the TLAS into their own
        // texture, which the resolve pass shows instead of the scene color.
        let rt_view = match tlas {
            Some(tlas) if self.debug_view.ray_traced() => {
                let view = graph.create_texture(
                    "rt view",
                    size.0,
                    size.1,
                    Format::Rgba32Float,
                    TextureUsage {
                        sampled: true,
                        storage: true,
                        ..TextureUsage::default()
                    },
                );
                let (name, pipeline) = match self.debug_view {
                    DebugView::RtShading => ("rt-shading", &pipelines.rt_shading),
                    DebugView::Reference => ("rt-reference", &pipelines.rt_reference),
                    _ => ("rt-debug", &pipelines.rt_debug),
                };
                // The reference's accumulation, kept across frames.
                let reference_textures = match self.reference.as_mut() {
                    Some(r) if self.debug_view == DebugView::Reference => {
                        let [mean_from, m2_from] =
                            std::mem::replace(&mut r.layouts, [TextureLayout::ShaderResource; 2]);
                        let mean = graph.import_texture(
                            "rt reference mean",
                            &r.mean,
                            None,
                            mean_from,
                            TextureLayout::ShaderResource,
                        );
                        let m2 = graph.import_texture(
                            "rt reference m2",
                            &r.m2,
                            None,
                            m2_from,
                            TextureLayout::ShaderResource,
                        );
                        Some((mean, m2))
                    }
                    _ => None,
                };
                // Hits read the scene's geometry and materials (alpha tests too).
                let mut pass = graph
                    .add_pass(name)
                    .buffer(tlas, BufferUse::AccelerationStructure)
                    .texture(view, TextureUse::Storage)
                    .buffer(instances, BufferUse::ShaderRead(INSTANCE))
                    .buffer(meshes, BufferUse::ShaderRead(MESH))
                    .buffer(vertices, BufferUse::ShaderRead(VERTEX))
                    .buffer(indices, BufferUse::ShaderRead(INDEX))
                    .buffer(draws, BufferUse::ShaderRead(DRAW))
                    .buffer(materials, BufferUse::ShaderRead(MATERIAL))
                    .virtual_textures(vt);
                if let Some(atmosphere) = atmosphere {
                    pass = pass.buffer(atmosphere, BufferUse::ShaderRead(F32X4));
                }
                if let Some((mean, m2)) = reference_textures {
                    pass = pass
                        .texture(mean, TextureUse::Storage)
                        .texture(m2, TextureUse::Storage);
                }
                pass.execute(move |ctx| {
                    ctx.cmd.set_compute_pipeline(pipeline);
                    ctx.cmd.set_frame_constants(frame.frame_constants);
                    constants(
                        ctx.cmd,
                        &RtParams {
                            instances: ctx.res.buffer_srv(instances, INSTANCE),
                            meshes: ctx.res.buffer_srv(meshes, MESH),
                            vertices: ctx.res.buffer_srv(vertices, VERTEX),
                            draws: ctx.res.buffer_srv(draws, DRAW),
                            materials: ctx.res.buffer_srv(materials, MATERIAL),
                            output: ctx.res.uav(view),
                        },
                    )?;
                    ctx.cmd.dispatch(size.0.div_ceil(8), size.1.div_ceil(8), 1);
                    Ok(())
                });
                Some(view)
            }
            _ => None,
        };
        // Auto exposure (M6.8): the scene color's luminance histogram, read back when this frame
        // slot comes around again.
        if frame.auto_exposure {
            let histogram = graph.create_buffer(
                "exposure histogram",
                u64::from(crate::exposure::HISTOGRAM_BINS) * 8,
            );
            let exposure_slot = slot % self.exposure_readback.len();
            self.exposure_readback[exposure_slot].1 = true;
            let readback = graph.import_buffer(
                "exposure readback",
                &self.exposure_readback[exposure_slot].0,
                BufferAccess::CopyDest,
                BufferAccess::CopyDest,
            );
            graph
                .add_pass("exposure")
                .texture(scene_color, TextureUse::Sampled)
                .buffer(histogram, BufferUse::Storage(U32))
                .execute(move |ctx| {
                    let params = ExposureParams {
                        scene_color: ctx.res.srv(scene_color),
                        histogram: ctx.res.buffer_uav(histogram, U32),
                    };
                    ctx.cmd.set_compute_pipeline(&pipelines.exposure_clear);
                    ctx.cmd.set_frame_constants(frame.frame_constants);
                    constants(ctx.cmd, &params)?;
                    ctx.cmd.dispatch(1, 1, 1);
                    ctx.cmd.buffer_barrier(
                        ctx.res.buffer(histogram),
                        BufferAccess::UnorderedAccess,
                        BufferAccess::UnorderedAccess,
                    );
                    ctx.cmd.set_compute_pipeline(&pipelines.exposure_histogram);
                    ctx.cmd.set_frame_constants(frame.frame_constants);
                    constants(ctx.cmd, &params)?;
                    ctx.cmd
                        .dispatch(size.0.div_ceil(16), size.1.div_ceil(16), 1);
                    Ok(())
                });
            graph
                .add_pass("exposure-readback")
                .buffer(histogram, BufferUse::CopySource)
                .buffer(readback, BufferUse::CopyDest)
                .execute(move |ctx| {
                    let dest = ctx.res.buffer(readback);
                    ctx.cmd
                        .copy_buffer_region(dest, 0, ctx.res.buffer(histogram), 0, dest.size());
                    Ok(())
                });
        }
        graph
            .add_pass("vt-feedback")
            .buffer(vt_feedback.requests, BufferUse::CopySource)
            .buffer(vt_feedback.readback, BufferUse::CopyDest)
            .execute(move |ctx| {
                let dest = ctx.res.buffer(vt_feedback.readback);
                ctx.cmd.copy_buffer_region(
                    dest,
                    0,
                    ctx.res.buffer(vt_feedback.requests),
                    0,
                    dest.size(),
                );
                Ok(())
            });
        // Temporal antialiasing (M6.8): this frame's samples and the history into the other
        // history texture, which the resolve pass reads.
        let resolved = match taa_textures {
            Some((velocity, history, next)) => {
                graph
                    .add_pass("taa")
                    .texture(scene_color, TextureUse::Sampled)
                    .texture(velocity, TextureUse::Sampled)
                    .texture(history, TextureUse::Sampled)
                    .texture(next, TextureUse::Storage)
                    .execute(move |ctx| {
                        ctx.cmd.set_compute_pipeline(&pipelines.taa_resolve);
                        ctx.cmd.set_frame_constants(frame.frame_constants);
                        constants(
                            ctx.cmd,
                            &TaaParams {
                                scene_color: ctx.res.srv(scene_color),
                                velocity: ctx.res.srv(velocity),
                                history: ctx.res.srv(history),
                                output: ctx.res.uav(next),
                            },
                        )?;
                        ctx.cmd
                            .dispatch(output.0.div_ceil(8), output.1.div_ceil(8), 1);
                        Ok(())
                    });
                // The temporal instability metric (GI v2 step 0): this frame's resolved colour
                // against the history reprojected, summed per group and read back when this
                // frame slot comes around again.
                let readback_slot = slot % self.stability_readback.len();
                if self.stability && self.stability_readback[readback_slot].buffer.is_some() {
                    let groups_x = output.0.div_ceil(STABILITY_GROUP);
                    let groups_y = output.1.div_ceil(STABILITY_GROUP);
                    let bytes = u64::from(groups_x * groups_y) * 16;
                    let r = &mut self.stability_readback[readback_slot];
                    r.frame = Some(self.frame_index);
                    r.groups = groups_x * groups_y;
                    r.pixels = u64::from(output.0) * u64::from(output.1);
                    let buffer = self.stability_readback[readback_slot]
                        .buffer
                        .as_ref()
                        .expect("checked above");
                    let sums = graph.create_buffer("stability sums", bytes);
                    let readback = graph.import_buffer(
                        "stability readback",
                        buffer,
                        BufferAccess::CopyDest,
                        BufferAccess::CopyDest,
                    );
                    graph
                        .add_pass("stability")
                        .texture(next, TextureUse::Sampled)
                        .texture(velocity, TextureUse::Sampled)
                        .texture(history, TextureUse::Sampled)
                        .buffer(sums, BufferUse::Storage(F32X4))
                        .execute(move |ctx| {
                            ctx.cmd.set_compute_pipeline(&pipelines.stability_measure);
                            ctx.cmd.set_frame_constants(frame.frame_constants);
                            constants(
                                ctx.cmd,
                                &StabilityParams {
                                    current: ctx.res.srv(next),
                                    velocity: ctx.res.srv(velocity),
                                    history: ctx.res.srv(history),
                                    sums: ctx.res.buffer_uav(sums, F32X4),
                                },
                            )?;
                            ctx.cmd.dispatch(groups_x, groups_y, 1);
                            Ok(())
                        });
                    graph
                        .add_pass("stability-readback")
                        .buffer(sums, BufferUse::CopySource)
                        .buffer(readback, BufferUse::CopyDest)
                        .execute(move |ctx| {
                            ctx.cmd.copy_buffer_region(
                                ctx.res.buffer(readback),
                                0,
                                ctx.res.buffer(sums),
                                0,
                                bytes,
                            );
                            Ok(())
                        });
                }
                next
            }
            _ => scene_color,
        };
        let resolved = rt_view.unwrap_or(resolved);
        // Debug views are colours, not light: no tone curve.
        let tonemap = if self.debug_view == DebugView::Off {
            self.tonemapper.shader_value()
        } else {
            0
        };
        graph
            .add_pass("scene-resolve")
            .texture(resolved, TextureUse::Sampled)
            .texture(target, TextureUse::RenderTarget)
            .execute(move |ctx| {
                ctx.cmd.begin_render(&[ctx.res.rtv(target)], None);
                ctx.cmd.set_graphics_pipeline(&pipelines.resolve);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                constants(
                    ctx.cmd,
                    &ResolveParams {
                        scene_color: ctx.res.srv(resolved),
                        tonemap,
                    },
                )?;
                ctx.cmd.draw(3, 1);
                Ok(())
            });
        if let (Some(debug), Some(lines)) = (self.debug_lines.as_ref(), frame.debug_lines) {
            let vis = vis_outputs.map(|o| o.vis);
            let lines_srv = self.debug_lines_srv.index();
            let linear_scale = if self.display.mode != crate::exposure::HdrOutput::Off {
                self.display.paper_white / 80.0
            } else {
                0.0
            };
            let mut pass = graph.add_pass("debug-lines");
            if let Some(vis) = vis {
                pass = pass.texture(vis, TextureUse::Sampled);
            }
            pass.texture(target, TextureUse::RenderTarget)
                .execute(move |ctx| {
                    ctx.cmd.begin_render(&[ctx.res.rtv(target)], None);
                    ctx.cmd.set_graphics_pipeline(&debug.lines);
                    ctx.cmd.set_frame_constants(frame.frame_constants);
                    ctx.cmd
                        .set_constants(&DebugLineParams {
                            lines: lines_srv,
                            first: lines.first,
                            vis: vis.map_or(u32::MAX, |v| ctx.res.srv(v)),
                            hidden: crate::debug::DebugDraw::HIDDEN_ALPHA,
                            vis_size: [size.0, size.1],
                            target_size: [output.0, output.1],
                            jitter: lines.jitter,
                            linear_scale,
                            depth_bias: DEBUG_DEPTH_BIAS,
                            near: lines.near,
                            reserved: [0; 3],
                        })
                        .map_err(|e| invalid(e.0))?;
                    ctx.cmd.draw(6, lines.count);
                    Ok(())
                });
        }
        if let (Some(select), Some(outputs)) = (self.select.as_ref(), vis_outputs) {
            let params = SelectParams {
                vis_size: [size.0, size.1],
                target_size: [output.0, output.1],
                width: OUTLINE_WIDTH,
                fill: OUTLINE_FILL,
                color: OUTLINE_COLOR,
                hover: OUTLINE_HOVER,
                ..SelectParams::default()
            };
            let set = |cmd: &mut fe_rhi_d3d12::CommandList, p: &SelectParams| {
                cmd.set_constants(p).map_err(|e| invalid(e.0))
            };
            if !self.pick_requests.is_empty() {
                let count = self.pick_requests.len().min(MAX_PICKS);
                let requests: Vec<((u32, u32), u32)> = self.pick_requests.drain(..count).collect();
                let pick_slot = slot % self.exposure_readback.len();
                self.pick_readback[pick_slot].1 = requests.iter().map(|r| r.1).collect();
                let readback = graph.import_buffer(
                    "pick readback",
                    &self.pick_readback[pick_slot].0,
                    BufferAccess::CopyDest,
                    BufferAccess::CopyDest,
                );
                let bytes = count as u64 * 8;
                let result = graph.create_buffer("pick", bytes);
                // Each output pixel's centre in the visibility buffer.
                let at = |p: u32, from: u32, to: u32| {
                    ((u64::from(p) * 2 + 1) * u64::from(to) / (u64::from(from.max(1)) * 2))
                        .min(u64::from(to.max(1) - 1)) as u32
                };
                let pixels: Vec<[u32; 2]> = requests
                    .iter()
                    .map(|&(p, _)| [at(p.0, output.0, size.0), at(p.1, output.1, size.1)])
                    .collect();
                graph
                    .add_pass("pick")
                    .texture(outputs.vis, TextureUse::Sampled)
                    .buffer(outputs.clusters, BufferUse::ShaderRead(CLUSTER))
                    .buffer(result, BufferUse::Storage(U32))
                    .execute(move |ctx| {
                        ctx.cmd.set_compute_pipeline(&select.pick);
                        // Each pick writes its own two words: no barrier between them.
                        for (i, &pick_pixel) in pixels.iter().enumerate() {
                            set(
                                ctx.cmd,
                                &SelectParams {
                                    vis: ctx.res.srv(outputs.vis),
                                    clusters: ctx.res.buffer_srv(outputs.clusters, CLUSTER),
                                    pick: ctx.res.buffer_uav(result, U32),
                                    pick_pixel,
                                    pick_index: i as u32,
                                    ..params
                                },
                            )?;
                            ctx.cmd.dispatch(1, 1, 1);
                        }
                        Ok(())
                    });
                graph
                    .add_pass("pick-readback")
                    .buffer(result, BufferUse::CopySource)
                    .buffer(readback, BufferUse::CopyDest)
                    .execute(move |ctx| {
                        ctx.cmd.copy_buffer_region(
                            ctx.res.buffer(readback),
                            0,
                            ctx.res.buffer(result),
                            0,
                            bytes,
                        );
                        Ok(())
                    });
            }
            if frame.outline {
                graph
                    .add_pass("selection-outline")
                    .texture(outputs.vis, TextureUse::Sampled)
                    .buffer(outputs.clusters, BufferUse::ShaderRead(CLUSTER))
                    .buffer(instances, BufferUse::ShaderRead(INSTANCE))
                    .texture(target, TextureUse::RenderTarget)
                    .execute(move |ctx| {
                        ctx.cmd.begin_render(&[ctx.res.rtv(target)], None);
                        ctx.cmd.set_graphics_pipeline(&select.outline);
                        set(
                            ctx.cmd,
                            &SelectParams {
                                vis: ctx.res.srv(outputs.vis),
                                clusters: ctx.res.buffer_srv(outputs.clusters, CLUSTER),
                                instances: ctx.res.buffer_srv(instances, INSTANCE),
                                ..params
                            },
                        )?;
                        ctx.cmd.draw(3, 1);
                        Ok(())
                    });
            }
        }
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
        self.page_ring.submitted(QueueKind::Graphics, fence);
        self.rt.submitted(fence);
    }
}

/// The atmosphere's passes (M6.7, `AtmosphereLuts.hlsli`) into the table buffer `luts`:
/// `sky-luts` (transmittance, then multiple scattering) when the atmosphere changed, and every
/// frame `sky` (the sky view; then the aerial perspective volume and the environment; then the
/// irradiance), with barriers between the steps that read what earlier ones wrote.
fn add_atmosphere_passes<'a>(
    graph: &mut RenderGraph<'a>,
    pipelines: &'a Pipelines,
    luts: ResourceId,
    frame: SceneFrameData,
) {
    use crate::atmosphere::{
        AERIAL_SIZE, ENVIRONMENT_LEVELS, ENVIRONMENT_SIZE, MULTISCATTER_SIZE, SKY_VIEW_SIZE,
        TRANSMITTANCE_SIZE,
    };
    let groups = |(w, h): (u32, u32)| (w.div_ceil(8), h.div_ceil(8));
    let barrier = move |ctx: &mut crate::graph::PassContext<'_>| {
        ctx.cmd.buffer_barrier(
            ctx.res.buffer(luts),
            BufferAccess::UnorderedAccess,
            BufferAccess::UnorderedAccess,
        );
    };
    if frame.atmosphere_tables {
        graph
            .add_pass("sky-luts")
            .buffer(luts, BufferUse::Storage(F32X4))
            .execute(move |ctx| {
                let params = AtmosphereParams {
                    luts: ctx.res.buffer_uav(luts, F32X4),
                };
                let (x, y) = groups(TRANSMITTANCE_SIZE);
                ctx.cmd
                    .set_compute_pipeline(&pipelines.atmosphere_transmittance);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                ctx.cmd.set_constants(&params).map_err(|e| invalid(e.0))?;
                ctx.cmd.dispatch(x, y, 1);
                barrier(ctx);
                ctx.cmd
                    .set_compute_pipeline(&pipelines.atmosphere_multiscatter);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                ctx.cmd.set_constants(&params).map_err(|e| invalid(e.0))?;
                ctx.cmd
                    .dispatch(MULTISCATTER_SIZE.0, MULTISCATTER_SIZE.1, 1);
                Ok(())
            });
    }
    graph
        .add_pass("sky")
        .buffer(luts, BufferUse::Storage(F32X4))
        .execute(move |ctx| {
            let params = AtmosphereParams {
                luts: ctx.res.buffer_uav(luts, F32X4),
            };
            let run = |ctx: &mut crate::graph::PassContext<'_>,
                       pipeline: &ComputePipeline,
                       (x, y, z): (u32, u32, u32)|
             -> Result<()> {
                ctx.cmd.set_compute_pipeline(pipeline);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                ctx.cmd.set_constants(&params).map_err(|e| invalid(e.0))?;
                ctx.cmd.dispatch(x, y, z);
                Ok(())
            };
            let (x, y) = groups(SKY_VIEW_SIZE);
            run(ctx, &pipelines.atmosphere_sky_view, (x, y, 1))?;
            barrier(ctx);
            let (x, y) = groups((AERIAL_SIZE.0, AERIAL_SIZE.1));
            run(ctx, &pipelines.atmosphere_aerial, (x, y, 1))?;
            let (x, y) = groups(ENVIRONMENT_SIZE);
            run(
                ctx,
                &pipelines.atmosphere_environment,
                (x, y, ENVIRONMENT_LEVELS),
            )?;
            barrier(ctx);
            run(ctx, &pipelines.atmosphere_irradiance, (1, 1, 1))?;
            Ok(())
        });
}

/// Virtual texture feedback in the graph: tile stamps, the request list and its readback.
#[derive(Clone, Copy)]
struct VtFeedback {
    stamps: ResourceId,
    requests: ResourceId,
    readback: ResourceId,
}

/// The virtual texture tables in the graph (read through the frame constants).
#[derive(Clone, Copy)]
struct VtTables {
    records: ResourceId,
    pages: ResourceId,
}

/// Passes that sample materials read the virtual texture tables.
trait ReadsVirtualTextures {
    fn virtual_textures(self, vt: VtTables) -> Self;
}

impl ReadsVirtualTextures for crate::graph::PassBuilder<'_, '_> {
    fn virtual_textures(self, vt: VtTables) -> Self {
        self.buffer(
            vt.records,
            BufferUse::ShaderRead(BufferView::Structured {
                stride: GpuVirtualTexture::SIZE as u32,
            }),
        )
        .buffer(
            vt.pages,
            BufferUse::ShaderRead(BufferView::Structured { stride: 4 }),
        )
    }
}

/// Resources the visibility passes use.
#[derive(Clone, Copy)]
struct VisInputs {
    /// Clustered light lists (M6.3), read when shading.
    light_records: ResourceId,
    light_indices: ResourceId,
    instances: ResourceId,
    meshes: ResourceId,
    vertices: ResourceId,
    materials: ResourceId,
    vt: VtTables,
    args: ResourceId,
    chunks: ResourceId,
    indices: ResourceId,
    scene_color: ResourceId,
    vclusters: ResourceId,
    pages: ResourceId,
    readback: Option<ResourceId>,
    bvh_nodes: ResourceId,
    bvh_clusters: ResourceId,
    /// The HZB when occlusion is on this frame.
    hzb: Option<ResourceId>,
    /// Streaming: the page table, group residency, page stamps, this frame's request list and
    /// its readback.
    page_table: ResourceId,
    group_resident: ResourceId,
    page_stamps: ResourceId,
    page_requests: ResourceId,
    request_readback: ResourceId,
    /// Virtual texture feedback: tile stamps and this frame's request list.
    vt_stamps: ResourceId,
    vt_requests: ResourceId,
    /// The atmosphere's lookup tables, if the scene has an atmosphere (M6.7).
    atmosphere: Option<ResourceId>,
    /// With TAA (M6.8): the previous transforms and the velocity texture shading writes.
    motion: Option<(ResourceId, ResourceId)>,
    /// Probe GI (M7.3): the irradiance and visibility atlases shading reads.
    gi: Option<GiResources>,
    /// The probes' light for shading (M7.9): the textures the gather pass writes and shading
    /// reads, and its history.
    gi_gather: Option<GiGatherIds>,
    /// GTAO (M7.6): its depth, raw and blurred textures.
    gtao: Option<(ResourceId, ResourceId, ResourceId)>,
    /// RT reflections (M7.7): the surfaces and weights shading writes.
    reflections: Option<(ResourceId, ResourceId)>,
    /// Volumetric fog (M7.8): its froxels and the integrated volume shading reads.
    fog: Option<FogResources>,
    /// The shading bins (D-031), when shading uses them: the bins (dispatch arguments and
    /// counts) and the tile lists.
    bins: Option<(ResourceId, ResourceId)>,
}

/// The gather pass's textures in a frame's graph ([`GiGatherTextures`]).
#[derive(Debug, Clone, Copy)]
struct GiGatherIds {
    diffuse: ResourceId,
    specular: ResourceId,
    normal: ResourceId,
    /// Last frame's history, read.
    history_read: ResourceId,
    /// This frame's history, written.
    history_write: ResourceId,
}

/// The hierarchical depth buffer and what it holds.
#[derive(Debug)]
struct Hzb {
    buffer: Buffer,
    state: BufferAccess,
    /// The render size it was built for.
    size: (u32, u32),
    /// Built by a frame (so it holds the previous frame's depth for the next one).
    built: bool,
}

/// HZB level sizes: level 0 is half the render size (rounded up), each next one half again.
fn hzb_levels(size: (u32, u32)) -> Vec<(u32, u32)> {
    let mut levels = vec![(size.0.div_ceil(2).max(1), size.1.div_ceil(2).max(1))];
    while levels.len() < MAX_HZB_LEVELS {
        let (w, h) = *levels.last().expect("a level");
        if w == 1 && h == 1 {
            break;
        }
        levels.push((w.div_ceil(2).max(1), h.div_ceil(2).max(1)));
    }
    levels
}

/// The most nodes on one level of a BVH (node 0 the root): a breadth-first queue's size.
fn widest_level(bvh: &[fe_asset::vgeo::BvhNode]) -> u32 {
    let mut level = vec![0u32];
    let mut widest = 1usize;
    while !level.is_empty() {
        let next: Vec<u32> = level
            .iter()
            .filter_map(|n| bvh.get(*n as usize))
            .flat_map(|node| node.children)
            .filter(|c| *c != fe_asset::vgeo::NONE && (*c as usize) < bvh.len())
            .collect();
        widest = widest.max(next.len());
        level = next;
    }
    widest as u32
}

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
const F32: BufferView = BufferView::Structured { stride: 4 };
const F32X4: BufferView = BufferView::Structured { stride: 16 };
const GI_PROBE: BufferView = BufferView::Structured {
    stride: GpuProbe::SIZE as u32,
};
/// The update list's header words before its slots (`Scene.hlsl`'s `CACHE_LIST_HEADER`: 8 words
/// and a histogram of 1024 buckets).
const CACHE_LIST_HEADER: u64 = 8 + 1024;
const CACHE_ENTRY: BufferView = BufferView::Structured {
    stride: GpuCacheEntry::SIZE as u32,
};
const SCREEN_PROBE: BufferView = BufferView::Structured {
    stride: GpuScreenProbe::SIZE as u32,
};
const INDEX: BufferView = BufferView::Structured { stride: 4 };
const DRAW: BufferView = BufferView::Structured {
    stride: GpuDraw::SIZE as u32,
};

/// The screen probes' resources in this frame's graph (GI v2 step 2, imported by `add_passes`)
/// and what the trace needs beyond the visibility passes' inputs.
#[derive(Clone, Copy)]
struct ScreenProbeInputs<'a> {
    trace_pipeline: &'a ComputePipeline,
    filter_pipeline: &'a ComputePipeline,
    /// This frame's and last frame's.
    probes: [ResourceId; 2],
    cells: [ResourceId; 2],
    directions: [ResourceId; 2],
    irradiance: ResourceId,
    tiles: (u32, u32),
    /// Placed and traced this frame (else the gather reads the held ones).
    trace: bool,
    tlas: Option<ResourceId>,
    draws: ResourceId,
}

/// GI's resources in the graph that shading reads: probe GI's atlases and probe states
/// (relocated positions, inactive probes; M7.3, M7.5), or the world radiance cache's keys and
/// entries (GI v2 step 1: read and written as UAVs, the gather allocates entries).
#[derive(Clone, Copy)]
enum GiResources {
    Probes {
        irradiance: ResourceId,
        visibility: ResourceId,
        probes: ResourceId,
    },
    Cache {
        keys: ResourceId,
        entries: ResourceId,
        claims: ResourceId,
    },
}

impl GiResources {
    /// Declares what a pass reading GI's light uses.
    fn declare<'g, 'a>(
        self,
        pass: crate::graph::PassBuilder<'g, 'a>,
    ) -> crate::graph::PassBuilder<'g, 'a> {
        match self {
            GiResources::Probes {
                irradiance,
                visibility,
                probes,
            } => pass
                .texture(irradiance, TextureUse::Sampled)
                .texture(visibility, TextureUse::Sampled)
                .buffer(probes, BufferUse::ShaderRead(GI_PROBE)),
            GiResources::Cache {
                keys,
                entries,
                claims,
            } => pass
                .buffer(keys, BufferUse::Storage(U32))
                .buffer(entries, BufferUse::Storage(CACHE_ENTRY))
                .buffer(claims, BufferUse::Storage(U64)),
        }
    }
}
const MOTION: BufferView = BufferView::Structured {
    stride: GpuMotion::SIZE as u32,
};
/// Shadow cache slot records (`uint4`).
const SLOT_INFO: BufferView = BufferView::Structured { stride: 16 };
/// 64-bit unsigned integers (the cache's claims, 64-bit atomics).
const U64: BufferView = BufferView::Structured { stride: 8 };
/// The material table (raw: rows, then parameter blocks).
const MATERIAL: BufferView = BufferView::Raw;
const CHUNK: BufferView = BufferView::Structured {
    stride: GpuChunk::SIZE as u32,
};
const CLUSTER: BufferView = BufferView::Structured {
    stride: VisCluster::SIZE as u32,
};
const VCLUSTER: BufferView = BufferView::Structured {
    stride: GpuVCluster::SIZE as u32,
};
const BVH_NODE: BufferView = BufferView::Structured {
    stride: GpuBvhNode::SIZE as u32,
};
const RAW: BufferView = BufferView::Raw;

/// The visibility path's per-frame lists and targets.
#[derive(Clone, Copy)]
struct VisLists {
    clusters: ResourceId,
    /// Per region (hardware, software): count, then the raster dispatch's group counts
    /// (indirect arguments at bytes 4 and 20).
    count: ResourceId,
    /// The current raster ranges: hardware end and start, software end and start.
    total: ResourceId,
    /// Virtual instances: the count at element 0, then instance slots.
    vinstances: ResourceId,
    vcount: ResourceId,
    occluded_instances: ResourceId,
    occluded_clusters: ResourceId,
    occlusion_args: ResourceId,
    vis: ResourceId,
}

/// Sets a scene pass's root constants (`ScatterParams`, `CullParams`, ...: one struct per pass).
fn constants<T: fe_gpu_types::GpuStruct>(
    cmd: &mut fe_rhi_d3d12::CommandList,
    params: &T,
) -> Result<()> {
    cmd.set_constants(params).map_err(|e| invalid(e.0))
}

fn set_vis_constants(cmd: &mut fe_rhi_d3d12::CommandList, params: &VisParams) -> Result<()> {
    cmd.set_constants(params).map_err(|e| invalid(e.0))
}

/// The visibility buffer path: clear; pass 1 (cull, select, raster against the previous
/// frame's HZB); with occlusion, the HZB from pass 1's depth, then pass 2 (re-test what pass 1
/// found occluded, raster it) and the final HZB for the next frame; then shade.
fn add_visibility_passes<'a>(
    graph: &mut RenderGraph<'a>,
    vis: &'a VisPipelines,
    r: VisInputs,
    size: (u32, u32),
    frame: SceneFrameData,
    shadows: Option<ShadowInputs<'a>>,
    screen: Option<ScreenProbeInputs<'a>>,
) -> VisOutputs {
    let capacity = frame.cluster_capacity;
    let l = VisLists {
        // The hardware region, then the software region from element `capacity`.
        clusters: graph.create_buffer(
            "visible clusters",
            2 * u64::from(capacity.max(1)) * VisCluster::SIZE as u64,
        ),
        count: graph.create_buffer("visible cluster count", 32),
        total: graph.create_buffer("visible cluster range", 16),
        vinstances: graph.create_buffer(
            "virtual instances",
            u64::from(frame.vinstance_capacity + 1) * 4,
        ),
        vcount: graph.create_buffer("virtual instance count", 16),
        occluded_instances: graph
            .create_buffer("occluded instances", u64::from(frame.slots + 1) * 4),
        occluded_clusters: graph.create_buffer(
            "occluded clusters",
            u64::from(capacity + 1) * VisCluster::SIZE as u64,
        ),
        occlusion_args: graph.create_buffer("occlusion args", 32),
        vis: graph.create_texture(
            "visibility",
            size.0,
            size.1,
            VIS_FORMAT,
            TextureUsage {
                sampled: true,
                storage: true,
                ..TextureUsage::default()
            },
        ),
    };
    let tiles = (size.0.div_ceil(8), size.1.div_ceil(8));
    let mut clear = graph
        .add_pass("vis-clear")
        .texture(l.vis, TextureUse::Storage);
    if let Some(bins) = r.bins {
        clear = clear.buffer(bins.0, BufferUse::Storage(U32));
    }
    clear
        .buffer(l.count, BufferUse::Storage(U32))
        .buffer(l.vcount, BufferUse::Storage(U32))
        .buffer(l.total, BufferUse::Storage(U32))
        .buffer(l.occluded_instances, BufferUse::Storage(U32))
        .buffer(l.occluded_clusters, BufferUse::Storage(CLUSTER))
        .buffer(r.page_requests, BufferUse::Storage(U32))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.clear);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_vis_constants(
                ctx.cmd,
                &VisParams {
                    vis: ctx.res.uav(l.vis),
                    cluster_count: ctx.res.buffer_uav(l.count, U32),
                    vinstance_count: ctx.res.buffer_uav(l.vcount, U32),
                    cluster_total: ctx.res.buffer_uav(l.total, U32),
                    occluded_instances: ctx.res.buffer_uav(l.occluded_instances, U32),
                    occluded_clusters: ctx.res.buffer_uav(l.occluded_clusters, CLUSTER),
                    page_requests: ctx.res.buffer_uav(r.page_requests, U32),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd.dispatch(tiles.0, tiles.1, 1);
            Ok(())
        });
    let passes: &[u32] = if r.hzb.is_some() { &[1, 2] } else { &[1] };
    for &pass in passes {
        if pass == 2 {
            let hzb = r.hzb.expect("pass 2 needs the HZB");
            add_hzb_pass(graph, vis, l, hzb, frame, "hzb-build");
            graph
                .add_pass("occlusion-args")
                .buffer(l.occluded_instances, BufferUse::Storage(U32))
                .buffer(l.occluded_clusters, BufferUse::Storage(CLUSTER))
                .buffer(l.occlusion_args, BufferUse::Storage(U32))
                .buffer(l.vcount, BufferUse::Storage(U32))
                .execute(move |ctx| {
                    ctx.cmd.set_compute_pipeline(&vis.occlusion_args);
                    ctx.cmd.set_frame_constants(frame.frame_constants);
                    set_vis_constants(
                        ctx.cmd,
                        &VisParams {
                            occluded_instances: ctx.res.buffer_uav(l.occluded_instances, U32),
                            occluded_clusters: ctx.res.buffer_uav(l.occluded_clusters, CLUSTER),
                            occlusion_args: ctx.res.buffer_uav(l.occlusion_args, U32),
                            vinstance_count: ctx.res.buffer_uav(l.vcount, U32),
                            ..VisParams::default()
                        },
                    )?;
                    ctx.cmd.dispatch(1, 1, 1);
                    Ok(())
                });
        }
        add_cull_pass(graph, vis, r, l, frame, pass);
        add_select_passes(graph, vis, r, l, frame, pass);
        add_raster_passes(graph, vis, r, l, size, frame, pass);
    }
    if let Some(hzb) = r.hzb {
        add_hzb_pass(graph, vis, l, hzb, frame, "hzb-final");
    }
    // Sun shadows: the shadow map this frame's pixels need, before shading.
    let shadow = shadows
        .filter(|_| frame.shadows)
        .map(|s| add_shadow_passes(graph, vis, s, r, l, size, frame));
    // GTAO (M7.6): the half-resolution horizons from the visibility buffer's depth, then their
    // blur, before shading reads them. The taps read a half-resolution copy of the depth (M7.9:
    // an eighth of the visibility buffer's bytes, so taps far apart stay in the cache).
    if let Some((depths, raw, blurred)) = r.gtao {
        let half = crate::gtao::half_size(size);
        let half_tiles = (half.0.div_ceil(8), half.1.div_ceil(8));
        graph
            .add_pass("gtao-depth")
            .texture(l.vis, TextureUse::Sampled)
            .texture(depths, TextureUse::Storage)
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&vis.gtao_depth);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_vis_constants(
                    ctx.cmd,
                    &VisParams {
                        vis: ctx.res.srv(l.vis),
                        ..VisParams::default()
                    },
                )?;
                ctx.cmd.dispatch(half_tiles.0, half_tiles.1, 1);
                Ok(())
            });
        graph
            .add_pass("gtao")
            .texture(l.vis, TextureUse::Sampled)
            .texture(depths, TextureUse::Sampled)
            .texture(raw, TextureUse::Storage)
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&vis.gtao);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_vis_constants(
                    ctx.cmd,
                    &VisParams {
                        vis: ctx.res.srv(l.vis),
                        ..VisParams::default()
                    },
                )?;
                ctx.cmd.dispatch(half_tiles.0, half_tiles.1, 1);
                Ok(())
            });
        graph
            .add_pass("gtao-blur")
            .texture(raw, TextureUse::Storage)
            .texture(blurred, TextureUse::Storage)
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&vis.gtao_blur);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_vis_constants(ctx.cmd, &VisParams::default())?;
                ctx.cmd.dispatch(half_tiles.0, half_tiles.1, 1);
                Ok(())
            });
    }
    // Volumetric fog (M7.8): the froxels' medium and light (sun and local light shadows from the
    // pages just rendered, the probes), blended into their history, then integrated front to
    // back for shading.
    if let Some(f) = r.fog {
        let (across, down, slices) = f.grid;
        let groups = (across.div_ceil(8), down.div_ceil(8));
        // With probe GI, the ambient light on the coarse grid first.
        if let Some(g) = r.gi {
            g.declare(
                graph
                    .add_pass("fog-ambient")
                    .texture(f.ambient, TextureUse::Storage),
            )
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&vis.fog_ambient);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_vis_constants(ctx.cmd, &VisParams::default())?;
                let (a, b) = (across.div_ceil(2), down.div_ceil(2));
                ctx.cmd.dispatch(a.div_ceil(8), b.div_ceil(8), slices / 2);
                Ok(())
            });
        }
        let mut inject = graph
            .add_pass("fog-inject")
            .texture(f.history_read, TextureUse::Storage)
            .texture(f.history_write, TextureUse::Storage)
            .texture(f.ambient, TextureUse::Storage)
            .buffer(r.light_records, BufferUse::ShaderRead(U32))
            .buffer(r.light_indices, BufferUse::ShaderRead(U32));
        if let Some((atlas, table)) = shadow {
            inject = inject
                .texture(atlas, TextureUse::Sampled)
                .buffer(table, BufferUse::ShaderRead(U32));
        }
        if let Some(atmosphere) = r.atmosphere {
            inject = inject.buffer(atmosphere, BufferUse::ShaderRead(F32X4));
        }
        inject.execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.fog_inject);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_vis_constants(
                ctx.cmd,
                &VisParams {
                    shadow_atlas: shadow.map_or(NO_TEXTURE, |(a, _)| ctx.res.srv(a)),
                    shadow_pages: shadow.map_or(NO_TEXTURE, |(_, t)| ctx.res.buffer_srv(t, U32)),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd.dispatch(groups.0, groups.1, slices);
            Ok(())
        });
        graph
            .add_pass("fog-integrate")
            .texture(f.history_write, TextureUse::Storage)
            .texture(f.integrated, TextureUse::Storage)
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&vis.fog_integrate);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_vis_constants(ctx.cmd, &VisParams::default())?;
                ctx.cmd.dispatch(groups.0, groups.1, 1);
                Ok(())
            });
    }
    // The screen probes (GI v2 step 2): each tile's probe placed on the visibility buffer, then
    // its history, rays (hit-shaded with the world cache) and blend, then the spatial filter
    // between neighbours and the irradiance.
    if let (Some(s), Some(g)) = (screen, r.gi)
        && s.trace
    {
        graph
            .add_pass("gi-screen-place")
            .texture(l.vis, TextureUse::Sampled)
            .buffer(s.probes[0], BufferUse::Storage(SCREEN_PROBE))
            .buffer(s.probes[1], BufferUse::Storage(SCREEN_PROBE))
            .buffer(l.clusters, BufferUse::ShaderRead(CLUSTER))
            .buffer(r.chunks, BufferUse::ShaderRead(CHUNK))
            .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
            .buffer(r.vertices, BufferUse::ShaderRead(VERTEX))
            .buffer(r.indices, BufferUse::ShaderRead(U32))
            .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
            .buffer(r.pages, BufferUse::ShaderRead(RAW))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&vis.screen_probe_place);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_vis_constants(
                    ctx.cmd,
                    &VisParams {
                        vis: ctx.res.srv(l.vis),
                        clusters: ctx.res.buffer_srv(l.clusters, CLUSTER),
                        chunks: ctx.res.buffer_srv(r.chunks, CHUNK),
                        instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                        vertices: ctx.res.buffer_srv(r.vertices, VERTEX),
                        indices: ctx.res.buffer_srv(r.indices, U32),
                        vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                        pages: ctx.res.buffer_srv(r.pages, RAW),
                        ..VisParams::default()
                    },
                )?;
                ctx.cmd.dispatch(s.tiles.0, s.tiles.1, 1);
                Ok(())
            });
        let mut trace = g
            .declare(graph.add_pass("gi-screen-trace"))
            .buffer(s.probes[0], BufferUse::Storage(SCREEN_PROBE))
            .buffer(s.probes[1], BufferUse::Storage(SCREEN_PROBE))
            .buffer(s.cells[0], BufferUse::Storage(F32X4))
            .buffer(s.cells[1], BufferUse::Storage(F32X4))
            .buffer(s.directions[0], BufferUse::Storage(U32))
            .buffer(s.directions[1], BufferUse::Storage(U32))
            .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
            .buffer(r.meshes, BufferUse::ShaderRead(MESH))
            .buffer(r.vertices, BufferUse::ShaderRead(VERTEX))
            .buffer(r.indices, BufferUse::ShaderRead(INDEX))
            .buffer(s.draws, BufferUse::ShaderRead(DRAW))
            .buffer(r.materials, BufferUse::ShaderRead(MATERIAL))
            .virtual_textures(r.vt);
        if let Some(tlas) = s.tlas {
            trace = trace.buffer(tlas, BufferUse::AccelerationStructure);
        }
        if let Some(atmosphere) = r.atmosphere {
            trace = trace.buffer(atmosphere, BufferUse::ShaderRead(F32X4));
        }
        let probes = s.tiles.0 * s.tiles.1;
        trace.execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(s.trace_pipeline);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            constants(
                ctx.cmd,
                &RtParams {
                    instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                    meshes: ctx.res.buffer_srv(r.meshes, MESH),
                    vertices: ctx.res.buffer_srv(r.vertices, VERTEX),
                    draws: ctx.res.buffer_srv(s.draws, DRAW),
                    materials: ctx.res.buffer_srv(r.materials, MATERIAL),
                    output: 0,
                },
            )?;
            ctx.cmd.dispatch(probes, 1, 1);
            Ok(())
        });
        graph
            .add_pass("gi-screen-filter")
            .buffer(s.probes[0], BufferUse::Storage(SCREEN_PROBE))
            .buffer(s.cells[0], BufferUse::Storage(F32X4))
            .buffer(s.directions[0], BufferUse::Storage(U32))
            .buffer(s.irradiance, BufferUse::Storage(F32X4))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(s.filter_pipeline);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                constants(ctx.cmd, &RtParams::default())?;
                ctx.cmd.dispatch(probes, 1, 1);
                Ok(())
            });
    }
    // The probes' light at half resolution (M7.9): shading upsamples it, so the lookup runs at a
    // quarter of the pixels and not at shading's occupancy.
    if let (Some(g), Some(ids)) = (r.gi, r.gi_gather) {
        let half = crate::gtao::half_size(size);
        let half_tiles = (half.0.div_ceil(8), half.1.div_ceil(8));
        let mut gather = graph
            .add_pass("gi-gather")
            .texture(l.vis, TextureUse::Sampled)
            .texture(ids.diffuse, TextureUse::Storage)
            .texture(ids.specular, TextureUse::Storage)
            .texture(ids.normal, TextureUse::Storage)
            .texture(ids.history_read, TextureUse::Sampled)
            .texture(ids.history_write, TextureUse::Storage);
        if let Some(s) = screen {
            gather = gather
                .buffer(s.probes[0], BufferUse::Storage(SCREEN_PROBE))
                .buffer(s.irradiance, BufferUse::Storage(F32X4));
        }
        g.declare(gather)
            .buffer(l.clusters, BufferUse::ShaderRead(CLUSTER))
            .buffer(r.chunks, BufferUse::ShaderRead(CHUNK))
            .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
            .buffer(r.vertices, BufferUse::ShaderRead(VERTEX))
            .buffer(r.indices, BufferUse::ShaderRead(U32))
            .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
            .buffer(r.pages, BufferUse::ShaderRead(RAW))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&vis.gi_gather);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_vis_constants(
                    ctx.cmd,
                    &VisParams {
                        vis: ctx.res.srv(l.vis),
                        clusters: ctx.res.buffer_srv(l.clusters, CLUSTER),
                        chunks: ctx.res.buffer_srv(r.chunks, CHUNK),
                        instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                        vertices: ctx.res.buffer_srv(r.vertices, VERTEX),
                        indices: ctx.res.buffer_srv(r.indices, U32),
                        vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                        pages: ctx.res.buffer_srv(r.pages, RAW),
                        ..VisParams::default()
                    },
                )?;
                ctx.cmd.dispatch(half_tiles.0, half_tiles.1, 1);
                Ok(())
            });
    }
    // Shading bins (D-031): each tile's pixels sorted into bins, the bins' dispatches, then one
    // indirect dispatch per bin over its tiles.
    if let Some(bins) = r.bins {
        graph
            .add_pass("vis-classify")
            .texture(l.vis, TextureUse::Sampled)
            .buffer(l.clusters, BufferUse::ShaderRead(CLUSTER))
            .buffer(r.chunks, BufferUse::ShaderRead(CHUNK))
            .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
            .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
            .buffer(r.materials, BufferUse::ShaderRead(MATERIAL))
            .buffer(bins.0, BufferUse::Storage(U32))
            .buffer(bins.1, BufferUse::Storage(F32X4))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&vis.classify);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_vis_constants(
                    ctx.cmd,
                    &VisParams {
                        vis: ctx.res.srv(l.vis),
                        clusters: ctx.res.buffer_srv(l.clusters, CLUSTER),
                        chunks: ctx.res.buffer_srv(r.chunks, CHUNK),
                        instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                        vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                        materials: ctx.res.buffer_srv(r.materials, MATERIAL),
                        ..VisParams::default()
                    },
                )?;
                ctx.cmd.dispatch(tiles.0, tiles.1, 1);
                Ok(())
            });
        graph
            .add_pass("vis-bin-args")
            .buffer(bins.0, BufferUse::Storage(U32))
            .buffer(bins.1, BufferUse::Storage(F32X4))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&vis.bin_args);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_vis_constants(ctx.cmd, &VisParams::default())?;
                ctx.cmd.dispatch(1, 1, 1);
                Ok(())
            });
    }
    let mut shade = graph.add_pass("vis-shade");
    if let Some(bins) = r.bins {
        shade = shade
            .buffer(bins.0, BufferUse::Indirect)
            .buffer(bins.1, BufferUse::Storage(F32X4));
    }
    let mut shade = shade
        .texture(l.vis, TextureUse::Sampled)
        .texture(r.scene_color, TextureUse::Storage)
        .buffer(r.light_records, BufferUse::ShaderRead(U32))
        .buffer(r.light_indices, BufferUse::ShaderRead(U32))
        .buffer(l.clusters, BufferUse::ShaderRead(CLUSTER))
        .buffer(r.chunks, BufferUse::ShaderRead(CHUNK))
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.vertices, BufferUse::ShaderRead(VERTEX))
        .buffer(r.indices, BufferUse::ShaderRead(U32))
        .buffer(r.materials, BufferUse::ShaderRead(MATERIAL))
        .virtual_textures(r.vt)
        .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
        .buffer(r.pages, BufferUse::ShaderRead(RAW))
        .buffer(r.page_table, BufferUse::ShaderRead(U32))
        .buffer(r.vt_stamps, BufferUse::Storage(U32))
        .buffer(r.vt_requests, BufferUse::Storage(U32));
    if let Some((atlas, table)) = shadow {
        shade = shade
            .texture(atlas, TextureUse::Sampled)
            .buffer(table, BufferUse::ShaderRead(U32));
    }
    if let Some(atmosphere) = r.atmosphere {
        shade = shade.buffer(atmosphere, BufferUse::ShaderRead(F32X4));
    }
    if let Some((motion, velocity)) = r.motion {
        shade = shade
            .buffer(motion, BufferUse::ShaderRead(MOTION))
            .texture(velocity, TextureUse::Storage);
    }
    if let Some(ids) = r.gi_gather {
        shade = shade
            .texture(ids.diffuse, TextureUse::Sampled)
            .texture(ids.specular, TextureUse::Sampled)
            .texture(ids.normal, TextureUse::Sampled);
    }
    if let Some((_, _, blurred)) = r.gtao {
        shade = shade.texture(blurred, TextureUse::Sampled);
    }
    if let Some((surface, weight)) = r.reflections {
        shade = shade
            .texture(surface, TextureUse::Storage)
            .texture(weight, TextureUse::Storage);
    }
    shade.execute(move |ctx| {
        let params = VisParams {
            vis: ctx.res.srv(l.vis),
            scene_color: ctx.res.uav(r.scene_color),
            clusters: ctx.res.buffer_srv(l.clusters, CLUSTER),
            chunks: ctx.res.buffer_srv(r.chunks, CHUNK),
            instances: ctx.res.buffer_srv(r.instances, INSTANCE),
            vertices: ctx.res.buffer_srv(r.vertices, VERTEX),
            indices: ctx.res.buffer_srv(r.indices, U32),
            materials: ctx.res.buffer_srv(r.materials, MATERIAL),
            vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
            pages: ctx.res.buffer_srv(r.pages, RAW),
            page_table: ctx.res.buffer_srv(r.page_table, U32),
            vt_stamps: ctx.res.buffer_uav(r.vt_stamps, U32),
            vt_requests: ctx.res.buffer_uav(r.vt_requests, U32),
            shadow_atlas: shadow.map_or(NO_TEXTURE, |(a, _)| ctx.res.srv(a)),
            shadow_pages: shadow.map_or(NO_TEXTURE, |(_, t)| ctx.res.buffer_srv(t, U32)),
            ..VisParams::default()
        };
        let Some(bins) = r.bins else {
            ctx.cmd.set_compute_pipeline(&vis.shade_all);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_vis_constants(ctx.cmd, &params)?;
            ctx.cmd.dispatch(tiles.0, tiles.1, 1);
            return Ok(());
        };
        for (bin, pipeline) in vis.shade.iter().enumerate() {
            ctx.cmd.set_compute_pipeline(pipeline);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_vis_constants(ctx.cmd, &params)?;
            ctx.cmd.draw_indirect(
                &vis.dispatch,
                1,
                ctx.res.buffer(bins.0),
                bin as u64 * 16,
                None,
            );
        }
        Ok(())
    });
    graph
        .add_pass("vgeo-requests")
        .buffer(r.page_requests, BufferUse::CopySource)
        .buffer(r.request_readback, BufferUse::CopyDest)
        .execute(move |ctx| {
            let dest = ctx.res.buffer(r.request_readback);
            ctx.cmd
                .copy_buffer_region(dest, 0, ctx.res.buffer(r.page_requests), 0, dest.size());
            Ok(())
        });
    if let Some(readback) = r.readback {
        graph
            .add_pass("vis-readback")
            .buffer(l.total, BufferUse::CopySource)
            .buffer(l.clusters, BufferUse::CopySource)
            .buffer(readback, BufferUse::CopyDest)
            .execute(move |ctx| {
                let dest = ctx.res.buffer(readback);
                ctx.cmd
                    .copy_buffer_region(dest, 0, ctx.res.buffer(l.total), 0, 16);
                // Each region: as much as fits half the room.
                let room = (dest.size() - 16) / 2;
                let list = ctx.res.buffer(l.clusters);
                let region = list.size() / 2;
                let bytes = room.min(region);
                ctx.cmd.copy_buffer_region(dest, 16, list, 0, bytes);
                ctx.cmd
                    .copy_buffer_region(dest, 16 + room, list, region, bytes);
                Ok(())
            });
    }
    VisOutputs {
        vis: l.vis,
        clusters: l.clusters,
    }
}

/// What the visibility passes leave for later passes: the visibility buffer and the visible
/// cluster list its payloads index.
#[derive(Debug, Clone, Copy)]
struct VisOutputs {
    vis: ResourceId,
    clusters: ResourceId,
}

const ITEM: BufferView = BufferView::Structured { stride: 16 };
const PAIR: BufferView = BufferView::Structured { stride: 8 };

fn set_shadow_constants(cmd: &mut fe_rhi_d3d12::CommandList, params: &ShadowParams) -> Result<()> {
    cmd.set_constants(params).map_err(|e| invalid(e.0))
}

/// The shadow cache's resources in this frame's graph (imported by `add_passes`, before the
/// scatter upload writes the moved bounds).
#[derive(Clone, Copy)]
struct ShadowInputs<'a> {
    pipelines: &'a ShadowPipelines,
    table: ResourceId,
    slots: ResourceId,
    atlas: ResourceId,
    /// Old and new bounds of this frame's instance updates (none without updates).
    moved: Option<ResourceId>,
}

/// Virtual shadow maps for the sun (M6.4, caching M6.5, `Shadows.hlsl`): forget pages that left
/// the clipmap or that moved instances cover, mark the pages this frame's pixels need, keep the
/// cached ones and allocate the rest, cull casters into (instance, page) pairs for the pages to
/// render, expand those into (chunk or virtual cluster, page) items, clear those pages and
/// rasterize the items; the atlas and the page table for shading.
fn add_shadow_passes<'a>(
    graph: &mut RenderGraph<'a>,
    vis: &'a VisPipelines,
    s: ShadowInputs<'a>,
    r: VisInputs,
    l: VisLists,
    size: (u32, u32),
    frame: SceneFrameData,
) -> (ResourceId, ResourceId) {
    let sp = s.pipelines;
    let (table, slots, atlas) = (s.table, s.slots, s.atlas);
    let virtual_pages = VSM_TABLE_ENTRIES;
    let pool = frame.shadow_pool;
    let marks = graph.create_buffer("vsm marks", u64::from(virtual_pages) * 4);
    let render_list = graph.create_buffer("vsm render list", u64::from(pool + 1) * 4);
    // A total, 16 bucket counts and offsets, then (page, place) per needed page.
    let need = graph.create_buffer("vsm need", u64::from(33 + 2 * virtual_pages) * 4);
    let avail = graph.create_buffer("vsm avail", u64::from(3 * pool + 3) * 4);
    let render_args = graph.create_buffer("vsm render args", 16);
    let pairs = graph.create_buffer("vsm pairs", u64::from(VSM_PAIRS + 1) * 8);
    let pair_args = graph.create_buffer("vsm pair args", 16);
    let items = graph.create_buffer("vsm items", u64::from(VSM_ITEMS) * 16);
    let item_count = graph.create_buffer("vsm item count", 32);
    let item_total = graph.create_buffer("vsm item total", 16);
    let base = ShadowParams {
        item_capacity: VSM_ITEMS,
        pair_capacity: VSM_PAIRS,
        slots_in_use: frame.slots,
        flags: frame.shadow_flags,
        frame_index: frame.shadow_frame,
        ..ShadowParams::default()
    };
    let page_groups = virtual_pages.max(pool).div_ceil(64);
    let pool_groups = pool.div_ceil(64);
    let tiles = (size.0.div_ceil(8), size.1.div_ceil(8));
    graph
        .add_pass("vsm-update")
        .buffer(marks, BufferUse::Storage(U32))
        .buffer(table, BufferUse::Storage(U32))
        .buffer(slots, BufferUse::Storage(SLOT_INFO))
        .buffer(render_list, BufferUse::Storage(U32))
        .buffer(need, BufferUse::Storage(U32))
        .buffer(avail, BufferUse::Storage(U32))
        .buffer(item_count, BufferUse::Storage(U32))
        .buffer(pairs, BufferUse::Storage(PAIR))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&sp.update);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_shadow_constants(
                ctx.cmd,
                &ShadowParams {
                    marks: ctx.res.buffer_uav(marks, U32),
                    page_table: ctx.res.buffer_uav(table, U32),
                    slot_info: ctx.res.buffer_uav(slots, SLOT_INFO),
                    render_list: ctx.res.buffer_uav(render_list, U32),
                    need: ctx.res.buffer_uav(need, U32),
                    avail: ctx.res.buffer_uav(avail, U32),
                    item_count: ctx.res.buffer_uav(item_count, U32),
                    pairs: ctx.res.buffer_uav(pairs, PAIR),
                    ..base
                },
            )?;
            ctx.cmd.dispatch(page_groups, 1, 1);
            Ok(())
        });
    if let Some(moved) = s.moved {
        let count = frame.update_count * 2;
        graph
            .add_pass("vsm-invalidate")
            .buffer(moved, BufferUse::ShaderRead(F32X4))
            .buffer(table, BufferUse::ShaderRead(U32))
            .buffer(slots, BufferUse::Storage(SLOT_INFO))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&sp.invalidate);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_shadow_constants(
                    ctx.cmd,
                    &ShadowParams {
                        moved: ctx.res.buffer_srv(moved, F32X4),
                        moved_count: count,
                        page_table: ctx.res.buffer_srv(table, U32),
                        slot_info: ctx.res.buffer_uav(slots, SLOT_INFO),
                        ..base
                    },
                )?;
                ctx.cmd.dispatch(count.div_ceil(64).max(1), 1, 1);
                Ok(())
            });
    }
    graph
        .add_pass("vsm-mark")
        .texture(l.vis, TextureUse::Sampled)
        .buffer(r.light_records, BufferUse::ShaderRead(U32))
        .buffer(r.light_indices, BufferUse::ShaderRead(U32))
        .buffer(marks, BufferUse::Storage(U32))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&sp.mark);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_shadow_constants(
                ctx.cmd,
                &ShadowParams {
                    vis: ctx.res.srv(l.vis),
                    marks: ctx.res.buffer_uav(marks, U32),
                    ..base
                },
            )?;
            ctx.cmd.dispatch(tiles.0, tiles.1, 1);
            Ok(())
        });
    // Volumetric fog (M7.8): the pages the froxels read, at the levels matching their size.
    if let Some(f) = r.fog {
        let (across, down, slices) = f.grid;
        graph
            .add_pass("vsm-mark-fog")
            .buffer(r.light_records, BufferUse::ShaderRead(U32))
            .buffer(r.light_indices, BufferUse::ShaderRead(U32))
            .buffer(marks, BufferUse::Storage(U32))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&sp.mark_fog);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_shadow_constants(
                    ctx.cmd,
                    &ShadowParams {
                        marks: ctx.res.buffer_uav(marks, U32),
                        ..base
                    },
                )?;
                ctx.cmd
                    .dispatch(across.div_ceil(8), down.div_ceil(8), slices);
                Ok(())
            });
    }
    graph
        .add_pass("vsm-allocate")
        .buffer(marks, BufferUse::ShaderRead(U32))
        .buffer(table, BufferUse::Storage(U32))
        .buffer(slots, BufferUse::Storage(SLOT_INFO))
        .buffer(render_list, BufferUse::Storage(U32))
        .buffer(need, BufferUse::Storage(U32))
        .buffer(avail, BufferUse::Storage(U32))
        .buffer(render_args, BufferUse::Storage(U32))
        .execute(move |ctx| {
            let params = ShadowParams {
                marks: ctx.res.buffer_srv(marks, U32),
                page_table: ctx.res.buffer_uav(table, U32),
                slot_info: ctx.res.buffer_uav(slots, SLOT_INFO),
                render_list: ctx.res.buffer_uav(render_list, U32),
                need: ctx.res.buffer_uav(need, U32),
                avail: ctx.res.buffer_uav(avail, U32),
                render_args: ctx.res.buffer_uav(render_args, U32),
                ..base
            };
            let steps: [(&ComputePipeline, u32); 4] = [
                (&sp.allocate_a, virtual_pages.div_ceil(64)),
                (&sp.allocate_b, pool_groups),
                (&sp.allocate_c, virtual_pages.div_ceil(64)),
                (&sp.render_args, 1),
            ];
            for (i, (pipeline, groups)) in steps.into_iter().enumerate() {
                if i > 0 {
                    // Each step reads what the previous one wrote (lists, slot records, table).
                    for buffer in [table, slots, render_list, need, avail] {
                        ctx.cmd.buffer_barrier(
                            ctx.res.buffer(buffer),
                            BufferAccess::UnorderedAccess,
                            BufferAccess::UnorderedAccess,
                        );
                    }
                }
                ctx.cmd.set_compute_pipeline(pipeline);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_shadow_constants(ctx.cmd, &params)?;
                ctx.cmd.dispatch(groups, 1, 1);
            }
            Ok(())
        });
    graph
        .add_pass("vsm-cull")
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.meshes, BufferUse::ShaderRead(MESH))
        .buffer(table, BufferUse::ShaderRead(U32))
        .buffer(render_list, BufferUse::ShaderRead(U32))
        .buffer(pairs, BufferUse::Storage(PAIR))
        .buffer(pair_args, BufferUse::Storage(U32))
        .execute(move |ctx| {
            let params = ShadowParams {
                instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                meshes: ctx.res.buffer_srv(r.meshes, MESH),
                page_table: ctx.res.buffer_srv(table, U32),
                render_list: ctx.res.buffer_srv(render_list, U32),
                pairs: ctx.res.buffer_uav(pairs, PAIR),
                pair_args: ctx.res.buffer_uav(pair_args, U32),
                ..base
            };
            ctx.cmd.set_compute_pipeline(&sp.cull);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_shadow_constants(ctx.cmd, &params)?;
            ctx.cmd.dispatch(frame.slots.div_ceil(GROUP).max(1), 1, 1);
            ctx.cmd.buffer_barrier(
                ctx.res.buffer(pairs),
                BufferAccess::UnorderedAccess,
                BufferAccess::UnorderedAccess,
            );
            ctx.cmd.set_compute_pipeline(&sp.pair_args);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_shadow_constants(ctx.cmd, &params)?;
            ctx.cmd.dispatch(1, 1, 1);
            Ok(())
        });
    graph
        .add_pass("vsm-expand")
        .buffer(pair_args, BufferUse::Indirect)
        .buffer(pairs, BufferUse::ShaderRead(PAIR))
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.meshes, BufferUse::ShaderRead(MESH))
        .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
        .buffer(r.group_resident, BufferUse::ShaderRead(U32))
        .buffer(r.bvh_nodes, BufferUse::ShaderRead(BVH_NODE))
        .buffer(r.bvh_clusters, BufferUse::ShaderRead(U32))
        .buffer(items, BufferUse::Storage(ITEM))
        .buffer(item_count, BufferUse::Storage(U32))
        .buffer(item_total, BufferUse::Storage(U32))
        .execute(move |ctx| {
            let params = ShadowParams {
                pairs: ctx.res.buffer_srv(pairs, PAIR),
                instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                meshes: ctx.res.buffer_srv(r.meshes, MESH),
                vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                group_resident: ctx.res.buffer_srv(r.group_resident, U32),
                bvh_nodes: ctx.res.buffer_srv(r.bvh_nodes, BVH_NODE),
                bvh_clusters: ctx.res.buffer_srv(r.bvh_clusters, U32),
                items: ctx.res.buffer_uav(items, ITEM),
                item_count: ctx.res.buffer_uav(item_count, U32),
                item_total: ctx.res.buffer_uav(item_total, U32),
                ..base
            };
            ctx.cmd.set_compute_pipeline(&sp.expand);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_shadow_constants(ctx.cmd, &params)?;
            ctx.cmd
                .draw_indirect(&vis.dispatch, 1, ctx.res.buffer(pair_args), 4, None);
            ctx.cmd.buffer_barrier(
                ctx.res.buffer(item_count),
                BufferAccess::UnorderedAccess,
                BufferAccess::UnorderedAccess,
            );
            ctx.cmd.set_compute_pipeline(&sp.args);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_shadow_constants(ctx.cmd, &params)?;
            ctx.cmd.dispatch(1, 1, 1);
            Ok(())
        });
    graph
        .add_pass("vsm-render")
        .texture(atlas, TextureUse::DepthWrite)
        .buffer(render_args, BufferUse::Indirect)
        .buffer(render_list, BufferUse::ShaderRead(U32))
        .buffer(item_count, BufferUse::Indirect)
        .buffer(item_total, BufferUse::ShaderRead(U32))
        .buffer(items, BufferUse::ShaderRead(ITEM))
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.chunks, BufferUse::ShaderRead(CHUNK))
        .buffer(r.vertices, BufferUse::ShaderRead(VERTEX))
        .buffer(r.indices, BufferUse::ShaderRead(U32))
        .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
        .buffer(r.pages, BufferUse::ShaderRead(RAW))
        .buffer(r.page_table, BufferUse::ShaderRead(U32))
        .execute(move |ctx| {
            // The atlas keeps cached pages: no clear, the pages to render are cleared first.
            ctx.cmd
                .begin_render_depth(&[], None, Some(ctx.res.dsv(atlas)), None);
            let params = ShadowParams {
                render_list: ctx.res.buffer_srv(render_list, U32),
                item_total: ctx.res.buffer_srv(item_total, U32),
                items: ctx.res.buffer_srv(items, ITEM),
                instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                chunks: ctx.res.buffer_srv(r.chunks, CHUNK),
                vertices: ctx.res.buffer_srv(r.vertices, VERTEX),
                indices: ctx.res.buffer_srv(r.indices, U32),
                vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                vgeo_pages: ctx.res.buffer_srv(r.pages, RAW),
                vgeo_table: ctx.res.buffer_srv(r.page_table, U32),
                ..base
            };
            ctx.cmd.set_graphics_pipeline(&sp.clear);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_shadow_constants(ctx.cmd, &params)?;
            ctx.cmd
                .draw_indirect(&vis.signature, 1, ctx.res.buffer(render_args), 0, None);
            ctx.cmd.set_graphics_pipeline(&sp.render);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_shadow_constants(ctx.cmd, &params)?;
            ctx.cmd
                .draw_indirect(&vis.signature, 1, ctx.res.buffer(item_count), 8, None);
            Ok(())
        });
    (atlas, table)
}

fn pass_name(base: &str, pass: u32) -> String {
    if pass == 1 {
        base.to_owned()
    } else {
        format!("{base}-{pass}")
    }
}

/// Instances: pass 1 tests every slot, pass 2 the ones pass 1 found occluded (indirect).
fn add_cull_pass<'a>(
    graph: &mut RenderGraph<'a>,
    vis: &'a VisPipelines,
    r: VisInputs,
    l: VisLists,
    frame: SceneFrameData,
    pass: u32,
) {
    let mut builder = graph
        .add_pass(&pass_name("cull-clusters", pass))
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.meshes, BufferUse::ShaderRead(MESH))
        .buffer(r.chunks, BufferUse::ShaderRead(CHUNK))
        .buffer(r.materials, BufferUse::ShaderRead(MATERIAL))
        .virtual_textures(r.vt)
        .buffer(r.args, BufferUse::Storage(ARGS))
        .buffer(l.count, BufferUse::Storage(U32))
        .buffer(l.clusters, BufferUse::Storage(CLUSTER))
        .buffer(l.vcount, BufferUse::Storage(U32))
        .buffer(l.vinstances, BufferUse::Storage(U32))
        .buffer(l.occluded_instances, BufferUse::Storage(U32));
    if let Some(hzb) = r.hzb {
        builder = builder.buffer(hzb, BufferUse::ShaderRead(F32));
    }
    if pass == 2 {
        builder = builder.buffer(l.occlusion_args, BufferUse::Indirect);
    }
    builder.execute(move |ctx| {
        ctx.cmd.set_compute_pipeline(&vis.cull);
        ctx.cmd.set_frame_constants(frame.frame_constants);
        set_vis_constants(
            ctx.cmd,
            &VisParams {
                instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                meshes: ctx.res.buffer_srv(r.meshes, MESH),
                chunks: ctx.res.buffer_srv(r.chunks, CHUNK),
                materials: ctx.res.buffer_srv(r.materials, MATERIAL),
                args: ctx.res.buffer_uav(r.args, ARGS),
                cluster_count: ctx.res.buffer_uav(l.count, U32),
                clusters: ctx.res.buffer_uav(l.clusters, CLUSTER),
                vinstance_count: ctx.res.buffer_uav(l.vcount, U32),
                vinstances: ctx.res.buffer_uav(l.vinstances, U32),
                occluded_instances: ctx.res.buffer_uav(l.occluded_instances, U32),
                hzb: r.hzb.map_or(0, |h| ctx.res.buffer_srv(h, F32)),
                pass,
                ..VisParams::default()
            },
        )?;
        if pass == 2 {
            ctx.cmd
                .draw_indirect(&vis.dispatch, 1, ctx.res.buffer(l.occlusion_args), 0, None);
        } else {
            ctx.cmd.dispatch(frame.slots.div_ceil(GROUP).max(1), 1, 1);
        }
        Ok(())
    });
}

/// Virtual instances: the selection dispatch's arguments, the BVH selection, and in pass 2
/// the re-test of the clusters pass 1 found occluded.
fn add_select_passes<'a>(
    graph: &mut RenderGraph<'a>,
    vis: &'a VisPipelines,
    r: VisInputs,
    l: VisLists,
    frame: SceneFrameData,
    pass: u32,
) {
    graph
        .add_pass(&pass_name("vinstance-args", pass))
        .buffer(l.vcount, BufferUse::Storage(U32))
        .buffer(l.vinstances, BufferUse::Storage(U32))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.vinstance_args);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_vis_constants(
                ctx.cmd,
                &VisParams {
                    vinstance_count: ctx.res.buffer_uav(l.vcount, U32),
                    vinstances: ctx.res.buffer_uav(l.vinstances, U32),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd.dispatch(1, 1, 1);
            Ok(())
        });
    let mut select = graph
        .add_pass(&pass_name("select-clusters", pass))
        .buffer(l.vcount, BufferUse::Indirect)
        .buffer(l.vinstances, BufferUse::ShaderRead(U32))
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.meshes, BufferUse::ShaderRead(MESH))
        .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
        .buffer(r.materials, BufferUse::ShaderRead(MATERIAL))
        .virtual_textures(r.vt)
        .buffer(r.bvh_nodes, BufferUse::ShaderRead(BVH_NODE))
        .buffer(r.bvh_clusters, BufferUse::ShaderRead(U32))
        .buffer(l.count, BufferUse::Storage(U32))
        .buffer(l.clusters, BufferUse::Storage(CLUSTER))
        .buffer(l.occluded_clusters, BufferUse::Storage(CLUSTER))
        .buffer(r.group_resident, BufferUse::ShaderRead(U32))
        .buffer(r.page_stamps, BufferUse::Storage(U32))
        .buffer(r.page_requests, BufferUse::Storage(U32));
    if let Some(hzb) = r.hzb {
        select = select.buffer(hzb, BufferUse::ShaderRead(F32));
    }
    select.execute(move |ctx| {
        ctx.cmd.set_compute_pipeline(&vis.select);
        ctx.cmd.set_frame_constants(frame.frame_constants);
        set_vis_constants(
            ctx.cmd,
            &VisParams {
                vinstances: ctx.res.buffer_srv(l.vinstances, U32),
                instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                meshes: ctx.res.buffer_srv(r.meshes, MESH),
                vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                materials: ctx.res.buffer_srv(r.materials, MATERIAL),
                bvh_nodes: ctx.res.buffer_srv(r.bvh_nodes, BVH_NODE),
                bvh_clusters: ctx.res.buffer_srv(r.bvh_clusters, U32),
                cluster_count: ctx.res.buffer_uav(l.count, U32),
                clusters: ctx.res.buffer_uav(l.clusters, CLUSTER),
                occluded_clusters: ctx.res.buffer_uav(l.occluded_clusters, CLUSTER),
                hzb: r.hzb.map_or(0, |h| ctx.res.buffer_srv(h, F32)),
                group_resident: ctx.res.buffer_srv(r.group_resident, U32),
                page_stamps: ctx.res.buffer_uav(r.page_stamps, U32),
                page_requests: ctx.res.buffer_uav(r.page_requests, U32),
                pass,
                ..VisParams::default()
            },
        )?;
        ctx.cmd
            .draw_indirect(&vis.dispatch, 1, ctx.res.buffer(l.vcount), 4, None);
        Ok(())
    });
    if pass == 2 {
        let hzb = r.hzb.expect("pass 2 needs the HZB");
        graph
            .add_pass("retest-clusters")
            .buffer(l.occlusion_args, BufferUse::Indirect)
            .buffer(l.occluded_clusters, BufferUse::ShaderRead(CLUSTER))
            .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
            .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
            .buffer(r.materials, BufferUse::ShaderRead(MATERIAL))
            .virtual_textures(r.vt)
            .virtual_textures(r.vt)
            .buffer(hzb, BufferUse::ShaderRead(F32))
            .buffer(l.count, BufferUse::Storage(U32))
            .buffer(l.clusters, BufferUse::Storage(CLUSTER))
            .execute(move |ctx| {
                ctx.cmd.set_compute_pipeline(&vis.retest);
                ctx.cmd.set_frame_constants(frame.frame_constants);
                set_vis_constants(
                    ctx.cmd,
                    &VisParams {
                        occluded_clusters: ctx.res.buffer_srv(l.occluded_clusters, CLUSTER),
                        instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                        vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                        materials: ctx.res.buffer_srv(r.materials, MATERIAL),
                        hzb: ctx.res.buffer_srv(hzb, F32),
                        cluster_count: ctx.res.buffer_uav(l.count, U32),
                        clusters: ctx.res.buffer_uav(l.clusters, CLUSTER),
                        pass,
                        ..VisParams::default()
                    },
                )?;
                ctx.cmd
                    .draw_indirect(&vis.dispatch, 1, ctx.res.buffer(l.occlusion_args), 16, None);
                Ok(())
            });
    }
}

/// This pass's ranges of the visible cluster list: their dispatches, then the hardware raster
/// (mesh shaders) and the software raster (compute) into the same visibility buffer.
fn add_raster_passes<'a>(
    graph: &mut RenderGraph<'a>,
    vis: &'a VisPipelines,
    r: VisInputs,
    l: VisLists,
    size: (u32, u32),
    frame: SceneFrameData,
    pass: u32,
) {
    graph
        .add_pass(&pass_name("cluster-args", pass))
        .buffer(l.count, BufferUse::Storage(U32))
        .buffer(l.total, BufferUse::Storage(U32))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.args);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_vis_constants(
                ctx.cmd,
                &VisParams {
                    cluster_count: ctx.res.buffer_uav(l.count, U32),
                    cluster_total: ctx.res.buffer_uav(l.total, U32),
                    pass,
                    ..VisParams::default()
                },
            )?;
            ctx.cmd.dispatch(1, 1, 1);
            Ok(())
        });
    graph
        .add_pass(&pass_name("vis-raster", pass))
        .texture(l.vis, TextureUse::Storage)
        .buffer(l.count, BufferUse::Indirect)
        .buffer(l.total, BufferUse::ShaderRead(U32))
        .buffer(l.clusters, BufferUse::ShaderRead(CLUSTER))
        .buffer(r.chunks, BufferUse::ShaderRead(CHUNK))
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.vertices, BufferUse::ShaderRead(VERTEX))
        .buffer(r.indices, BufferUse::ShaderRead(U32))
        .buffer(r.materials, BufferUse::ShaderRead(MATERIAL))
        .virtual_textures(r.vt)
        .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
        .buffer(r.pages, BufferUse::ShaderRead(RAW))
        .buffer(r.page_table, BufferUse::ShaderRead(U32))
        .execute(move |ctx| {
            ctx.cmd.begin_render_size(size);
            ctx.cmd.set_graphics_pipeline(&vis.raster);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_vis_constants(
                ctx.cmd,
                &VisParams {
                    vis: ctx.res.uav(l.vis),
                    cluster_total: ctx.res.buffer_srv(l.total, U32),
                    clusters: ctx.res.buffer_srv(l.clusters, CLUSTER),
                    chunks: ctx.res.buffer_srv(r.chunks, CHUNK),
                    instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                    vertices: ctx.res.buffer_srv(r.vertices, VERTEX),
                    indices: ctx.res.buffer_srv(r.indices, U32),
                    materials: ctx.res.buffer_srv(r.materials, MATERIAL),
                    vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                    pages: ctx.res.buffer_srv(r.pages, RAW),
                    page_table: ctx.res.buffer_srv(r.page_table, U32),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd
                .draw_indirect(&vis.signature, 1, ctx.res.buffer(l.count), 4, None);
            Ok(())
        });
    graph
        .add_pass(&pass_name("vis-raster-sw", pass))
        .texture(l.vis, TextureUse::Storage)
        .buffer(l.count, BufferUse::Indirect)
        .buffer(l.total, BufferUse::ShaderRead(U32))
        .buffer(l.clusters, BufferUse::ShaderRead(CLUSTER))
        .buffer(r.chunks, BufferUse::ShaderRead(CHUNK))
        .buffer(r.instances, BufferUse::ShaderRead(INSTANCE))
        .buffer(r.vertices, BufferUse::ShaderRead(VERTEX))
        .buffer(r.indices, BufferUse::ShaderRead(U32))
        .buffer(r.vclusters, BufferUse::ShaderRead(VCLUSTER))
        .buffer(r.pages, BufferUse::ShaderRead(RAW))
        .buffer(r.page_table, BufferUse::ShaderRead(U32))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.software);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            set_vis_constants(
                ctx.cmd,
                &VisParams {
                    vis: ctx.res.uav(l.vis),
                    cluster_total: ctx.res.buffer_srv(l.total, U32),
                    clusters: ctx.res.buffer_srv(l.clusters, CLUSTER),
                    chunks: ctx.res.buffer_srv(r.chunks, CHUNK),
                    instances: ctx.res.buffer_srv(r.instances, INSTANCE),
                    vertices: ctx.res.buffer_srv(r.vertices, VERTEX),
                    indices: ctx.res.buffer_srv(r.indices, U32),
                    vclusters: ctx.res.buffer_srv(r.vclusters, VCLUSTER),
                    pages: ctx.res.buffer_srv(r.pages, RAW),
                    page_table: ctx.res.buffer_srv(r.page_table, U32),
                    ..VisParams::default()
                },
            )?;
            ctx.cmd
                .draw_indirect(&vis.dispatch, 1, ctx.res.buffer(l.count), 20, None);
            Ok(())
        });
}

/// Every HZB level from the visibility buffer's depth (a dispatch per level, UAV barriers in
/// between).
fn add_hzb_pass<'a>(
    graph: &mut RenderGraph<'a>,
    vis: &'a VisPipelines,
    l: VisLists,
    hzb: ResourceId,
    frame: SceneFrameData,
    name: &str,
) {
    graph
        .add_pass(name)
        .texture(l.vis, TextureUse::Sampled)
        .buffer(hzb, BufferUse::Storage(F32))
        .execute(move |ctx| {
            ctx.cmd.set_compute_pipeline(&vis.hzb);
            ctx.cmd.set_frame_constants(frame.frame_constants);
            let levels = hzb_levels(frame.size);
            for (level, (w, h)) in levels.iter().enumerate() {
                if level > 0 {
                    ctx.cmd.buffer_barrier(
                        ctx.res.buffer(hzb),
                        BufferAccess::UnorderedAccess,
                        BufferAccess::UnorderedAccess,
                    );
                }
                set_vis_constants(
                    ctx.cmd,
                    &VisParams {
                        vis: ctx.res.srv(l.vis),
                        hzb: ctx.res.buffer_uav(hzb, F32),
                        hzb_level: level as u32,
                        ..VisParams::default()
                    },
                )?;
                ctx.cmd.dispatch(w.div_ceil(8), h.div_ceil(8), 1);
            }
            Ok(())
        });
}

/// Little-endian bytes of `values` (a `StructuredBuffer<uint>`).
fn u32_bytes(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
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
    upload_static_sized(device, bytes, bytes.len() as u64, name)
}

/// A GPU buffer of `size` bytes (at least `bytes`) starting with `bytes` (waits for the copy).
fn upload_static_sized(device: &Device, bytes: &[u8], size: u64, name: &str) -> Result<Buffer> {
    let size = size.max(bytes.len() as u64).max(16);
    let buffer = device.create_buffer(size, MemoryKind::Gpu, name)?;
    let copy = (bytes.len() as u64).max(16);
    let mut upload = device.create_buffer(copy, MemoryKind::Upload, &format!("{name}.upload"))?;
    upload.upload_mut()[..bytes.len()].copy_from_slice(bytes);
    let mut cmd = device.command_list(QueueKind::Graphics)?;
    cmd.copy_buffer_region(&buffer, 0, &upload, 0, copy);
    let done = device.submit(cmd)?;
    device.wait(QueueKind::Graphics, done, UPLOAD_TIMEOUT_MS)?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hzb_levels_halve_down_to_one_texel() {
        let levels = hzb_levels((1280, 720));
        assert_eq!(levels[0], (640, 360));
        assert_eq!(levels[1], (320, 180));
        assert_eq!(*levels.last().expect("levels"), (1, 1));
        // Odd sizes round up, so every pixel is under some texel.
        let odd = hzb_levels((641, 359));
        assert_eq!(odd[0], (321, 180));
        assert_eq!(odd[1], (161, 90));
        assert_eq!(hzb_levels((1, 1)), vec![(1, 1)]);
        assert!(hzb_levels((16384, 16384)).len() <= MAX_HZB_LEVELS);
    }

    #[test]
    fn the_widest_bvh_level_sizes_the_traversal_queue() {
        use fe_asset::vgeo::{BvhNode, LodSphere, NONE};
        let node = |children: [u32; 4]| BvhNode {
            bounds: [0.0; 4],
            lod: LodSphere {
                center: [0.0; 3],
                radius: 0.0,
                error: 0.0,
            },
            children,
            first_cluster: 0,
            cluster_count: u32::from(children == [NONE; 4]),
        };
        // Root → 3 inner nodes → 2 + 4 + 1 leaves: the widest level holds 7.
        let bvh = vec![
            node([1, 2, 3, NONE]),
            node([4, 5, NONE, NONE]),
            node([6, 7, 8, 9]),
            node([10, NONE, NONE, NONE]),
            node([NONE; 4]),
            node([NONE; 4]),
            node([NONE; 4]),
            node([NONE; 4]),
            node([NONE; 4]),
            node([NONE; 4]),
            node([NONE; 4]),
        ];
        assert_eq!(widest_level(&bvh), 7);
        assert_eq!(widest_level(&bvh[4..5]), 1);
    }
}
