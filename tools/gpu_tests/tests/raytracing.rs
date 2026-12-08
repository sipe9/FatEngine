//! Inline ray queries against a BLAS/TLAS built on the GPU (TESTING.md → RHI: ray query
//! against a known BLAS/TLAS returns the expected hits).

#![cfg(windows)]

mod common;

use common::{TIMEOUT_MS, assert_clean, compile, device, gpu_buffer_with, read_back, words};
use fe_render::types::RayQueryParams;
use fe_rhi::{BufferAccess, BufferView, MemoryKind, QueueKind};
use fe_rhi_d3d12::{BlasTriangles, TlasInstance};
use fe_shader::Stage;

const GRID: u32 = 16;
const INSTANCE_ID: u32 = 41;

#[test]
fn ray_queries_hit_exactly_the_triangle_in_the_tlas() {
    let device = device();

    // One triangle covering the lower-left half of the unit square at z = 0.
    let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let mut vertices = device
        .create_buffer(36, MemoryKind::Upload, "test.rt.vertices")
        .expect("vertices");
    for (i, v) in positions.iter().flatten().enumerate() {
        vertices.upload_mut()[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let geometry = [BlasTriangles {
        vertices: &vertices,
        vertex_offset: 0,
        vertex_count: 3,
        vertex_stride: 12,
        indices: None,
        index_offset: 0,
        opaque: true,
    }];
    let blas_sizes = device.blas_sizes(&geometry).expect("blas sizes");
    let blas = device
        .create_acceleration_structure_buffer(blas_sizes.result, "test.rt.blas")
        .expect("blas");
    let tlas_sizes = device.tlas_sizes(1).expect("tlas sizes");
    let tlas = device
        .create_acceleration_structure_buffer(tlas_sizes.result, "test.rt.tlas")
        .expect("tlas");
    let scratch_size = blas_sizes.scratch.max(tlas_sizes.scratch);
    let blas_scratch = device
        .create_buffer(scratch_size, MemoryKind::Gpu, "test.rt.scratch.blas")
        .expect("scratch");
    let tlas_scratch = device
        .create_buffer(scratch_size, MemoryKind::Gpu, "test.rt.scratch.tlas")
        .expect("scratch");
    let mut instances = device
        .create_buffer(
            TlasInstance::SIZE as u64,
            MemoryKind::Upload,
            "test.rt.instances",
        )
        .expect("instances");
    instances.upload_mut().copy_from_slice(
        &TlasInstance {
            transform: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ],
            id: INSTANCE_ID,
            mask: 0xFF,
            non_opaque: false,
            blas: blas.gpu_address(),
        }
        .to_bytes(),
    );

    let output = gpu_buffer_with(
        &device,
        &vec![0xFF; (GRID * GRID * 4) as usize],
        "test.rt.out",
    );
    let output_uav = device
        .create_buffer_uav(&output, BufferView::Raw)
        .expect("uav");
    let tlas_srv = device
        .create_acceleration_structure_srv(&tlas)
        .expect("tlas srv");
    let bytecode = compile(
        "Engine/Shaders/Test/RayQueryProbe.hlsl",
        "main",
        Stage::Compute,
        &[],
    );
    let pipeline = device
        .create_compute_pipeline("test.rayquery", &bytecode)
        .expect("pipeline");

    let mut list = device.command_list(QueueKind::Compute).expect("list");
    list.begin_event("build acceleration structures");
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
    list.set_compute_pipeline(&pipeline);
    list.set_constants(&RayQueryParams {
        tlas: tlas_srv.index(),
        output: output_uav.index(),
        width: GRID,
        height: GRID,
    })
    .expect("root constants");
    list.dispatch(GRID / 8, GRID / 8, 1);
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Compute, done, TIMEOUT_MS)
        .expect("wait");

    let results = words(&read_back(&device, &output));
    let mut hits = 0;
    for y in 0..GRID {
        for x in 0..GRID {
            let value = results[(y * GRID + x) as usize];
            match x + y + 1 {
                s if s < GRID => {
                    assert_eq!(
                        value,
                        INSTANCE_ID + 1,
                        "ray ({x}, {y}) should hit instance {INSTANCE_ID}"
                    );
                    hits += 1;
                }
                s if s > GRID => assert_eq!(value, 0, "ray ({x}, {y}) should miss"),
                _ => {} // exactly on the diagonal edge: either is correct
            }
        }
    }
    assert_eq!(hits, (GRID * (GRID - 1) / 2) as usize);
    assert_clean(&device);
}
