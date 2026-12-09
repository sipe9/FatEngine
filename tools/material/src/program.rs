//! The compose program (D-031): a [`Stack`] as flat `u32` words for the GPU compose kernel
//! (`Engine/Shaders/Compose.hlsl`, whose `MaterialNodes.hlsli` reads this layout), plus the
//! table of the images it samples. Floats are stored as their bits. Records have fixed sizes,
//! so the kernel finds each by index:
//!
//! | Words | Holds |
//! |---|---|
//! | [`HEADER_WORDS`] | [`VERSION`], layer count, mask count, texture count |
//! | [`SOURCE_WORDS`] | the base source |
//! | [`LAYER_WORDS`] × layers | each layer: its source, opacity, blends, its masks' first index and count, its height blend |
//! | [`MASK_WORDS`] × masks | every mask input, layer by layer |
//!
//! A source is `kind, base_color[4], metallic, roughness, occlusion, emissive[3], scale[2],
//! offset[2]`, then texture slots for base colour, normal, metallic-roughness, roughness,
//! metallic, occlusion and emissive ([`NO_TEXTURE`] when absent), then the height (a texture
//! set's height scale) and the height texture slot, then hex tiling as `cells[2], sharpness,
//! rotate, seed` (cells 0: none). A layer record follows its source with `opacity`, five
//! channel blends, the normal blend, its masks' first index and count and the height blend. A
//! fill is a source without textures; a
//! texture set's occlusion word is 1. A mask input is `kind, combine, texture slot, channel,
//! invert, value (or range[0]), range[1], scale[2], offset[2]`; noise puts its kind in the slot
//! word, its octaves in the channel word and `period[2], gain, seed` in place of the transform;
//! a height blend is `kind, combine, -, -, -, contrast, offset`.

use crate::{Blend, Combine, Image, MaskInput, NoiseKind, NormalBlend, Source, Stack, Transform};

pub const VERSION: u32 = 3;
pub const HEADER_WORDS: usize = 4;
pub const SOURCE_WORDS: usize = 32;
pub const LAYER_WORDS: usize = SOURCE_WORDS + 12;
pub const MASK_WORDS: usize = 12;
pub const NO_TEXTURE: u32 = u32::MAX;

pub const SOURCE_FILL: u32 = 0;
pub const SOURCE_TEXTURE_SET: u32 = 1;
pub const MASK_TEXTURE: u32 = 0;
pub const MASK_SOURCE_ALPHA: u32 = 1;
pub const MASK_CONSTANT: u32 = 2;
pub const MASK_NOISE: u32 = 3;
pub const MASK_HEIGHT_BLEND: u32 = 4;

pub fn noise_code(kind: NoiseKind) -> u32 {
    match kind {
        NoiseKind::Value => 0,
        NoiseKind::Gradient => 1,
        NoiseKind::Cellular => 2,
    }
}

/// A stack encoded for the GPU, and the images its texture slots name, by slot.
#[derive(Debug, Clone)]
pub struct Program<'a> {
    pub words: Vec<u32>,
    pub textures: Vec<&'a Image>,
}

impl Program<'_> {
    pub fn layer_count(&self) -> u32 {
        self.words[1]
    }
}

pub fn blend_code(blend: Blend) -> u32 {
    match blend {
        Blend::Normal => 0,
        Blend::Multiply => 1,
        Blend::Add => 2,
        Blend::Subtract => 3,
        Blend::Screen => 4,
        Blend::Overlay => 5,
        Blend::Darken => 6,
        Blend::Lighten => 7,
        Blend::PassThrough => 8,
    }
}

pub fn normal_blend_code(blend: NormalBlend) -> u32 {
    match blend {
        NormalBlend::Combine => 0,
        NormalBlend::Replace => 1,
        NormalBlend::PassThrough => 2,
    }
}

pub fn combine_code(combine: Combine) -> u32 {
    match combine {
        Combine::Multiply => 0,
        Combine::Add => 1,
        Combine::Subtract => 2,
        Combine::Max => 3,
        Combine::Min => 4,
    }
}

struct Encoder<'a> {
    textures: Vec<&'a Image>,
}

impl<'a> Encoder<'a> {
    /// The slot of `image`, by identity: the same image read twice is one slot.
    fn slot(&mut self, image: Option<&'a Image>) -> u32 {
        let Some(image) = image else {
            return NO_TEXTURE;
        };
        let at = match self.textures.iter().position(|t| std::ptr::eq(*t, image)) {
            Some(i) => i,
            None => {
                self.textures.push(image);
                self.textures.len() - 1
            }
        };
        at as u32
    }

