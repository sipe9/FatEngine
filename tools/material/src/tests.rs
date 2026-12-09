use super::*;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-5
}

fn close3(a: [f32; 3], b: [f32; 3]) -> bool {
    (0..3).all(|i| close(a[i], b[i]))
}

fn fill(base: [f32; 3], roughness: f32) -> Source<'static> {
    Source::Fill(Surface {
        base_color: [base[0], base[1], base[2], 1.0],
        roughness,
        ..Surface::default()
    })
}

fn layer(source: Source<'_>, opacity: f32) -> Layer<'_> {
    Layer {
        source,
        mask: Vec::new(),
        opacity,
        blend: Blends::default(),
    }
}

#[test]
fn sampling_is_bilinear_between_texel_centres_and_wraps() {
    let image = Image {
        width: 2,
        height: 1,
        texels: vec![[0.0; 4], [1.0; 4]],
    };
    assert!(close(image.sample([0.25, 0.5])[0], 0.0), "first centre");
    assert!(close(image.sample([0.75, 0.5])[0], 1.0), "second centre");
    assert!(close(image.sample([0.5, 0.5])[0], 0.5), "halfway");
    // Past the right edge it blends back into the first texel.
    assert!(close(image.sample([1.0, 0.5])[0], 0.5));
    assert!(close(image.sample([1.25, 0.5])[0], 0.0), "wrapped");
}

#[test]
fn blend_modes_follow_their_formulas() {
    let cases = [
        (Blend::Normal, 0.8),
        (Blend::Multiply, 0.2 * 0.8),
        (Blend::Add, 1.0),
        (Blend::Subtract, 0.2 - 0.8),
        (Blend::Screen, 1.0 - 0.8 * 0.2),
        (Blend::Overlay, 2.0 * 0.2 * 0.8),
        (Blend::Darken, 0.2),
        (Blend::Lighten, 0.8),
        (Blend::PassThrough, 0.2),
    ];
    for (mode, expected) in cases {
        assert!(close(blend(mode, 0.2, 0.8, 1.0), expected), "{mode:?}");
        assert!(close(blend(mode, 0.2, 0.8, 0.0), 0.2), "{mode:?} unmasked");
    }
    assert!(close(
        blend(Blend::Overlay, 0.6, 0.5, 1.0),
        1.0 - 2.0 * 0.4 * 0.5
    ));
    assert!(
        close(blend(Blend::Normal, 0.2, 0.8, 0.25), 0.35),
        "mixed by coverage"
    );
}

#[test]
fn reoriented_normal_mapping_keeps_either_side_when_the_other_is_flat() {
    let n = normalize([0.3, -0.2, 0.9]);
    let flat = Surface::FLAT_NORMAL;
    assert!(close3(rnm(flat, n), n), "detail on a flat base");
    assert!(close3(rnm(n, flat), n), "flat detail on a base");
    // Two equal tilts add up to more than either.
    let tilt = normalize([0.3, 0.0, 1.0]);
    let both = rnm(tilt, tilt);
    assert!(both[0] / both[2] > tilt[0] / tilt[2] * 1.9, "{both:?}");
}

#[test]
fn a_hidden_layer_leaves_the_base_and_a_full_one_replaces_it() {
    let base = fill([0.2, 0.4, 0.6], 0.5);
    let top = fill([1.0, 0.0, 0.0], 0.1);
    let hidden = Stack {
        base,
        layers: vec![layer(top, 0.0)],
    };
    assert_eq!(hidden.evaluate([0.5, 0.5]), base.evaluate([0.5, 0.5]));
    let full = Stack {
        base,
        layers: vec![layer(top, 1.0)],
    };
    let s = full.evaluate([0.5, 0.5]);
    assert_eq!(s.base_color, [1.0, 0.0, 0.0, 1.0]);
    assert!(close(s.roughness, 0.1));
    let half = Stack {
        base,
        layers: vec![layer(top, 0.5)],
    };
    let s = half.evaluate([0.5, 0.5]);
    assert!(close3(
        [s.base_color[0], s.base_color[1], s.base_color[2]],
        [0.6, 0.2, 0.3]
    ));
    assert!(close(s.roughness, 0.3));
}

#[test]
fn alpha_is_the_bases_and_pass_through_channels_are_untouched() {
    let base = Source::Fill(Surface {
        base_color: [0.5, 0.5, 0.5, 0.25],
        metallic: 0.7,
        ..Surface::default()
    });
    let mut top = layer(fill([1.0; 3], 0.2), 1.0);
    top.blend.metallic = Blend::PassThrough;
    top.blend.roughness = Blend::PassThrough;
    let s = Stack {
        base,
        layers: vec![top],
    }
    .evaluate([0.5, 0.5]);
    assert_eq!(s.base_color, [1.0, 1.0, 1.0, 0.25]);
    assert!(close(s.metallic, 0.7));
    assert!(close(s.roughness, 1.0));
}

#[test]
fn masks_combine_their_inputs_and_remap_texture_channels() {
    // Left half 0.2, right half 0.8 in G.
    let mask = Image {
        width: 2,
        height: 1,
        texels: vec![[0.0, 0.2, 0.0, 1.0], [0.0, 0.8, 0.0, 1.0]],
    };
    let input = |invert, range| MaskInput::Texture {
        image: &mask,
        transform: Transform::IDENTITY,
        channel: 1,
        invert,
        range,
    };
    let coverage = |ops: Vec<MaskOp<'_>>, uv| {
        let l = Layer {
            source: fill([1.0; 3], 1.0),
            mask: ops,
            opacity: 1.0,
            blend: Blends::default(),
        };
        l.coverage(uv, &Surface::default(), &Surface::default())
    };
    let op = |input, combine| MaskOp { input, combine };
    let (left, right) = ([0.25, 0.5], [0.75, 0.5]);
    assert!(close(
        coverage(vec![op(input(false, [0.0, 1.0]), Combine::Multiply)], left),
        0.2
    ));
    assert!(close(
        coverage(vec![op(input(true, [0.0, 1.0]), Combine::Multiply)], left),
        0.8
    ));
    // A threshold at 0.5 with no softness.
    let hard = vec![op(input(false, [0.5, 0.5]), Combine::Multiply)];
    assert_eq!(
        (coverage(hard.clone(), left), coverage(hard, right)),
        (0.0, 1.0)
    );
    // A soft range from 0.1 to 0.3.
    assert!(close(
        coverage(vec![op(input(false, [0.1, 0.3]), Combine::Multiply)], left),
        0.5
    ));
    // Combining with a constant: multiply, subtract, min, max.
    let half = MaskInput::Constant(0.5);
    let two = |second| {
        vec![
            op(input(false, [0.0, 1.0]), Combine::Multiply),
            op(half, second),
        ]
    };
    assert!(close(coverage(two(Combine::Multiply), right), 0.4));
    assert!(close(coverage(two(Combine::Subtract), right), 0.3));
    assert!(close(coverage(two(Combine::Min), right), 0.5));
    assert!(close(coverage(two(Combine::Max), left), 0.5));
    assert!(close(coverage(two(Combine::Add), right), 1.0), "clamped");
}

