//! GPU presenter + overlay (TESTING.md → Renderer): draw lists rendered on the GPU match the
//! CPU canvas for solid shapes, text renders inside its layout box, and frames survive resizes,
//! offscreen and through a real (hidden) window swapchain. WARP, validation on.

#![cfg(windows)]

mod common;

use std::path::Path;
use std::sync::Arc;

use common::{assert_clean, compile, device};
use fe_asset::Guid;
use fe_asset::font::FontAsset;
use fe_asset::shader::{ShaderEntry, ShaderLibrary, ShaderStage};
use fe_cook::font_source::{FontSource, build_font};
use fe_platform::canvas::Canvas;
use fe_platform::{DrawList, EventQueue, Image, RawSurfaceHandle, WindowConfig, WindowMode};
use fe_render::{GpuPresenter, PresentTarget, PresenterDesc};
use fe_rhi::QueueKind;
use fe_rhi_d3d12::Device;
use fe_shader::Stage;

fn overlay_library() -> ShaderLibrary {
    let source = "Engine/Shaders/Overlay.hlsl";
    let entry = |name: &str, stage, runtime| ShaderEntry {
        name: name.to_owned(),
        function: name.to_owned(),
        stage: runtime,
        permutation: 0,
        bytecode: compile(source, name, stage, &[]),
    };
    ShaderLibrary {
        guid: Guid::from_u128(7),
        name: "Overlay".to_owned(),
        compiler: "test".to_owned(),
        features: Vec::new(),
        entries: vec![
            entry("ps", Stage::Pixel, ShaderStage::Pixel),
            entry("vs", Stage::Vertex, ShaderStage::Vertex),
        ],
        digest: [7; 32],
    }
}

fn engine_font() -> FontAsset {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content/Fonts");
    let text = std::fs::read_to_string(dir.join("Mono.ffont")).expect("descriptor");
    let source = FontSource::parse(&text, Path::new("Mono.ffont")).expect("parse");
    build_font(
        &std::fs::read(dir.join(&source.source)).expect("ttf"),
        &source,
    )
    .expect("font")
}

fn presenter(device: &Arc<Device>, target: PresentTarget, size: (u32, u32)) -> GpuPresenter {
    GpuPresenter::new(
        Arc::clone(device),
        PresenterDesc {
            target,
            width: size.0,
            height: size.1,
            vsync: false,
            frames_in_flight: 2,
        },
        &overlay_library(),
        engine_font(),
    )
    .expect("presenter")
}

fn shapes(seed: i32) -> DrawList {
    let mut list = DrawList::default();
    list.clear([0.05, 0.1, 0.2]);
    list.rect(3 + seed, 4, 20, 9, [0.9, 0.2, 0.1]);
    list.rect(-5, 30, 15, 50, [0.1, 0.8, 0.3]); // clipped
    list.rect(10, 12, 30, 6, [0.5, 0.5, 0.5]); // overlaps the first: draw order matters
    list
}

fn cpu_reference(list: &DrawList, size: (u32, u32)) -> Image {
    let mut canvas = Canvas::new(size.0, size.1).expect("canvas");
    canvas.render(list);
    canvas.capture()
}

