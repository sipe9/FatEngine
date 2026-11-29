//! Validation messages are routed to the log and counted, so GPU tests can fail on them.
//! Own test binary: the error provoked here would count against other tests' devices.

#![cfg(windows)]

use fe_rhi::{AdapterSelect, DebugLevel, InstanceDesc};
use fe_rhi_d3d12::Instance;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
    ID3D12CommandQueue,
};

#[test]
fn invalid_api_use_is_counted_as_a_validation_error() {
    let instance = Instance::new(InstanceDesc {
        debug: DebugLevel::Layer,
        dred: false,
    })
    .expect("factory");
    if instance.debug_level() == DebugLevel::Off {
        eprintln!("skipped: D3D12 debug layer not installed on this machine");
        return;
    }
    let device = instance
        .create_device(AdapterSelect::Warp)
        .expect("WARP device");
    assert!(device.validation_routed());
    assert_eq!(device.validation().failures(), 0);

    let bogus = D3D12_COMMAND_QUEUE_DESC {
        Type: D3D12_COMMAND_LIST_TYPE(77),
        Priority: 0,
        Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
        NodeMask: 0,
    };
    // SAFETY: a valid device and descriptor pointer; the descriptor's queue type is invalid on
    // purpose, which the runtime rejects (and the debug layer reports) without side effects.
    let result: windows::core::Result<ID3D12CommandQueue> =
        unsafe { device.raw().CreateCommandQueue(&bogus) };
    assert!(result.is_err(), "invalid queue type was accepted");
    assert!(
        device.validation().failures() >= 1,
        "the debug layer error was not counted: {:?}",
        device.validation()
    );
    device
        .check()
        .expect("an invalid call does not remove the device");
}
