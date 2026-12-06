//! Backend-neutral RHI types (D-004, [rhi.md](../../../docs/features/rhi.md)).
//!
//! Backends (`fe_rhi_d3d12` now; Vulkan and Metal in M12; console backends in private repos)
//! implement the same API with static dispatch. This crate holds what every backend and every
//! consumer shares: adapter descriptions, capabilities, the minimum hardware baseline (D-003)
//! and error types. It has no platform code, so all of it is unit-testable anywhere.

use std::fmt;

use serde::{Serialize, Serializer};

/// GPU vendor, from the PCI vendor ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    /// Microsoft software adapters (WARP, Basic Render Driver).
    Microsoft,
    Qualcomm,
    Apple,
    Other,
}

impl Vendor {
    pub const fn from_pci_id(id: u32) -> Vendor {
        match id {
            0x10DE => Vendor::Nvidia,
            0x1002 | 0x1022 => Vendor::Amd,
            0x8086 => Vendor::Intel,
            0x1414 => Vendor::Microsoft,
            0x5143 | 0x4D4F_4351 => Vendor::Qualcomm,
            0x106B => Vendor::Apple,
            _ => Vendor::Other,
        }
    }
}

/// Hardware GPU or a software rasterizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AdapterKind {
    Hardware,
    /// WARP or another software adapter: correct but slow; for tests and CI only.
    Software,
}

/// A `major.minor` version (feature level, shader model, ray tracing tier, â€¦).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Version {
    pub major: u8,
    pub minor: u8,
}

impl Version {
    pub const fn new(major: u8, minor: u8) -> Version {
        Version { major, minor }
    }

    /// `0.0`: the feature is not supported at all.
    pub const NONE: Version = Version::new(0, 0);
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// One GPU adapter as the OS reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdapterInfo {
    /// Position in the backend's high-performance-first enumeration (`--gpu <index>`).
    pub index: u32,
    pub name: String,
    pub vendor: Vendor,
    pub vendor_id: u32,
    pub device_id: u32,
    pub kind: AdapterKind,
    pub dedicated_video_memory: u64,
    pub shared_system_memory: u64,
    /// User-mode driver version as Windows shows it (e.g. `32.0.16.1714`).
    pub driver_version: Option<String>,
}

impl AdapterInfo {
    /// Short human-readable description for logs and crash context.
    pub fn summary(&self) -> String {
        let driver = self.driver_version.as_deref().unwrap_or("unknown driver");
        format!(
            "{} ({:?}, {} MiB VRAM, driver {driver})",
            self.name,
            self.kind,
            self.dedicated_video_memory / (1024 * 1024)
        )
    }
}

/// What a device supports, normalized across backends.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct Capabilities {
    /// D3D feature level (e.g. `12.2`).
    pub feature_level: Version,
    pub shader_model: Version,
    /// Bindless resource binding tier (3 = fully bindless).
    pub resource_binding_tier: u8,
    /// Mesh shader tier (0 = none, 1 = tier 1).
    pub mesh_shader_tier: u8,
    /// DXR tier (`0.0` = none, `1.0`, `1.1` = inline ray queries).
    pub raytracing_tier: Version,
    /// 64-bit atomics on typed resources (SM 6.6).
    pub atomic_int64_typed_resource: bool,
    /// 64-bit atomics on resources reached through the descriptor heap (bindless).
    pub atomic_int64_descriptor_heap_resource: bool,
    pub atomic_int64_group_shared: bool,
    /// D3D12 Enhanced Barriers (layouts + sync + access).
    pub enhanced_barriers: bool,
    /// Sampler feedback tier (`0.0` = none, `0.9`, `1.0`); optional (D-003).
    pub sampler_feedback_tier: Version,
    /// Variable rate shading tier (0, 1, 2).
    pub variable_shading_rate_tier: u8,
    pub wave_ops: bool,
    pub wave_lane_count_min: u32,
    pub wave_lane_count_max: u32,
    /// CPU-visible VRAM heaps (ReBAR), for direct uploads.
    pub gpu_upload_heap: bool,
    /// Unified memory architecture (integrated GPU).
    pub uma: bool,
    pub highest_root_signature: Version,
}

/// One unmet baseline requirement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unmet {
    pub requirement: &'static str,
    pub required: String,
    pub found: String,
}

impl fmt::Display for Unmet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (requires {}, found {})",
            self.requirement, self.required, self.found
        )
    }
}

