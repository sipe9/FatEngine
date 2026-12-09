//! Material recipes (D-031): the layer stack and its CPU evaluator.
//!
//! A stack is a base [`Source`] and [`Layer`]s above it, bottom to top. Each layer has a
//! source, a mask (combined [`MaskOp`]s), an opacity and a [`Blends`] mode per channel. The
//! evaluator works on resolved images in linear light (normal maps as unit tangent-space
//! vectors), so it knows nothing of files or GUIDs: the cooker resolves a material's file into
//! a [`Stack`] and bakes it with [`Stack::bake`].
//!
//! Every operation is plain `f32` arithmetic per texel (no transcendental functions), so a
//! bake is the same on every machine and in any thread count.

/// An image in linear light: RGBA per texel, rows top to bottom. Normal maps hold unit XYZ in
/// RGB.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub texels: Vec<[f32; 4]>,
}

impl Image {
    /// A `width`×`height` image of `value`.
    pub fn filled(width: u32, height: u32, value: [f32; 4]) -> Image {
        Image {
            width,
            height,
            texels: vec![value; width as usize * height as usize],
        }
    }

    pub fn at(&self, x: u32, y: u32) -> [f32; 4] {
        self.texels[y as usize * self.width as usize + x as usize]
    }

    /// Bilinear sample at `uv` (texel centres at half-integers), wrapping at the edges, from
    /// the full-resolution image.
    pub fn sample(&self, uv: [f32; 2]) -> [f32; 4] {
        let (w, h) = (self.width as i64, self.height as i64);
        let x = uv[0] * w as f32 - 0.5;
        let y = uv[1] * h as f32 - 0.5;
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let wrap = |v: i64, n: i64| v.rem_euclid(n) as u32;
        let (x0, y0) = (x0 as i64, y0 as i64);
        let (xa, xb) = (wrap(x0, w), wrap(x0 + 1, w));
        let (ya, yb) = (wrap(y0, h), wrap(y0 + 1, h));
        let (a, b, c, d) = (
            self.at(xa, ya),
            self.at(xb, ya),
            self.at(xa, yb),
            self.at(xb, yb),
        );
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * fx;
            let bottom = c[i] + (d[i] - c[i]) * fx;
            top + (bottom - top) * fy
        })
    }
}

/// Where a source reads its textures: `uv × scale + offset` (tiling a texture `scale` times
/// across the material).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub scale: [f32; 2],
    pub offset: [f32; 2],
}

impl Transform {
    pub const IDENTITY: Transform = Transform {
        scale: [1.0, 1.0],
        offset: [0.0, 0.0],
    };

    pub fn apply(&self, uv: [f32; 2]) -> [f32; 2] {
        [
            uv[0] * self.scale[0] + self.offset[0],
            uv[1] * self.scale[1] + self.offset[1],
        ]
    }
}

impl Default for Transform {
    fn default() -> Transform {
        Transform::IDENTITY
    }
}

/// The surface at one point: every channel a stack produces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Surface {
    /// Linear RGB and alpha.
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub occlusion: f32,
    /// Linear RGB, unbounded.
    pub emissive: [f32; 3],
    /// Unit tangent-space normal.
    pub normal: [f32; 3],
    /// Height, 0 to 1: what height blends compare. Not baked (nothing renders it yet).
    pub height: f32,
}

impl Surface {
    pub const FLAT_NORMAL: [f32; 3] = [0.0, 0.0, 1.0];
}

impl Default for Surface {
    fn default() -> Surface {
        Surface {
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            occlusion: 1.0,
            emissive: [0.0; 3],
            normal: Surface::FLAT_NORMAL,
            height: 0.0,
        }
    }
}

/// The values a texture set's textures are multiplied by (glTF 2.0 semantics).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Factors {
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: [f32; 3],
    /// Scales the height texture. Without one the height is 0.
    pub height: f32,
}

