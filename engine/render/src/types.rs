//! Structs shared with shaders (`#[derive(GpuStruct)]`). Every type here is registered in
//! [`gpu_types`], from which `fe-shader gen-types` writes
//! `engine/content/Shaders/Generated/GpuTypes.hlsl` (CI checks it is up to date).

use fe_gpu_types::{GpuStruct, GpuStructInfo, info};

/// Parameters of `Engine/Shaders/Fill` (root constants): writes `base + i * stride` (or
/// `base + i * i * stride` with `FILL_SQUARES`) for `i < count`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct FillParams {
    pub count: u32,
    pub base: u32,
    pub stride: u32,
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
    vec![info::<FillParams>(), info::<LayoutProbe>()]
}
