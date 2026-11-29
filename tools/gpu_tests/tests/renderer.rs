//! Renderer services on the GPU (WARP): the startup self-test, the pipeline cache's reuse and
//! hot-reload rebuilds, and per-pass GPU timings from the presenter's profiler.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, compile, device};
use fe_asset::Guid;
use fe_asset::shader::{ShaderEntry, ShaderLibrary, ShaderStage};
use fe_render::{PipelineCache, selftest};
use fe_shader::Stage;

/// A Fill library as the cooker would produce it (one permutation, given digest).
fn fill_library(squares: &str, digest: u8) -> ShaderLibrary {
    ShaderLibrary {
        guid: Guid::from_u128(1),
        name: "Fill".to_owned(),
        compiler: "test".to_owned(),
        features: Vec::new(),
        entries: vec![ShaderEntry {
            name: "main".to_owned(),
            function: "main".to_owned(),
            stage: ShaderStage::Compute,
            permutation: 0,
            bytecode: compile(
                "Engine/Shaders/Fill.hlsl",
                "main",
                Stage::Compute,
                &[("FILL_SQUARES", squares)],
            ),
        }],
        digest: [digest; 32],
    }
}

#[test]
fn self_test_passes_and_detects_wrong_shaders() {
    let device = Arc::new(device());
    let mut cache = PipelineCache::new(Arc::clone(&device));
    let checked = selftest::run(&device, &mut cache, &fill_library("0", 1)).expect("self-test");
    assert_eq!(checked, 256);
    // A library whose shader computes something else must fail the self-test.
    let err = selftest::run(&device, &mut cache, &fill_library("1", 2)).expect_err("wrong shader");
    assert!(err.contains("expected"), "{err}");
    assert_clean(&device);
}

#[test]
fn pipeline_cache_reuses_and_rebuilds_on_library_changes() {
    let device = Arc::new(device());
    let mut cache = PipelineCache::new(Arc::clone(&device));
    let v1 = fill_library("0", 1);
    let a = cache
        .compute("Engine/Shaders/Fill", &v1, "main", 0)
        .expect("pipeline");
    let b = cache
        .compute("Engine/Shaders/Fill", &v1, "main", 0)
        .expect("pipeline");
    assert!(
        Arc::ptr_eq(&a, &b),
        "same library version must reuse the pipeline"
    );
    assert_eq!(cache.len(), 1);

    let v2 = fill_library("1", 2);
    assert_eq!(
        cache.refresh("Engine/Shaders/Fill", &v2).expect("refresh"),
        1
    );
    assert_eq!(
        cache.refresh("Engine/Shaders/Fill", &v2).expect("refresh"),
        0,
        "already current"
    );
    let c = cache
        .compute("Engine/Shaders/Fill", &v2, "main", 0)
        .expect("pipeline");
    assert!(!Arc::ptr_eq(&a, &c), "a changed library must rebuild");
    assert!(
        cache
            .compute("Engine/Shaders/Fill", &v2, "other", 0)
            .is_err()
    );
    cache.forget("Engine/Shaders/Fill");
    assert!(cache.is_empty());
    drop((a, b, c));
    device.wait_idle(common::TIMEOUT_MS).expect("idle");
    assert_clean(&device);
}
