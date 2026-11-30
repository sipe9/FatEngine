//! The universal root signature and pipelines (rhi.md: one root signature for nearly all
//! pipelines, which keeps PSO creation simple).
//!
//! Root signature layout, shared by compute, graphics and mesh pipelines:
//! - parameter 0: [`ROOT_CONSTANT_DWORDS`] 32-bit constants at `b0` (per-dispatch/draw data,
//!   usually bindless indices; see `fe_gpu_types::GpuStruct`),
//! - parameter 1: a root constant buffer view at `b1` (per-frame/pass data, from an upload ring),
//! - flags: `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED | SAMPLER_HEAP_DIRECTLY_INDEXED`, so shaders read
//!   every resource through `ResourceDescriptorHeap[i]` / `SamplerDescriptorHeap[i]`.

use std::sync::Arc;

use fe_rhi::{BlendMode, CullMode, Format, Result, RhiError};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION_1_1, D3D12_BLEND_DESC, D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_ONE,
    D3D12_BLEND_OP_ADD, D3D12_BLEND_SRC_ALPHA, D3D12_BLEND_ZERO, D3D12_COLOR_WRITE_ENABLE_ALL,
    D3D12_COMPARISON_FUNC_ALWAYS, D3D12_COMPUTE_PIPELINE_STATE_DESC,
    D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF, D3D12_CULL_MODE_BACK, D3D12_CULL_MODE_FRONT,
    D3D12_CULL_MODE_NONE, D3D12_DEPTH_STENCIL_DESC, D3D12_DEPTH_WRITE_MASK_ZERO,
    D3D12_FILL_MODE_SOLID, D3D12_LOGIC_OP_NOOP, D3D12_PIPELINE_STATE_STREAM_DESC,
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS,
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS,
    D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE, D3D12_RASTERIZER_DESC, D3D12_RENDER_TARGET_BLEND_DESC,
    D3D12_ROOT_CONSTANTS, D3D12_ROOT_DESCRIPTOR_FLAG_NONE, D3D12_ROOT_DESCRIPTOR1,
    D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, D3D12_ROOT_PARAMETER_TYPE_CBV,
    D3D12_ROOT_PARAMETER1, D3D12_ROOT_PARAMETER1_0, D3D12_ROOT_SIGNATURE_DESC1,
    D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
    D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED, D3D12_RT_FORMAT_ARRAY,
    D3D12_SHADER_BYTECODE, D3D12_SHADER_VISIBILITY_ALL, D3D12_VERSIONED_ROOT_SIGNATURE_DESC,
    D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0, D3D12SerializeVersionedRootSignature, ID3D12Device,
    ID3D12Device2, ID3D12PipelineState, ID3D12RootSignature,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::device::{Device, Shared};
use crate::resource::dxgi_format;
use crate::util::{api, set_name};

/// 32-bit root constants available to every dispatch/draw (64 bytes).
pub const ROOT_CONSTANT_DWORDS: u32 = 32;
/// Root parameter index of the root constants.
pub(crate) const ROOT_CONSTANTS: u32 = 0;
/// Root parameter index of the per-frame constant buffer view.
pub(crate) const ROOT_FRAME_CBV: u32 = 1;
/// Most render targets a graphics pipeline can write.
pub const MAX_COLOR_TARGETS: usize = 8;

pub(crate) fn universal_root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature> {
    let params = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: ROOT_CONSTANT_DWORDS,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 1,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: valid descriptor (params outlive the call); out-parameter blobs.
    let serialized =
        unsafe { D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut errors)) };
    if let Err(e) = serialized {
        let detail = errors.map(|b| {
            // SAFETY: the error blob owns `GetBufferSize` bytes of text.
            let bytes = unsafe {
                std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
            };
            String::from_utf8_lossy(bytes).into_owned()
        });
        return Err(RhiError::Api {
            call: "D3D12SerializeVersionedRootSignature",
            code: e.code().0,
            message: detail.unwrap_or_else(|| e.message()),
        });
    }
    let blob = blob.ok_or_else(|| RhiError::Api {
        call: "D3D12SerializeVersionedRootSignature",
        code: 0,
        message: "no blob".to_owned(),
    })?;
    // SAFETY: the blob owns `GetBufferSize` bytes.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    // SAFETY: a serialized root signature.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, bytes) }
        .map_err(api("ID3D12Device::CreateRootSignature"))?;
    set_name(&root, "fe.root_signature");
    Ok(root)
}

