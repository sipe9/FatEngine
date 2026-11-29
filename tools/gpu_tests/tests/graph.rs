//! Render graph execution (TESTING.md → Renderer: render graph): transient resources in
//! aliased memory give correct results under validation, culled passes never run, transient
//! memory is reused across frames, and the native GPU capture (D-025) reads every resource back
//! after its last use. WARP, validation on.

#![cfg(windows)]

mod common;

use std::cell::Cell;

use common::{
    TIMEOUT_MS, assert_clean, compile, device, gpu_buffer_with, read_back, repeat_word, words,
};
use fe_render::graph::{BufferUse, RenderGraph, TextureUse, TransientPool};
use fe_render::types::FillParams;
use fe_rhi::{BufferAccess, BufferView, Format, QueueKind, TextureLayout, TextureUsage};
use fe_rhi_d3d12::{ComputePipeline, Device};
use fe_shader::Stage;

const WORDS: u32 = 4096;
const BYTES: u64 = WORDS as u64 * 4;

fn fill_pipeline(device: &Device) -> ComputePipeline {
    let bytecode = compile(
        "Engine/Shaders/Fill.hlsl",
        "main",
        Stage::Compute,
        &[("FILL_SQUARES", "0")],
    );
    device
        .create_compute_pipeline("test.graph.fill", &bytecode)
        .expect("pipeline")
}

fn expected(base: u32) -> Vec<u32> {
    (0..WORDS).map(|i| base + i * 3).collect()
}

/// The imported outputs of [`record_chains`].
struct Chains {
    out_a: fe_rhi_d3d12::Buffer,
    out_b: fe_rhi_d3d12::Buffer,
}

/// Two fill→copy chains whose transients (`a`, `b`) never live at the same time, plus a dead
/// pass that sets `dead_ran` if it runs.
fn record_chains<'a>(
    graph: &mut RenderGraph<'a>,
    pipeline: &'a ComputePipeline,
    chains: &'a Chains,
    dead_ran: &'a Cell<bool>,
) {
    let a = graph.create_buffer("a", BYTES);
    let b = graph.create_buffer("b", BYTES);
    let dead = graph.create_buffer("dead", BYTES);
    let out_a = graph.import_buffer(
        "out_a",
        &chains.out_a,
        BufferAccess::None,
        BufferAccess::UnorderedAccess,
    );
    let out_b = graph.import_buffer(
        "out_b",
        &chains.out_b,
        BufferAccess::None,
        BufferAccess::UnorderedAccess,
    );
    let fill = move |id, base| {
        move |ctx: &mut fe_render::graph::PassContext<'_>| {
            ctx.cmd.set_compute_pipeline(pipeline);
            ctx.cmd
                .set_constants(&FillParams {
                    output: ctx.res.buffer_uav(id, BufferView::Raw),
                    count: WORDS,
                    base,
                    stride: 3,
                })
                .expect("constants");
            ctx.cmd.dispatch(WORDS / 64, 1, 1);
            Ok(())
        }
    };
    let copy = |src, dst| {
        move |ctx: &mut fe_render::graph::PassContext<'_>| {
            ctx.cmd
                .copy_buffer(ctx.res.buffer(dst), ctx.res.buffer(src), BYTES);
            Ok(())
        }
    };
    graph
        .add_pass("fill-a")
        .buffer(a, BufferUse::Storage(BufferView::Raw))
        .execute(fill(a, 1));
    graph
        .add_pass("copy-a")
        .buffer(a, BufferUse::CopySource)
        .buffer(out_a, BufferUse::CopyDest)
        .execute(copy(a, out_a));
    graph
        .add_pass("dead")
        .buffer(dead, BufferUse::Storage(BufferView::Raw))
        .execute(|_| {
            dead_ran.set(true);
            Ok(())
        });
    graph
        .add_pass("fill-b")
        .buffer(b, BufferUse::Storage(BufferView::Raw))
        .execute(fill(b, 100_000));
    graph
        .add_pass("copy-b")
        .buffer(b, BufferUse::CopySource)
        .buffer(out_b, BufferUse::CopyDest)
        .execute(copy(b, out_b));
}

fn chains(device: &Device) -> Chains {
    let init = repeat_word(0xDEAD_BEEF, WORDS as usize);
    Chains {
        out_a: gpu_buffer_with(device, &init, "test.graph.out_a"),
        out_b: gpu_buffer_with(device, &init, "test.graph.out_b"),
    }
}

#[test]
fn aliased_transients_give_correct_results_and_culled_passes_never_run() {
    let device = device();
    let pipeline = fill_pipeline(&device);
    let chains = chains(&device);
    let mut pool = TransientPool::new();
    let mut heap_bytes = None;
    for frame in 0..3 {
        let dead_ran = Cell::new(false);
        let mut graph = RenderGraph::new();
        record_chains(&mut graph, &pipeline, &chains, &dead_ran);
        let mut cmd = device.command_list(QueueKind::Graphics).expect("list");
        let executed = graph
            .execute(&device, &mut cmd, &mut pool, None, false)
            .expect("execute");
        let done = device.submit(cmd).expect("submit");
        drop(executed.capture);
        device
            .wait(QueueKind::Graphics, done, TIMEOUT_MS)
            .expect("wait");

        let compiled = &executed.compiled;
        assert_eq!(compiled.culled, ["dead"]);
        assert!(!dead_ran.get(), "a culled pass's callback must not run");
        assert_eq!(
            compiled.slots.len(),
            1,
            "a and b share one slot: {:?}",
            compiled.slots
        );
        assert!(compiled.transient_bytes() < compiled.unaliased_bytes());
        assert_eq!(
            words(&read_back(&device, &chains.out_a)),
            expected(1),
            "frame {frame}"
        );
        assert_eq!(
            words(&read_back(&device, &chains.out_b)),
            expected(100_000),
            "frame {frame}"
        );

        // Same graph every frame: heaps and placed resources are reused.
        let bytes = pool.heap_bytes();
        assert_eq!(*heap_bytes.get_or_insert(bytes), bytes, "frame {frame}");
        assert_eq!(
            pool.cached_resources(),
            1,
            "a and b have one description: one resource"
        );
    }
    assert_clean(&device);
}

