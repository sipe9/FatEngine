//! The compose kernel (D-031 slices 3c and 3d, `Engine/Shaders/Compose`) against the CPU
//! reference (`fe_material`): a stack using every source, blend mode, mask input (every noise
//! kind and height blends among them) and combine, every normal mode and hex tiling with and
//! without rotation, composed on WARP whole and in tiles, matches the CPU bake.

#![cfg(windows)]

mod common;

use common::{TIMEOUT_MS, assert_clean, compile, device, gpu_buffer_with};
use fe_material::{
    Blend, Blends, Combine, Factors, HexTiling, Image, Layer, MaskInput, MaskOp, Noise, NoiseKind,
    NormalBlend, SetTextures, Source, Stack, Surface, Transform,
};
use fe_render::types::{ComposeParams, MAT_TEXTURE_GRAY, MAT_TEXTURE_NORMAL_MAP};
use fe_rhi::{BufferView, Format, MemoryKind, QueueKind, TextureLayout, TextureUsage};
use fe_rhi_d3d12::{Device, Texture};
use fe_shader::Stage;

/// A deterministic image of `width × height` from `f(x, y)`.
fn image(width: u32, height: u32, f: impl Fn(u32, u32) -> [f32; 4]) -> Image {
    Image {
        width,
        height,
        texels: (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| f(x, y))
            .collect(),
    }
}

/// Values in [0, 1) that vary from texel to texel.
fn hash(x: u32, y: u32, salt: u32) -> f32 {
    let mut h =
        x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ salt.wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0xFFFF) as f32 / 65536.0
}

fn unit(v: [f32; 3]) -> [f32; 3] {
    fe_material::normalize(v)
}

struct Images {
    color: Image,
    normal: Image,
    mr: Image,
    mask: Image,
    emissive: Image,
    threshold: Image,
    height: Image,
}

fn images() -> Images {
    Images {
        color: image(7, 5, |x, y| {
            [hash(x, y, 1), hash(x, y, 2), hash(x, y, 3), hash(x, y, 4)]
        }),
        normal: image(4, 4, |x, y| {
            let n = unit([hash(x, y, 5) - 0.5, hash(x, y, 6) - 0.5, 1.0]);
            [n[0], n[1], n[2], 1.0]
        }),
        mr: image(3, 3, |x, y| [0.0, hash(x, y, 7), hash(x, y, 8), 1.0]),
        mask: image(5, 6, |x, y| {
            [hash(x, y, 9), hash(x, y, 10), hash(x, y, 11), 1.0]
        }),
        emissive: image(2, 2, |x, y| [hash(x, y, 12), hash(x, y, 13), 0.0, 1.0]),
        // Values far from the threshold at 0.5, so a hard threshold decides alike on both sides
        // (the GPU may round the bilinear weights differently by an ulp).
        threshold: image(4, 3, |x, y| {
            let v = if (x + y) % 2 == 0 { 0.1 } else { 0.9 };
            [v, v, v, 1.0]
        }),
        height: image(5, 4, |x, y| [hash(x, y, 14), 0.0, 0.0, 1.0]),
    }
}

fn fill(
    base_color: [f32; 4],
    metallic: f32,
    roughness: f32,
    occlusion: f32,
    emissive: [f32; 3],
) -> Source<'static> {
    Source::Fill(Surface {
        base_color,
        metallic,
        roughness,
        occlusion,
        emissive,
        normal: Surface::FLAT_NORMAL,
        height: 0.0,
    })
}

/// A fill at `height`.
fn raised(source: Source<'static>, height: f32) -> Source<'static> {
    match source {
        Source::Fill(s) => Source::Fill(Surface { height, ..s }),
        other => other,
    }
}

fn noise(
    kind: NoiseKind,
    period: [u32; 2],
    octaves: u32,
    invert: bool,
    range: [f32; 2],
    combine: Combine,
) -> MaskOp<'static> {
    MaskOp {
        input: MaskInput::Noise {
            noise: Noise {
                kind,
                period,
                octaves,
                gain: 0.6,
                seed: 5 + octaves,
            },
            invert,
            range,
        },
        combine,
    }
}