#[test]
fn source_alpha_masks_the_layer_by_its_own_alpha() {
    let base = fill([0.0; 3], 1.0);
    let top = Source::Fill(Surface {
        base_color: [1.0, 1.0, 1.0, 0.25],
        ..Surface::default()
    });
    let mut l = layer(top, 1.0);
    l.mask.push(MaskOp {
        input: MaskInput::SourceAlpha,
        combine: Combine::Multiply,
    });
    let s = Stack {
        base,
        layers: vec![l],
    }
    .evaluate([0.5, 0.5]);
    assert!(close(s.base_color[0], 0.25));
    assert!(close(s.base_color[3], 1.0), "the base's alpha");
}

#[test]
fn texture_sets_multiply_factors_by_textures_and_tile() {
    // Two texels across: red then green; metallic-roughness with G 0.5, B 1.
    let color = Image {
        width: 2,
        height: 1,
        texels: vec![[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0]],
    };
    let mr = Image::filled(1, 1, [0.0, 0.5, 1.0, 1.0]);
    let normal = Image::filled(1, 1, [0.6, 0.0, 0.8, 1.0]);
    let set = |transform| Source::TextureSet {
        factors: Factors {
            base_color: [0.5, 0.5, 0.5, 1.0],
            metallic: 0.8,
            roughness: 0.6,
            emissive: [0.0; 3],
            height: 1.0,
        },
        textures: SetTextures {
            base_color: Some(&color),
            metallic_roughness: Some(&mr),
            normal: Some(&normal),
            ..SetTextures::default()
        },
        transform,
        hex: None,
    };
    let s = set(Transform::IDENTITY).evaluate([0.25, 0.5]);
    assert_eq!(s.base_color, [0.5, 0.0, 0.0, 1.0]);
    assert!(close(s.metallic, 0.8) && close(s.roughness, 0.3));
    assert!(close3(s.normal, [0.6, 0.0, 0.8]));
    // Tiled twice: u 0.125 reads where 0.25 did, 0.375 where 0.75 did.
    let tiled = set(Transform {
        scale: [2.0, 1.0],
        offset: [0.0, 0.0],
    });
    assert_eq!(
        tiled.evaluate([0.125, 0.5]).base_color,
        [0.5, 0.0, 0.0, 1.0]
    );
    assert_eq!(
        tiled.evaluate([0.375, 0.5]).base_color,
        [0.0, 0.5, 0.0, 1.0]
    );
}