fn bytecode(bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE {
        pShaderBytecode: bytes.as_ptr().cast(),
        BytecodeLength: bytes.len(),
    }
}

/// A pipeline state object. Dropping it is deferred until the GPU is done with it, so pipelines
/// can be replaced (shader hot reload) while frames are in flight.
#[derive(Debug)]
struct Pso {
    raw: Option<ID3D12PipelineState>,
    shared: Arc<Shared>,
}

impl Drop for Pso {
    fn drop(&mut self) {
        if let Some(raw) = self.raw.take() {
            self.shared.retire(raw);
        }
    }
}

impl Pso {
    fn raw(&self) -> &ID3D12PipelineState {
        self.raw.as_ref().expect("alive")
    }
}

/// A compute pipeline.
#[derive(Debug)]
pub struct ComputePipeline {
    pso: Pso,
}

impl ComputePipeline {
    pub fn raw(&self) -> &ID3D12PipelineState {
        self.pso.raw()
    }
}

/// Shader stages of a graphics pipeline: classic vertex shading or mesh shading.
#[derive(Debug, Clone, Copy)]
pub enum GraphicsShaders<'a> {
    /// Vertex + pixel shader. No input layout: vertex shaders pull their data (bindless).
    Vertex { vertex: &'a [u8], pixel: &'a [u8] },
    /// Optional amplification + mesh + pixel shader.
    Mesh {
        amplification: Option<&'a [u8]>,
        mesh: &'a [u8],
        pixel: &'a [u8],
    },
}

/// How to build a graphics pipeline (depth arrives with the render graph, M2.6).
#[derive(Debug, Clone, Copy)]
pub struct GraphicsPipelineDesc<'a> {
    pub name: &'a str,
    pub shaders: GraphicsShaders<'a>,
    pub color_formats: &'a [Format],
    pub blend: BlendMode,
    pub cull: CullMode,
    /// Depth testing (`None`: no depth buffer).
    pub depth: Option<fe_rhi::DepthState>,
}

/// A graphics pipeline (vertex or mesh shading).
#[derive(Debug)]
pub struct GraphicsPipeline {
    pso: Pso,
    mesh: bool,
}

impl GraphicsPipeline {
    pub fn raw(&self) -> &ID3D12PipelineState {
        self.pso.raw()
    }

    /// Whether this pipeline is drawn with `dispatch_mesh` (otherwise `draw`).
    pub fn is_mesh(&self) -> bool {
        self.mesh
    }
}

/// A pipeline state stream subobject: the type tag followed by its payload, aligned to a
/// pointer as D3D12 requires (`CD3DX12_PIPELINE_STATE_STREAM_SUBOBJECT`).
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct Sub<T: Copy> {
    ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE,
    inner: T,
}

const fn sub<T: Copy>(ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, inner: T) -> Sub<T> {
    Sub { ty, inner }
}

/// Appends subobjects to a byte stream, keeping every one pointer-aligned.
#[derive(Default)]
struct Stream {
    bytes: Vec<u64>, // u64 storage keeps the stream 8-byte aligned
    len: usize,
}

impl Stream {
    fn push<T: Copy>(&mut self, object: Sub<T>) {
        let size = size_of::<Sub<T>>();
        debug_assert_eq!(size % 8, 0);
        let start = self.len;
        self.len += size;
        self.bytes.resize(self.len.div_ceil(8), 0);
        // SAFETY: `bytes` has room for `len` bytes; `Sub<T>` is plain data (Copy, repr(C)).
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&raw const object).cast::<u8>(),
                self.bytes.as_mut_ptr().cast::<u8>().add(start),
                size,
            );
        }
    }
}

fn rasterizer(cull: CullMode) -> D3D12_RASTERIZER_DESC {
    D3D12_RASTERIZER_DESC {
        FillMode: D3D12_FILL_MODE_SOLID,
        CullMode: match cull {
            CullMode::None => D3D12_CULL_MODE_NONE,
            CullMode::Back => D3D12_CULL_MODE_BACK,
            CullMode::Front => D3D12_CULL_MODE_FRONT,
        },
        // Counter-clockwise front faces (right-handed convention, like Vulkan and fe_render meshes).
        FrontCounterClockwise: true.into(),
        DepthBias: 0,
        DepthBiasClamp: 0.0,
        SlopeScaledDepthBias: 0.0,
        DepthClipEnable: true.into(),
        MultisampleEnable: false.into(),
        AntialiasedLineEnable: false.into(),
        ForcedSampleCount: 0,
        ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
    }
}

