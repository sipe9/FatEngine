//! Shared helpers: a validated WARP device, engine shader compilation, buffer transfers.

#![allow(dead_code, reason = "each test binary uses a subset")]

#[cfg(windows)]
pub mod rt;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use fe_asset::Guid;
use fe_asset::font::FontAsset;
use fe_asset::shader::{ShaderEntry, ShaderLibrary, ShaderStage};
use fe_cook::font_source::{FontSource, build_font};
use fe_render::{GpuPresenter, PresentTarget, PresenterDesc};

use fe_rhi::{AdapterSelect, BufferAccess, DebugLevel, InstanceDesc, MemoryKind, QueueKind};
use fe_rhi_d3d12::{Buffer, Device, Instance};
use fe_shader::{Dxc, EntryRequest, Stage, resolve};

/// The tests' own waits (readbacks, idle): WARP's timeout in `fe_render`'s presenter, since a
/// frame that compiles the GI passes' shaders can take minutes while `fe ci` runs eight test
/// binaries at once.
pub const TIMEOUT_MS: u32 = 300_000;

/// A WARP device with the debug layer (where installed). `FE_TEST_GPU=hardware` uses the
/// first adapter meeting the baseline instead (local runs on a real GPU).
pub fn device() -> Device {
    // Validation messages go to stderr (shown for failing tests).
    let _ = fe_core::log::init(Some("warn"));
    Instance::new(InstanceDesc {
        debug: DebugLevel::Layer,
        dred: true,
    })
    .expect("factory")
    .create_device(
        if std::env::var("FE_TEST_GPU").as_deref() == Ok("hardware") {
            AdapterSelect::Auto
        } else {
            AdapterSelect::Warp
        },
    )
    .expect("test device")
}

pub fn assert_clean(device: &Device) {
    let v = device.validation();
    assert_eq!(v.failures(), 0, "validation errors: {v:?}");
}

/// Compiles `function` of an engine shader (`Engine/Shaders/...`) from the repository.
pub fn compile(main: &str, function: &str, stage: Stage, defines: &[(&str, &str)]) -> Vec<u8> {
    let content = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content");
    let sources = resolve(main, |logical| {
        let rest = logical
            .strip_prefix("Engine/")
            .ok_or("not engine content")?;
        std::fs::read(content.join(rest)).map_err(|e| e.to_string())
    })
    .expect("resolve");
    let request = EntryRequest {
        entry: function.to_owned(),
        stage,
        defines: defines
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    };
    Dxc::shared()
        .expect("DXC")
        .compile(&sources, &request)
        .unwrap_or_else(|e| panic!("{main} {function}: {e}"))
        .bytecode
}

/// A GPU buffer initialized with `bytes` (uploaded and copied in its own submission).
pub fn gpu_buffer_with(device: &Device, bytes: &[u8], name: &str) -> Buffer {
    let buffer = device
        .create_buffer(bytes.len() as u64, MemoryKind::Gpu, name)
        .expect("gpu buffer");
    let mut upload = device
        .create_buffer(bytes.len() as u64, MemoryKind::Upload, "test.init")
        .expect("upload");
    upload.upload_mut()[..bytes.len()].copy_from_slice(bytes);
    let mut list = device.command_list(QueueKind::Graphics).expect("list");
    // No closing barrier: buffer writes of one submission are visible to the next (a barrier
    // to `None` would make the buffer inaccessible until another barrier).
    list.copy_buffer(&buffer, &upload, bytes.len() as u64);
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .expect("wait");
    buffer
}

/// Copies a GPU buffer (last used for UAV writes) back to the CPU.
pub fn read_back(device: &Device, buffer: &Buffer) -> Vec<u8> {
    let readback = device
        .create_buffer(buffer.size(), MemoryKind::Readback, "test.readback")
        .expect("readback");
    let mut list = device.command_list(QueueKind::Graphics).expect("list");
    list.buffer_barrier(
        buffer,
        BufferAccess::UnorderedAccess,
        BufferAccess::CopySource,
    );
    list.copy_buffer(&readback, buffer, buffer.size());
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .expect("wait");
    readback.readback().to_vec()
}