#[test]
fn bakes_do_not_depend_on_the_thread_count() {
    let noise = Image {
        width: 7,
        height: 5,
        texels: (0..35)
            .map(|i| {
                let v = ((i * 37) % 11) as f32 / 10.0;
                [v, 1.0 - v, v * 0.5, 1.0]
            })
            .collect(),
    };
    let mut top = layer(fill([0.9, 0.8, 0.1], 0.2), 0.8);
    top.mask.push(MaskOp {
        input: MaskInput::Texture {
            image: &noise,
            transform: Transform {
                scale: [3.0, 2.0],
                offset: [0.1, 0.0],
            },
            channel: 0,
            invert: false,
            range: [0.2, 0.7],
        },
        combine: Combine::Multiply,
    });
    let stack = Stack {
        base: fill([0.1, 0.2, 0.3], 0.9),
        layers: vec![top],
    };
    let one = stack.bake(13, 9, 1);
    assert_eq!(one, stack.bake(13, 9, 4));
    assert_eq!(one, stack.bake(13, 9, 64));
    let (x, y) = (5, 3);
    let s = stack.evaluate([(x as f32 + 0.5) / 13.0, (y as f32 + 0.5) / 9.0]);
    assert_eq!(
        one.orm.at(x, y),
        [s.occlusion, s.roughness, s.metallic, 1.0]
    );
}

#[test]
fn programs_lay_out_fixed_records_and_share_texture_slots() {
    use crate::program::*;
    let image = Image::filled(2, 2, [0.5; 4]);
    let other = Image::filled(1, 1, [1.0; 4]);
    let set = Source::TextureSet {
        factors: Factors {
            base_color: [1.0; 4],
            metallic: 0.25,
            roughness: 0.75,
            emissive: [0.0; 3],
            height: 1.0,
        },
        textures: SetTextures {
            base_color: Some(&image),
            normal: Some(&other),
            ..SetTextures::default()
        },
        transform: Transform {
            scale: [2.0, 3.0],
            offset: [0.5, 0.0],
        },
        hex: None,
    };
    let mut masked = layer(fill([1.0; 3], 0.5), 0.75);
    masked.blend.roughness = Blend::Overlay;
    masked.blend.normal = NormalBlend::Replace;
    masked.mask = vec![
        MaskOp {
            input: MaskInput::Texture {
                image: &image,
                transform: Transform::IDENTITY,
                channel: 2,
                invert: true,
                range: [0.25, 0.5],
            },
            combine: Combine::Max,
        },
        MaskOp {
            input: MaskInput::Constant(0.5),
            combine: Combine::Subtract,
        },
    ];
    let stack = Stack {
        base: set,
        layers: vec![layer(fill([0.0; 3], 1.0), 1.0), masked],
    };
    let p = stack.program();
    let w = &p.words;
    assert_eq!(
        &w[..4],
        &[VERSION, 2, 2, 2],
        "two textures: the shared image is one slot"
    );
    assert_eq!(
        w.len(),
        HEADER_WORDS + SOURCE_WORDS + 2 * LAYER_WORDS + 2 * MASK_WORDS
    );
    assert!(std::ptr::eq(p.textures[0], &image) && std::ptr::eq(p.textures[1], &other));
    let base = HEADER_WORDS;
    assert_eq!(w[base], SOURCE_TEXTURE_SET);
    assert_eq!(f32::from_bits(w[base + 5]), 0.25);
    assert_eq!(f32::from_bits(w[base + 12]), 3.0, "scale y");
    assert_eq!(&w[base + 15..base + 18], &[0, 1, NO_TEXTURE]);
    let second = HEADER_WORDS + SOURCE_WORDS + LAYER_WORDS;
    assert_eq!(w[second], SOURCE_FILL);
    assert_eq!(f32::from_bits(w[second + SOURCE_WORDS]), 0.75, "opacity");
    assert_eq!(
        w[second + SOURCE_WORDS + 3],
        blend_code(Blend::Overlay),
        "roughness blend"
    );
    assert_eq!(
        w[second + SOURCE_WORDS + 6],
        normal_blend_code(NormalBlend::Replace)
    );
    assert_eq!(
        &w[second + SOURCE_WORDS + 7..second + SOURCE_WORDS + 9],
        &[0, 2],
        "masks 0 and 1"
    );
    let masks = HEADER_WORDS + SOURCE_WORDS + 2 * LAYER_WORDS;
    assert_eq!(
        &w[masks..masks + 5],
        &[MASK_TEXTURE, combine_code(Combine::Max), 0, 2, 1]
    );
    assert_eq!(w[masks + MASK_WORDS], MASK_CONSTANT);
    assert_eq!(f32::from_bits(w[masks + MASK_WORDS + 5]), 0.5);
}