/// Largest per-channel difference (sRGB conversion may round differently by one step).
fn max_difference(a: &Image, b: &Image) -> u8 {
    assert_eq!((a.width, a.height), (b.width, b.height), "size");
    a.rgba
        .iter()
        .zip(&b.rgba)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

#[test]
fn solid_shapes_match_the_cpu_canvas_across_resizes() {
    let device = Arc::new(device());
    let mut p = presenter(&device, PresentTarget::Offscreen, (64, 40));
    assert!(
        p.capture().expect("capture").is_none(),
        "nothing presented yet"
    );
    for (seed, size) in [(0, (64, 40)), (1, (64, 40)), (2, (101, 33)), (3, (17, 70))] {
        let list = shapes(seed);
        p.present(&list, size).expect("present");
        let gpu = p.capture().expect("capture").expect("frame");
        let diff = max_difference(&gpu, &cpu_reference(&list, size));
        assert!(
            diff <= 1,
            "frame {seed} at {size:?}: channel difference {diff}"
        );
    }
    p.present(&shapes(9), (0, 0))
        .expect("minimized frames are skipped");
    assert_eq!(p.frames(), 4);
    drop(p);
    assert_eq!(
        device.collect_retired(),
        0,
        "resize leftovers were not freed"
    );
    assert_clean(&device);
}

#[test]
fn text_is_inked_only_inside_its_layout_box_and_deterministic() {
    let device = Arc::new(device());
    let font = engine_font();
    let size = (320, 80);
    let (x, y, em) = (20, 16, 24);
    let text = "FatEngine 2D";
    let mut list = DrawList::default();
    list.clear([0.0, 0.0, 0.0]);
    list.text(x, y, em, [1.0, 1.0, 1.0], text);
    let mut p = presenter(&device, PresentTarget::Offscreen, size);
    p.present(&list, size).expect("present");
    let first = p.capture().expect("capture").expect("frame");
    p.present(&list, size).expect("present");
    let second = p.capture().expect("capture").expect("frame");
    assert!(first == second, "text rendering is not deterministic");

    let width = font.measure(text, em as f32);
    let scale = em as f32 / font.raster_size;
    let (x0, x1) = (x as f32 - 2.0, x as f32 + width + 2.0);
    let (y0, y1) = (
        y as f32 - 2.0,
        y as f32 + (font.ascent - font.descent) * scale + 2.0,
    );
    let mut inked = 0;
    for py in 0..size.1 {
        for px in 0..size.0 {
            let lum = first.pixel(px, py)[1];
            let inside = (x0..x1).contains(&(px as f32)) && (y0..y1).contains(&(py as f32));
            if !inside {
                assert_eq!(lum, 0, "ink outside the text box at ({px}, {py})");
            } else if lum > 200 {
                inked += 1;
            }
        }
    }
    // 11 visible glyphs at 24 px: a few hundred solidly inked pixels.
    assert!((150..3000).contains(&inked), "{inked} inked pixels");
    // A space advances without ink: the gap before "2D" stays dark in its middle.
    let gap_x =
        x as f32 + font.measure("FatEngine", em as f32) + font.measure(" ", em as f32) * 0.5;
    let mid_y = y as f32 + font.ascent * scale * 0.6;
    assert!(
        first.pixel(gap_x as u32, mid_y as u32)[1] < 40,
        "space is inked"
    );
    assert_clean(&device);
}

#[test]
fn frames_in_flight_reuse_slots_and_command_lists() {
    let device = Arc::new(device());
    let mut p = presenter(&device, PresentTarget::Offscreen, (320, 180));
    for frame in 0..30 {
        p.present(&shapes(frame % 5), (320, 180)).expect("present");
    }
    let pooled = device.pooled_command_lists(QueueKind::Graphics);
    assert!(pooled <= 4, "{pooled} command lists pooled after 30 frames");
    let gpu = p.capture().expect("capture").expect("frame");
    assert!(max_difference(&gpu, &cpu_reference(&shapes(4), (320, 180))) <= 1);
    assert_clean(&device);
}

#[test]
fn window_swapchain_presents_resizes_and_captures() {
    let device = Arc::new(device());
    let window = fe_platform::create_window(
        &WindowConfig {
            title: "fe overlay swapchain test".to_owned(),
            width: 320,
            height: 180,
            mode: WindowMode::Hidden,
        },
        EventQueue::new(),
    )
    .expect("hidden window");
    let RawSurfaceHandle::Win32 { hwnd, .. } = window.raw_handle() else {
        panic!("not a Win32 window");
    };
    let size = window.client_size();
    let mut p = presenter(&device, PresentTarget::Window { hwnd }, size);
    assert_eq!(p.name(), "d3d12-swapchain");
    for frame in 0..5 {
        p.present(&shapes(frame), size).expect("present");
    }
    let gpu = p.capture().expect("capture").expect("frame");
    assert!(max_difference(&gpu, &cpu_reference(&shapes(4), size)) <= 1);
    let resized = (400, 250);
    for frame in 5..8 {
        p.present(&shapes(frame), resized)
            .expect("present after resize");
    }
    assert_eq!(p.size(), resized);
    let gpu = p.capture().expect("capture").expect("frame");
    assert!(max_difference(&gpu, &cpu_reference(&shapes(7), resized)) <= 1);
    let timings = p.gpu_timings();
    assert!(timings.iter().any(|t| t.name == "overlay"), "{timings:?}");
    assert!(timings.iter().any(|t| t.name == "blit"), "{timings:?}");

    // Native GPU capture (D-025) of the last frame: the graph's passes and every resource.
    let dir = tempfile::tempdir().expect("dir");
    let report = p
        .capture_gpu_frame(&shapes(7), dir.path())
        .expect("GPU capture");
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report.manifest).expect("manifest"))
            .expect("json");
    assert_eq!(manifest["passes"][0]["name"], "overlay");
    assert_eq!(manifest["passes"][1]["name"], "blit");
    assert_eq!(manifest["frame"]["width"], resized.0);
    assert_eq!(manifest["resources"][0]["capture"]["file"], "frame.png");
    assert_eq!(
        manifest["resources"][1]["capture"]["file"],
        "backbuffer.png"
    );
    let decoder = png::Decoder::new(std::io::BufReader::new(
        std::fs::File::open(dir.path().join("frame.png")).expect("frame.png"),
    ));
    let mut reader = decoder.read_info().expect("png");
    let mut rgba = vec![0; reader.output_buffer_size().expect("size")];
    reader.next_frame(&mut rgba).expect("frame");
    assert!(
        rgba == gpu.rgba,
        "captured frame texture differs from the presented frame"
    );
    p.present(&shapes(8), resized)
        .expect("presenting continues after a capture");
    drop(p);
    drop(window);
    assert_clean(&device);
}