/// Minimum capabilities a GPU must have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Baseline {
    pub feature_level: Version,
    pub shader_model: Version,
    pub resource_binding_tier: u8,
    pub mesh_shader_tier: u8,
    pub raytracing_tier: Version,
    pub atomic_int64: bool,
    pub enhanced_barriers: bool,
}

impl Baseline {
    /// D-003: DirectX 12 Ultimate class hardware (NVIDIA Turing / AMD RDNA2 / Intel Arc and
    /// newer) with a driver recent enough for Enhanced Barriers.
    pub const D003: Baseline = Baseline {
        feature_level: Version::new(12, 2),
        shader_model: Version::new(6, 6),
        resource_binding_tier: 3,
        mesh_shader_tier: 1,
        raytracing_tier: Version::new(1, 1),
        atomic_int64: true,
        enhanced_barriers: true,
    };

    /// Every requirement `caps` does not meet (empty = the baseline is met).
    pub fn check(&self, caps: &Capabilities) -> Vec<Unmet> {
        let mut unmet = Vec::new();
        let mut require = |ok: bool, requirement: &'static str, required: String, found: String| {
            if !ok {
                unmet.push(Unmet {
                    requirement,
                    required,
                    found,
                });
            }
        };
        require(
            caps.feature_level >= self.feature_level,
            "feature level",
            self.feature_level.to_string(),
            caps.feature_level.to_string(),
        );
        require(
            caps.shader_model >= self.shader_model,
            "shader model",
            self.shader_model.to_string(),
            caps.shader_model.to_string(),
        );
        require(
            caps.resource_binding_tier >= self.resource_binding_tier,
            "resource binding tier",
            self.resource_binding_tier.to_string(),
            caps.resource_binding_tier.to_string(),
        );
        require(
            caps.mesh_shader_tier >= self.mesh_shader_tier,
            "mesh shader tier",
            self.mesh_shader_tier.to_string(),
            caps.mesh_shader_tier.to_string(),
        );
        require(
            caps.raytracing_tier >= self.raytracing_tier,
            "ray tracing tier",
            self.raytracing_tier.to_string(),
            caps.raytracing_tier.to_string(),
        );
        let atomics =
            caps.atomic_int64_typed_resource && caps.atomic_int64_descriptor_heap_resource;
        require(
            atomics || !self.atomic_int64,
            "64-bit atomics (typed + descriptor heap resources)",
            "yes".to_owned(),
            format!(
                "typed={} heap={}",
                caps.atomic_int64_typed_resource, caps.atomic_int64_descriptor_heap_resource
            ),
        );
        require(
            caps.enhanced_barriers || !self.enhanced_barriers,
            "enhanced barriers",
            "yes".to_owned(),
            "no (update the GPU driver)".to_owned(),
        );
        unmet
    }
}

/// Which adapter to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdapterSelect {
    /// The first hardware adapter, in high-performance order, that meets the baseline.
    #[default]
    Auto,
    /// A specific adapter by enumeration index; it must meet the baseline.
    Index(u32),
    /// The WARP software rasterizer. Allowed below the baseline (with a warning): it is a test
    /// device, for CI machines without a GPU.
    Warp,
}

impl AdapterSelect {
    /// Parses `auto`, `warp` or an adapter index.
    pub fn parse(value: &str) -> Option<AdapterSelect> {
        match value {
            "auto" => Some(AdapterSelect::Auto),
            "warp" => Some(AdapterSelect::Warp),
            index => index.parse().ok().map(AdapterSelect::Index),
        }
    }
}

impl fmt::Display for AdapterSelect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AdapterSelect::Auto => f.write_str("auto"),
            AdapterSelect::Index(i) => write!(f, "{i}"),
            AdapterSelect::Warp => f.write_str("warp"),
        }
    }
}

/// Graphics API validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DebugLevel {
    #[default]
    Off,
    /// API validation (D3D12 debug layer). Every GPU test runs with it.
    Layer,
    /// API validation plus GPU-based validation (much slower; catches bindless misuse).
    GpuValidation,
}

impl DebugLevel {
    /// Parses `off`, `layer` or `gbv`.
    pub fn parse(value: &str) -> Option<DebugLevel> {
        match value {
            "off" => Some(DebugLevel::Off),
            "layer" => Some(DebugLevel::Layer),
            "gbv" => Some(DebugLevel::GpuValidation),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            DebugLevel::Off => "off",
            DebugLevel::Layer => "layer",
            DebugLevel::GpuValidation => "gbv",
        }
    }
}

