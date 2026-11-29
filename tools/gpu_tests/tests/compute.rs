//! Compute pipelines with bindless resources and root constants (TESTING.md → RHI, shader
//! pipeline): the engine's `Fill`, `LayoutProbe` and `Atomics64` shaders on WARP.

#![cfg(windows)]

mod common;

use common::{
    TIMEOUT_MS, assert_clean, compile, device, gpu_buffer_with, read_back, repeat_word, words,
};
use fe_gpu_types::{GpuStruct, GpuType, from_bytes};
use fe_render::types::{AtomicsParams, FillParams, LayoutProbe, ProbeParams};
use fe_rhi::{BufferAccess, BufferView, QueueKind};
use fe_shader::Stage;

const SENTINEL: u32 = 0xDEAD_BEEF;

#[test]
fn fill_runs_bindless_in_each_permutation() {
    let device = device();
    for (squares, expect) in [
        ("0", (|i: u32| 7 + i * 3) as fn(u32) -> u32),
        ("1", |i: u32| 7 + i * i * 3),
    ] {
        let bytecode = compile(
            "Engine/Shaders/Fill.hlsl",
            "main",
            Stage::Compute,
            &[("FILL_SQUARES", squares)],
        );
        let pipeline = device
            .create_compute_pipeline("test.fill", &bytecode)
            .expect("pipeline");
        let output = gpu_buffer_with(&device, &repeat_word(SENTINEL, 128), "test.fill.output");
        let uav = device
            .create_buffer_uav(&output, BufferView::Raw)
            .expect("uav");
        let mut list = device.command_list(QueueKind::Compute).expect("list");
        list.begin_event("fill");
        list.set_compute_pipeline(&pipeline);
        list.set_constants(&FillParams {
            output: uav.index(),
            count: 100,
            base: 7,
            stride: 3,
        })
        .expect("root constants");
        list.dispatch(2, 1, 1);
        list.end_event();
        let done = device.submit(list).expect("submit");
        device
            .wait(QueueKind::Compute, done, TIMEOUT_MS)
            .expect("wait");
        let out = words(&read_back(&device, &output));
        for (i, value) in out.iter().enumerate().take(100) {
            assert_eq!(
                *value,
                expect(i as u32),
                "FILL_SQUARES={squares} element {i}"
            );
        }
        assert!(
            out[100..].iter().all(|&v| v == SENTINEL),
            "wrote past count"
        );
    }
    assert_clean(&device);
}

#[test]
fn layout_probe_written_by_hlsl_reads_back_as_the_rust_struct() {
    let device = device();
    let count = 64u32;
    let bytecode = compile(
        "Engine/Shaders/Test/LayoutProbe.hlsl",
        "main",
        Stage::Compute,
        &[],
    );
    let pipeline = device
        .create_compute_pipeline("test.probe", &bytecode)
        .expect("pipeline");
    let size = count as usize * LayoutProbe::SIZE;
    let output = gpu_buffer_with(&device, &vec![0; size], "test.probe.output");
    let uav = device
        .create_buffer_uav(
            &output,
            BufferView::Structured {
                stride: LayoutProbe::SIZE as u32,
            },
        )
        .expect("uav");
    let mut list = device.command_list(QueueKind::Compute).expect("list");
    list.set_compute_pipeline(&pipeline);
    list.set_constants(&ProbeParams {
        output: uav.index(),
        count,
    })
    .expect("root constants");
    list.dispatch(count / 32, 1, 1);
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Compute, done, TIMEOUT_MS)
        .expect("wait");
    let probes: Vec<LayoutProbe> = from_bytes(&read_back(&device, &output)).expect("structs");
    for (i, probe) in probes.iter().enumerate() {
        assert_eq!(*probe, LayoutProbe::expected(i as u32), "element {i}");
    }
    assert_clean(&device);
}

#[test]
fn atomic_max64_and_add_are_exact_under_contention() {
    let device = device();
    let count = 4096u32;
    let bytecode = compile(
        "Engine/Shaders/Test/Atomics64.hlsl",
        "main",
        Stage::Compute,
        &[],
    );
    let pipeline = device
        .create_compute_pipeline("test.atomics", &bytecode)
        .expect("pipeline");
    let output = gpu_buffer_with(&device, &[0u8; 16], "test.atomics.output");
    let uav = device
        .create_buffer_uav(&output, BufferView::Raw)
        .expect("uav");
    let mut list = device.command_list(QueueKind::Compute).expect("list");
    list.set_compute_pipeline(&pipeline);
    list.set_constants(&AtomicsParams {
        output: uav.index(),
        count,
    })
    .expect("root constants");
    list.dispatch(count / 64, 1, 1);
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Compute, done, TIMEOUT_MS)
        .expect("wait");
    let bytes = read_back(&device, &output);
    let max = u64::from_le_bytes(bytes[0..8].try_into().expect("8 bytes"));
    let last = u64::from(count - 1);
    assert_eq!(
        max,
        (last << 32) | (last * 7 + 3),
        "InterlockedMax64 lost an update"
    );
    assert_eq!(
        words(&bytes[8..12])[0],
        count,
        "InterlockedAdd lost an update"
    );
    assert_clean(&device);
}

#[test]
fn dependent_dispatches_need_and_get_a_uav_barrier() {
    // Two fills into the same buffer, the second overwriting a prefix: with the barrier the
    // result is deterministic (second wins), and validation stays clean.
    let device = device();
    let bytecode = compile(
        "Engine/Shaders/Fill.hlsl",
        "main",
        Stage::Compute,
        &[("FILL_SQUARES", "0")],
    );
    let pipeline = device
        .create_compute_pipeline("test.fill", &bytecode)
        .expect("pipeline");
    let output = gpu_buffer_with(&device, &repeat_word(0, 64), "test.output");
    let uav = device
        .create_buffer_uav(&output, BufferView::Raw)
        .expect("uav");
    let mut list = device.command_list(QueueKind::Compute).expect("list");
    list.set_compute_pipeline(&pipeline);
    for (count, base) in [(64, 1000), (16, 5)] {
        list.set_constants(&FillParams {
            output: uav.index(),
            count,
            base,
            stride: 0,
        })
        .expect("root constants");
        list.dispatch(1, 1, 1);
        list.buffer_barrier(
            &output,
            BufferAccess::UnorderedAccess,
            BufferAccess::UnorderedAccess,
        );
    }
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Compute, done, TIMEOUT_MS)
        .expect("wait");
    let out = words(&read_back(&device, &output));
    assert!(out[..16].iter().all(|&v| v == 5));
    assert!(out[16..].iter().all(|&v| v == 1000));
    assert_clean(&device);
}

#[test]
fn root_constants_reject_structs_with_constant_buffer_hazards() {
    #[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
    #[repr(C)]
    struct Straddling {
        index: u32,
        tint: [f32; 4],
    }
    let device = device();
    let bytecode = compile(
        "Engine/Shaders/Fill.hlsl",
        "main",
        Stage::Compute,
        &[("FILL_SQUARES", "0")],
    );
    let pipeline = device
        .create_compute_pipeline("test.fill", &bytecode)
        .expect("pipeline");
    let mut list = device.command_list(QueueKind::Compute).expect("list");
    list.set_compute_pipeline(&pipeline);
    let err = list
        .set_constants(&Straddling {
            index: 0,
            tint: [0.0; 4],
        })
        .expect_err("float4 at offset 4 crosses a register");
    assert!(err.0.contains("crosses"), "{err:?}");
    device.submit(list).expect("submit");
    device.wait_idle(TIMEOUT_MS).expect("idle");
}