/// A texture set's images by meaning. `metallic_roughness` is glTF's packing (roughness in G,
/// metallic in B); the single-channel images read R.
#[derive(Debug, Clone, Copy, Default)]
pub struct SetTextures<'a> {
    pub base_color: Option<&'a Image>,
    pub normal: Option<&'a Image>,
    pub metallic_roughness: Option<&'a Image>,
    pub roughness: Option<&'a Image>,
    pub metallic: Option<&'a Image>,
    pub occlusion: Option<&'a Image>,
    pub emissive: Option<&'a Image>,
    pub height: Option<&'a Image>,
}

/// Where a layer's channel values come from.
#[derive(Debug, Clone, Copy)]
pub enum Source<'a> {
    /// The same values everywhere.
    Fill(Surface),
    /// Factors times textures, as a material's own values and textures are, optionally hex
    /// tiled.
    TextureSet {
        factors: Factors,
        textures: SetTextures<'a>,
        transform: Transform,
        hex: Option<HexTiling>,
    },
}

impl Source<'_> {
    pub fn evaluate(&self, uv: [f32; 2]) -> Surface {
        match *self {
            Source::Fill(surface) => surface,
            Source::TextureSet {
                factors,
                textures,
                transform,
                hex,
            } => {
                let reads = hex.map(|h| h.reads(uv, &transform));
                let uv = transform.apply(uv);
                let read = |image: Option<&Image>| {
                    image.map(|i| match &reads {
                        None => i.sample(uv),
                        Some(reads) => {
                            let mut sum = [0.0f32; 4];
                            for r in reads {
                                let t = i.sample(r.uv);
                                for c in 0..4 {
                                    sum[c] += r.weight * t[c];
                                }
                            }
                            sum
                        }
                    })
                };
                let mut s = Surface {
                    base_color: factors.base_color,
                    metallic: factors.metallic,
                    roughness: factors.roughness,
                    occlusion: 1.0,
                    emissive: factors.emissive,
                    normal: Surface::FLAT_NORMAL,
                    height: 0.0,
                };
                if let Some(t) = read(textures.base_color) {
                    s.base_color = std::array::from_fn(|i| s.base_color[i] * t[i]);
                }
                if let Some(t) = read(textures.metallic_roughness) {
                    s.roughness *= t[1];
                    s.metallic *= t[2];
                }
                if let Some(t) = read(textures.roughness) {
                    s.roughness *= t[0];
                }
                if let Some(t) = read(textures.metallic) {
                    s.metallic *= t[0];
                }
                if let Some(t) = read(textures.occlusion) {
                    s.occlusion = t[0];
                }
                if let Some(t) = read(textures.emissive) {
                    s.emissive = std::array::from_fn(|i| s.emissive[i] * t[i]);
                }
                if let Some(image) = textures.normal {
                    s.normal = match &reads {
                        None => {
                            let t = image.sample(uv);
                            normalize([t[0], t[1], t[2]])
                        }
                        Some(reads) => {
                            let mut sum = [0.0f32; 3];
                            for r in reads {
                                let t = image.sample(r.uv);
                                let n = r.unrotate([t[0], t[1], t[2]]);
                                for c in 0..3 {
                                    sum[c] += r.weight * n[c];
                                }
                            }
                            normalize(sum)
                        }
                    };
                }
                if let Some(t) = read(textures.height) {
                    s.height = (factors.height * t[0]).clamp(0.0, 1.0);
                }
                s
            }
        }
    }
}

/// One input of a layer's mask.
#[derive(Debug, Clone, Copy)]
pub enum MaskInput<'a> {
    /// A channel (0 to 3) of an image, optionally inverted, then remapped so that `range[0]`
    /// and below give 0 and `range[1]` and above give 1.
    Texture {
        image: &'a Image,
        transform: Transform,
        channel: usize,
        invert: bool,
        range: [f32; 2],
    },
    /// The alpha of the layer's own source.
    SourceAlpha,
    /// The same value everywhere.
    Constant(f32),
    /// Tileable noise, optionally inverted, then remapped by `range` as a texture is.
    Noise {
        noise: Noise,
        invert: bool,
        range: [f32; 2],
    },
    /// Where the layer stands above the surface below: 0.5 where its height plus `offset`
    /// equals the height below, rising to 1 over `0.5 / contrast` of height above it.
    HeightBlend { contrast: f32, offset: f32 },
}