/// Process-wide graphics API setup. Validation and device-removed diagnostics must be
/// configured before the first device exists, so they belong to the instance, not the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstanceDesc {
    pub debug: DebugLevel,
    /// Device-removed diagnostics (D3D12 DRED: auto-breadcrumbs + page fault reports).
    pub dred: bool,
}

impl Default for InstanceDesc {
    fn default() -> Self {
        InstanceDesc {
            debug: DebugLevel::Off,
            dred: true,
        }
    }
}

/// Texture formats (grows with the renderer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Format {
    /// 8-bit BGRA, values already sRGB-encoded (swapchains, the CPU canvas).
    Bgra8Unorm,
    Rgba8Unorm,
    /// 8-bit RGBA, sampled with sRGB → linear conversion.
    Rgba8UnormSrgb,
    R8Unorm,
    R32Uint,
    /// Two 32-bit unsigned integers; as a UAV, `RWTexture2D<uint64_t>` for 64-bit atomics
    /// (the visibility buffer).
    Rg32Uint,
    R32Float,
    Rgba16Float,
    Rgba32Float,
    /// Four 32-bit unsigned integers (packed records, such as the GI gather's history).
    Rgba32Uint,
    /// 10 bits per colour channel and 2 of alpha (HDR10 swapchains: PQ-encoded Rec. 2020).
    Rgb10A2Unorm,
    /// 32-bit float depth (reversed: near = 1, far = 0; cleared to [`DEPTH_CLEAR`]).
    D32Float,
    /// Block-compressed (4×4 texel blocks), sample-only formats of cooked textures (D-026).
    /// One channel, 8 bytes per block.
    Bc4Unorm,
    /// Two channels (normal maps), 16 bytes per block.
    Bc5Unorm,
    /// RGBA, 16 bytes per block.
    Bc7Unorm,
    /// RGBA sampled with sRGB → linear conversion of RGB, 16 bytes per block.
    Bc7UnormSrgb,
}

/// The colour space a swapchain's values are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorSpace {
    /// sRGB-encoded Rec. 709 (SDR).
    #[default]
    Srgb,
    /// Linear Rec. 709 in half floats, 1.0 = 80 nits (scRGB: HDR on Windows' compositor).
    ScRgb,
    /// PQ-encoded Rec. 2020 (HDR10).
    Hdr10,
}

/// The depth clear value: the far plane under reversed depth.
pub const DEPTH_CLEAR: f32 = 0.0;

impl Format {
    /// Whether the format stores 4×4 texel blocks.
    pub const fn is_block_compressed(self) -> bool {
        matches!(
            self,
            Format::Bc4Unorm | Format::Bc5Unorm | Format::Bc7Unorm | Format::Bc7UnormSrgb
        )
    }

    /// Bytes per element: per texel, or per 4×4 block for block-compressed formats.
    pub const fn bytes_per_element(self) -> u32 {
        match self {
            Format::Bgra8Unorm
            | Format::Rgba8Unorm
            | Format::Rgba8UnormSrgb
            | Format::R32Uint
            | Format::R32Float
            | Format::Rgb10A2Unorm
            | Format::D32Float => 4,
            Format::R8Unorm => 1,
            Format::Rgba16Float | Format::Rg32Uint | Format::Bc4Unorm => 8,
            Format::Rgba32Float
            | Format::Rgba32Uint
            | Format::Bc5Unorm
            | Format::Bc7Unorm
            | Format::Bc7UnormSrgb => 16,
        }
    }

    /// Bytes of tightly packed data for a `width` × `height` image (partial blocks round up).
    pub const fn image_size(self, width: u32, height: u32) -> u64 {
        let (w, h) = if self.is_block_compressed() {
            (width.div_ceil(4), height.div_ceil(4))
        } else {
            (width, height)
        };
        w as u64 * h as u64 * self.bytes_per_element() as u64
    }
}

/// Which kind of heap a resource can be placed in (D3D12 resource heap tier 1 rules; kept
/// separate on every tier for simplicity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HeapCategory {
    Buffer,
    /// Render target / depth textures.
    RenderTarget,
    /// Other textures.
    Texture,
}

