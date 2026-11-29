//! Graphics pipelines (TESTING.md → RHI: mesh shader pipeline draws a known pattern): the
//! reference triangle through vertex shading and through mesh shading must cover exactly the
//! pixels a CPU edge-function rasterizer predicts, and both paths must give identical images.

#![cfg(windows)]

mod common;

use common::{TIMEOUT_MS, assert_clean, compile, device};
use fe_rhi::{BlendMode, CullMode, Format, MemoryKind, QueueKind, TextureLayout, TextureUsage};
use fe_rhi_d3d12::{Device, GraphicsPipelineDesc, GraphicsShaders};
use fe_shader::Stage;

const SIZE: u32 = 64;
/// Clip-space corners of the triangle (TriangleCommon.hlsl).
const CORNERS: [[f32; 2]; 3] = [[-0.75, -0.75], [0.0, 0.75], [0.75, -0.75]];

fn render(device: &Device, mesh: bool) -> Vec<u8> {
    let source = "Engine/Shaders/Test/Triangle.hlsl";
    let pixel = compile(source, "ps", Stage::Pixel, &[]);
    let (first, shaders_owned) = if mesh {
        (compile(source, "ms", Stage::Mesh, &[]), true)
    } else {
        (compile(source, "vs", Stage::Vertex, &[]), false)
    };
    let shaders = if shaders_owned {
        GraphicsShaders::Mesh {
            amplification: None,
            mesh: &first,
            pixel: &pixel,
        }
    } else {
        GraphicsShaders::Vertex {
            vertex: &first,
            pixel: &pixel,
        }
    };
    let pipeline = device
        .create_graphics_pipeline(&GraphicsPipelineDesc {
            name: if mesh {
                "test.triangle.mesh"
            } else {
                "test.triangle.vertex"
            },
            shaders,
            color_formats: &[Format::Rgba8Unorm],
            blend: BlendMode::Opaque,
            cull: CullMode::None,
            depth: None,
        })
        .expect("pipeline");
    assert_eq!(pipeline.is_mesh(), mesh);

    let target = device
        .create_texture(
            SIZE,
            SIZE,
            Format::Rgba8Unorm,
            TextureUsage {
                render_target: true,
                ..TextureUsage::default()
            },
            "test.target",
        )
        .expect("target");
    assert_eq!(target.initial_layout(), TextureLayout::Undefined);
    let rtv = device.create_render_target_view(&target).expect("rtv");
    let footprint = device.footprint(&target);
    let readback = device
        .create_buffer(footprint.total_bytes, MemoryKind::Readback, "test.readback")
        .expect("readback");

    let mut list = device.command_list(QueueKind::Graphics).expect("list");
    list.texture_barrier(
        &target,
        TextureLayout::Undefined,
        TextureLayout::RenderTarget,
    );
    list.begin_render(&[&rtv], Some([0.0, 0.0, 0.0, 1.0]));
    list.set_graphics_pipeline(&pipeline);
    if mesh {
        list.dispatch_mesh(1, 1, 1);
    } else {
        list.draw(3, 1);
    }
    list.texture_barrier(
        &target,
        TextureLayout::RenderTarget,
        TextureLayout::CopySource,
    );
    list.copy_texture_to_buffer(&target, &readback, &footprint);
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .expect("wait");

    let bytes = readback.readback();
    let mut image = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE as usize {
        let row = &bytes[y * footprint.row_pitch as usize..][..footprint.row_bytes as usize];
        image.extend_from_slice(row);
    }
    image
}

/// Signed distances (in pixels) of a pixel center to the triangle's edges; all positive =
/// inside (clockwise in screen space).
fn edge_distances(px: f32, py: f32) -> [f32; 3] {
    let to_screen =
        |[x, y]: [f32; 2]| [(x + 1.0) * 0.5 * SIZE as f32, (1.0 - y) * 0.5 * SIZE as f32];
    let v = CORNERS.map(to_screen);
    let mut out = [0.0; 3];
    for i in 0..3 {
        let a = v[i];
        let b = v[(i + 1) % 3];
        let (ex, ey) = (b[0] - a[0], b[1] - a[1]);
        let len = (ex * ex + ey * ey).sqrt();
        // Positive on the interior side for this (screen-space clockwise) winding.
        out[i] = ((py - a[1]) * ex - (px - a[0]) * ey) / len;
    }
    out
}

fn check_coverage(image: &[u8], what: &str) {
    let mut inside_checked = 0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let d = edge_distances(x as f32 + 0.5, y as f32 + 0.5);
            let i = ((y * SIZE + x) * 4) as usize;
            let rgba = &image[i..i + 4];
            if d.iter().all(|&e| e > 1.0) {
                inside_checked += 1;
                assert!(
                    rgba[3] == 255
                        && u32::from(rgba[0]) + u32::from(rgba[1]) + u32::from(rgba[2]) > 64,
                    "{what}: pixel ({x}, {y}) inside the triangle is {rgba:?}"
                );
            } else if d.iter().any(|&e| e < -1.0) {
                assert_eq!(
                    rgba,
                    [0, 0, 0, 255],
                    "{what}: pixel ({x}, {y}) outside is drawn"
                );
            }
        }
    }
    assert!(
        inside_checked > 500,
        "{what}: only {inside_checked} interior pixels"
    );
}

#[test]
fn vertex_and_mesh_shading_draw_the_same_triangle() {
    let device = device();
    let vertex = render(&device, false);
    check_coverage(&vertex, "vertex shading");
    let mesh = render(&device, true);
    check_coverage(&mesh, "mesh shading");
    assert!(vertex == mesh, "vertex and mesh shading images differ");
    // The vertex colors interpolate: the bottom-left corner region is mostly red.
    let i = ((52 * SIZE + 14) * 4) as usize;
    assert!(
        vertex[i] > vertex[i + 1] && vertex[i] > vertex[i + 2],
        "{:?}",
        &vertex[i..i + 4]
    );
    assert_clean(&device);
}