fn blend(mode: BlendMode, targets: usize) -> D3D12_BLEND_DESC {
    let target = match mode {
        BlendMode::Opaque => D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: false.into(),
            LogicOpEnable: false.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ZERO,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
        },
        BlendMode::Alpha => D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            LogicOpEnable: false.into(),
            SrcBlend: D3D12_BLEND_SRC_ALPHA,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
        },
    };
    let mut desc = D3D12_BLEND_DESC {
        AlphaToCoverageEnable: false.into(),
        IndependentBlendEnable: false.into(),
        RenderTarget: [target; 8],
    };
    for t in desc.RenderTarget.iter_mut().skip(targets.max(1)) {
        t.RenderTargetWriteMask = 0;
    }
    desc
}

fn no_depth() -> D3D12_DEPTH_STENCIL_DESC {
    D3D12_DEPTH_STENCIL_DESC {
        DepthEnable: false.into(),
        DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
        DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        StencilEnable: false.into(),
        ..Default::default()
    }
}

fn depth_desc(state: fe_rhi::DepthState) -> D3D12_DEPTH_STENCIL_DESC {
    use fe_rhi::CompareOp;
    D3D12_DEPTH_STENCIL_DESC {
        DepthEnable: true.into(),
        DepthWriteMask: if state.write {
            windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_WRITE_MASK_ALL
        } else {
            D3D12_DEPTH_WRITE_MASK_ZERO
        },
        DepthFunc: match state.compare {
            CompareOp::Always => D3D12_COMPARISON_FUNC_ALWAYS,
            CompareOp::Greater => {
                windows::Win32::Graphics::Direct3D12::D3D12_COMPARISON_FUNC_GREATER
            }
            CompareOp::GreaterEqual => {
                windows::Win32::Graphics::Direct3D12::D3D12_COMPARISON_FUNC_GREATER_EQUAL
            }
            CompareOp::Less => windows::Win32::Graphics::Direct3D12::D3D12_COMPARISON_FUNC_LESS,
            CompareOp::LessEqual => {
                windows::Win32::Graphics::Direct3D12::D3D12_COMPARISON_FUNC_LESS_EQUAL
            }
        },
        StencilEnable: false.into(),
        ..Default::default()
    }
}

/// An `ExecuteIndirect` layout: per command, one root constant (`draw`, written to the root
/// constants at a fixed dword) followed by `D3D12_DRAW_ARGUMENTS` (20 bytes per command) or
/// `D3D12_DRAW_INDEXED_ARGUMENTS` (24 bytes per command).
#[derive(Debug)]
pub struct CommandSignature {
    raw: Option<windows::Win32::Graphics::Direct3D12::ID3D12CommandSignature>,
    shared: Arc<crate::device::Shared>,
}

impl CommandSignature {
    /// Bytes per command of [`Device::create_draw_signature`].
    pub const DRAW_STRIDE: u32 = 20;
    /// Bytes per command of [`Device::create_draw_indexed_signature`].
    pub const DRAW_INDEXED_STRIDE: u32 = 24;
    /// `D3D12_DISPATCH_MESH_ARGUMENTS`: thread group counts x, y, z.
    pub const DISPATCH_MESH_STRIDE: u32 = 12;

    pub fn raw(&self) -> &windows::Win32::Graphics::Direct3D12::ID3D12CommandSignature {
        self.raw.as_ref().expect("live signature")
    }
}

impl Drop for CommandSignature {
    fn drop(&mut self) {
        if let Some(raw) = self.raw.take() {
            self.shared.retire(SendCom(raw));
        }
    }
}

