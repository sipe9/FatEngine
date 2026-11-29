//! Ray tracing acceleration structures (rhi.md: BLAS/TLAS build, inline ray queries).
//!
//! M2.4 covers what inline `RayQuery` needs: triangle BLAS builds, TLAS builds from instance
//! descriptions, and the TLAS view (`Device::create_acceleration_structure_srv`). Update,
//! compaction and RT pipelines come with the features that need them (M7).

use fe_rhi::{Result, RhiError};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0, D3D12_ELEMENTS_LAYOUT_ARRAY,
    D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL, D3D12_RAYTRACING_GEOMETRY_DESC,
    D3D12_RAYTRACING_GEOMETRY_DESC_0, D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
    D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE, D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC,
    D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES, ID3D12Device5,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN,
};
use windows::core::Interface;

use crate::command::CommandList;
use crate::device::Device;
use crate::resource::{Buffer, BufferKind};
use crate::util::api;

/// Triangle geometry of a bottom-level acceleration structure. Vertices are `float3`
/// positions at the start of each `vertex_stride`-byte element; indices are `u32`.
#[derive(Debug, Clone, Copy)]
pub struct BlasTriangles<'a> {
    pub vertices: &'a Buffer,
    pub vertex_count: u32,
    pub vertex_stride: u32,
    /// `(index buffer, index count)`; `None` = non-indexed triangle list.
    pub indices: Option<(&'a Buffer, u32)>,
    /// Opaque geometry skips any-hit handling (ray queries commit hits directly).
    pub opaque: bool,
}

/// Buffer sizes an acceleration structure build needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccelerationStructureSizes {
    pub result: u64,
    pub scratch: u64,
}

/// One TLAS instance (`D3D12_RAYTRACING_INSTANCE_DESC`, 64 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TlasInstance {
    /// Row-major 3×4 object-to-world transform.
    pub transform: [[f32; 4]; 3],
    /// `InstanceID()` in shaders (24 bits).
    pub id: u32,
    /// Instance inclusion mask, ANDed with the ray's mask.
    pub mask: u8,
    /// GPU address of the instance's BLAS.
    pub blas: u64,
}

impl TlasInstance {
    pub const SIZE: usize = 64;

    /// The 64-byte GPU layout.
    pub fn to_bytes(self) -> [u8; 64] {
        let mut out = [0u8; 64];
        for (i, value) in self.transform.iter().flatten().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        let id_mask = (self.id & 0x00FF_FFFF) | (u32::from(self.mask) << 24);
        out[48..52].copy_from_slice(&id_mask.to_le_bytes());
        // Hit group contribution 0, flags 0 (inline ray queries use no hit groups).
        out[52..56].copy_from_slice(&0u32.to_le_bytes());
        out[56..64].copy_from_slice(&self.blas.to_le_bytes());
        out
    }
}

fn geometry_desc(t: &BlasTriangles<'_>) -> D3D12_RAYTRACING_GEOMETRY_DESC {
    let (index_format, index_count, index_buffer) = match t.indices {
        Some((buffer, count)) => (DXGI_FORMAT_R32_UINT, count, buffer.gpu_address()),
        None => (DXGI_FORMAT_UNKNOWN, 0, 0),
    };
    D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: if t.opaque {
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE
        } else {
            D3D12_RAYTRACING_GEOMETRY_FLAG_NONE
        },
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: 0,
                IndexFormat: index_format,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                IndexCount: index_count,
                VertexCount: t.vertex_count,
                IndexBuffer: index_buffer,
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: t.vertices.gpu_address(),
                    StrideInBytes: u64::from(t.vertex_stride),
                },
            },
        },
    }
}

fn blas_inputs(
    descs: &[D3D12_RAYTRACING_GEOMETRY_DESC],
) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
        NumDescs: descs.len() as u32,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
            pGeometryDescs: descs.as_ptr(),
        },
    }
}

fn tlas_inputs(instances: u64, count: u32) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
        NumDescs: count,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
            InstanceDescs: instances,
        },
    }
}

impl Device {
    fn prebuild(
        &self,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    ) -> Result<AccelerationStructureSizes> {
        let device5: ID3D12Device5 = self.raw.cast().map_err(api("cast ID3D12Device5"))?;
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: valid inputs (their geometry array outlives the call); out-parameter info.
        unsafe { device5.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
        if info.ResultDataMaxSizeInBytes == 0 {
            return Err(RhiError::Api {
                call: "GetRaytracingAccelerationStructurePrebuildInfo",
                code: 0,
                message: "invalid acceleration structure inputs".to_owned(),
            });
        }
        Ok(AccelerationStructureSizes {
            result: info.ResultDataMaxSizeInBytes,
            scratch: info.ScratchDataSizeInBytes,
        })
    }

    /// Result and scratch sizes of a BLAS over `geometry`.
    pub fn blas_sizes(&self, geometry: &[BlasTriangles<'_>]) -> Result<AccelerationStructureSizes> {
        let descs: Vec<_> = geometry.iter().map(geometry_desc).collect();
        self.prebuild(&blas_inputs(&descs))
    }

    /// Result and scratch sizes of a TLAS with `instances` instances.
    pub fn tlas_sizes(&self, instances: u32) -> Result<AccelerationStructureSizes> {
        self.prebuild(&tlas_inputs(0, instances))
    }

    /// GPU-local storage for an acceleration structure (BLAS/TLAS result).
    pub fn create_acceleration_structure_buffer(&self, size: u64, name: &str) -> Result<Buffer> {
        self.removal_aware(Buffer::create(
            &self.shared,
            &self.memory,
            size,
            BufferKind::AccelerationStructure,
            name,
        ))
    }
}

impl CommandList {
    /// Builds a BLAS into `result`. `scratch` must be a GPU buffer of at least the prebuild
    /// scratch size; both are written (`BufferAccess::AccelerationStructureWrite`).
    pub fn build_blas(
        &mut self,
        geometry: &[BlasTriangles<'_>],
        scratch: &Buffer,
        result: &Buffer,
    ) {
        let descs: Vec<_> = geometry.iter().map(geometry_desc).collect();
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: result.gpu_address(),
            Inputs: blas_inputs(&descs),
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.gpu_address(),
        };
        // SAFETY: recording list; the geometry array outlives the call.
        unsafe { self.list.BuildRaytracingAccelerationStructure(&desc, None) };
    }

    /// Builds a TLAS into `result` from `count` instance descriptions (see [`TlasInstance`]) at
    /// GPU address `instances` (upload or GPU memory).
    pub fn build_tlas(&mut self, instances: u64, count: u32, scratch: &Buffer, result: &Buffer) {
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: result.gpu_address(),
            Inputs: tlas_inputs(instances, count),
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.gpu_address(),
        };
        // SAFETY: recording list.
        unsafe { self.list.BuildRaytracingAccelerationStructure(&desc, None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_layout_matches_d3d12() {
        let instance = TlasInstance {
            transform: [
                [1.0, 0.0, 0.0, 5.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ],
            id: 0x0012_3456,
            mask: 0xAB,
            blas: 0x1122_3344_5566_7788,
        };
        let bytes = instance.to_bytes();
        assert_eq!(f32::from_le_bytes(bytes[12..16].try_into().unwrap()), 5.0);
        assert_eq!(
            u32::from_le_bytes(bytes[48..52].try_into().unwrap()),
            0xAB12_3456
        );
        assert_eq!(
            u64::from_le_bytes(bytes[56..64].try_into().unwrap()),
            0x1122_3344_5566_7788
        );
    }
}
