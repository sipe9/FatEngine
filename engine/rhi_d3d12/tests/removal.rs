//! Device removal produces a clean, reported error (TESTING.md → RHI: device removal).
//! Own test binary: removing the device affects every user of it in the process.

#![cfg(windows)]

use fe_rhi::{AdapterSelect, DebugLevel, InstanceDesc, QueueKind, RhiError};
use fe_rhi_d3d12::Instance;

#[test]
fn removed_device_reports_reason_and_fails_waits() {
    let instance = Instance::new(InstanceDesc {
        debug: DebugLevel::Off,
        dred: true,
    })
    .expect("factory");
    let device = instance
        .create_device(AdapterSelect::Warp)
        .expect("WARP device");
    device.wait_idle(10_000).expect("healthy before removal");

    device.simulate_removal().expect("RemoveDevice");

    let report = device.removed_report().expect("device reports removal");
    assert!(report.reason.starts_with("0x887A"), "{}", report.reason);
    assert!(report.to_string().starts_with("GPU device removed: "));
    match device.check() {
        Err(RhiError::DeviceRemoved(r)) => assert_eq!(r.reason, report.reason),
        other => panic!("check: expected DeviceRemoved, got {other:?}"),
    }
    match device.wait_idle(1000) {
        Err(RhiError::DeviceRemoved(_)) => {}
        other => panic!("wait_idle: expected DeviceRemoved, got {other:?}"),
    }
    assert_eq!(device.queue(QueueKind::Graphics).completed(), u64::MAX);
}
