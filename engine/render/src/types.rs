//! Structs shared with shaders (`#[derive(GpuStruct)]`). Every type here is registered in
//! [`gpu_types`], from which `fe-shader gen-types` writes
//! `engine/content/Shaders/Generated/GpuTypes.hlsl` (CI checks it is up to date).

use fe_gpu_types::{GpuStruct, GpuStructInfo, info};

/// Root constants of `Engine/Shaders/Fill`: writes `base + i * stride` (or
/// `base + i * i * stride` with `FILL_SQUARES`) for `i < count` into the raw buffer at bindless
/// descriptor `output`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct FillParams {
    pub output: u32,
    pub count: u32,
    pub base: u32,
    pub stride: u32,
}

/// Root constants of `Engine/Shaders/Test/LayoutProbe`: `count` probes into the structured
/// buffer at bindless descriptor `output`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct ProbeParams {
    pub output: u32,
    pub count: u32,
}

/// Root constants of `Engine/Shaders/Test/RayQueryProbe`: a `width × height` ray grid against
/// the TLAS at descriptor `tlas`, results into the raw buffer at descriptor `output`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct RayQueryParams {
    pub tlas: u32,
    pub output: u32,
    pub width: u32,
    pub height: u32,
}

/// Root constants of `Engine/Shaders/Test/Atomics64`: `count` threads contend on the raw buffer
/// at descriptor `output` (u64 max at byte 0, u32 count at byte 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct AtomicsParams {
    pub output: u32,
    pub count: u32,
}

/// One overlay quad (`Engine/Shaders/Overlay`): a solid rectangle (`kind` 0) or a glyph from
/// the font's distance-field atlas (`kind` 1). 64 bytes so ring allocations stay aligned.
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct OverlayInstance {
    /// `[x0, y0, x1, y1]` in pixels (top-left origin).
    pub rect: [f32; 4],
    /// Atlas coordinates `[u0, v0, u1, v1]` (glyphs only).
    pub uv: [f32; 4],
    /// Linear RGB + alpha.
    pub color: [f32; 4],
    pub kind: u32,
    pub reserved: [u32; 3],
}

/// Root constants of `Engine/Shaders/Overlay`.
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct OverlayParams {
    /// Structured buffer of `OverlayInstance`s (bindless).
    pub instances: u32,
    /// Index of this draw's first instance in that buffer.
    pub first: u32,
    /// Font atlas texture (bindless) and its sampler.
    pub atlas: u32,
    pub sampler: u32,
    /// Render target size in pixels.
    pub viewport: [f32; 2],
    pub reserved: [f32; 2],
}

/// Layout parity probe: vectors, a matrix and scalars in the order that breaks naive packing
/// (`float3` followed by `uint`, `float2` before a matrix). `Engine/Shaders/Test/LayoutProbe`
/// fills these on the GPU and tests read them back as this Rust struct.
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct LayoutProbe {
    pub position: [f32; 3],
    pub id: u32,
    pub color: [f32; 4],
    pub scale: [f32; 2],
    pub flags: u32,
    pub transform: [[f32; 4]; 3],
    pub offset: [i32; 3],
}

impl LayoutProbe {
    /// The values the probe shader writes for element `i` (kept in sync with the shader).
    pub fn expected(i: u32) -> LayoutProbe {
        let f = i as f32;
        LayoutProbe {
            position: [f, f + 0.5, f + 0.25],
            id: i * 3 + 1,
            color: [f * 0.125, 1.0, 2.0, 3.0],
            scale: [f * 2.0, -f],
            flags: 0xA000_0000 | i,
            transform: [
                [1.0, 2.0, 3.0, f],
                [4.0, 5.0, 6.0, f + 1.0],
                [7.0, 8.0, 9.0, f + 2.0],
            ],
            offset: [-(i as i32), i as i32, 7],
        }
    }
}

/// Every GPU-shared struct, dependencies first (header generation order).
pub fn gpu_types() -> Vec<GpuStructInfo> {
    vec![
        info::<FillParams>(),
        info::<ProbeParams>(),
        info::<RayQueryParams>(),
        info::<AtomicsParams>(),
        info::<OverlayInstance>(),
        info::<OverlayParams>(),
        info::<LayoutProbe>(),
    ]
}
