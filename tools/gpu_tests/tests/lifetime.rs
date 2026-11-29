//! Resource lifetime, memory and frame utilities (TESTING.md → RHI): timestamps, the upload
//! ring, descriptor reuse, memory returning to baseline under create/destroy churn, and
//! pipelines dropped while the GPU still uses them.

#![cfg(windows)]

mod common;

use common::{
    TIMEOUT_MS, assert_clean, compile, device, gpu_buffer_with, read_back, repeat_word, words,
};
use fe_render::types::FillParams;
use fe_rhi::{BufferAccess, BufferView, MemoryKind, QueueKind};
use fe_rhi_d3d12::UploadRing;
use fe_shader::Stage;

fn fill_bytecode() -> Vec<u8> {
    compile(
        "Engine/Shaders/Fill.hlsl",
        "main",
        Stage::Compute,
        &[("FILL_SQUARES", "1")],
    )
}

#[test]
fn timestamps_bracket_gpu_work() {
    let device = device();
    let pool = device
        .create_timestamp_pool(2, "test.timestamps")
        .expect("pool");
    let pipeline = device
        .create_compute_pipeline("test.fill", &fill_bytecode())
        .expect("pipeline");
    let output = device
        .create_buffer(4 * 65_536, MemoryKind::Gpu, "test.output")
        .expect("buffer");
    let uav = device
        .create_buffer_uav(&output, BufferView::Raw)
        .expect("uav");
    let mut list = device.command_list(QueueKind::Graphics).expect("list");
    list.write_timestamp(&pool, 0);
    list.set_compute_pipeline(&pipeline);
    list.set_constants(&FillParams {
        output: uav.index(),
        count: 65_536,
        base: 1,
        stride: 1,
    })
    .expect("constants");
    list.dispatch(1024, 1, 1);
    list.write_timestamp(&pool, 1);
    list.resolve_timestamps(&pool, 0, 2);
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .expect("wait");
    let ticks = pool.read(0, 2);
    let frequency = device
        .timestamp_frequency(QueueKind::Graphics)
        .expect("frequency");
    assert!(frequency > 0);
    assert!(
        ticks[1] > ticks[0],
        "end {} not after start {}",
        ticks[1],
        ticks[0]
    );
    let seconds = (ticks[1] - ticks[0]) as f64 / frequency as f64;
    assert!(seconds < 10.0, "implausible GPU time {seconds}s");
    assert_clean(&device);
}

#[test]
fn upload_ring_wraps_waits_and_delivers_every_byte() {
    let device = device();
    let mut ring = UploadRing::new(&device, 4096, "test.ring").expect("ring");
    let rounds = 12u32;
    let chunk = 1500u64;
    let target = gpu_buffer_with(
        &device,
        &vec![0; (u64::from(rounds) * chunk) as usize],
        "test.dst",
    );
    let capacity = ring.capacity();
    for round in 0..rounds {
        let slice = ring.alloc(&device, chunk, 256).expect("alloc");
        assert_eq!(slice.offset % 256, 0, "alignment");
        assert!(
            slice.offset + chunk <= capacity,
            "allocation straddles the end"
        );
        slice.bytes.fill(round as u8 + 1);
        let offset = slice.offset;
        let mut list = device.command_list(QueueKind::Graphics).expect("list");
        list.copy_buffer_region(
            &target,
            u64::from(round) * chunk,
            ring.buffer(),
            offset,
            chunk,
        );
        let done = device.submit(list).expect("submit");
        ring.submitted(QueueKind::Graphics, done);
        assert!(ring.in_use() <= ring.capacity());
    }
    device.wait_idle(TIMEOUT_MS).expect("idle");
    let mut list = device.command_list(QueueKind::Graphics).expect("list");
    list.buffer_barrier(
        &target,
        BufferAccess::CopyDest,
        BufferAccess::UnorderedAccess,
    );
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .expect("wait");
    let bytes = read_back(&device, &target);
    for round in 0..rounds {
        let start = (u64::from(round) * chunk) as usize;
        assert!(
            bytes[start..start + chunk as usize]
                .iter()
                .all(|&b| b == round as u8 + 1),
            "round {round} corrupted (ring reused memory the GPU had not read yet)"
        );
    }
    assert!(
        ring.alloc(&device, 8192, 4).is_err(),
        "oversized allocation must fail"
    );
    assert_clean(&device);
}

#[test]
fn descriptors_return_to_their_heap_after_the_gpu_is_done() {
    let device = device();
    let buffer = device
        .create_buffer(1024, MemoryKind::Gpu, "test.buffer")
        .expect("buffer");
    let baseline = device.descriptor_usage();
    let views: Vec<_> = (0..100)
        .map(|_| {
            device
                .create_buffer_srv(&buffer, BufferView::Raw)
                .expect("srv")
        })
        .collect();
    let highest = views.iter().map(|v| v.index()).max().expect("views");
    assert_eq!(
        device.descriptor_usage().resources,
        baseline.resources + 100
    );
    drop(views);
    device.wait_idle(TIMEOUT_MS).expect("idle");
    device.collect_retired();
    assert_eq!(device.descriptor_usage(), baseline, "descriptors leaked");
    let again = device
        .create_buffer_srv(&buffer, BufferView::Raw)
        .expect("srv");
    assert!(again.index() <= highest, "freed indices are not reused");
    assert_clean(&device);
}

#[test]
fn memory_returns_to_baseline_after_create_destroy_churn() {
    let device = device();
    device.wait_idle(TIMEOUT_MS).expect("idle");
    device.collect_retired();
    let baseline = device.memory_report().allocated;
    for frame in 0..20 {
        let buffers: Vec<_> = (0..50)
            .map(|i| {
                device
                    .create_buffer(64 * 1024, MemoryKind::Gpu, &format!("churn.{frame}.{i}"))
                    .expect("buffer")
            })
            .collect();
        // Use them on the GPU, then drop them while the work may still be in flight.
        let mut list = device.command_list(QueueKind::Graphics).expect("list");
        for b in &buffers {
            list.buffer_barrier(b, BufferAccess::None, BufferAccess::CopyDest);
        }
        device.submit(list).expect("submit");
        drop(buffers);
    }
    device.wait_idle(TIMEOUT_MS).expect("idle");
    device.collect_retired();
    assert_eq!(
        device.memory_report().allocated,
        baseline,
        "GPU memory leaked"
    );
    assert_clean(&device);
}

#[test]
fn pipelines_dropped_while_in_flight_stay_alive_until_the_gpu_is_done() {
    let device = device();
    let output = gpu_buffer_with(&device, &repeat_word(0, 64), "test.output");
    let uav = device
        .create_buffer_uav(&output, BufferView::Raw)
        .expect("uav");
    let mut list = device.command_list(QueueKind::Compute).expect("list");
    {
        let pipeline = device
            .create_compute_pipeline("test.fill.transient", &fill_bytecode())
            .expect("pipeline");
        list.set_compute_pipeline(&pipeline);
        list.set_constants(&FillParams {
            output: uav.index(),
            count: 64,
            base: 2,
            stride: 1,
        })
        .expect("constants");
        list.dispatch(1, 1, 1);
        // `pipeline` is dropped here, before the list is even submitted.
    }
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Compute, done, TIMEOUT_MS)
        .expect("wait");
    let out = words(&read_back(&device, &output));
    assert_eq!(out[5], 2 + 25, "squares fill: base + i*i*stride");
    assert_clean(&device);
}