#[test]
fn programs_carry_heights_noise_and_height_blends() {
    use crate::program::*;
    let height = Image::filled(1, 1, [0.5; 4]);
    let set = Source::TextureSet {
        factors: Factors {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            height: 0.75,
        },
        textures: SetTextures {
            height: Some(&height),
            ..SetTextures::default()
        },
        transform: Transform::IDENTITY,
        hex: None,
    };
    let mut top = layer(
        Source::Fill(Surface {
            height: 0.25,
            ..Surface::default()
        }),
        1.0,
    );
    top.blend.height = Blend::Lighten;
    top.mask = vec![
        MaskOp {
            input: MaskInput::Noise {
                noise: Noise {
                    kind: NoiseKind::Cellular,
                    period: [3, 5],
                    octaves: 2,
                    gain: 0.5,
                    seed: 9,
                },
                invert: true,
                range: [0.25, 0.75],
            },
            combine: Combine::Min,
        },
        MaskOp {
            input: MaskInput::HeightBlend {
                contrast: 4.0,
                offset: -0.125,
            },
            combine: Combine::Multiply,
        },
    ];
    let p = Stack {
        base: set,
        layers: vec![top],
    }
    .program();
    let w = &p.words;
    let base = HEADER_WORDS;
    assert_eq!(f32::from_bits(w[base + 22]), 0.75, "height scale");
    assert_eq!(w[base + 23], 0, "height slot");
    let l = HEADER_WORDS + SOURCE_WORDS;
    assert_eq!(f32::from_bits(w[l + 22]), 0.25, "fill height");
    assert_eq!(w[l + 23], NO_TEXTURE);
    assert_eq!(
        w[l + SOURCE_WORDS + 9],
        blend_code(Blend::Lighten),
        "height blend"
    );
    let m = l + LAYER_WORDS;
    assert_eq!(
        &w[m..m + 5],
        &[
            MASK_NOISE,
            combine_code(Combine::Min),
            noise_code(NoiseKind::Cellular),
            2,
            1
        ]
    );
    assert_eq!(&w[m + 7..m + 9], &[3, 5], "period");
    assert_eq!(f32::from_bits(w[m + 9]), 0.5);
    assert_eq!(w[m + 10], 9, "seed");
    let h = m + MASK_WORDS;
    assert_eq!(w[h], MASK_HEIGHT_BLEND);
    assert_eq!(f32::from_bits(w[h + 5]), 4.0);
    assert_eq!(f32::from_bits(w[h + 6]), -0.125);
}

const KINDS: [NoiseKind; 3] = [NoiseKind::Value, NoiseKind::Gradient, NoiseKind::Cellular];

fn noise(kind: NoiseKind, octaves: u32, seed: u32) -> Noise {
    Noise {
        kind,
        period: [3, 5],
        octaves,
        gain: 0.5,
        seed,
    }
}

