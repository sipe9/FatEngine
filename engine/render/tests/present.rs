//! GPU presenter tests (TESTING.md → Renderer / RHI): what the GPU presents and reads back
//! must equal the CPU rasterization of the same draw list, pixel for pixel, through resizes,
//! offscreen and through a real (hidden) window swapchain. WARP, validation on.

#![cfg(windows)]

use std::sync::Arc;

use fe_platform::canvas::Canvas;
use fe_platform::{DrawList, EventQueue, Image, RawSurfaceHandle, WindowConfig, WindowMode};
use fe_render::backend::{Device, Instance};
use fe_render::{GpuPresenter, PresentTarget, PresenterDesc};
use fe_rhi::{AdapterSelect, DebugLevel, InstanceDesc, QueueKind};

fn device() -> Arc<Device> {
    Arc::new(
        Instance::new(InstanceDesc {
            debug: DebugLevel::Layer,
            dred: true,
        })
        .expect("factory")
        .create_device(AdapterSelect::Warp)
        .expect("WARP device"),
    )
}

fn scene(seed: u32) -> DrawList {
    let mut list = DrawList::default();
    list.clear([0.05, 0.1, 0.2]);
    list.rect(3 + seed as i32, 4, 20, 9, [0.9, 0.2, 0.1]);
    list.rect(-5, 30, 15, 50, [0.1, 0.8, 0.3]); // clipped
    list.text(2, 14, 12, [1.0, 1.0, 1.0], format!("frame {seed}"));
    list
}

fn cpu_reference(list: &DrawList, size: (u32, u32)) -> Image {
    let mut canvas = Canvas::new(size.0, size.1).expect("canvas");
    canvas.render(list);
    canvas.capture()
}

fn assert_same(gpu: &Image, cpu: &Image, what: &str) {
    assert_eq!(
        (gpu.width, gpu.height),
        (cpu.width, cpu.height),
        "{what}: size"
    );
    if gpu.rgba != cpu.rgba {
        let first = gpu
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(cpu.rgba.as_chunks::<4>().0)
            .position(|(a, b)| a != b)
            .unwrap_or(0) as u32;
        panic!(
            "{what}: first differing pixel ({}, {}): gpu {:?} cpu {:?}",
            first % gpu.width,
            first / gpu.width,
            gpu.pixel(first % gpu.width, first / gpu.width),
            cpu.pixel(first % gpu.width, first / gpu.width),
        );
    }
}

fn assert_clean(device: &Device) {
    let v = device.validation();
    assert_eq!(v.failures(), 0, "validation errors: {v:?}");
}

#[test]
fn offscreen_frames_read_back_exactly_and_survive_resizes() {
    let device = device();
    let mut presenter = GpuPresenter::new(
        Arc::clone(&device),
        PresenterDesc {
            target: PresentTarget::Offscreen,
            width: 64,
            height: 40,
            vsync: false,
            frames_in_flight: 2,
        },
    )
    .expect("presenter");
    assert_eq!(presenter.name(), "d3d12-offscreen");
    assert!(
        presenter.capture().expect("capture").is_none(),
        "nothing presented yet"
    );

    for (frame, size) in [(0, (64, 40)), (1, (64, 40)), (2, (101, 33)), (3, (17, 70))] {
        let list = scene(frame);
        presenter.present(&list, size).expect("present");
        let gpu = presenter.capture().expect("capture").expect("frame");
        assert_same(
            &gpu,
            &cpu_reference(&list, size),
            &format!("frame {frame} at {size:?}"),
        );
    }
    presenter
        .present(&scene(9), (0, 0))
        .expect("minimized frames are skipped");
    assert_eq!(presenter.frames(), 4);
    drop(presenter);
    assert_eq!(
        device.collect_retired(),
        0,
        "resize leftovers were not freed"
    );
    assert_clean(&device);
}

#[test]
fn frames_in_flight_reuse_slots_and_command_lists() {
    let device = device();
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
    for frame in 0..30 {
        presenter
            .present(&scene(frame), (320, 180))
            .expect("present");
    }
    // Two slots in flight: allocators get recycled instead of growing with the frame count.
    let pooled = device.pooled_command_lists(QueueKind::Graphics);
    assert!(pooled <= 4, "{pooled} command lists pooled after 30 frames");
    let gpu = presenter.capture().expect("capture").expect("frame");
    assert_same(&gpu, &cpu_reference(&scene(29), (320, 180)), "last frame");
    assert_clean(&device);
}

#[test]
fn window_swapchain_presents_resizes_and_captures() {
    let device = device();
    let queue = EventQueue::new();
    let window = fe_platform::create_window(
        &WindowConfig {
            title: "fe_render swapchain test".to_owned(),
            width: 320,
            height: 180,
            mode: WindowMode::Hidden,
        },
        queue,
    )
    .expect("hidden window");
    let RawSurfaceHandle::Win32 { hwnd, .. } = window.raw_handle() else {
        panic!("not a Win32 window");
    };
    let size = window.client_size();
    let mut presenter = GpuPresenter::new(
        Arc::clone(&device),
        PresenterDesc {
            target: PresentTarget::Window { hwnd },
            width: size.0,
            height: size.1,
            vsync: false,
            frames_in_flight: 2,
        },
    )
    .expect("presenter");
    assert_eq!(presenter.name(), "d3d12-swapchain");

    for frame in 0..5 {
        presenter.present(&scene(frame), size).expect("present");
    }
    let gpu = presenter.capture().expect("capture").expect("frame");
    assert_same(&gpu, &cpu_reference(&scene(4), size), "window frame");

    let resized = (400, 250);
    for frame in 5..8 {
        presenter
            .present(&scene(frame), resized)
            .expect("present after resize");
    }
    assert_eq!(presenter.size(), resized);
    let gpu = presenter.capture().expect("capture").expect("frame");
    assert_same(
        &gpu,
        &cpu_reference(&scene(7), resized),
        "resized window frame",
    );
    drop(presenter);
    drop(window);
    assert_clean(&device);
}