fn stack(i: &Images) -> Stack<'_> {
    let base = Source::TextureSet {
        factors: Factors {
            base_color: [0.9, 0.8, 0.7, 1.0],
            metallic: 0.6,
            roughness: 0.9,
            emissive: [0.5, 0.25, 0.0],
            height: 0.9,
        },
        textures: SetTextures {
            base_color: Some(&i.color),
            normal: Some(&i.normal),
            metallic_roughness: Some(&i.mr),
            emissive: Some(&i.emissive),
            height: Some(&i.height),
            ..SetTextures::default()
        },
        transform: Transform::IDENTITY,
        hex: None,
    };
    let tiled = Source::TextureSet {
        factors: Factors {
            base_color: [1.0, 0.9, 0.8, 1.0],
            metallic: 0.3,
            roughness: 0.7,
            emissive: [0.0, 0.2, 0.4],
            height: 0.6,
        },
        textures: SetTextures {
            base_color: Some(&i.color),
            normal: Some(&i.normal),
            roughness: Some(&i.mask),
            metallic: Some(&i.mr),
            occlusion: Some(&i.mask),
            height: Some(&i.mask),
            ..SetTextures::default()
        },
        transform: Transform {
            scale: [3.0, 2.0],
            offset: [0.25, 0.1],
        },
        hex: Some(HexTiling {
            cells: [3, 2],
            sharpness: 3,
            rotate: true,
            seed: 7,
        }),
    };
    // Hex tiled without rotation, at the softest weights.
    let unturned = Source::TextureSet {
        factors: Factors {
            base_color: [1.0; 4],
            metallic: 0.5,
            roughness: 0.5,
            emissive: [0.0; 3],
            height: 1.0,
        },
        textures: SetTextures {
            base_color: Some(&i.color),
            normal: Some(&i.normal),
            ..SetTextures::default()
        },
        transform: Transform {
            scale: [2.0, 2.0],
            offset: [0.0, 0.0],
        },
        hex: Some(HexTiling {
            cells: [5, 4],
            sharpness: 1,
            rotate: false,
            seed: 2,
        }),
    };
    let layers = vec![
        Layer {
            source: raised(fill([0.8, 0.2, 0.1, 1.0], 0.9, 0.3, 0.5, [0.0; 3]), 0.4),
            mask: vec![masked(&i.mask, 1, true, [0.2, 0.8], Combine::Multiply)],
            opacity: 0.9,
            blend: Blends {
                base_color: Blend::Multiply,
                metallic: Blend::Overlay,
                roughness: Blend::Screen,
                occlusion: Blend::Darken,
                emissive: Blend::Normal,
                height: Blend::Overlay,
                normal: NormalBlend::Combine,
            },
        },
        Layer {
            source: tiled,
            mask: vec![
                MaskOp {
                    input: MaskInput::SourceAlpha,
                    combine: Combine::Multiply,
                },
                MaskOp {
                    input: MaskInput::Constant(0.8),
                    combine: Combine::Min,
                },
            ],
            opacity: 1.0,
            blend: Blends {
                base_color: Blend::Overlay,
                metallic: Blend::Lighten,
                roughness: Blend::Subtract,
                occlusion: Blend::Normal,
                emissive: Blend::Add,
                height: Blend::Lighten,
                normal: NormalBlend::Replace,
            },
        },
        Layer {
            source: fill([0.2, 0.4, 0.9, 1.0], 0.1, 0.6, 0.9, [1.0; 3]),
            mask: vec![
                MaskOp {
                    input: MaskInput::Constant(0.3),
                    combine: Combine::Multiply,
                },
                masked(&i.mask, 0, false, [0.0, 1.0], Combine::Add),
                masked(&i.mask, 2, false, [0.1, 0.6], Combine::Subtract),
                masked(&i.mask, 1, false, [0.0, 1.0], Combine::Max),
            ],
            opacity: 0.7,
            blend: Blends {
                base_color: Blend::Screen,
                metallic: Blend::Darken,
                roughness: Blend::Multiply,
                occlusion: Blend::Add,
                emissive: Blend::PassThrough,
                height: Blend::Normal,
                normal: NormalBlend::PassThrough,
            },
        },
        Layer {
            source: fill([1.0, 1.0, 1.0, 1.0], 0.0, 0.2, 1.0, [3.0, 0.5, 0.0]),
            mask: vec![masked(
                &i.threshold,
                0,
                false,
                [0.5, 0.5],
                Combine::Multiply,
            )],
            opacity: 1.0,
            blend: Blends {
                base_color: Blend::PassThrough,
                metallic: Blend::PassThrough,
                roughness: Blend::Normal,
                occlusion: Blend::Subtract,
                emissive: Blend::Normal,
                height: Blend::PassThrough,
                normal: NormalBlend::Combine,
            },
        },
        // Gradient noise and a height blend against everything below.
        Layer {
            source: raised(
                fill([0.1, 0.7, 0.3, 1.0], 0.2, 0.5, 0.8, [0.0, 0.0, 0.6]),
                0.7,
            ),
            mask: vec![
                noise(
                    NoiseKind::Gradient,
                    [3, 2],
                    3,
                    false,
                    [0.2, 0.8],
                    Combine::Multiply,
                ),
                MaskOp {
                    input: MaskInput::HeightBlend {
                        contrast: 3.0,
                        offset: -0.1,
                    },
                    combine: Combine::Multiply,
                },
            ],
            opacity: 1.0,
            blend: Blends {
                base_color: Blend::Normal,
                metallic: Blend::Add,
                roughness: Blend::Lighten,
                occlusion: Blend::Multiply,
                emissive: Blend::Lighten,
                height: Blend::Add,
                normal: NormalBlend::Combine,
            },
        },
        Layer {
            source: unturned,
            mask: Vec::new(),
            opacity: 0.5,
            blend: Blends::default(),
        },
        // Value and cellular noise.
        Layer {
            source: raised(fill([0.9, 0.9, 0.2, 1.0], 0.5, 0.1, 0.6, [0.0; 3]), 0.3),
            mask: vec![
                MaskOp {
                    input: MaskInput::Constant(0.2),
                    combine: Combine::Multiply,
                },
                noise(NoiseKind::Value, [2, 3], 2, false, [0.0, 1.0], Combine::Max),
                noise(
                    NoiseKind::Cellular,
                    [4, 3],
                    1,
                    true,
                    [0.1, 0.9],
                    Combine::Min,
                ),
                MaskOp {
                    input: MaskInput::HeightBlend {
                        contrast: 2.0,
                        offset: 0.2,
                    },
                    combine: Combine::Add,
                },
            ],
            opacity: 0.8,
            blend: Blends {
                base_color: Blend::Darken,
                metallic: Blend::Normal,
                roughness: Blend::Overlay,
                occlusion: Blend::Lighten,
                emissive: Blend::Multiply,
                height: Blend::Subtract,
                normal: NormalBlend::Replace,
            },
        },
    ];
    Stack { base, layers }
}