#[test]
fn noise_tiles_once_per_uv_unit_without_seams() {
    for kind in KINDS {
        let n = noise(kind, 3, 7);
        for i in 0..64 {
            let uv = [i as f32 / 64.0 + 0.003, (i * 7 % 64) as f32 / 64.0 + 0.002];
            let v = n.evaluate(uv);
            assert!((0.0..=1.0).contains(&v), "{kind:?} {v}");
            for shift in [[1.0, 0.0], [0.0, 1.0], [-2.0, 3.0]] {
                let w = n.evaluate([uv[0] + shift[0], uv[1] + shift[1]]);
                assert!((v - w).abs() < 1e-3, "{kind:?} at {uv:?}: {v} vs {w}");
            }
        }
        // Across the wrap and across a cell edge it is continuous.
        let e = 1e-4;
        for (a, b) in [
            ([1.0 - e, 0.4], [e, 0.4]),
            ([1.0 / 3.0 - e, 0.7], [1.0 / 3.0 + e, 0.7]),
        ] {
            let (va, vb) = (n.evaluate(a), n.evaluate(b));
            assert!((va - vb).abs() < 0.02, "{kind:?} {a:?}/{b:?}: {va} vs {vb}");
        }
    }
}

#[test]
fn noise_varies_by_place_and_seed_and_octaves_add_detail() {
    for kind in KINDS {
        let samples = |n: Noise| -> Vec<f32> {
            (0..256)
                .map(|i| n.evaluate([(i % 16) as f32 / 16.0 + 0.01, (i / 16) as f32 / 16.0 + 0.01]))
                .collect()
        };
        let a = samples(noise(kind, 1, 1));
        let mean = a.iter().sum::<f32>() / a.len() as f32;
        let spread = a.iter().map(|v| (v - mean).abs()).sum::<f32>() / a.len() as f32;
        assert!(spread > 0.03, "{kind:?} varies: {spread}");
        let b = samples(noise(kind, 1, 2));
        assert!(
            a.iter().zip(&b).any(|(x, y)| (x - y).abs() > 0.1),
            "{kind:?} seeds differ"
        );
        let c = samples(noise(kind, 4, 1));
        assert!(a != c, "{kind:?} octaves change it");
    }
    // Gradient noise is ½ on the lattice; value noise is its hash there.
    let g = noise(NoiseKind::Gradient, 1, 3);
    assert!(close(g.evaluate([1.0 / 3.0, 0.4]), 0.5));
    assert!(close(
        crate::noise::octave(NoiseKind::Value, [1.0 / 3.0, 0.4], [3, 5], 3),
        crate::noise::unit(crate::noise::hash(1, 2, 3))
    ));
}

#[test]
fn height_blends_show_a_layer_where_it_stands_above_the_surface_below() {
    // Base height 0.2 on the left, 0.8 on the right.
    let height = Image {
        width: 2,
        height: 1,
        texels: vec![[0.2; 4], [0.8; 4]],
    };
    let base = Source::TextureSet {
        factors: Factors {
            base_color: [0.0, 0.0, 0.0, 1.0],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            height: 1.0,
        },
        textures: SetTextures {
            height: Some(&height),
            ..SetTextures::default()
        },
        transform: Transform::IDENTITY,
        hex: None,
    };
    let top = Source::Fill(Surface {
        height: 0.5,
        ..Surface::default()
    });
    let mut l = layer(top, 1.0);
    l.mask.push(MaskOp {
        input: MaskInput::HeightBlend {
            contrast: 100.0,
            offset: 0.0,
        },
        combine: Combine::Multiply,
    });
    let stack = Stack {
        base,
        layers: vec![l.clone()],
    };
    let (left, right) = (stack.evaluate([0.25, 0.5]), stack.evaluate([0.75, 0.5]));
    assert_eq!(left.base_color[0], 1.0, "above the low side");
    assert!(close(left.height, 0.5), "and the height follows the layer");
    assert_eq!(right.base_color[0], 0.0, "below the high side");
    assert!(close(right.height, 0.8));
    // An offset raises the layer over the high side too; a soft contrast blends.
    l.mask[0].input = MaskInput::HeightBlend {
        contrast: 100.0,
        offset: 0.4,
    };
    let raised = Stack {
        base,
        layers: vec![l.clone()],
    };
    assert_eq!(raised.evaluate([0.75, 0.5]).base_color[0], 1.0);
    assert!(close(height_blend(0.5, 0.6, 2.0, 0.0), 0.3));
    // Without a height texture a texture set stands at 0.
    let flat = Source::TextureSet {
        factors: Factors {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            height: 1.0,
        },
        textures: SetTextures::default(),
        transform: Transform::IDENTITY,
        hex: None,
    };
    assert_eq!(flat.evaluate([0.5, 0.5]).height, 0.0);
}

