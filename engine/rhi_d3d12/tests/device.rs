//! GPU functional tests for device bring-up (TESTING.md → RHI).
//!
//! They run on WARP everywhere (CI has no GPU) and additionally on the hardware adapter when
//! one meets D-003. Validation is on (debug layer) where the machine has it, and every test
//! asserts zero validation errors.
//!
//! D3D12 devices are per-adapter singletons inside a process, and validation callbacks see all
//! messages of that device. Tests that remove the device or provoke validation errors on
//! purpose therefore live in their own test binaries (`removal.rs`, `validation.rs`).

#![cfg(windows)]

use fe_rhi::{AdapterKind, AdapterSelect, DebugLevel, InstanceDesc, QueueKind, RhiError, Version};
use fe_rhi_d3d12::{Device, Instance};

fn instance() -> Instance {
    Instance::new(InstanceDesc {
        debug: DebugLevel::Layer,
        dred: true,
    })
    .expect("DXGI factory")
}

fn assert_clean(device: &Device) {
    let v = device.validation();
    assert_eq!(v.failures(), 0, "validation errors: {v:?}");
}

#[test]
fn warp_device_comes_up_with_queues() {
    let instance = instance();
    let device = instance
        .create_device(AdapterSelect::Warp)
        .expect("WARP device");
    assert_eq!(device.info().kind, AdapterKind::Software);
    let caps = device.capabilities();
    assert!(caps.feature_level >= Version::new(12, 0), "{caps:?}");
    assert!(caps.shader_model >= Version::new(6, 6), "{caps:?}");
    assert_eq!(caps.resource_binding_tier, 3);
    if instance.debug_level() != DebugLevel::Off {
        assert!(
            device.validation_routed(),
            "validation on but messages not routed"
        );
    }

    for kind in QueueKind::ALL {
        let queue = device.queue(kind);
        assert_eq!(queue.kind(), kind);
        let first = queue.signal().expect("signal");
        let second = queue.signal().expect("signal");
        assert_eq!(second, first + 1, "timeline values increase by one");
        device.wait(kind, second, 10_000).expect("wait");
        assert!(queue.completed() >= second);
        assert_eq!(queue.last_signaled(), second);
    }
    device.wait_idle(10_000).expect("idle");
    device.check().expect("healthy");
    assert!(device.removed_report().is_none());
    assert_clean(&device);
}

#[test]
fn waiting_for_an_unsignaled_value_times_out() {
    let device = instance()
        .create_device(AdapterSelect::Warp)
        .expect("WARP device");
    let queue = device.queue(QueueKind::Copy);
    let never = queue.last_signaled() + 1000;
    match device.wait(QueueKind::Copy, never, 50) {
        Err(RhiError::Timeout { millis, .. }) => assert_eq!(millis, 50),
        other => panic!("expected a timeout, got {other:?}"),
    }
    assert_clean(&device);
}

#[test]
fn adapters_are_enumerated_with_capabilities() {
    let instance = instance();
    let adapters = instance.adapters().expect("adapters");
    for (i, a) in adapters.iter().enumerate() {
        assert_eq!(a.info.index as usize, i);
        assert!(!a.info.name.is_empty());
        let report = a.report();
        assert_eq!(report["meets_baseline"], a.unmet().is_empty());
    }
    let warp = instance.warp_adapter().expect("WARP adapter");
    assert_eq!(warp.info.kind, AdapterKind::Software);
    assert!(warp.caps.is_some());
}

#[test]
fn auto_selects_a_baseline_adapter_or_explains_why_not() {
    let instance = instance();
    let adapters = instance.adapters().expect("adapters");
    let qualified = adapters
        .iter()
        .find(|a| a.info.kind == AdapterKind::Hardware && a.unmet().is_empty());
    match (instance.create_device(AdapterSelect::Auto), qualified) {
        (Ok(device), Some(expected)) => {
            assert_eq!(device.info().name, expected.info.name);
            assert!(device.unmet_baseline().is_empty());
            device.wait_idle(10_000).expect("idle");
            assert_clean(&device);
        }
        (Err(RhiError::BaselineNotMet { adapters: rejected }), None) => {
            assert!(!rejected.is_empty());
            assert!(rejected.iter().all(|(_, unmet)| !unmet.is_empty()));
        }
        (Err(RhiError::NoAdapter), None) => {} // CI runner: software adapters only
        (result, qualified) => panic!(
            "auto selection {:?} disagrees with enumeration (qualified: {:?})",
            result.map(|d| d.info().name.clone()),
            qualified.map(|a| &a.info.name)
        ),
    }
}

#[test]
fn bad_adapter_index_is_an_error() {
    let instance = instance();
    let count = instance.adapters().expect("adapters").len() as u32;
    match instance.create_device(AdapterSelect::Index(count + 5)) {
        Err(RhiError::AdapterIndex { index, count: c }) => {
            assert_eq!(index, count + 5);
            assert_eq!(c, count);
        }
        other => panic!(
            "expected AdapterIndex, got {:?}",
            other.map(|d| d.info().name.clone())
        ),
    }
}

#[test]
fn device_report_is_complete_json() {
    let device = instance()
        .create_device(AdapterSelect::Warp)
        .expect("WARP device");
    let report = device.report();
    for key in [
        "backend",
        "adapter",
        "capabilities",
        "meets_baseline",
        "unmet",
        "debug",
        "dred",
        "validation",
    ] {
        assert!(report.get(key).is_some(), "missing {key}: {report:#}");
    }
    assert_eq!(report["backend"], "d3d12");
    assert!(report["capabilities"]["shader_model"].is_string());
}