/// Placement requirements of a resource (aliasing, render graph memory planning).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct Requirements {
    pub size: u64,
    pub alignment: u64,
    pub category: HeapCategory,
}

/// What a texture can be used for besides copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TextureUsage {
    /// Read in shaders through a bindless SRV.
    pub sampled: bool,
    /// Written in shaders through a bindless UAV.
    pub storage: bool,
    /// Rendered to by graphics pipelines.
    pub render_target: bool,
    /// A depth buffer (depth formats only).
    pub depth_stencil: bool,
}

/// How a buffer is viewed by shaders (bindless descriptors).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BufferView {
    /// `ByteAddressBuffer` / `RWByteAddressBuffer`.
    Raw,
    /// `StructuredBuffer<T>` / `RWStructuredBuffer<T>` with `stride`-byte elements.
    Structured { stride: u32 },
}

/// Element type of an index buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndexFormat {
    U16,
    U32,
}

/// Texture filtering of a sampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Filter {
    Point,
    Linear,
    /// 16× anisotropic (material textures).
    Anisotropic,
}

/// Texture addressing of a sampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddressMode {
    Wrap,
    Clamp,
}

/// Face culling of a graphics pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CullMode {
    #[default]
    None,
    Back,
    Front,
}

/// Depth comparison of a graphics pipeline (passes if `new <op> stored`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CompareOp {
    #[default]
    Always,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
}

/// Depth testing of a graphics pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DepthState {
    pub format: Format,
    pub write: bool,
    pub compare: CompareOp,
}

impl DepthState {
    /// Reversed-depth test and write (`GreaterEqual`, [`Format::D32Float`]).
    pub const REVERSED: DepthState = DepthState {
        format: Format::D32Float,
        write: true,
        compare: CompareOp::GreaterEqual,
    };
}

/// Color blending of a graphics pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendMode {
    #[default]
    Opaque,
    /// Straight alpha: `src * a + dst * (1 - a)`.
    Alpha,
}

/// Where a buffer lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    /// GPU-local, not CPU-visible.
    Gpu,
    /// CPU-written, GPU-read (persistently mapped).
    Upload,
    /// GPU-written, CPU-read (persistently mapped; read after a fence).
    Readback,
}

/// How a texture is being used, which decides its layout and the synchronization needed
/// before and after (D3D12 Enhanced Barriers / Vulkan sync2). Grows with the render graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextureLayout {
    /// Contents do not matter (first use, or being overwritten entirely). A barrier from here
    /// discards the previous contents.
    Undefined,
    /// Common / present: no GPU access in flight (swapchain images between frames).
    Present,
    CopySource,
    CopyDest,
    RenderTarget,
    /// Read in shaders (SRV).
    ShaderResource,
    /// Read/written in shaders (UAV).
    UnorderedAccess,
    /// Depth test and write.
    DepthWrite,
}

/// How a buffer is being accessed, which decides the synchronization of buffer barriers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BufferAccess {
    /// No GPU access in flight.
    None,
    CopySource,
    CopyDest,
    /// Read in shaders (SRV, constant data).
    ShaderRead,
    /// Read/written in shaders (UAV).
    UnorderedAccess,
    /// Indirect draw/dispatch arguments.
    IndirectArgument,
    /// Bound as the index buffer of draws.
    IndexBuffer,
    /// Written by acceleration structure builds (results and scratch).
    AccelerationStructureWrite,
    /// Read by acceleration structure builds (BLAS → TLAS), compaction copies, postbuild info
    /// and ray queries.
    AccelerationStructureRead,
    /// Written with acceleration structure postbuild info (compacted sizes).
    AccelerationStructurePostbuild,
    /// Scratch memory of acceleration structure builds (an ordinary GPU buffer).
    AccelerationStructureScratch,
}

/// Command queue type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueKind {
    Graphics,
    Compute,
    Copy,
}

impl QueueKind {
    pub const ALL: [QueueKind; 3] = [QueueKind::Graphics, QueueKind::Compute, QueueKind::Copy];

    pub const fn as_str(self) -> &'static str {
        match self {
            QueueKind::Graphics => "graphics",
            QueueKind::Compute => "compute",
            QueueKind::Copy => "copy",
        }
    }
}

/// The last commands a queue's command lists ran before the device was lost.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct Breadcrumbs {
    pub queue: String,
    pub command_list: String,
    /// Operations the GPU finished, of `total`.
    pub completed: u32,
    pub total: u32,
    /// Operations around the point of failure (`*` marks the first unfinished one).
    pub ops: Vec<String>,
}