fn hex(cells: [u32; 2], sharpness: u32, rotate: bool) -> HexTiling {
    HexTiling {
        cells,
        sharpness,
        rotate,
        seed: 11,
    }
}

fn fract(v: f32) -> f32 {
    v - v.floor()
}

#[test]
fn hex_reads_blend_three_corners_and_repeat_with_the_lattice() {
    let h = hex([3, 4], 3, true);
    let t = Transform {
        scale: [2.0, 3.0],
        offset: [0.25, 0.0],
    };
    for i in 0..97 {
        let uv = [
            fract(i as f32 * 0.137 + 0.01),
            fract(i as f32 * 0.291 + 0.02),
        ];
        let reads = h.reads(uv, &t);
        let total: f32 = reads.iter().map(|r| r.weight).sum();
        assert!(close(total, 1.0) && reads.iter().all(|r| r.weight >= 0.0));
        // A whole UV unit on, the same reads (the texture wraps, so whole texture units of
        // difference read the same texels).
        let moved = h.reads([uv[0] + 1.0, uv[1] - 2.0], &t);
        for (a, b) in reads.iter().zip(&moved) {
            assert_eq!(a.rotation, b.rotation);
            assert!((a.weight - b.weight).abs() < 1e-4);
            for c in 0..2 {
                let d = fract(a.uv[c] - b.uv[c] + 0.5) - 0.5;
                assert!(d.abs() < 1e-4, "{uv:?}: {a:?} vs {b:?}");
            }
        }
    }
    // On a lattice corner only that corner reads.
    let corner = h.reads([2.0 / 3.0, 0.25], &t);
    assert!(close(corner[0].weight, 1.0), "{corner:?}");
    // Without rotation every read is unrotated; rotations vary from corner to corner.
    assert!(
        hex([3, 4], 3, false)
            .reads([0.4, 0.3], &t)
            .iter()
            .all(|r| r.rotation == [1.0, 0.0])
    );
    let rotations: std::collections::BTreeSet<u32> = (0..12)
        .map(|i| {
            let r = h.reads([(i % 3) as f32 / 3.0, (i / 3) as f32 / 4.0], &t)[0].rotation;
            r[0].to_bits() ^ r[1].to_bits().rotate_left(7)
        })
        .collect();
    assert!(rotations.len() > 4, "{rotations:?}");
}

#[test]
fn hex_tiled_sets_are_continuous_and_turn_their_normals_with_the_texture() {
    // Height in R: a cosine along texture u; its normal map tilts down the slope.
    const W: u32 = 64;
    let tau = std::f32::consts::TAU;
    let height = |x: u32| 0.5 + 0.5 * ((x as f32 + 0.5) / W as f32 * tau).cos();
    let color = Image {
        width: W,
        height: 1,
        texels: (0..W).map(|x| [height(x), 0.0, 0.0, 1.0]).collect(),
    };
    let normal = Image {
        width: W,
        height: 1,
        texels: (0..W)
            .map(|x| {
                let slope = -0.5 * tau * ((x as f32 + 0.5) / W as f32 * tau).sin();
                let n = normalize([-slope * 0.1, 0.0, 1.0]);
                [n[0], n[1], n[2], 1.0]
            })
            .collect(),
    };
    let set = |h: HexTiling| Source::TextureSet {
        factors: Factors {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            height: 1.0,
        },
        textures: SetTextures {
            base_color: Some(&color),
            normal: Some(&normal),
            ..SetTextures::default()
        },
        transform: Transform::IDENTITY,
        hex: Some(h),
    };
    // Continuous across the triangles' diagonals and the cells' edges, the wrap included.
    let smooth = set(hex([4, 4], 2, true));
    let e = 1e-4;
    for (a, b) in [
        ([0.125 - e, 0.125 + e], [0.125 + e, 0.125 - e]),
        ([0.25 - e, 0.6], [0.25 + e, 0.6]),
        ([0.4, 0.5 - e], [0.4, 0.5 + e]),
        ([1.0 - e, 0.3], [e, 0.3]),
    ] {
        let (sa, sb) = (smooth.evaluate(a), smooth.evaluate(b));
        assert!((sa.base_color[0] - sb.base_color[0]).abs() < 0.01, "{a:?}");
        assert!(
            close3(sa.normal, sb.normal)
                || (0..3).all(|i| (sa.normal[i] - sb.normal[i]).abs() < 0.01)
        );
    }
    // Near a corner (sharp weights) the normal still points down the height's slope as the
    // rotated texture lays it out.
    let sharp = set(hex([4, 4], 16, true));
    let mut turned = 0;
    for i in 0..16 {
        let uv = [(i % 4) as f32 / 4.0, (i / 4) as f32 / 4.0];
        let r = sharp.evaluate(uv);
        let at = |du: f32, dv: f32| sharp.evaluate([uv[0] + du, uv[1] + dv]).base_color[0];
        let d = 2e-3;
        let g = [at(d, 0.0) - at(-d, 0.0), at(0.0, d) - at(0.0, -d)];
        let gl = (g[0] * g[0] + g[1] * g[1]).sqrt();
        let nl = (r.normal[0] * r.normal[0] + r.normal[1] * r.normal[1]).sqrt();
        if gl < 1e-3 || nl < 1e-3 {
            continue;
        }
        let cos = -(g[0] * r.normal[0] + g[1] * r.normal[1]) / (gl * nl);
        assert!(cos > 0.98, "corner {i}: slope {g:?}, normal {:?}", r.normal);
        let rot = hex([4, 4], 16, true).reads(uv, &Transform::IDENTITY)[0].rotation;
        if rot[1].abs() > 0.3 {
            turned += 1;
        }
    }
    assert!(
        turned >= 3,
        "enough corners turned to test the rotation: {turned}"
    );
}