#[test]
fn transient_render_target_renders_and_copies_out() {
    let device = device();
    let output = device
        .create_texture(
            32,
            16,
            Format::Rgba8Unorm,
            TextureUsage::default(),
            "test.graph.output",
        )
        .expect("output");
    let mut pool = TransientPool::new();
    // The caller tracks imported resources' layouts between frames.
    let mut layout = output.initial_layout();
    for _ in 0..2 {
        let mut graph = RenderGraph::new();
        let color = graph.create_texture(
            "color",
            32,
            16,
            Format::Rgba8Unorm,
            TextureUsage {
                render_target: true,
                ..TextureUsage::default()
            },
        );
        let out = graph.import_texture("output", &output, None, layout, TextureLayout::CopySource);
        layout = TextureLayout::CopySource;
        graph
            .add_pass("clear")
            .texture(color, TextureUse::RenderTarget)
            .execute(move |ctx| {
                ctx.cmd
                    .begin_render(&[ctx.res.rtv(color)], Some([1.0, 0.0, 1.0, 1.0]));
                Ok(())
            });
        graph
            .add_pass("copy")
            .texture(color, TextureUse::CopySource)
            .texture(out, TextureUse::CopyDest)
            .execute(move |ctx| {
                ctx.cmd
                    .copy_texture(ctx.res.texture(out), ctx.res.texture(color));
                Ok(())
            });
        let mut cmd = device.command_list(QueueKind::Graphics).expect("list");
        let executed = graph
            .execute(&device, &mut cmd, &mut pool, None, true)
            .expect("execute");
        let done = device.submit(cmd).expect("submit");
        device
            .wait(QueueKind::Graphics, done, TIMEOUT_MS)
            .expect("wait");

        let dir = tempfile::tempdir().expect("dir");
        let report = executed
            .capture
            .expect("capture")
            .write(dir.path(), serde_json::json!({ "test": true }))
            .expect("write");
        for name in ["color.png", "output.png"] {
            let path = dir.path().join(name);
            let decoder = png::Decoder::new(std::io::BufReader::new(
                std::fs::File::open(&path).expect(name),
            ));
            let mut reader = decoder.read_info().expect("png");
            let mut pixels = vec![0; reader.output_buffer_size().expect("size")];
            reader.next_frame(&mut pixels).expect("frame");
            assert_eq!(&pixels[..4], &[255, 0, 255, 255], "{name}");
            assert_eq!(&pixels[pixels.len() - 4..], &[255, 0, 255, 255], "{name}");
        }
        assert_eq!(report.files.len(), 2);
    }
    assert_clean(&device);
}

#[test]
fn capture_reads_each_resource_after_its_last_use() {
    let device = device();
    let pipeline = fill_pipeline(&device);
    let chains = chains(&device);
    let mut pool = TransientPool::new();
    let dead_ran = Cell::new(false);
    let mut graph = RenderGraph::new();
    record_chains(&mut graph, &pipeline, &chains, &dead_ran);
    let mut cmd = device.command_list(QueueKind::Graphics).expect("list");
    let executed = graph
        .execute(&device, &mut cmd, &mut pool, None, true)
        .expect("execute");
    let done = device.submit(cmd).expect("submit");
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .expect("wait");

    let dir = tempfile::tempdir().expect("dir");
    let report = executed
        .capture
        .expect("capture requested")
        .write(dir.path(), serde_json::json!({ "frame": 1 }))
        .expect("write");
    let bin = |name: &str| words(&std::fs::read(dir.path().join(name)).expect(name));
    // `a` and `b` share memory; each capture holds its own contents.
    assert_eq!(bin("a.bin"), expected(1));
    assert_eq!(bin("b.bin"), expected(100_000));
    assert_eq!(bin("out_a.bin"), expected(1));
    assert_eq!(bin("out_b.bin"), expected(100_000));
    assert_eq!(
        report.files.len(),
        4,
        "the culled pass's resource is not captured"
    );

    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report.manifest).expect("manifest"))
            .expect("json");
    assert_eq!(manifest["format"], "fe-gpu-capture/1");
    assert_eq!(manifest["frame"]["frame"], 1);
    let passes: Vec<&str> = manifest["passes"]
        .as_array()
        .expect("passes")
        .iter()
        .map(|p| p["name"].as_str().expect("name"))
        .collect();
    assert_eq!(passes, ["fill-a", "copy-a", "fill-b", "copy-b"]);
    assert_eq!(manifest["culled"][0], "dead");
    let resource = |name: &str| {
        manifest["resources"]
            .as_array()
            .expect("resources")
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("{name} in manifest"))
            .clone()
    };
    assert_eq!(resource("a")["capture"]["file"], "a.bin");
    assert_eq!(resource("a")["capture"]["after_pass"], "copy-a");
    assert_eq!(resource("a")["slot"], resource("b")["slot"]);
    assert_eq!(resource("dead")["capture"], serde_json::Value::Null);
    assert!(
        manifest["passes"][2]["barriers"][0]["aliasing"]
            .as_bool()
            .expect("bool")
    );
    assert_clean(&device);
}
