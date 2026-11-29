//! Startup GPU self-test: runs the cooked `Engine/Shaders/Fill` library through the pipeline
//! cache and bindless resources, and checks every value on the CPU. Proves, in both run modes,
//! that cooked shaders, the universal root signature, descriptors, barriers and readback work
//! on this machine before the first frame.

use fe_asset::shader::ShaderLibrary;
use fe_rhi::{BufferAccess, BufferView, MemoryKind, QueueKind};

use crate::pipelines::PipelineCache;
use crate::types::FillParams;

/// Library the self-test runs.
pub const SELF_TEST_LIBRARY: &str = "Engine/Shaders/Fill";
const VALUES: u32 = 256;
const BASE: u32 = 3;
const STRIDE: u32 = 5;
const TIMEOUT_MS: u32 = 10_000;

/// Runs the self-test; `Ok(values checked)`.
pub fn run(
    device: &fe_rhi_d3d12::Device,
    cache: &mut PipelineCache,
    library: &ShaderLibrary,
) -> Result<u32, String> {
    let squares = library
        .permutation(&[])
        .ok_or("Fill has an unexpected feature set")?;
    let pipeline = cache
        .compute(SELF_TEST_LIBRARY, library, "main", squares)
        .map_err(|e| e.to_string())?;
    let size = u64::from(VALUES) * 4;
    let output = device
        .create_buffer(size, MemoryKind::Gpu, "fe.selftest.output")
        .map_err(|e| e.to_string())?;
    let readback = device
        .create_buffer(size, MemoryKind::Readback, "fe.selftest.readback")
        .map_err(|e| e.to_string())?;
    let uav = device
        .create_buffer_uav(&output, BufferView::Raw)
        .map_err(|e| e.to_string())?;
    let mut list = device
        .command_list(QueueKind::Graphics)
        .map_err(|e| e.to_string())?;
    list.begin_event("gpu self-test");
    list.set_compute_pipeline(&pipeline);
    list.set_constants(&FillParams {
        output: uav.index(),
        count: VALUES,
        base: BASE,
        stride: STRIDE,
    })
    .map_err(|e| e.0)?;
    list.dispatch(VALUES.div_ceil(64), 1, 1);
    list.buffer_barrier(
        &output,
        BufferAccess::UnorderedAccess,
        BufferAccess::CopySource,
    );
    list.copy_buffer(&readback, &output, size);
    list.end_event();
    let done = device.submit(list).map_err(|e| e.to_string())?;
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .map_err(|e| e.to_string())?;
    for (i, word) in readback.readback().as_chunks::<4>().0.iter().enumerate() {
        let value = u32::from_le_bytes(*word);
        let expected = BASE + i as u32 * STRIDE;
        if value != expected {
            return Err(format!("element {i} is {value}, expected {expected}"));
        }
    }
    Ok(VALUES)
}