pub fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect()
}

pub fn repeat_word(value: u32, count: usize) -> Vec<u8> {
    std::iter::repeat_n(value.to_le_bytes(), count)
        .flatten()
        .collect()
}

pub fn overlay_library() -> ShaderLibrary {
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
            entry("fullscreen_vs", Stage::Vertex, ShaderStage::Vertex),
            entry("hdr10_ps", Stage::Pixel, ShaderStage::Pixel),
        ],
        digest: [7; 32],
    }
}

pub fn engine_font() -> FontAsset {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content/Fonts");
    let text = std::fs::read_to_string(dir.join("Mono.ffont")).expect("descriptor");
    let source = FontSource::parse(&text, Path::new("Mono.ffont")).expect("parse");
    build_font(
        &std::fs::read(dir.join(&source.source)).expect("ttf"),
        &source,
    )
    .expect("font")
}

pub fn presenter(device: &Arc<Device>, target: PresentTarget, size: (u32, u32)) -> GpuPresenter {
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

/// A shader library compiled from the repository's engine source (`name` → entry function).
pub fn shader_library(
    source: &str,
    name: &str,
    entries: &[(&str, Stage, ShaderStage)],
) -> ShaderLibrary {
    ShaderLibrary {
        guid: Guid::from_u128(name.len() as u128 + 100),
        name: name.to_owned(),
        compiler: "test".to_owned(),
        features: Vec::new(),
        entries: entries
            .iter()
            .map(|&(entry, stage, runtime)| ShaderEntry {
                name: entry.to_owned(),
                function: entry.to_owned(),
                stage: runtime,
                permutation: 0,
                bytecode: compile(source, entry, stage, &[]),
            })
            .collect(),
        digest: [name.len() as u8; 32],
    }
}

/// `Engine/Shaders/Shadows` compiled from source (virtual shadow maps, M6.4).
pub fn shadows_library() -> ShaderLibrary {
    shader_library(
        "Engine/Shaders/Shadows.hlsl",
        "Shadows",
        &[
            ("vsm_update", Stage::Compute, ShaderStage::Compute),
            ("vsm_invalidate", Stage::Compute, ShaderStage::Compute),
            ("vsm_mark", Stage::Compute, ShaderStage::Compute),
            ("vsm_mark_fog", Stage::Compute, ShaderStage::Compute),
            ("vsm_allocate_a", Stage::Compute, ShaderStage::Compute),
            ("vsm_allocate_b", Stage::Compute, ShaderStage::Compute),
            ("vsm_allocate_c", Stage::Compute, ShaderStage::Compute),
            ("vsm_render_args", Stage::Compute, ShaderStage::Compute),
            ("vsm_cull", Stage::Compute, ShaderStage::Compute),
            ("vsm_pair_args", Stage::Compute, ShaderStage::Compute),
            ("vsm_expand", Stage::Compute, ShaderStage::Compute),
            ("vsm_args", Stage::Compute, ShaderStage::Compute),
            ("vsm_clear_ms", Stage::Mesh, ShaderStage::Mesh),
            ("vsm_ms", Stage::Mesh, ShaderStage::Mesh),
            ("vsm_ps", Stage::Pixel, ShaderStage::Pixel),
        ],
    )
}

/// `Engine/Shaders/Scene` compiled from source.
pub fn visibility_library() -> ShaderLibrary {
    shader_library(
        "Engine/Shaders/Visibility.hlsl",
        "Visibility",
        &[
            ("vis_clear", Stage::Compute, ShaderStage::Compute),
            ("cull_clusters", Stage::Compute, ShaderStage::Compute),
            ("vinstance_args", Stage::Compute, ShaderStage::Compute),
            ("select_clusters", Stage::Compute, ShaderStage::Compute),
            ("retest_clusters", Stage::Compute, ShaderStage::Compute),
            ("occlusion_args", Stage::Compute, ShaderStage::Compute),
            ("cluster_args", Stage::Compute, ShaderStage::Compute),
            ("hzb_build", Stage::Compute, ShaderStage::Compute),
            ("vis_sw", Stage::Compute, ShaderStage::Compute),
            ("vis_ms", Stage::Mesh, ShaderStage::Mesh),
            ("vis_ps", Stage::Pixel, ShaderStage::Pixel),
            ("vis_shade", Stage::Compute, ShaderStage::Compute),
            ("vis_classify", Stage::Compute, ShaderStage::Compute),
            ("vis_bin_args", Stage::Compute, ShaderStage::Compute),
            ("vis_shade_background", Stage::Compute, ShaderStage::Compute),
            ("vis_shade_standard", Stage::Compute, ShaderStage::Compute),
            ("vis_shade_unlit", Stage::Compute, ShaderStage::Compute),
            ("vis_shade_coat", Stage::Compute, ShaderStage::Compute),
            ("vis_gi_gather", Stage::Compute, ShaderStage::Compute),
            (
                "vis_screen_probe_place",
                Stage::Compute,
                ShaderStage::Compute,
            ),
            ("vis_gtao_depth", Stage::Compute, ShaderStage::Compute),
            ("vis_gtao", Stage::Compute, ShaderStage::Compute),
            ("vis_gtao_blur", Stage::Compute, ShaderStage::Compute),
            ("fog_ambient_update", Stage::Compute, ShaderStage::Compute),
            ("fog_inject", Stage::Compute, ShaderStage::Compute),
            ("fog_integrate", Stage::Compute, ShaderStage::Compute),
            ("fog_apply", Stage::Compute, ShaderStage::Compute),
        ],
    )
}

pub fn scene_library() -> ShaderLibrary {
    shader_library(
        "Engine/Shaders/Scene.hlsl",
        "Scene",
        &[
            ("clear", Stage::Compute, ShaderStage::Compute),
            ("scatter", Stage::Compute, ShaderStage::Compute),
            ("cull_reset", Stage::Compute, ShaderStage::Compute),
            ("cull", Stage::Compute, ShaderStage::Compute),
            ("light_cull_reset", Stage::Compute, ShaderStage::Compute),
            ("light_cull", Stage::Compute, ShaderStage::Compute),
            ("taa_resolve", Stage::Compute, ShaderStage::Compute),
            ("stability_measure", Stage::Compute, ShaderStage::Compute),
            ("rt_debug", Stage::Compute, ShaderStage::Compute),
            ("rt_shading", Stage::Compute, ShaderStage::Compute),
            ("rt_reflect", Stage::Compute, ShaderStage::Compute),
            ("reflect_temporal", Stage::Compute, ShaderStage::Compute),
            ("reflect_spatial", Stage::Compute, ShaderStage::Compute),
            ("reflect_composite", Stage::Compute, ShaderStage::Compute),
            ("rt_reference", Stage::Compute, ShaderStage::Compute),
            ("gi_schedule", Stage::Compute, ShaderStage::Compute),
            ("gi_trace", Stage::Compute, ShaderStage::Compute),
            ("gi_irradiance", Stage::Compute, ShaderStage::Compute),
            ("gi_visibility", Stage::Compute, ShaderStage::Compute),
            ("cache_clear", Stage::Compute, ShaderStage::Compute),
            ("cache_reset", Stage::Compute, ShaderStage::Compute),
            ("cache_maintain", Stage::Compute, ShaderStage::Compute),
            ("cache_cut", Stage::Compute, ShaderStage::Compute),
            ("cache_relist", Stage::Compute, ShaderStage::Compute),
            ("cache_update", Stage::Compute, ShaderStage::Compute),
            ("cache_commit", Stage::Compute, ShaderStage::Compute),
            ("cache_warm", Stage::Compute, ShaderStage::Compute),
            ("screen_probe_trace", Stage::Compute, ShaderStage::Compute),
            ("screen_probe_filter", Stage::Compute, ShaderStage::Compute),
            ("exposure_clear", Stage::Compute, ShaderStage::Compute),
            ("exposure_histogram", Stage::Compute, ShaderStage::Compute),
            (
                "atmosphere_transmittance",
                Stage::Compute,
                ShaderStage::Compute,
            ),
            (
                "atmosphere_multiscatter",
                Stage::Compute,
                ShaderStage::Compute,
            ),
            ("atmosphere_sky_view", Stage::Compute, ShaderStage::Compute),
            ("atmosphere_aerial", Stage::Compute, ShaderStage::Compute),
            (
                "atmosphere_environment",
                Stage::Compute,
                ShaderStage::Compute,
            ),
            (
                "atmosphere_irradiance",
                Stage::Compute,
                ShaderStage::Compute,
            ),
            ("vs", Stage::Vertex, ShaderStage::Vertex),
            ("ps", Stage::Pixel, ShaderStage::Pixel),
            ("ps_motion", Stage::Pixel, ShaderStage::Pixel),
            ("background_vs", Stage::Vertex, ShaderStage::Vertex),
            ("background_ps", Stage::Pixel, ShaderStage::Pixel),
            ("background_motion_ps", Stage::Pixel, ShaderStage::Pixel),
            ("resolve_ps", Stage::Pixel, ShaderStage::Pixel),
        ],
    )
}

/// A UV sphere (radius 1, `rings` × `segments` quads) with normals, tangents and UVs, and its
/// cooked virtual geometry.
pub fn vgeo_sphere(rings: u32, segments: u32) -> fe_render::mesh::MeshData {
    let mut vertices = Vec::new();
    for i in 0..=rings {
        for j in 0..=segments {
            // Computed naively: the seam column (φ = 2π) and the bottom pole (θ = π) are not
            // bit-identical to their twins in f32. The cook's grid snapping welds them.
            let theta = std::f32::consts::PI * i as f32 / rings as f32;
            let phi = std::f32::consts::TAU * j as f32 / segments as f32;
            let p = [
                theta.sin() * phi.cos(),
                theta.cos(),
                theta.sin() * phi.sin(),
            ];
            vertices.push(fe_render::types::SceneVertex {
                position: p,
                normal: p,
                tangent: [-phi.sin(), 0.0, phi.cos(), 1.0],
                uv: [j as f32 / segments as f32, i as f32 / rings as f32],
            });
        }
    }
    let v = |i: u32, j: u32| i * (segments + 1) + j;
    let mut indices = Vec::new();
    for i in 0..rings {
        for j in 0..segments {
            // Counter-clockwise seen from outside; the pole rows are one point, so their quads
            // are single triangles (no zero-area ones).
            if i != 0 {
                indices.extend([v(i, j), v(i, j + 1), v(i + 1, j + 1)]);
            }
            if i + 1 != rings {
                indices.extend([v(i, j), v(i + 1, j + 1), v(i + 1, j)]);
            }
        }
    }
    let positions: Vec<[f32; 3]> = vertices.iter().map(|v| v.position).collect();
    let normals: Vec<[f32; 3]> = vertices.iter().map(|v| v.normal).collect();
    let tangents: Vec<[f32; 4]> = vertices.iter().map(|v| v.tangent).collect();
    let uvs: Vec<[f32; 2]> = vertices.iter().map(|v| v.uv).collect();
    let materials = vec![0u32; indices.len() / 3];
    let cooked = fe_vgeo_build::cook::cook(
        &fe_vgeo_build::cook::SourceMesh {
            positions: &positions,
            normals: &normals,
            tangents: Some(&tangents),
            uv0: Some(&uvs),
            indices: &indices,
            materials: &materials,
        },
        &fe_vgeo_build::cook::CookSettings::default(),
    )
    .expect("cook");
    let index_count = indices.len() as u32;
    fe_render::mesh::MeshData {
        name: "vgeo sphere".into(),
        vertices,
        // The full-resolution mesh: what the forward path draws, the reference.
        indices,
        submeshes: vec![fe_render::mesh::Submesh {
            first_index: 0,
            index_count,
            material: fe_render::mesh::MaterialId::DEFAULT,
        }],
        bounds: fe_math::Sphere::new(fe_math::Vec3::ZERO, 1.0),
        virtual_geometry: Some(Arc::new(cooked.vgeo)),
        page_source: None,
    }
}