/// GPU page fault details.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct PageFault {
    pub virtual_address: u64,
    /// Allocations at that address that still exist / were recently freed.
    pub existing: Vec<String>,
    pub recently_freed: Vec<String>,
}

/// Why and where the GPU device was lost.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct RemovedReport {
    /// Reason code and name (e.g. `0x887A0006 DXGI_ERROR_DEVICE_HUNG`).
    pub reason: String,
    /// Only command lists that did not complete.
    pub breadcrumbs: Vec<Breadcrumbs>,
    pub page_fault: Option<PageFault>,
}

impl fmt::Display for RemovedReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GPU device removed: {}", self.reason)?;
        for b in &self.breadcrumbs {
            write!(
                f,
                "\n  queue '{}' list '{}': {}/{} ops completed: {}",
                b.queue,
                b.command_list,
                b.completed,
                b.total,
                b.ops.join(", ")
            )?;
        }
        if let Some(pf) = &self.page_fault {
            write!(f, "\n  page fault at {:#x}", pf.virtual_address)?;
            if !pf.existing.is_empty() {
                write!(f, "; existing: {}", pf.existing.join(", "))?;
            }
            if !pf.recently_freed.is_empty() {
                write!(f, "; recently freed: {}", pf.recently_freed.join(", "))?;
            }
        }
        Ok(())
    }
}

/// RHI errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RhiError {
    /// No GPU adapters at all.
    NoAdapter,
    /// `--gpu <index>` out of range.
    AdapterIndex {
        index: u32,
        count: u32,
    },
    /// No adapter (or not the selected one) meets the baseline.
    BaselineNotMet {
        adapters: Vec<(String, Vec<Unmet>)>,
    },
    /// A graphics API call failed.
    Api {
        call: &'static str,
        code: i32,
        message: String,
    },
    /// Waiting on the GPU took longer than the timeout (hang without removal).
    Timeout {
        what: String,
        millis: u32,
    },
    DeviceRemoved(Box<RemovedReport>),
    /// The caller used the API wrongly (e.g. an invalid render graph).
    InvalidUsage(String),
}

impl fmt::Display for RhiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RhiError::NoAdapter => f.write_str("no GPU adapter found"),
            RhiError::AdapterIndex { index, count } => {
                write!(f, "GPU adapter {index} does not exist ({count} adapters)")
            }
            RhiError::BaselineNotMet { adapters } => {
                f.write_str(
                    "no GPU meets the minimum requirements (DirectX 12 Ultimate: feature level \
                     12_2, shader model 6.6, mesh shaders, DXR 1.1, 64-bit atomics, enhanced \
                     barriers)",
                )?;
                for (name, unmet) in adapters {
                    write!(f, "\n  {name}:")?;
                    for u in unmet {
                        write!(f, "\n    - {u}")?;
                    }
                }
                Ok(())
            }
            RhiError::Api {
                call,
                code,
                message,
            } => write!(f, "{call} failed: {code:#010X} {message}"),
            RhiError::Timeout { what, millis } => {
                write!(f, "GPU timeout: {what} did not finish within {millis} ms")
            }
            RhiError::DeviceRemoved(report) => write!(f, "{report}"),
            RhiError::InvalidUsage(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for RhiError {}

pub type Result<T> = std::result::Result<T, RhiError>;

/// Validation message counts since the device was created (all zero without validation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct ValidationCounts {
    pub corruption: u64,
    pub errors: u64,
    pub warnings: u64,
}

