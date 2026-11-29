//! Compiled engine shaders run on the GPU (WARP, validation on), and `GpuStruct` layouts match
//! what HLSL writes (TESTING.md → Shader pipeline: GpuStruct layout parity).
//!
//! Pipelines are built by hand here (root constants + a root UAV); the engine's universal root
//! signature and pipeline API arrive in M2.4.

#![cfg(windows)]

use std::collections::BTreeMap;
use std::mem::ManuallyDrop;
use std::path::Path;

use fe_gpu_types::{GpuType, from_bytes};
use fe_render::types::{FillParams, LayoutProbe};
use fe_rhi::{AdapterSelect, DebugLevel, InstanceDesc, MemoryKind, QueueKind};
use fe_rhi_d3d12::{Device, Instance};
use fe_shader::{Dxc, EntryRequest, Stage, resolve};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION_1_0, D3D12_BARRIER_ACCESS_COPY_SOURCE,
    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0,
    D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_TYPE_BUFFER,
    D3D12_BUFFER_BARRIER, D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_ROOT_CONSTANTS,
    D3D12_ROOT_DESCRIPTOR, D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0,
    D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, D3D12_ROOT_PARAMETER_TYPE_UAV,
    D3D12_ROOT_SIGNATURE_DESC, D3D12_SHADER_BYTECODE, D3D12_SHADER_VISIBILITY_ALL,
    D3D12SerializeRootSignature, ID3D12PipelineState, ID3D12RootSignature,
};

fn device() -> Device {
    Instance::new(InstanceDesc {
        debug: DebugLevel::Layer,
        dred: true,
    })
    .expect("factory")
    .create_device(AdapterSelect::Warp)
    .expect("WARP device")
}

/// Compiles an engine shader from the repository's engine content.
fn compile(main: &str, defines: &[(&str, &str)]) -> Vec<u8> {
    let content = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content");
    let sources = resolve(main, |logical| {
        let rest = logical
            .strip_prefix("Engine/")
            .ok_or("not engine content")?;
        std::fs::read(content.join(rest)).map_err(|e| e.to_string())
    })
    .expect("resolve");
    let request = EntryRequest {
        entry: "main".to_owned(),
        stage: Stage::Compute,
        defines: defines
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    };
    Dxc::shared()
        .expect("DXC")
        .compile(&sources, &request)
        .expect("compile")
        .bytecode
}

/// Root signature: [0] `constants` 32-bit root constants at b0, [1] root UAV at u0.
fn pipeline(
    device: &Device,
    bytecode: &[u8],
    constants: u32,
) -> (ID3D12RootSignature, ID3D12PipelineState) {
    let mut params = vec![D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR {
                ShaderRegister: 0,
                RegisterSpace: 0,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }];
    if constants > 0 {
        params.insert(
            0,
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: constants,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        );
    }
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        ..Default::default()
    };
    let mut blob: Option<ID3DBlob> = None;
    // SAFETY: valid descriptor; out-parameter blob.
    unsafe { D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1_0, &mut blob, None) }
        .expect("serialize root signature");
    let blob = blob.expect("blob");
    // SAFETY: the blob owns `GetBufferSize` bytes at `GetBufferPointer`.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    // SAFETY: a serialized root signature.
    let root: ID3D12RootSignature =
        unsafe { device.raw().CreateRootSignature(0, bytes) }.expect("root signature");
    let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: borrowed for the call below; `root` outlives it.
        pRootSignature: unsafe { std::mem::transmute_copy(&root) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytecode.as_ptr().cast(),
            BytecodeLength: bytecode.len(),
        },
        ..Default::default()
    };
    // SAFETY: valid descriptor; the D3D12 runtime validates the DXIL signature here.
    let pso: ID3D12PipelineState = unsafe { device.raw().CreateComputePipelineState(&pso_desc) }
        .expect("compute pipeline (DXIL accepted by the runtime)");
    let _ = ManuallyDrop::new(pso_desc); // the borrowed root signature must not be released
    (root, pso)
}

/// Runs `bytecode` with `groups` thread groups and returns the first `bytes` of u0.
fn run(device: &Device, bytecode: &[u8], constants: &[u32], groups: u32, bytes: u64) -> Vec<u8> {
    let (root, pso) = pipeline(device, bytecode, constants.len() as u32);
    let output = device
        .create_buffer(bytes, MemoryKind::Gpu, "test.output")
        .expect("buffer");
    let readback = device
        .create_buffer(bytes, MemoryKind::Readback, "test.readback")
        .expect("readback");
    let mut list = device.command_list(QueueKind::Compute).expect("list");
    let raw = list.raw().clone();
    // SAFETY: recording valid state into an open list.
    unsafe {
        raw.SetComputeRootSignature(&root);
        raw.SetPipelineState(&pso);
        let uav_param = if constants.is_empty() {
            0
        } else {
            raw.SetComputeRoot32BitConstants(
                0,
                constants.len() as u32,
                constants.as_ptr().cast(),
                0,
            );
            1
        };
        raw.SetComputeRootUnorderedAccessView(uav_param, output.gpu_address());
        raw.Dispatch(groups, 1, 1);
        let barrier = D3D12_BUFFER_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            SyncAfter: D3D12_BARRIER_SYNC_COPY,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
            pResource: std::mem::transmute_copy(output.raw()),
            Offset: 0,
            Size: u64::MAX,
        };
        raw.Barrier(&[D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pBufferBarriers: &raw const barrier,
            },
        }]);
        let _ = ManuallyDrop::new(barrier);
    }
    list.copy_buffer(&readback, &output, bytes);
    let done = device.submit(list).expect("submit");
    device.wait(QueueKind::Compute, done, 10_000).expect("wait");
    let data = readback.readback()[..bytes as usize].to_vec();
    let v = device.validation();
    assert_eq!(v.failures(), 0, "validation errors: {v:?}");
    data
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect()
}

#[test]
fn fill_shader_runs_with_each_permutation() {
    let device = device();
    let params = FillParams {
        count: 100,
        base: 7,
        stride: 3,
    };
    let constants = [params.count, params.base, params.stride];
    assert_eq!(FillParams::SIZE, constants.len() * 4);
    for (squares, expect) in [
        ("0", Box::new(|i: u32| 7 + i * 3) as Box<dyn Fn(u32) -> u32>),
        ("1", Box::new(|i: u32| 7 + i * i * 3)),
    ] {
        let bytecode = compile("Engine/Shaders/Fill.hlsl", &[("FILL_SQUARES", squares)]);
        let out = words(&run(&device, &bytecode, &constants, 2, 128 * 4));
        for (i, value) in out.iter().enumerate().take(100) {
            assert_eq!(
                *value,
                expect(i as u32),
                "FILL_SQUARES={squares} element {i}"
            );
        }
        assert!(out[100..].iter().all(|&v| v == 0), "wrote past count");
    }
}

#[test]
fn layout_probe_written_by_hlsl_reads_back_as_the_rust_struct() {
    let device = device();
    let count = 64u32;
    let bytecode = compile("Engine/Shaders/Test/LayoutProbe.hlsl", &[]);
    let bytes = run(
        &device,
        &bytecode,
        &[],
        count / 32,
        u64::from(count) * LayoutProbe::SIZE as u64,
    );
    let probes: Vec<LayoutProbe> = from_bytes(&bytes).expect("whole structs");
    for (i, probe) in probes.iter().enumerate() {
        assert_eq!(*probe, LayoutProbe::expected(i as u32), "element {i}");
    }
}