/// A COM object moved to the retirement queue (released there, after the GPU is done).
struct SendCom<T>(#[allow(dead_code, reason = "released on drop")] T);

// SAFETY: D3D12 objects are free-threaded; the queue only drops it.
unsafe impl<T> Send for SendCom<T> {}

impl Device {
    /// An indirect draw layout setting root constant dword `draw_constant` per command.
    pub fn create_draw_signature(
        &self,
        draw_constant: u32,
        name: &str,
    ) -> Result<CommandSignature> {
        self.create_signature(draw_constant, false, name)
    }

    /// An indirect indexed draw layout setting root constant dword `draw_constant` per command.
    pub fn create_draw_indexed_signature(
        &self,
        draw_constant: u32,
        name: &str,
    ) -> Result<CommandSignature> {
        self.create_signature(draw_constant, true, name)
    }

    /// An indirect mesh-shader dispatch layout (`D3D12_DISPATCH_MESH_ARGUMENTS`), for
    /// [`crate::CommandList::draw_indirect`] with a mesh pipeline bound.
    pub fn create_dispatch_mesh_signature(&self, name: &str) -> Result<CommandSignature> {
        self.create_group_signature(
            windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
            name,
        )
    }

    /// An indirect compute dispatch layout (`D3D12_DISPATCH_ARGUMENTS`, the same 12 bytes),
    /// for [`crate::CommandList::draw_indirect`] with a compute pipeline bound.
    pub fn create_dispatch_signature(&self, name: &str) -> Result<CommandSignature> {
        self.create_group_signature(
            windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
            name,
        )
    }

    fn create_group_signature(
        &self,
        kind: windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_TYPE,
        name: &str,
    ) -> Result<CommandSignature> {
        let arguments = [
            windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_DESC {
                Type: kind,
                ..Default::default()
            },
        ];
        let desc = windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: CommandSignature::DISPATCH_MESH_STRIDE,
            NumArgumentDescs: arguments.len() as u32,
            pArgumentDescs: arguments.as_ptr(),
            NodeMask: 0,
        };
        let mut raw: Option<windows::Win32::Graphics::Direct3D12::ID3D12CommandSignature> = None;
        // SAFETY: valid descriptor; no root arguments, so no root signature is needed.
        let created = unsafe { self.raw.CreateCommandSignature(&desc, None, &mut raw) };
        self.removal_aware(created.map_err(api("ID3D12Device::CreateCommandSignature")))?;
        let raw = raw.ok_or_else(|| RhiError::Api {
            call: "ID3D12Device::CreateCommandSignature",
            code: 0,
            message: "no signature".to_owned(),
        })?;
        set_name(&raw, name);
        Ok(CommandSignature {
            raw: Some(raw),
            shared: Arc::clone(&self.shared),
        })
    }

    fn create_signature(
        &self,
        draw_constant: u32,
        indexed: bool,
        name: &str,
    ) -> Result<CommandSignature> {
        let arguments = [
            windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_DESC {
                Type: windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_DESC_0 {
                    Constant:
                        windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                            RootParameterIndex: ROOT_CONSTANTS,
                            DestOffsetIn32BitValues: draw_constant,
                            Num32BitValuesToSet: 1,
                        },
                },
            },
            windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_DESC {
                Type: if indexed {
                    windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED
                } else {
                    windows::Win32::Graphics::Direct3D12::D3D12_INDIRECT_ARGUMENT_TYPE_DRAW
                },
                ..Default::default()
            },
        ];
        let desc = windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: if indexed {
                CommandSignature::DRAW_INDEXED_STRIDE
            } else {
                CommandSignature::DRAW_STRIDE
            },
            NumArgumentDescs: arguments.len() as u32,
            pArgumentDescs: arguments.as_ptr(),
            NodeMask: 0,
        };
        let mut raw: Option<windows::Win32::Graphics::Direct3D12::ID3D12CommandSignature> = None;
        // SAFETY: valid descriptor; the root signature matches the constant argument.
        let created = unsafe { self.raw.CreateCommandSignature(&desc, &self.root, &mut raw) };
        self.removal_aware(created.map_err(api("ID3D12Device::CreateCommandSignature")))?;
        let raw = raw.ok_or_else(|| RhiError::Api {
            call: "ID3D12Device::CreateCommandSignature",
            code: 0,
            message: "no signature".to_owned(),
        })?;
        set_name(&raw, name);
        Ok(CommandSignature {
            raw: Some(raw),
            shared: Arc::clone(&self.shared),
        })
    }

    fn pso(&self, raw: ID3D12PipelineState, name: &str) -> Pso {
        set_name(&raw, name);
        fe_core::stat_add!("rhi.pipelines_created", 1);
        Pso {
            raw: Some(raw),
            shared: Arc::clone(&self.shared),
        }
    }

    /// A compute pipeline from signed DXIL, using the universal root signature.
    pub fn create_compute_pipeline(&self, name: &str, compute: &[u8]) -> Result<ComputePipeline> {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: borrowed (no AddRef/Release) for the call; the root signature outlives it.
            pRootSignature: unsafe { std::mem::transmute_copy(&self.root) },
            CS: bytecode(compute),
            ..Default::default()
        };
        // SAFETY: valid descriptor; the runtime validates the DXIL signature.
        let created = unsafe { self.raw.CreateComputePipelineState(&desc) };
        let _ = std::mem::ManuallyDrop::new(desc); // the borrowed root signature is not released
        let raw: ID3D12PipelineState =
            self.removal_aware(created.map_err(api("ID3D12Device::CreateComputePipelineState")))?;
        Ok(ComputePipeline {
            pso: self.pso(raw, name),
        })
    }

    /// A graphics pipeline (vertex or mesh shading) using the universal root signature.
    pub fn create_graphics_pipeline(
        &self,
        desc: &GraphicsPipelineDesc<'_>,
    ) -> Result<GraphicsPipeline> {
        // No targets at all is allowed: pixel shaders that only write UAVs (the visibility
        // buffer's raster).
        let targetless = desc.color_formats.is_empty() && desc.depth.is_none();
        if (desc.color_formats.is_empty() && !targetless)
            || desc.color_formats.len() > MAX_COLOR_TARGETS
        {
            return Err(RhiError::Api {
                call: "create_graphics_pipeline",
                code: 0,
                message: format!(
                    "'{}': 1–{MAX_COLOR_TARGETS} color targets required (or none and no depth)",
                    desc.name
                ),
            });
        }
        let mut formats = D3D12_RT_FORMAT_ARRAY {
            RTFormats: [DXGI_FORMAT_UNKNOWN; 8],
            NumRenderTargets: desc.color_formats.len() as u32,
        };
        for (slot, format) in formats.RTFormats.iter_mut().zip(desc.color_formats) {
            *slot = dxgi_format(*format);
        }
        let mut stream = Stream::default();
        stream.push(sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
            self.root.as_raw(),
        ));
        let mesh = match desc.shaders {
            GraphicsShaders::Vertex { vertex, pixel } => {
                stream.push(sub(
                    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS,
                    bytecode(vertex),
                ));
                stream.push(sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, bytecode(pixel)));
                stream.push(sub(
                    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                    D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                ));
                false
            }
            GraphicsShaders::Mesh {
                amplification,
                mesh,
                pixel,
            } => {
                if let Some(amp) = amplification {
                    stream.push(sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS, bytecode(amp)));
                }
                stream.push(sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, bytecode(mesh)));
                stream.push(sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, bytecode(pixel)));
                true
            }
        };
        stream.push(sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
            rasterizer(desc.cull),
        ));
        stream.push(sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND,
            blend(desc.blend, desc.color_formats.len()),
        ));
        stream.push(sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
            desc.depth.map_or_else(no_depth, depth_desc),
        ));
        stream.push(sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
            desc.depth
                .map_or(DXGI_FORMAT_UNKNOWN, |d| dxgi_format(d.format)),
        ));
        stream.push(sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
            formats,
        ));
        stream.push(sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
            DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
        ));
        stream.push(sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK,
            u32::MAX,
        ));
        let stream_desc = D3D12_PIPELINE_STATE_STREAM_DESC {
            SizeInBytes: stream.len,
            pPipelineStateSubobjectStream: stream.bytes.as_mut_ptr().cast(),
        };
        let device2: ID3D12Device2 = self.raw.cast().map_err(api("cast ID3D12Device2"))?;
        // SAFETY: a well-formed stream (pointer-aligned subobjects) that outlives the call; the
        // root signature pointer is borrowed from `self.root`.
        let created = unsafe { device2.CreatePipelineState(&stream_desc) };
        let raw: ID3D12PipelineState =
            self.removal_aware(created.map_err(api("ID3D12Device2::CreatePipelineState")))?;
        Ok(GraphicsPipeline {
            pso: self.pso(raw, desc.name),
            mesh,
        })
    }
}
