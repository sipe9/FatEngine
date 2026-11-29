//! GPU functional tests: buffers, textures, copies, barriers, command list pooling and
//! deferred destruction (TESTING.md → RHI). WARP everywhere, validation on, zero errors.

#![cfg(windows)]

use std::sync::Arc;

use fe_rhi::{
    AdapterSelect, DebugLevel, Format, InstanceDesc, MemoryKind, QueueKind, TextureLayout,
};
use fe_rhi_d3d12::{Device, Instance};
use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12Fence};

fn device() -> Device {
    Instance::new(InstanceDesc {
        debug: DebugLevel::Layer,
        dred: true,
    })
    .expect("factory")
    .create_device(AdapterSelect::Warp)
    .expect("WARP device")
}

fn assert_clean(device: &Device) {
    let v = device.validation();
    assert_eq!(v.failures(), 0, "validation errors: {v:?}");
}

fn pattern(x: u32, y: u32) -> [u8; 4] {
    [(x * 7) as u8, (y * 13) as u8, (x ^ y) as u8, 0xFF]
}

#[test]
fn texture_upload_copy_and_readback_round_trip() {
    let device = device();
    // Odd width: rows need padding to the 256-byte copy pitch.
    let (w, h) = (37, 19);
    let tex = device
        .create_texture_2d(w, h, Format::Bgra8Unorm, "test.tex")
        .expect("texture");
    let copy = device
        .create_texture_2d(w, h, Format::Bgra8Unorm, "test.copy")
        .expect("texture");
    let fp = device.footprint(&tex);
    assert_eq!(fp.row_bytes, w * 4);
    assert!(
        fp.row_pitch >= fp.row_bytes && fp.row_pitch.is_multiple_of(256),
        "{fp:?}"
    );
    assert_eq!(fp.rows, h);

    let mut upload = device
        .create_buffer(fp.total_bytes, MemoryKind::Upload, "test.upload")
        .expect("upload");
    {
        let bytes = upload.upload_mut();
        for y in 0..h {
            for x in 0..w {
                let at = (y * fp.row_pitch + x * 4) as usize;
                bytes[at..at + 4].copy_from_slice(&pattern(x, y));
            }
        }
    }
    let readback = device
        .create_buffer(fp.total_bytes, MemoryKind::Readback, "test.readback")
        .expect("readback");

    let mut list = device.command_list(QueueKind::Graphics).expect("list");
    list.texture_barrier(&tex, TextureLayout::Present, TextureLayout::CopyDest);
    list.copy_buffer_to_texture(&upload, &fp, &tex);
    list.texture_barrier(&tex, TextureLayout::CopyDest, TextureLayout::CopySource);
    list.texture_barrier(&copy, TextureLayout::Present, TextureLayout::CopyDest);
    list.copy_texture(&copy, &tex);
    list.texture_barrier(&copy, TextureLayout::CopyDest, TextureLayout::CopySource);
    list.copy_texture_to_buffer(&copy, &readback, &fp);
    list.texture_barrier(&tex, TextureLayout::CopySource, TextureLayout::Present);
    list.texture_barrier(&copy, TextureLayout::CopySource, TextureLayout::Present);
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Graphics, done, 10_000)
        .expect("wait");

    let bytes = readback.readback();
    for y in 0..h {
        for x in 0..w {
            let at = (y * fp.row_pitch + x * 4) as usize;
            assert_eq!(bytes[at..at + 4], pattern(x, y), "pixel ({x}, {y})");
        }
    }
    assert_clean(&device);
}

#[test]
fn command_lists_are_pooled_and_reused_after_their_fence() {
    let device = device();
    for kind in QueueKind::ALL {
        let before = device.pooled_command_lists(kind);
        let list = device.command_list(kind).expect("list");
        let done = device.submit(list).expect("submit");
        device.wait(kind, done, 10_000).expect("wait");
        assert_eq!(device.pooled_command_lists(kind), before + 1);
        // The finished pair is reused instead of creating a new one.
        let again = device.command_list(kind).expect("list");
        assert_eq!(device.pooled_command_lists(kind), before);
        device.submit(again).expect("submit");
    }
    device.wait_idle(10_000).expect("idle");
    assert_clean(&device);
}

#[test]
fn retired_objects_live_until_the_gpu_passes_them() {
    let device = device();
    // Hold the graphics queue on a GPU-side wait for a fence only the test signals.
    // SAFETY: valid device; plain fence creation.
    let gate: ID3D12Fence =
        unsafe { device.raw().CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("fence");
    let queue = device.queue(QueueKind::Graphics);
    // SAFETY: valid queue and fence; the wait is released below.
    unsafe { queue.raw().Wait(&gate, 1) }.expect("queue wait");
    let blocked = queue.signal().expect("signal");

    let marker = Arc::new(());
    device.retire(Arc::clone(&marker));
    assert_eq!(
        device.collect_retired(),
        1,
        "freed while the GPU was still behind"
    );
    assert_eq!(Arc::strong_count(&marker), 2);

    // SAFETY: CPU-side signal of the test's own fence.
    unsafe { gate.Signal(1) }.expect("release");
    device
        .wait(QueueKind::Graphics, blocked, 10_000)
        .expect("wait");
    assert_eq!(device.collect_retired(), 0);
    assert_eq!(
        Arc::strong_count(&marker),
        1,
        "retired object was not freed"
    );
    assert_clean(&device);
}

#[test]
fn readback_and_upload_buffers_are_mapped_for_their_lifetime() {
    let device = device();
    let mut upload = device
        .create_buffer(1024, MemoryKind::Upload, "test.upload")
        .expect("upload");
    assert_eq!(upload.upload_mut().len(), 1024);
    let readback = device
        .create_buffer(512, MemoryKind::Readback, "test.readback")
        .expect("readback");
    assert_eq!(readback.readback().len(), 512);
    let gpu = device
        .create_buffer(4096, MemoryKind::Gpu, "test.gpu")
        .expect("gpu buffer");
    assert_eq!(gpu.size(), 4096);
    assert_clean(&device);
}