/// `v`, optionally inverted, remapped so that `range[0]` and below give 0 and `range[1]` and
/// above give 1 (equal: a hard threshold).
pub fn remap(v: f32, invert: bool, range: [f32; 2]) -> f32 {
    let v = if invert { 1.0 - v } else { v };
    let span = range[1] - range[0];
    if span > 0.0 {
        ((v - range[0]) / span).clamp(0.0, 1.0)
    } else if v >= range[1] {
        1.0
    } else {
        0.0
    }
}

/// The height-blend mask (see [`MaskInput::HeightBlend`]).
pub fn height_blend(layer: f32, below: f32, contrast: f32, offset: f32) -> f32 {
    ((layer + offset - below) * contrast + 0.5).clamp(0.0, 1.0)
}

/// How a mask input combines with the mask so far (which starts at 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combine {
    Multiply,
    Add,
    Subtract,
    Max,
    Min,
}

#[derive(Debug, Clone, Copy)]
pub struct MaskOp<'a> {
    pub input: MaskInput<'a>,
    pub combine: Combine,
}

/// How a layer's value meets the value below it, before the mask mixes the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Blend {
    /// The layer's value.
    #[default]
    Normal,
    Multiply,
    Add,
    Subtract,
    Screen,
    Overlay,
    /// The smaller of the two.
    Darken,
    /// The larger of the two.
    Lighten,
    /// The layer leaves the channel alone.
    PassThrough,
}

/// How a layer's normal meets the normal below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NormalBlend {
    /// Reoriented normal mapping (Barré-Brisebois and Hill 2012): the layer's detail follows
    /// the shape below.
    #[default]
    Combine,
    /// The layer's normal replaces the one below.
    Replace,
    PassThrough,
}

/// A blend mode per channel. Base colour blends RGB; alpha is always the base's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Blends {
    pub base_color: Blend,
    pub metallic: Blend,
    pub roughness: Blend,
    pub occlusion: Blend,
    pub emissive: Blend,
    pub height: Blend,
    pub normal: NormalBlend,
}

#[derive(Debug, Clone)]
pub struct Layer<'a> {
    pub source: Source<'a>,
    pub mask: Vec<MaskOp<'a>>,
    pub opacity: f32,
    pub blend: Blends,
}

impl Layer<'_> {
    /// How much of the layer shows at `uv` (0 to 1), given its source's value there and the
    /// surface below it.
    fn coverage(&self, uv: [f32; 2], source: &Surface, below: &Surface) -> f32 {
        let mut mask = 1.0f32;
        for op in &self.mask {
            let v = match op.input {
                MaskInput::Texture {
                    image,
                    transform,
                    channel,
                    invert,
                    range,
                } => remap(image.sample(transform.apply(uv))[channel], invert, range),
                MaskInput::SourceAlpha => source.base_color[3],
                MaskInput::Constant(v) => v,
                MaskInput::Noise {
                    noise,
                    invert,
                    range,
                } => remap(noise.evaluate(uv), invert, range),
                MaskInput::HeightBlend { contrast, offset } => {
                    height_blend(source.height, below.height, contrast, offset)
                }
            };
            mask = match op.combine {
                Combine::Multiply => mask * v,
                Combine::Add => mask + v,
                Combine::Subtract => mask - v,
                Combine::Max => mask.max(v),
                Combine::Min => mask.min(v),
            }
            .clamp(0.0, 1.0);
        }
        (mask * self.opacity).clamp(0.0, 1.0)
    }
}