impl ValidationCounts {
    /// Errors and corruption messages: any of these fails a GPU test (TESTING.md).
    pub const fn failures(&self) -> u64 {
        self.corruption + self.errors
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ultimate() -> Capabilities {
        Capabilities {
            feature_level: Version::new(12, 2),
            shader_model: Version::new(6, 8),
            resource_binding_tier: 3,
            mesh_shader_tier: 1,
            raytracing_tier: Version::new(1, 1),
            atomic_int64_typed_resource: true,
            atomic_int64_descriptor_heap_resource: true,
            atomic_int64_group_shared: true,
            enhanced_barriers: true,
            ..Capabilities::default()
        }
    }

    #[test]
    fn ultimate_class_hardware_meets_d003() {
        assert_eq!(Baseline::D003.check(&ultimate()), vec![]);
    }

    #[test]
    fn each_missing_requirement_is_reported() {
        type Degrade = fn(&mut Capabilities);
        let cases: [(&str, Degrade); 7] = [
            ("feature level", |c| c.feature_level = Version::new(12, 1)),
            ("shader model", |c| c.shader_model = Version::new(6, 5)),
            ("resource binding tier", |c| c.resource_binding_tier = 2),
            ("mesh shader tier", |c| c.mesh_shader_tier = 0),
            ("ray tracing tier", |c| {
                c.raytracing_tier = Version::new(1, 0)
            }),
            ("64-bit atomics (typed + descriptor heap resources)", |c| {
                c.atomic_int64_descriptor_heap_resource = false;
            }),
            ("enhanced barriers", |c| c.enhanced_barriers = false),
        ];
        for (requirement, degrade) in cases {
            let mut caps = ultimate();
            degrade(&mut caps);
            let unmet = Baseline::D003.check(&caps);
            assert_eq!(unmet.len(), 1, "{requirement}: {unmet:?}");
            assert_eq!(unmet[0].requirement, requirement);
        }
        assert_eq!(Baseline::D003.check(&Capabilities::default()).len(), 7);
    }

    #[test]
    fn versions_order_and_print() {
        assert!(Version::new(12, 2) > Version::new(12, 1));
        assert!(Version::new(6, 10) > Version::new(6, 9));
        assert!(Version::new(1, 0) > Version::NONE);
        assert_eq!(Version::new(6, 6).to_string(), "6.6");
        assert_eq!(
            serde_json::to_string(&Version::new(1, 1)).unwrap(),
            "\"1.1\""
        );
    }

    #[test]
    fn parse_selectors() {
        assert_eq!(AdapterSelect::parse("auto"), Some(AdapterSelect::Auto));
        assert_eq!(AdapterSelect::parse("warp"), Some(AdapterSelect::Warp));
        assert_eq!(AdapterSelect::parse("2"), Some(AdapterSelect::Index(2)));
        assert_eq!(AdapterSelect::parse("gpu"), None);
        for level in [
            DebugLevel::Off,
            DebugLevel::Layer,
            DebugLevel::GpuValidation,
        ] {
            assert_eq!(DebugLevel::parse(level.as_str()), Some(level));
        }
        assert_eq!(DebugLevel::parse("on"), None);
    }

    #[test]
    fn vendors_from_pci_ids() {
        assert_eq!(Vendor::from_pci_id(0x10DE), Vendor::Nvidia);
        assert_eq!(Vendor::from_pci_id(0x1002), Vendor::Amd);
        assert_eq!(Vendor::from_pci_id(0x8086), Vendor::Intel);
        assert_eq!(Vendor::from_pci_id(0x1414), Vendor::Microsoft);
        assert_eq!(Vendor::from_pci_id(0x1234), Vendor::Other);
    }

    #[test]
    fn baseline_error_lists_every_adapter() {
        let err = RhiError::BaselineNotMet {
            adapters: vec![(
                "Old GPU".to_owned(),
                Baseline::D003.check(&Capabilities {
                    mesh_shader_tier: 0,
                    ..ultimate()
                }),
            )],
        };
        let text = err.to_string();
        assert!(text.contains("Old GPU:"), "{text}");
        assert!(
            text.contains("mesh shader tier (requires 1, found 0)"),
            "{text}"
        );
    }

    #[test]
    fn removed_report_prints_breadcrumbs_and_page_faults() {
        let report = RemovedReport {
            reason: "0x887A0006 DXGI_ERROR_DEVICE_HUNG".to_owned(),
            breadcrumbs: vec![Breadcrumbs {
                queue: "fe.graphics".to_owned(),
                command_list: "frame 12".to_owned(),
                completed: 3,
                total: 5,
                ops: vec!["DRAW".to_owned(), "*DISPATCH".to_owned()],
            }],
            page_fault: Some(PageFault {
                virtual_address: 0x1000,
                existing: vec![],
                recently_freed: vec!["gbuffer".to_owned()],
            }),
        };
        let text = report.to_string();
        assert!(text.contains("DEVICE_HUNG"));
        assert!(text.contains("'frame 12': 3/5 ops completed: DRAW, *DISPATCH"));
        assert!(text.contains("page fault at 0x1000; recently freed: gbuffer"));
    }
}