#[test]
fn hex_rotations_are_sixteenths_of_a_turn() {
    for (k, r) in crate::hex::ROTATIONS.iter().enumerate() {
        let a = k as f64 * std::f64::consts::PI / 8.0;
        assert!(
            (r[0] as f64 - a.cos()).abs() < 1e-6 && (r[1] as f64 - a.sin()).abs() < 1e-6,
            "{k}: {r:?}"
        );
    }
}

#[test]
fn previews_show_each_layers_source_coverage_and_the_stack_so_far() {
    let mut rust = layer(fill([0.6, 0.25, 0.1], 0.8), 0.9);
    rust.mask.push(MaskOp {
        input: MaskInput::Noise {
            noise: noise(NoiseKind::Gradient, 2, 3),
            invert: false,
            range: [0.3, 0.6],
        },
        combine: Combine::Multiply,
    });
    let mut paint = layer(fill([0.05, 0.1, 0.4], 0.4), 1.0);
    paint.mask.push(MaskOp {
        input: MaskInput::Constant(0.25),
        combine: Combine::Multiply,
    });
    paint.blend.base_color = Blend::Multiply;
    let stack = Stack {
        base: fill([0.55, 0.55, 0.55], 0.4),
        layers: vec![rust, paint],
    };
    let size = 12;
    let p = stack.previews(size);
    assert_eq!(p.layers.len(), 2);
    assert!(p.base.texels.iter().all(|&t| t == [0.55, 0.55, 0.55, 1.0]));
    let first = &p.layers[0];
    assert!(
        first
            .source
            .texels
            .iter()
            .all(|&t| t == [0.6, 0.25, 0.1, 1.0])
    );
    // Noise coverage varies, within opacity, and grey.
    let a: Vec<f32> = first.mask.texels.iter().map(|t| t[0]).collect();
    assert!(a.iter().all(|&v| (0.0..=0.9).contains(&v)));
    assert!(a.contains(&0.0) && a.iter().any(|&v| v > 0.5), "{a:?}");
    assert!(
        first
            .mask
            .texels
            .iter()
            .all(|t| t[0] == t[1] && t[1] == t[2] && t[3] == 1.0)
    );
    // A constant mask covers a quarter everywhere.
    assert!(
        p.layers[1]
            .mask
            .texels
            .iter()
            .all(|&t| t == [0.25, 0.25, 0.25, 1.0])
    );
    // The last layer's result is the bake's colour; the first's is the stack without the paint.
    let baked = stack.bake(size, size, 1);
    assert_eq!(p.layers[1].after.texels, baked.base_color.texels);
    let without = Stack {
        base: stack.base,
        layers: stack.layers[..1].to_vec(),
    };
    assert_eq!(
        first.after.texels,
        without.bake(size, size, 1).base_color.texels
    );
}