/// `below` blended with `layer` by `mode`, mixed by `a`.
pub fn blend(mode: Blend, below: f32, layer: f32, a: f32) -> f32 {
    let blended = match mode {
        Blend::Normal => layer,
        Blend::Multiply => below * layer,
        Blend::Add => below + layer,
        Blend::Subtract => below - layer,
        Blend::Screen => 1.0 - (1.0 - below) * (1.0 - layer),
        Blend::Overlay => {
            if below < 0.5 {
                2.0 * below * layer
            } else {
                1.0 - 2.0 * (1.0 - below) * (1.0 - layer)
            }
        }
        Blend::Darken => below.min(layer),
        Blend::Lighten => below.max(layer),
        Blend::PassThrough => return below,
    };
    below + (blended - below) * a
}

/// Reoriented normal mapping: `detail` applied on top of `base` (both unit tangent-space).
pub fn rnm(base: [f32; 3], detail: [f32; 3]) -> [f32; 3] {
    let t = [base[0], base[1], base[2] + 1.0];
    let u = [-detail[0], -detail[1], detail[2]];
    let d = (t[0] * u[0] + t[1] * u[1] + t[2] * u[2]) / t[2];
    normalize([t[0] * d - u[0], t[1] * d - u[1], t[2] * d - u[2]])
}

pub fn normalize(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-12 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        Surface::FLAT_NORMAL
    }
}

/// A material's base and the layers above it.
#[derive(Debug, Clone)]
pub struct Stack<'a> {
    pub base: Source<'a>,
    pub layers: Vec<Layer<'a>>,
}

/// A baked stack: one image per cooked channel group, all the same size.
#[derive(Debug, Clone, PartialEq)]
pub struct Baked {
    /// Linear RGB and alpha.
    pub base_color: Image,
    /// Occlusion, roughness, metallic (R, G, B), alpha 1.
    pub orm: Image,
    /// Unit tangent-space normals, alpha 1.
    pub normal: Image,
    /// Linear RGB, unbounded, alpha 1.
    pub emissive: Image,
}

/// `s` with a layer's surface `top` blended over it by `b`, mixed by coverage `a`.
fn apply(s: &mut Surface, b: Blends, top: &Surface, a: f32) {
    for i in 0..3 {
        s.base_color[i] =
            blend(b.base_color, s.base_color[i], top.base_color[i], a).clamp(0.0, 1.0);
        s.emissive[i] = blend(b.emissive, s.emissive[i], top.emissive[i], a).max(0.0);
    }
    s.metallic = blend(b.metallic, s.metallic, top.metallic, a).clamp(0.0, 1.0);
    s.roughness = blend(b.roughness, s.roughness, top.roughness, a).clamp(0.0, 1.0);
    s.occlusion = blend(b.occlusion, s.occlusion, top.occlusion, a).clamp(0.0, 1.0);
    s.height = blend(b.height, s.height, top.height, a).clamp(0.0, 1.0);
    let target = match b.normal {
        NormalBlend::Combine => rnm(s.normal, top.normal),
        NormalBlend::Replace => top.normal,
        NormalBlend::PassThrough => s.normal,
    };
    s.normal = normalize(std::array::from_fn(|i| {
        s.normal[i] + (target[i] - s.normal[i]) * a
    }));
}

/// One layer's thumbnails (see [`Stack::previews`]).
#[derive(Debug, Clone, PartialEq)]
pub struct LayerPreview {
    /// The layer's source alone: its base colour, alpha 1.
    pub source: Image,
    /// How much of the layer shows (its coverage, opacity included) as grey, alpha 1.
    pub mask: Image,
    /// The base colour of the stack up to and including this layer, alpha 1.
    pub after: Image,
}

/// Thumbnails of a stack, for the editor: the base's colour and, per layer, what it brings
/// and where (see [`LayerPreview`]). The last layer's `after` is the material's colour.
#[derive(Debug, Clone, PartialEq)]
pub struct Previews {
    pub base: Image,
    pub layers: Vec<LayerPreview>,
}

