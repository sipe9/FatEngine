//! Shared helpers: a validated WARP device, engine shader compilation, buffer transfers.

#![allow(dead_code, reason = "each test binary uses a subset")]

use std::collections::BTreeMap;
use std::path::Path;

use fe_rhi::{AdapterSelect, BufferAccess, DebugLevel, InstanceDesc, MemoryKind, QueueKind};
use fe_rhi_d3d12::{Buffer, Device, Instance};
use fe_shader::{Dxc, EntryRequest, Stage, resolve};

pub const TIMEOUT_MS: u32 = 10_000;

/// A WARP device with the debug layer (where installed).
pub fn device() -> Device {
    // Validation messages go to stderr (shown for failing tests).
    let _ = fe_core::log::init(Some("warn"));
    Instance::new(InstanceDesc {
        debug: DebugLevel::Layer,
        dred: true,
    })
    .expect("factory")
    .create_device(AdapterSelect::Warp)
    .expect("WARP device")
}

pub fn assert_clean(device: &Device) {
    let v = device.validation();
    assert_eq!(v.failures(), 0, "validation errors: {v:?}");
}

/// Compiles `function` of an engine shader (`Engine/Shaders/...`) from the repository.
pub fn compile(main: &str, function: &str, stage: Stage, defines: &[(&str, &str)]) -> Vec<u8> {
    let content = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content");
    let sources = resolve(main, |logical| {
        let rest = logical
            .strip_prefix("Engine/")
            .ok_or("not engine content")?;
        std::fs::read(content.join(rest)).map_err(|e| e.to_string())
    })
    .expect("resolve");
    let request = EntryRequest {
        entry: function.to_owned(),
        stage,
        defines: defines
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    };
    Dxc::shared()
        .expect("DXC")
        .compile(&sources, &request)
        .unwrap_or_else(|e| panic!("{main} {function}: {e}"))
        .bytecode
}

/// A GPU buffer initialized with `bytes` (uploaded and copied in its own submission).
pub fn gpu_buffer_with(device: &Device, bytes: &[u8], name: &str) -> Buffer {
    let buffer = device
        .create_buffer(bytes.len() as u64, MemoryKind::Gpu, name)
        .expect("gpu buffer");
    let mut upload = device
        .create_buffer(bytes.len() as u64, MemoryKind::Upload, "test.init")
        .expect("upload");
    upload.upload_mut()[..bytes.len()].copy_from_slice(bytes);
    let mut list = device.command_list(QueueKind::Graphics).expect("list");
    // No closing barrier: buffer writes of one submission are visible to the next (a barrier
    // to `None` would make the buffer inaccessible until another barrier).
    list.copy_buffer(&buffer, &upload, bytes.len() as u64);
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .expect("wait");
    buffer
}

/// Copies a GPU buffer (last used for UAV writes) back to the CPU.
pub fn read_back(device: &Device, buffer: &Buffer) -> Vec<u8> {
    let readback = device
        .create_buffer(buffer.size(), MemoryKind::Readback, "test.readback")
        .expect("readback");
    let mut list = device.command_list(QueueKind::Graphics).expect("list");
    list.buffer_barrier(
        buffer,
        BufferAccess::UnorderedAccess,
        BufferAccess::CopySource,
    );
    list.copy_buffer(&readback, buffer, buffer.size());
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .expect("wait");
    readback.readback().to_vec()
}

pub fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect()
}

pub fn repeat_word(value: u32, count: usize) -> Vec<u8> {
    std::iter::repeat_n(value.to_le_bytes(), count)
        .flatten()
        .collect()
}