/// A texture channel of `image` (tiled 1.5 × 1, offset 0.3 down) as a mask input.
fn masked(
    image: &Image,
    channel: usize,
    invert: bool,
    range: [f32; 2],
    combine: Combine,
) -> MaskOp<'_> {
    MaskOp {
        input: MaskInput::Texture {
            image,
            transform: Transform {
                scale: [1.5, 1.0],
                offset: [0.0, 0.3],
            },
            channel,
            invert,
            range,
        },
        combine,
    }
}

/// An RGBA32F texture holding `image`, ready to be sampled.
fn upload(device: &Device, image: &Image) -> Texture {
    let texture = device
        .create_texture(
            image.width,
            image.height,
            Format::Rgba32Float,
            TextureUsage {
                sampled: true,
                ..TextureUsage::default()
            },
            "test.compose.input",
        )
        .expect("texture");
    let footprint = device.footprint(&texture);
    let mut staging = device
        .create_buffer(
            footprint.total_bytes,
            MemoryKind::Upload,
            "test.compose.staging",
        )
        .expect("staging");
    {
        let bytes = staging.upload_mut();
        for y in 0..image.height as usize {
            let row = &mut bytes[y * footprint.row_pitch as usize..];
            for x in 0..image.width as usize {
                let t = image.texels[y * image.width as usize + x];
                for (c, v) in t.iter().enumerate() {
                    row[x * 16 + c * 4..][..4].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
    }
    let mut list = device.command_list(QueueKind::Graphics).expect("list");
    list.texture_barrier(&texture, texture.initial_layout(), TextureLayout::CopyDest);
    list.copy_buffer_to_texture(&staging, &footprint, &texture);
    list.texture_barrier(
        &texture,
        TextureLayout::CopyDest,
        TextureLayout::ShaderResource,
    );
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Graphics, done, TIMEOUT_MS)
        .expect("wait");
    texture
}

/// `image` as a cooked texture stores it for `read`: a normal map's X and Y mapped to 0 to 1
/// (BC5, no Z), a gray image's R alone (BC4).
fn stored(image: &Image, read: u32) -> Image {
    let mut out = image.clone();
    for t in &mut out.texels {
        if read & MAT_TEXTURE_NORMAL_MAP != 0 {
            *t = [t[0] * 0.5 + 0.5, t[1] * 0.5 + 0.5, 0.0, 1.0];
        } else if read & MAT_TEXTURE_GRAY != 0 {
            *t = [t[0], 0.0, 0.0, 1.0];
        }
    }
    out
}

/// The four channel images of a compose: base colour, orm, normal, emissive.
type Channels = [Image; 4];

/// Composes `stack` at `size` on the GPU, as rectangles `tiles` of (origin, count).
fn compose(
    device: &Device,
    stack: &Stack<'_>,
    size: [u32; 2],
    tiles: &[([u32; 2], [u32; 2])],
) -> Channels {
    compose_reading(device, stack, size, tiles, &[])
}

/// [`compose`] with texture slot `i` stored as a cooked texture would be and read back by
/// flags `reads[i]` (`MAT_TEXTURE_*`; none past the end).
fn compose_reading(
    device: &Device,
    stack: &Stack<'_>,
    size: [u32; 2],
    tiles: &[([u32; 2], [u32; 2])],
    reads: &[u32],
) -> Channels {
    let bytecode = compile(
        "Engine/Shaders/Compose.hlsl",
        "compose",
        Stage::Compute,
        &[],
    );
    let pipeline = device
        .create_compute_pipeline("test.compose", &bytecode)
        .expect("pipeline");
    let program = stack.program();
    let words: Vec<u8> = program.words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let program_buffer = gpu_buffer_with(device, &words, "test.compose.program");
    let program_srv = device
        .create_buffer_srv(&program_buffer, BufferView::Raw)
        .expect("program srv");
    let read = |slot: usize| reads.get(slot).copied().unwrap_or(0);
    let inputs: Vec<Texture> = program
        .textures
        .iter()
        .enumerate()
        .map(|(slot, i)| upload(device, &stored(i, read(slot))))
        .collect();
    let srvs: Vec<_> = inputs
        .iter()
        .map(|t| device.create_texture_srv(t).expect("srv"))
        .collect();
    let table: Vec<u8> = if srvs.is_empty() {
        vec![0; 4]
    } else {
        srvs.iter()
            .enumerate()
            .flat_map(|(slot, s)| (s.index() | read(slot)).to_le_bytes())
            .collect()
    };
    let table_buffer = gpu_buffer_with(device, &table, "test.compose.textures");
    let table_srv = device
        .create_buffer_srv(&table_buffer, BufferView::Raw)
        .expect("table srv");

    let outputs: Vec<Texture> = (0..4)
        .map(|_| {
            device
                .create_texture(
                    size[0],
                    size[1],
                    Format::Rgba32Float,
                    TextureUsage {
                        storage: true,
                        ..TextureUsage::default()
                    },
                    "test.compose.output",
                )
                .expect("output")
        })
        .collect();
    let uavs: Vec<_> = outputs
        .iter()
        .map(|t| device.create_texture_uav(t).expect("uav"))
        .collect();
    let footprint = device.footprint(&outputs[0]);
    let readbacks: Vec<_> = (0..4)
        .map(|_| {
            device
                .create_buffer(
                    footprint.total_bytes,
                    MemoryKind::Readback,
                    "test.compose.readback",
                )
                .expect("readback")
        })
        .collect();

    let mut list = device.command_list(QueueKind::Compute).expect("list");
    for t in &outputs {
        list.texture_barrier(t, t.initial_layout(), TextureLayout::UnorderedAccess);
    }
    list.set_compute_pipeline(&pipeline);
    for &(origin, count) in tiles {
        list.set_constants(&ComposeParams {
            program: program_srv.index(),
            textures: table_srv.index(),
            base_color: uavs[0].index(),
            orm: uavs[1].index(),
            normal: uavs[2].index(),
            emissive: uavs[3].index(),
            size,
            origin,
            count,
            dst: origin,
            flags: 0,
        })
        .expect("constants");
        list.dispatch(count[0].div_ceil(8), count[1].div_ceil(8), 1);
    }
    for (t, readback) in outputs.iter().zip(&readbacks) {
        list.texture_barrier(t, TextureLayout::UnorderedAccess, TextureLayout::CopySource);
        list.copy_texture_to_buffer(t, readback, &footprint);
    }
    let done = device.submit(list).expect("submit");
    device
        .wait(QueueKind::Compute, done, TIMEOUT_MS)
        .expect("wait");

    let read = |buffer: &fe_rhi_d3d12::Buffer| {
        let bytes = buffer.readback();
        image(size[0], size[1], |x, y| {
            let at = y as usize * footprint.row_pitch as usize + x as usize * 16;
            std::array::from_fn(|c| {
                f32::from_le_bytes(bytes[at + c * 4..][..4].try_into().expect("4 bytes"))
            })
        })
    };
    [
        read(&readbacks[0]),
        read(&readbacks[1]),
        read(&readbacks[2]),
        read(&readbacks[3]),
    ]
}

/// The largest difference between `gpu` and `cpu` over every texel and channel, relative to
/// the value where it exceeds 1 (emission is unbounded).
fn worst(gpu: &Image, cpu: &Image) -> (f32, usize) {
    let mut out = (0.0f32, 0usize);
    for (i, (g, c)) in gpu.texels.iter().zip(&cpu.texels).enumerate() {
        for k in 0..4 {
            let d = (g[k] - c[k]).abs() / c[k].abs().max(1.0);
            if d > out.0 {
                out = (d, i);
            }
        }
    }
    out
}

#[test]
fn the_compose_kernel_matches_the_cpu_bake() {
    let device = device();
    let images = images();
    let stack = stack(&images);
    let size = [13, 9];
    let cpu = stack.bake(size[0], size[1], 4);
    let gpu = compose(&device, &stack, size, &[([0, 0], size)]);
    for (name, g, c) in [
        ("base colour", &gpu[0], &cpu.base_color),
        ("orm", &gpu[1], &cpu.orm),
        ("normal", &gpu[2], &cpu.normal),
        ("emissive", &gpu[3], &cpu.emissive),
    ] {
        let (d, at) = worst(g, c);
        assert!(
            d < 1e-4,
            "{name}: texel {at} differs by {d}: GPU {:?}, CPU {:?}",
            g.texels[at],
            c.texels[at]
        );
        // The stack does something in every channel: a kernel that skipped the layers would
        // not pass by luck.
        assert!(c.texels.windows(2).any(|w| w[0] != w[1]), "{name} varies");
    }

    // In four tiles of uneven sizes: the same texels, bit for bit.
    let tiles = [
        ([0, 0], [8, 4]),
        ([8, 0], [5, 4]),
        ([0, 4], [8, 5]),
        ([8, 4], [5, 5]),
    ];
    let tiled = compose(&device, &stack, size, &tiles);
    assert_eq!(tiled, gpu, "tiles compose what one dispatch composes");
    assert_clean(&device);
}

#[test]
fn a_stack_without_textures_composes_its_fills() {
    let device = device();
    let stack = Stack {
        base: fill([0.2, 0.4, 0.6, 1.0], 0.0, 1.0, 1.0, [0.0; 3]),
        layers: vec![Layer {
            source: fill([1.0, 0.0, 0.0, 1.0], 1.0, 0.2, 1.0, [0.0; 3]),
            mask: Vec::new(),
            opacity: 0.5,
            blend: Blends::default(),
        }],
    };
    let gpu = compose(&device, &stack, [4, 4], &[([0, 0], [4, 4])]);
    let cpu = stack.bake(4, 4, 1);
    assert!(worst(&gpu[0], &cpu.base_color).0 < 1e-6);
    assert!(worst(&gpu[1], &cpu.orm).0 < 1e-6);
    assert_clean(&device);
}

/// Hex tiling over enough corners that every one of the sixteen rotations is used (checked on
/// the CPU), composed on the GPU as on the CPU: the GPU's rotation table is the CPU's.
#[test]
fn hex_tiling_turns_through_every_rotation_alike() {
    let device = device();
    let images = images();
    let hex = HexTiling {
        cells: [16, 16],
        sharpness: 2,
        rotate: true,
        seed: 1,
    };
    let stack = Stack {
        base: Source::TextureSet {
            factors: Factors {
                base_color: [1.0; 4],
                metallic: 1.0,
                roughness: 1.0,
                emissive: [0.0; 3],
                height: 1.0,
            },
            textures: SetTextures {
                base_color: Some(&images.color),
                normal: Some(&images.normal),
                ..SetTextures::default()
            },
            transform: Transform::IDENTITY,
            hex: Some(hex),
        },
        layers: Vec::new(),
    };
    let size = [48, 48];
    let used: std::collections::BTreeSet<[u32; 2]> = (0..size[0] * size[1])
        .flat_map(|i| {
            let uv = [
                ((i % size[0]) as f32 + 0.5) / size[0] as f32,
                ((i / size[0]) as f32 + 0.5) / size[1] as f32,
            ];
            hex.reads(uv, &Transform::IDENTITY)
                .map(|r| r.rotation.map(f32::to_bits))
        })
        .collect();
    assert_eq!(used.len(), 16, "every rotation is used");
    let gpu = compose(&device, &stack, size, &[([0, 0], size)]);
    let cpu = stack.bake(size[0], size[1], 4);
    for (name, g, c) in [
        ("base colour", &gpu[0], &cpu.base_color),
        ("normal", &gpu[2], &cpu.normal),
    ] {
        let (d, at) = worst(g, c);
        assert!(d < 1e-4, "{name}: texel {at} differs by {d}");
    }
    assert_clean(&device);
}

/// Cooked textures read back as the CPU evaluator reads their images: a normal map stored as
/// X and Y in 0 to 1 (Z reconstructed) and a gray image stored in R alone, flagged in the
/// texture table, compose as the bake of the original images (at texel centres, where
/// interpolation does not mix them). The stored data differs from the images, so only the
/// read-back can match.
#[test]
fn cooked_normal_maps_and_gray_textures_read_back_as_the_bake_reads_them() {
    let device = device();
    let normal = image(8, 8, |x, y| {
        let [a, b, c] = unit([
            hash(x, y, 5) - 0.5,
            hash(x, y, 6) - 0.5,
            0.5 + hash(x, y, 7),
        ]);
        [a, b, c, 1.0]
    });
    let gray = image(8, 8, |x, y| {
        let v = hash(x, y, 8);
        [v, v, v, 1.0]
    });
    let stack = Stack {
        base: Source::TextureSet {
            factors: Factors {
                base_color: [1.0; 4],
                metallic: 1.0,
                roughness: 1.0,
                emissive: [0.0; 3],
                height: 1.0,
            },
            textures: SetTextures {
                normal: Some(&normal),
                roughness: Some(&gray),
                ..SetTextures::default()
            },
            transform: Transform::IDENTITY,
            hex: None,
        },
        layers: Vec::new(),
    };
    let program = stack.program();
    let reads: Vec<u32> = program
        .textures
        .iter()
        .map(|t| {
            if std::ptr::eq(*t, &normal) {
                MAT_TEXTURE_NORMAL_MAP
            } else {
                MAT_TEXTURE_GRAY
            }
        })
        .collect();
    let size = [8, 8];
    let cpu = stack.bake(size[0], size[1], 1);
    let gpu = compose_reading(&device, &stack, size, &[([0, 0], size)], &reads);
    for (name, g, c) in [("orm", &gpu[1], &cpu.orm), ("normal", &gpu[2], &cpu.normal)] {
        let (d, at) = worst(g, c);
        assert!(d < 1e-4, "{name}: texel {at} differs by {d}");
    }
    assert_clean(&device);
}