impl Stack<'_> {
    /// The surface at `uv`.
    pub fn evaluate(&self, uv: [f32; 2]) -> Surface {
        let mut s = self.base.evaluate(uv);
        for layer in &self.layers {
            let top = layer.source.evaluate(uv);
            let a = layer.coverage(uv, &top, &s);
            if a > 0.0 {
                apply(&mut s, layer.blend, &top, a);
            }
        }
        s
    }

    /// The stack's [`Previews`] at `size`×`size` texels over UV 0 to 1 (texel centres, as
    /// [`Stack::bake`] samples), in one pass: each layer's coverage is what the bake uses.
    pub fn previews(&self, size: u32) -> Previews {
        let n = size as usize * size as usize;
        let opaque = |c: [f32; 4]| [c[0], c[1], c[2], 1.0];
        let mut base = Vec::with_capacity(n);
        let mut layers: Vec<[Vec<[f32; 4]>; 3]> = self
            .layers
            .iter()
            .map(|_| std::array::from_fn(|_| Vec::with_capacity(n)))
            .collect();
        for y in 0..size {
            for x in 0..size {
                let uv = [
                    (x as f32 + 0.5) / size as f32,
                    (y as f32 + 0.5) / size as f32,
                ];
                let mut s = self.base.evaluate(uv);
                base.push(opaque(s.base_color));
                for (layer, out) in self.layers.iter().zip(&mut layers) {
                    let top = layer.source.evaluate(uv);
                    let a = layer.coverage(uv, &top, &s);
                    if a > 0.0 {
                        apply(&mut s, layer.blend, &top, a);
                    }
                    out[0].push(opaque(top.base_color));
                    out[1].push([a, a, a, 1.0]);
                    out[2].push(opaque(s.base_color));
                }
            }
        }
        let image = |texels| Image {
            width: size,
            height: size,
            texels,
        };
        Previews {
            base: image(base),
            layers: layers
                .into_iter()
                .map(|[source, mask, after]| LayerPreview {
                    source: image(source),
                    mask: image(mask),
                    after: image(after),
                })
                .collect(),
        }
    }

    /// Evaluates the stack at the centre of every texel of a `width`×`height` image over UV
    /// 0 to 1, on up to `threads` threads (the result does not depend on the count).
    pub fn bake(&self, width: u32, height: u32, threads: usize) -> Baked
    where
        Self: Sync,
    {
        let (w, h) = (width as usize, height as usize);
        let mut surfaces = vec![Surface::default(); w * h];
        let rows_per = h.div_ceil(threads.clamp(1, h.max(1))).max(1);
        std::thread::scope(|scope| {
            for (chunk, rows) in surfaces.chunks_mut(rows_per * w).enumerate() {
                scope.spawn(move || {
                    for (i, out) in rows.iter_mut().enumerate() {
                        let x = i % w;
                        let y = chunk * rows_per + i / w;
                        let uv = [
                            (x as f32 + 0.5) / width as f32,
                            (y as f32 + 0.5) / height as f32,
                        ];
                        *out = self.evaluate(uv);
                    }
                });
            }
        });
        let image = |f: &dyn Fn(&Surface) -> [f32; 4]| Image {
            width,
            height,
            texels: surfaces.iter().map(f).collect(),
        };
        Baked {
            base_color: image(&|s| s.base_color),
            orm: image(&|s| [s.occlusion, s.roughness, s.metallic, 1.0]),
            normal: image(&|s| [s.normal[0], s.normal[1], s.normal[2], 1.0]),
            emissive: image(&|s| [s.emissive[0], s.emissive[1], s.emissive[2], 1.0]),
        }
    }
}

pub mod hex;
pub mod noise;
pub mod program;

pub use hex::HexTiling;
pub use noise::{Noise, NoiseKind};

#[cfg(test)]
mod tests;
