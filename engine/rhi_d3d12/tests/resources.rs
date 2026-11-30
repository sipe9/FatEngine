//! GPU functional tests: buffers, textures, copies, barriers, command list pooling and
//! deferred destruction (TESTING.md → RHI). WARP everywhere, validation on, zero errors.

#![cfg(windows)]

use std::sync::Arc;

use fe_rhi::{
    AdapterSelect, DebugLevel, Format, InstanceDesc, MemoryKind, QueueKind, TextureLayout,
    TextureUsage,
};
use fe_rhi_d3d12::{Device, FOOTPRINT_ALIGNMENT, Instance};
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
fn block_compressed_mip_chains_upload_from_one_buffer_and_read_back() {
    let device = device();
    // 12x8 BC7: mips 12x8 (3x2 blocks), 6x4 (2x1), 3x2 (1x1 partial), 1x1 (1x1 partial).
    let (w, h, mips) = (12, 8, 4);
    let tex = device
        .create_texture_mips(
            w,
            h,
            mips,
            Format::Bc7UnormSrgb,
            TextureUsage {
                sampled: true,
                ..TextureUsage::default()
            },
            "test.bc7",
        )
        .expect("texture");
    assert_eq!(tex.mip_levels(), mips);
    let blocks = [(3, 2), (2, 1), (1, 1), (1, 1)];
    // Every mip at an aligned offset of one upload buffer.
    let mut footprints = Vec::new();
    let mut offset = 0u64;
    for (mip, &(bw, bh)) in blocks.iter().enumerate() {
        let fp = device.footprint_mip(&tex, mip as u32).at(offset);
        assert_eq!(
            (fp.mip, fp.rows, fp.row_bytes),
            (mip as u32, bh, bw * 16),
            "{fp:?}"
        );
        assert_eq!(
            Format::Bc7UnormSrgb.image_size(w >> mip, (h >> mip).max(1)),
            u64::from(bw * bh * 16)
        );
        offset = (offset + fp.total_bytes).next_multiple_of(FOOTPRINT_ALIGNMENT);
        footprints.push(fp);
    }
    let byte = |mip: usize, row: u32, i: usize| (mip * 64 + row as usize * 32 + i) as u8 ^ 0x5A;
    let mut upload = device
        .create_buffer(offset, MemoryKind::Upload, "test.bc7.upload")
        .expect("upload");
    {
        let bytes = upload.upload_mut();
        for (mip, fp) in footprints.iter().enumerate() {
            for row in 0..fp.rows {
                let at = (fp.offset() + u64::from(row * fp.row_pitch)) as usize;
                for i in 0..fp.row_bytes as usize {
                    bytes[at + i] = byte(mip, row, i);
                }
            }
        }
    }
    let readback = device
        .create_buffer(offset, MemoryKind::Readback, "test.bc7.readback")
        .expect("readback");
    let mut list = device.command_list(QueueKind::Graphics).expect("list");
    list.texture_barrier(&tex, tex.initial_layout(), TextureLayout::CopyDest);
    for fp in &footprints {
        list.copy_buffer_to_texture(&upload, fp, &tex);
    }
    list.texture_barrier(&tex, TextureLayout::CopyDest, TextureLayout::CopySource);
    for fp in &footprints {
        list.copy_texture_to_buffer(&tex, &readback, fp);
    }
    list.texture_barrier(
        &tex,
        TextureLayout::CopySource,
        TextureLayout::ShaderResource,
    );
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Graphics, done, 10_000)
        .expect("wait");
    let bytes = readback.readback();
    for (mip, fp) in footprints.iter().enumerate() {
        for row in 0..fp.rows {
            let at = (fp.offset() + u64::from(row * fp.row_pitch)) as usize;
            for i in 0..fp.row_bytes as usize {
                assert_eq!(
                    bytes[at + i],
                    byte(mip, row, i),
                    "mip {mip} row {row} byte {i}"
                );
            }
        }
    }
    // A view over every mip.
    device.create_texture_srv(&tex).expect("srv");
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
