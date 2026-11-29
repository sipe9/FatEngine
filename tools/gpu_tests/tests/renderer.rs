//! Renderer services on the GPU (WARP): the startup self-test, the pipeline cache's reuse and
//! hot-reload rebuilds, and per-pass GPU timings from the presenter's profiler.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, compile, device};
use fe_asset::Guid;
use fe_asset::shader::{ShaderEntry, ShaderLibrary, ShaderStage};
use fe_platform::DrawList;
use fe_render::{GpuPresenter, PipelineCache, PresentTarget, PresenterDesc, selftest};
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

#[test]
fn presenter_reports_per_pass_gpu_timings() {
    let device = Arc::new(device());
    let mut presenter = GpuPresenter::new(
        Arc::clone(&device),
        PresenterDesc {
            target: PresentTarget::Offscreen,
            width: 320,
            height: 180,
            vsync: false,
            frames_in_flight: 2,
        },
    )
    .expect("presenter");
    presenter.profiler_mut().record_all();
    let mut list = DrawList::default();
    list.clear([0.2, 0.3, 0.4]);
    for _ in 0..10 {
        presenter.present(&list, (320, 180)).expect("present");
    }
    let timings = presenter.gpu_timings();
    let upload = timings
        .iter()
        .find(|t| t.name == "upload")
        .expect("upload pass timed");
    assert!(upload.samples >= 7, "{upload:?}");
    assert!(
        upload.median_ms >= 0.0 && upload.median_ms < 1000.0,
        "{upload:?}"
    );
    let recorded = presenter.profiler_mut().recorded();
    assert_eq!(recorded["upload"].len(), upload.samples);
    drop(presenter);
    assert_clean(&device);
}
