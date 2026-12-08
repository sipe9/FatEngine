//! Ray tracing acceleration structures (rhi.md: BLAS/TLAS build, inline ray queries).
//!
//! M2.4 covers what inline `RayQuery` needs: triangle BLAS builds, TLAS builds from instance
//! descriptions, and the TLAS view (`Device::create_acceleration_structure_srv`). M7.1 adds
//! BLAS compaction (every BLAS is built compactable; [`CommandList::write_compacted_sizes`] and
//! [`CommandList::compact_acceleration_structure`]) and TLAS refits ([`CommandList::update_tlas`];
//! every TLAS is built updatable). RT pipelines come with the features that need them.

use fe_rhi::{Result, RhiError};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0, D3D12_ELEMENTS_LAYOUT_ARRAY,
    D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL, D3D12_RAYTRACING_GEOMETRY_DESC,
    D3D12_RAYTRACING_GEOMETRY_DESC_0, D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
    D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE, D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC,
    D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES, D3D12_RAYTRACING_INSTANCE_FLAG_FORCE_NON_OPAQUE,
    ID3D12Device5,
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
/// positions at the start of each `vertex_stride`-byte element; indices are `u32`, relative to
/// the first vertex.
#[derive(Debug, Clone, Copy)]
pub struct BlasTriangles<'a> {
    pub vertices: &'a Buffer,
    /// Byte offset of the first vertex in `vertices`.
    pub vertex_offset: u64,
    pub vertex_count: u32,
    pub vertex_stride: u32,
    /// `(index buffer, index count)`; `None` = non-indexed triangle list.
    pub indices: Option<(&'a Buffer, u32)>,
    /// Byte offset of the first index in the index buffer (a multiple of 4).
    pub index_offset: u64,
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
    /// Every triangle is a candidate the ray query tests (`FORCE_NON_OPAQUE`), whatever its
    /// geometry's flag says.
    pub non_opaque: bool,
    /// GPU address of the instance's BLAS.
    pub blas: u64,
}

/// Bytes of one compacted size [`CommandList::write_compacted_sizes`] writes (a `u64`).
pub const COMPACTED_SIZE_BYTES: u64 = 8;

/// Byte alignment of acceleration structures (results, scratch and compaction destinations).
pub const ACCELERATION_STRUCTURE_ALIGNMENT: u64 = 256;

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
        // Hit group contribution 0 (inline ray queries use no hit groups), then the flags.
        let flags = if self.non_opaque {
            D3D12_RAYTRACING_INSTANCE_FLAG_FORCE_NON_OPAQUE.0 as u32
        } else {
            0
        };
        out[52..56].copy_from_slice(&(flags << 24).to_le_bytes());
        out[56..64].copy_from_slice(&self.blas.to_le_bytes());
        out
    }
}

fn geometry_desc(t: &BlasTriangles<'_>) -> D3D12_RAYTRACING_GEOMETRY_DESC {
    let (index_format, index_count, index_buffer) = match t.indices {
        Some((buffer, count)) => (
            DXGI_FORMAT_R32_UINT,
            count,
            buffer.gpu_address() + t.index_offset,
        ),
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
                    StartAddress: t.vertices.gpu_address() + t.vertex_offset,
                    StrideInBytes: u64::from(t.vertex_stride),
                },
            },
        },
    }
}

/// BLASes are built for tracing speed and compactable (M7.1: the scene's BLASes are compacted
/// once their sizes are read back).
const BLAS_FLAGS: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0
            | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0,
    );

/// TLASes are built for tracing speed and updatable (M7.1: refits while the instance set stays
/// the same).
const TLAS_FLAGS: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0
            | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0,
    );

fn blas_inputs(
    descs: &[D3D12_RAYTRACING_GEOMETRY_DESC],
) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
        Flags: BLAS_FLAGS,
        NumDescs: descs.len() as u32,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
            pGeometryDescs: descs.as_ptr(),
        },
    }
}