    fn source(&mut self, source: &Source<'a>, out: &mut Vec<u32>) {
        let start = out.len();
        let f = |v: f32| v.to_bits();
        let push_transform = |out: &mut Vec<u32>, t: &Transform| {
            out.extend([f(t.scale[0]), f(t.scale[1]), f(t.offset[0]), f(t.offset[1])]);
        };
        match source {
            Source::Fill(s) => {
                out.push(SOURCE_FILL);
                out.extend(s.base_color.map(f));
                out.extend([f(s.metallic), f(s.roughness), f(s.occlusion)]);
                out.extend(s.emissive.map(f));
                push_transform(out, &Transform::IDENTITY);
                out.extend([NO_TEXTURE; 7]);
                out.extend([f(s.height), NO_TEXTURE]);
            }
            Source::TextureSet {
                factors,
                textures,
                transform,
                hex,
            } => {
                out.push(SOURCE_TEXTURE_SET);
                out.extend(factors.base_color.map(f));
                out.extend([f(factors.metallic), f(factors.roughness), f(1.0)]);
                out.extend(factors.emissive.map(f));
                push_transform(out, transform);
                let slots = [
                    textures.base_color,
                    textures.normal,
                    textures.metallic_roughness,
                    textures.roughness,
                    textures.metallic,
                    textures.occlusion,
                    textures.emissive,
                ]
                .map(|t| self.slot(t));
                out.extend(slots);
                let height = self.slot(textures.height);
                out.extend([f(factors.height), height]);
                if let Some(h) = hex {
                    out.extend([
                        h.cells[0],
                        h.cells[1],
                        h.sharpness,
                        u32::from(h.rotate),
                        h.seed,
                    ]);
                }
            }
        }
        out.resize(start + SOURCE_WORDS, 0);
    }
}

impl<'a> Stack<'a> {
    /// The compose program of this stack.
    pub fn program(&self) -> Program<'a> {
        let mut encoder = Encoder {
            textures: Vec::new(),
        };
        let mask_count: usize = self.layers.iter().map(|l| l.mask.len()).sum();
        let mut words = vec![VERSION, self.layers.len() as u32, mask_count as u32, 0];
        encoder.source(&self.base, &mut words);
        let mut masks = Vec::with_capacity(mask_count * MASK_WORDS);
        let mut first = 0u32;
        for layer in &self.layers {
            let start = words.len();
            encoder.source(&layer.source, &mut words);
            let b = &layer.blend;
            words.push(layer.opacity.to_bits());
            words.extend(
                [
                    b.base_color,
                    b.metallic,
                    b.roughness,
                    b.occlusion,
                    b.emissive,
                ]
                .map(blend_code),
            );
            words.push(normal_blend_code(b.normal));
            words.extend([first, layer.mask.len() as u32, blend_code(b.height)]);
            words.resize(start + LAYER_WORDS, 0);
            for op in &layer.mask {
                let at = masks.len();
                let combine = combine_code(op.combine);
                match op.input {
                    MaskInput::Texture {
                        image,
                        transform,
                        channel,
                        invert,
                        range,
                    } => {
                        let slot = encoder.slot(Some(image));
                        masks.extend([
                            MASK_TEXTURE,
                            combine,
                            slot,
                            channel as u32,
                            u32::from(invert),
                            range[0].to_bits(),
                            range[1].to_bits(),
                            transform.scale[0].to_bits(),
                            transform.scale[1].to_bits(),
                            transform.offset[0].to_bits(),
                            transform.offset[1].to_bits(),
                        ]);
                    }
                    MaskInput::SourceAlpha => masks.extend([MASK_SOURCE_ALPHA, combine]),
                    MaskInput::Constant(v) => {
                        masks.extend([MASK_CONSTANT, combine, NO_TEXTURE, 0, 0, v.to_bits()]);
                    }
                    MaskInput::Noise {
                        noise,
                        invert,
                        range,
                    } => masks.extend([
                        MASK_NOISE,
                        combine,
                        noise_code(noise.kind),
                        noise.octaves,
                        u32::from(invert),
                        range[0].to_bits(),
                        range[1].to_bits(),
                        noise.period[0],
                        noise.period[1],
                        noise.gain.to_bits(),
                        noise.seed,
                    ]),
                    MaskInput::HeightBlend { contrast, offset } => masks.extend([
                        MASK_HEIGHT_BLEND,
                        combine,
                        NO_TEXTURE,
                        0,
                        0,
                        contrast.to_bits(),
                        offset.to_bits(),
                    ]),
                }
                masks.resize(at + MASK_WORDS, 0);
            }
            first += layer.mask.len() as u32;
        }
        words.extend(masks);
        words[3] = encoder.textures.len() as u32;
        Program {
            words,
            textures: encoder.textures,
        }
    }
}