fn tlas_inputs(
    instances: u64,
    count: u32,
    update: bool,
) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    let flags = if update {
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(
            TLAS_FLAGS.0 | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0,
        )
    } else {
        TLAS_FLAGS
    };
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        Flags: flags,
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
            // A TLAS's scratch also covers its refits.
            scratch: info
                .ScratchDataSizeInBytes
                .max(info.UpdateScratchDataSizeInBytes),
        })
    }

    /// Result and scratch sizes of a BLAS over `geometry`.
    pub fn blas_sizes(&self, geometry: &[BlasTriangles<'_>]) -> Result<AccelerationStructureSizes> {
        let descs: Vec<_> = geometry.iter().map(geometry_desc).collect();
        self.prebuild(&blas_inputs(&descs))
    }

    /// Result and scratch sizes of a TLAS with `instances` instances (the scratch covers both
    /// builds and refits).
    pub fn tlas_sizes(&self, instances: u32) -> Result<AccelerationStructureSizes> {
        self.prebuild(&tlas_inputs(0, instances, false))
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
        self.build_blas_at(geometry, scratch, 0, result);
    }

    /// [`CommandList::build_blas`] with its scratch memory at `scratch_offset` (a multiple of
    /// [`ACCELERATION_STRUCTURE_ALIGNMENT`]), so builds without barriers between them can share
    /// one scratch buffer.
    pub fn build_blas_at(
        &mut self,
        geometry: &[BlasTriangles<'_>],
        scratch: &Buffer,
        scratch_offset: u64,
        result: &Buffer,
    ) {
        debug_assert!(scratch_offset.is_multiple_of(ACCELERATION_STRUCTURE_ALIGNMENT));
        let descs: Vec<_> = geometry.iter().map(geometry_desc).collect();
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: result.gpu_address(),
            Inputs: blas_inputs(&descs),
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.gpu_address() + scratch_offset,
        };
        // SAFETY: recording list; the geometry array outlives the call.
        unsafe { self.list.BuildRaytracingAccelerationStructure(&desc, None) };
    }

    /// Writes the compacted size of each built BLAS of `blases`, a `u64` each
    /// ([`COMPACTED_SIZE_BYTES`]), to `dest` from `dest_offset` on (a multiple of 8). The BLASes
    /// must be readable (`BufferAccess::AccelerationStructureRead`), `dest` in
    /// `BufferAccess::AccelerationStructurePostbuild`.
    pub fn write_compacted_sizes(&mut self, blases: &[&Buffer], dest: &Buffer, dest_offset: u64) {
        if blases.is_empty() {
            return;
        }
        debug_assert!(dest_offset.is_multiple_of(8));
        debug_assert!(dest_offset + blases.len() as u64 * COMPACTED_SIZE_BYTES <= dest.size());
        let addresses: Vec<u64> = blases.iter().map(|b| b.gpu_address()).collect();
        let desc = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
            DestBuffer: dest.gpu_address() + dest_offset,
            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
        };
        // SAFETY: recording list; `desc` and the address array outlive the call.
        unsafe {
            self.list
                .EmitRaytracingAccelerationStructurePostbuildInfo(&desc, &addresses)
        };
    }

    /// Copies the BLAS `source` (readable) into `dest` (written as
    /// `BufferAccess::AccelerationStructureWrite`), compacted: `dest` needs only the compacted
    /// size [`CommandList::write_compacted_sizes`] reported.
    pub fn compact_acceleration_structure(&mut self, dest: &Buffer, source: &Buffer) {
        // SAFETY: recording list.
        unsafe {
            self.list.CopyRaytracingAccelerationStructure(
                dest.gpu_address(),
                source.gpu_address(),
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
            )
        };
    }

    /// Builds a TLAS into `result` from `count` instance descriptions (see [`TlasInstance`]) at
    /// GPU address `instances` (upload or GPU memory).
    pub fn build_tlas(&mut self, instances: u64, count: u32, scratch: &Buffer, result: &Buffer) {
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: result.gpu_address(),
            Inputs: tlas_inputs(instances, count, false),
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.gpu_address(),
        };
        // SAFETY: recording list.
        unsafe { self.list.BuildRaytracingAccelerationStructure(&desc, None) };
    }

    /// Refits the TLAS `result` in place from new descriptions of the instances it was built
    /// with: the same `count`, each with the same BLAS, transforms changed. Faster than a build;
    /// the bounding volumes only grow, so a TLAS refitted for long should be built again.
    pub fn update_tlas(&mut self, instances: u64, count: u32, scratch: &Buffer, result: &Buffer) {
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: result.gpu_address(),
            Inputs: tlas_inputs(instances, count, true),
            SourceAccelerationStructureData: result.gpu_address(),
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
            non_opaque: true,
            blas: 0x1122_3344_5566_7788,
        };
        let bytes = instance.to_bytes();
        // Contribution 0, flags FORCE_NON_OPAQUE (8) in the top byte.
        assert_eq!(
            u32::from_le_bytes(bytes[52..56].try_into().unwrap()),
            0x0800_0000
        );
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
