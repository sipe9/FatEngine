//! Texture processor: intermediate texture (`.ftex` + source image) → cooked texture (`.ctex`):
//! decode, mips in linear space, block compression (D-026), cached in the DDC.
//!
//! | Usage | Format | Mips |
//! |---|---|---|
//! | `color` | BC7 (`_SRGB` if `srgb`) | box filter in linear light |
//! | `normal` | BC5 (X, Y; Z is reconstructed) | averaged vectors, renormalized |
//! | `linear`, gray (R = G = B; alpha is ignored) | BC4 | box filter |
//! | `linear`, otherwise | BC7 | box filter |
//!
//! A mip 0 whose size is not a multiple of 4 cannot be block-compressed (D3D12 rule) and is
//! stored as RGBA8 instead. Normal maps whose green points down are flipped to the engine's
//! green-up convention. Encoding is deterministic: the same image and settings give the same
//! bytes on every machine, which is what lets the DDC be shared.
//!
//! **Virtual textures** (`virtual_texture`, M5.1; layout in `fe_asset::texture`): every level
//! larger than one tile is cut into 128² tiles with a 4-texel border taken from the
//! neighbouring texels (wrapping at the texture's edges), each block-compressed on its own (in
//! parallel; the bytes do not depend on thread timing) and stored as a GDeflate stream in the
//! tile section. The levels that fit in one tile are encoded whole, as for a regular texture.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use fe_asset::Guid;
use fe_asset::manifest::AssetKind;
use fe_asset::texture::{
    self, PixelFormat, TILE_BORDER, TILE_SIZE, TILE_STRIDE, TextureAsset, VirtualTexture,
};
use image::{DynamicImage, ImageFormat};
use texture_compressor::{Effort, Format, ImageView, Settings};

use crate::CookError;
use crate::detmath::{linear_to_srgb8, srgb8_to_linear, srgb16_to_linear, unorm8};
use crate::hash::KeyBuilder;
use crate::imported::{
    self, ImageContainer, NormalGreen, TEXTURE_EXTENSION, TextureSettings, TextureSource,
    TextureUsage,
};
use crate::session::{CookContext, CookedAsset, Processor};

/// DDC bucket of cooked texture payloads.
const DDC_BUCKET: &str = "textures";
/// GDeflate level of virtual texture tiles (as virtual geometry pages).
const TILE_LEVEL: i32 = 9;
/// The BCn encoder and how it is built (part of every DDC key). Must change whenever the
/// encoder's output can (the workspace pins the crate version exactly).
pub const ENCODER: &str = "texture-compressor 0.2.4 scalar; bc7=quality bc4/bc5=balanced";

/// Intermediate texture (`.ftex`) → cooked texture (`.ctex`).
#[derive(Debug)]
pub struct TextureProcessor {
    /// `None`: the process-wide DDC ([`fe_ddc::Ddc::shared`]).
    ddc: Option<fe_ddc::Ddc>,
}

impl TextureProcessor {
    /// A processor using the shared DDC.
    pub const fn new() -> TextureProcessor {
        TextureProcessor { ddc: None }
    }

    /// A processor using its own DDC (tests, tools that must not touch the user's cache).
    pub fn with_ddc(ddc: fe_ddc::Ddc) -> TextureProcessor {
        TextureProcessor { ddc: Some(ddc) }
    }

    fn ddc(&self) -> &fe_ddc::Ddc {
        self.ddc.as_ref().unwrap_or_else(|| fe_ddc::Ddc::shared())
    }

    /// Hits and misses of the DDC this processor uses.
    pub fn ddc_stats(&self) -> fe_ddc::DdcStats {
        self.ddc().stats()
    }
}

impl Default for TextureProcessor {
    fn default() -> TextureProcessor {
        TextureProcessor::new()
    }
}

impl Processor for TextureProcessor {
    fn id(&self) -> &'static str {
        "fe.texture"
    }

    /// 3: the roughness companion of normal maps (M6.2).
    fn version(&self) -> u32 {
        3
    }

    fn format_version(&self) -> u32 {
        texture::COOKED_VERSION
    }

    fn source_extension(&self) -> &'static str {
        TEXTURE_EXTENSION
    }

    fn cooked_extension(&self) -> &'static str {
        texture::COOKED_EXTENSION
    }

    fn kind(&self) -> AssetKind {
        AssetKind::Texture
    }

    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
        fe_core::profile_scope!("cook texture", name);
        let display = ctx.display_path(&crate::source_path(name, TEXTURE_EXTENSION));
        let bytes = ctx.read_source(self, name)?;
        let text =
            String::from_utf8(bytes).map_err(|_| CookError::invalid(&display, "not UTF-8"))?;
        let source: TextureSource = imported::parse(&text, &display)?;
        source
            .validate()
            .map_err(|e| CookError::invalid(&display, e))?;
        let image = ctx.read_bulk(self, name, &source.bulk[0])?;

        let mut key = KeyBuilder::new("fe.texture.ddc");
        key.field("processor_version", &self.version().to_le_bytes())
            .field("format_version", &texture::COOKED_VERSION.to_le_bytes())
            .field("encoder", ENCODER.as_bytes())
            .field("image", source.bulk[0].hash.as_bytes())
            .field("container", source.image.container.extension().as_bytes())
            .field(
                "settings",
                &serde_json::to_vec(&source.settings).expect("settings serialize"),
            );
        let key = *key.finish().as_bytes();

        let ddc = self.ddc();
        let hit = ddc
            .get(DDC_BUCKET, &key)
            .and_then(|b| texture::decode(&b).ok());
        let (mut cooked, section) = match hit {
            Some(hit) => {
                fe_core::stat_add!("texture.ddc_hits", 1);
                let section = hit
                    .virtual_texture
                    .as_ref()
                    .and_then(|v| v.section.as_deref().map(<[u8]>::to_vec))
                    .unwrap_or_default();
                (hit, section)
            }
            // A miss, or an entry this build cannot read: process and (re)write it.
            None => {
                let (processed, section) =
                    process(&source, &image).map_err(|e| CookError::invalid(&display, e))?;
                fe_core::stat_add!("texture.encodes", 1);
                // A failed cache write only costs a re-encode next time.
                let _ = ddc.put(
                    DDC_BUCKET,
                    &key,
                    &texture::encode_with_tiles(&processed, &section),
                );
                (processed, section)
            }
        };
        cooked.guid = source.guid;
        cooked.name = source.name.clone();
        Ok(CookedAsset {
            guid: cooked.guid,
            bytes: texture::encode_with_tiles(&cooked, &section),
            derived: Vec::new(),
        })
    }
}

/// Encodes a texture generated by another processor (a material stack's bake, D-031) into the
/// bytes of a cooked texture file with `guid` and `name`, through the DDC: the key is the
/// plane's texels and the settings, so an unchanged bake is never encoded twice.
pub(crate) fn encode_generated(
    ddc: &fe_ddc::Ddc,
    plane: Plane,
    settings: TextureSettings,
    guid: Guid,
    name: &str,
) -> Result<Vec<u8>, String> {
    let mut key = KeyBuilder::new("fe.texture.generated.ddc");
    let texels: Vec<u8> = plane
        .texels
        .iter()
        .flat_map(|t| t.iter().flat_map(|v| v.to_le_bytes()))
        .collect();
    key.field("format_version", &texture::COOKED_VERSION.to_le_bytes())
        .field("encoder", ENCODER.as_bytes())
        .field("width", &plane.width.to_le_bytes())
        .field("height", &plane.height.to_le_bytes())
        .field("texels", &texels)
        .field(
            "settings",
            &serde_json::to_vec(&settings).expect("settings serialize"),
        );
    let key = *key.finish().as_bytes();
    let hit = ddc
        .get(DDC_BUCKET, &key)
        .and_then(|b| texture::decode(&b).ok());
    let (mut cooked, section) = match hit {
        Some(hit) => {
            fe_core::stat_add!("texture.ddc_hits", 1);
            let section = hit
                .virtual_texture
                .as_ref()
                .and_then(|v| v.section.as_deref().map(<[u8]>::to_vec))
                .unwrap_or_default();
            (hit, section)
        }
        None => {
            let (encoded, section) = encode_plane(plane, settings)?;
            fe_core::stat_add!("texture.encodes", 1);
            let _ = ddc.put(
                DDC_BUCKET,
                &key,
                &texture::encode_with_tiles(&encoded, &section),
            );
            (encoded, section)
        }
    };
    cooked.guid = guid;
    cooked.name = name.to_owned();
    Ok(texture::encode_with_tiles(&cooked, &section))
}

/// Cooks PNG `image` with `settings` into the bytes of a cooked texture file (a virtual
/// texture's tile section included), as the processor does without a project or the DDC
/// (GPU tests, tools). The guid and name are left empty.
pub fn cook_png(image: &[u8], settings: TextureSettings) -> Result<Vec<u8>, String> {
    use crate::bulk::BulkRef;
    use crate::imported::{ImageInfo, SCHEMA_VERSION, TEXTURE_FORMAT};
    let decoded = image::load_from_memory_with_format(image, ImageFormat::Png)
        .map_err(|e| format!("cannot decode the image: {e}"))?;
    let source = TextureSource {
        format: TEXTURE_FORMAT.into(),
        schema_version: SCHEMA_VERSION,
        guid: Guid::NIL,
        name: String::new(),
        image: ImageInfo {
            container: ImageContainer::Png,
            width: decoded.width(),
            height: decoded.height(),
            channels: 4,
            bits: 8,
        },
        settings,
        bulk: vec![BulkRef {
            file: String::new(),
            hash: crate::hash::ContentHash::of(image),
        }],
    };
    let (texture, section) = process(&source, image)?;
    Ok(texture::encode_with_tiles(&texture, &section))
}

/// An image in linear float RGBA (normal maps: unit XYZ in RGB, A = 1).
pub(crate) type Plane = fe_material::Image;

/// Decodes, builds the mip chain and encodes; the texture and its tile section (empty unless
/// virtual). The guid and name are left for the caller.
fn process(source: &TextureSource, bytes: &[u8]) -> Result<(TextureAsset, Vec<u8>), String> {
    encode_plane(decode_plane(source, bytes)?, source.settings)
}

/// Decodes a texture's image as its settings say: linear light, normal maps as unit vectors
/// with green up.
pub(crate) fn decode_plane(source: &TextureSource, bytes: &[u8]) -> Result<Plane, String> {
    let format = match source.image.container {
        ImageContainer::Png => ImageFormat::Png,
        ImageContainer::Jpeg => ImageFormat::Jpeg,
        ImageContainer::Tga => ImageFormat::Tga,
    };
    let image = {
        fe_core::profile_scope!("decode image");
        image::load_from_memory_with_format(bytes, format)
            .map_err(|e| format!("cannot decode the image: {e}"))?
    };
    if (image.width(), image.height()) != (source.image.width, source.image.height) {
        return Err(format!(
            "the image is {}x{}, the asset says {}x{} (reimport it)",
            image.width(),
            image.height(),
            source.image.width,
            source.image.height
        ));
    }
    Ok(to_plane(&image, source.settings))
}

/// Builds the mip chain of `plane` and encodes it (see [`process`]).
fn encode_plane(
    mut plane: Plane,
    settings: TextureSettings,
) -> Result<(TextureAsset, Vec<u8>), String> {
    let pixel_format = choose_format(&plane, settings);
    let (width, height) = (plane.width, plane.height);
    if settings.virtual_texture {
        if !texture::can_be_virtual(width, height) {
            return Err(format!(
                "a virtual texture must be square, a power of two and at least {} texels \
                 across, the image is {width}x{height}",
                texture::MIN_VIRTUAL_SIZE
            ));
        }
        if !settings.mips {
            return Err("a virtual texture needs mips".into());
        }
    }
    let levels = if settings.mips {
        texture::full_mip_count(plane.width, plane.height)
    } else {
        1
    };
    let tail = if settings.virtual_texture {
        texture::tail_level(width)
    } else {
        0
    };
    let mut mips = Vec::with_capacity(levels as usize);
    let mut tiles: Vec<Vec<u8>> = Vec::new();
    // Normal maps (regular, with mips): the mean of level 0's unit normals under each texel,
    // not renormalized, whose length measures their spread (the roughness companion).
    let companion =
        settings.usage == TextureUsage::Normal && !settings.virtual_texture && levels > 1;
    let mut mean = companion.then(|| plane.clone());
    let mut companion_mips = Vec::new();
    for level in 0..levels {
        fe_core::profile_scope!("encode mip");
        if level > 0 {
            plane = downsample(&plane, settings.usage == TextureUsage::Normal);
            if let Some(m) = &mut mean {
                *m = downsample(m, false);
                companion_mips.push(spread_roughness(m));
            }
        }
        if level < tail {
            tiles.extend(encode_tiles(&plane, pixel_format, settings)?);
        } else {
            mips.push(encode_level(&plane, pixel_format, settings)?);
        }
    }
    let mut cooked = TextureAsset {
        guid: Guid::NIL,
        name: String::new(),
        format: pixel_format,
        width,
        height,
        mips,
        virtual_texture: None,
        roughness: None,
    };
    if let Some(first) = companion_mips.first() {
        let linear = TextureSettings::for_usage(TextureUsage::Linear);
        let format = if first.width.is_multiple_of(4) && first.height.is_multiple_of(4) {
            PixelFormat::Bc4
        } else {
            PixelFormat::Rgba8
        };
        cooked.roughness = Some(fe_asset::texture::RoughnessCompanion {
            format,
            width: first.width,
            height: first.height,
            mips: companion_mips
                .iter()
                .map(|p| encode_level(p, format, linear))
                .collect::<Result<_, _>>()?,
        });
    }
    let mut section = Vec::new();
    if settings.virtual_texture {
        fe_core::profile_scope!("compress tiles");
        let (streams, bytes) =
            fe_asset::stream::build_section(tiles.iter().map(Vec::as_slice), |tile| {
                fe_io::gdeflate::compress(tile, TILE_LEVEL)
            })?;
        cooked.virtual_texture = Some(VirtualTexture {
            tail_level: tail,
            tiles: streams,
            tile_section: bytes.len() as u64,
            section: None,
        });
        section = bytes;
    }
    cooked.validate()?;
    Ok((cooked, section))
}

/// The stored tile (`tx`, `ty`) of `level`: [`TILE_STRIDE`]² texels starting [`TILE_BORDER`]
/// texels above and left of the tile, wrapping around the level's edges.
fn tile_plane(level: &Plane, tx: u32, ty: u32) -> Plane {
    let (w, h) = (level.width as i64, level.height as i64);
    let x0 = i64::from(tx * TILE_SIZE) - i64::from(TILE_BORDER);
    let y0 = i64::from(ty * TILE_SIZE) - i64::from(TILE_BORDER);
    let mut texels = Vec::with_capacity((TILE_STRIDE * TILE_STRIDE) as usize);
    for y in 0..i64::from(TILE_STRIDE) {
        let sy = (y0 + y).rem_euclid(h);
        for x in 0..i64::from(TILE_STRIDE) {
            let sx = (x0 + x).rem_euclid(w);
            texels.push(level.texels[(sy * w + sx) as usize]);
        }
    }
    Plane {
        width: TILE_STRIDE,
        height: TILE_STRIDE,
        texels,
    }
}

/// One tile's block-compressed bytes, or why encoding failed.
type EncodedTile = Result<Vec<u8>, String>;

/// Every tile of a tiled level, row by row, each encoded on its own, on all cores (the result
/// is in tile order whatever the thread timing).
fn encode_tiles(
    level: &Plane,
    format: PixelFormat,
    settings: TextureSettings,
) -> Result<Vec<Vec<u8>>, String> {
    let across = level.width / TILE_SIZE;
    let count = (across * (level.height / TILE_SIZE)) as usize;
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<EncodedTile>>> = (0..count).map(|_| Mutex::new(None)).collect();
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(count.max(1));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= count {
                        break;
                    }
                    let (tx, ty) = (i as u32 % across, i as u32 / across);
                    let encoded = encode_level(&tile_plane(level, tx, ty), format, settings);
                    *results[i]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(encoded);
                }
            });
        }
    });
    results
        .into_iter()
        .map(|r| {
            r.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .expect("every tile encoded")
        })
        .collect()
}

/// The image as linear floats. Color is decoded from sRGB when `srgb` is set; normals are
/// expanded to unit vectors with green pointing up.
fn to_plane(image: &DynamicImage, settings: TextureSettings) -> Plane {
    let (width, height) = (image.width(), image.height());
    let srgb = settings.srgb;
    let sixteen = matches!(
        image,
        DynamicImage::ImageLuma16(_)
            | DynamicImage::ImageLumaA16(_)
            | DynamicImage::ImageRgb16(_)
            | DynamicImage::ImageRgba16(_)
    );
    let has_blue = image.color().channel_count() >= 3;
    let mut texels: Vec<[f32; 4]> = if sixteen {
        image
            .to_rgba16()
            .pixels()
            .map(|p| {
                let c = |v: u16| {
                    if srgb {
                        srgb16_to_linear(v)
                    } else {
                        f32::from(v) / 65535.0
                    }
                };
                [c(p[0]), c(p[1]), c(p[2]), f32::from(p[3]) / 65535.0]
            })
            .collect()
    } else {
        image
            .to_rgba8()
            .pixels()
            .map(|p| {
                let c = |v: u8| {
                    if srgb {
                        srgb8_to_linear(v)
                    } else {
                        f32::from(v) / 255.0
                    }
                };
                [c(p[0]), c(p[1]), c(p[2]), f32::from(p[3]) / 255.0]
            })
            .collect()
    };
    if settings.usage == TextureUsage::Normal {
        let flip = settings.normal_green == Some(NormalGreen::Down);
        for t in &mut texels {
            let x = t[0] * 2.0 - 1.0;
            let mut y = t[1] * 2.0 - 1.0;
            if flip {
                y = -y;
            }
            let z = if has_blue {
                t[2] * 2.0 - 1.0
            } else {
                (1.0 - x * x - y * y).max(0.0).sqrt()
            };
            let n = normalize([x, y, z]);
            *t = [n[0], n[1], n[2], 1.0];
        }
    }
    Plane {
        width,
        height,
        texels,
    }
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-12 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn choose_format(plane: &Plane, settings: TextureSettings) -> PixelFormat {
    if !plane.width.is_multiple_of(4) || !plane.height.is_multiple_of(4) {
        return if settings.srgb {
            PixelFormat::Rgba8Srgb
        } else {
            PixelFormat::Rgba8
        };
    }
    match settings.usage {
        TextureUsage::Color if settings.srgb => PixelFormat::Bc7Srgb,
        TextureUsage::Color => PixelFormat::Bc7,
        TextureUsage::Normal => PixelFormat::Bc5,
        TextureUsage::Linear => {
            // No linear slot reads alpha (single-channel slots read R, metallic-roughness
            // reads G and B), so alpha does not stop a gray image from being one channel.
            let gray = plane.texels.iter().all(|t| t[0] == t[1] && t[1] == t[2]);
            if gray {
                PixelFormat::Bc4
            } else {
                PixelFormat::Bc7
            }
        }
    }
}

/// The next mip: a 2×2 box filter (the last row or column of an odd size is dropped, as in
/// D3D's mip sizing). Normals are averaged as vectors and renormalized.
fn downsample(src: &Plane, normals: bool) -> Plane {
    let width = (src.width / 2).max(1);
    let height = (src.height / 2).max(1);
    let mut texels = Vec::with_capacity(width as usize * height as usize);
    let at = |x: u32, y: u32| {
        src.texels[(y.min(src.height - 1) * src.width + x.min(src.width - 1)) as usize]
    };
    for y in 0..height {
        for x in 0..width {
            let (x0, y0) = (x * 2, y * 2);
            let samples = [
                at(x0, y0),
                at(x0 + 1, y0),
                at(x0, y0 + 1),
                at(x0 + 1, y0 + 1),
            ];
            let mut sum = [0.0f32; 4];
            for s in samples {
                for c in 0..4 {
                    sum[c] += s[c];
                }
            }
            let mut texel = sum.map(|v| v * 0.25);
            if normals {
                let n = normalize([texel[0], texel[1], texel[2]]);
                texel = [n[0], n[1], n[2], 1.0];
            }
            texels.push(texel);
        }
    }
    Plane {
        width,
        height,
        texels,
    }
}

/// A roughness companion level from mean normals: `(Δα²)^¼` in every channel (see
/// [`fe_asset::texture::RoughnessCompanion`]).
fn spread_roughness(mean: &Plane) -> Plane {
    let texels = mean
        .texels
        .iter()
        .map(|t| {
            let r = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
            let v = fe_asset::texture::spread_alpha2(r).sqrt().sqrt();
            [v, v, v, 1.0]
        })
        .collect();
    Plane {
        width: mean.width,
        height: mean.height,
        texels,
    }
}

/// Quantizes one level to 8 bits per channel and encodes it in `format`.
fn encode_level(
    plane: &Plane,
    format: PixelFormat,
    settings: TextureSettings,
) -> Result<Vec<u8>, String> {
    let normal = settings.usage == TextureUsage::Normal;
    let rgba: Vec<u8> = plane
        .texels
        .iter()
        .flat_map(|t| {
            let [r, g, b] = if normal {
                [0, 1, 2].map(|c| unorm8(t[c] * 0.5 + 0.5))
            } else if settings.srgb {
                [0, 1, 2].map(|c| linear_to_srgb8(t[c]))
            } else {
                [0, 1, 2].map(|c| unorm8(t[c]))
            };
            [r, g, b, unorm8(t[3])]
        })
        .collect();
    let (w, h) = (plane.width, plane.height);
    let encode = |view: Result<ImageView<'_>, texture_compressor::Error>, settings: Settings| {
        view.and_then(|v| texture_compressor::encode(v, &settings))
            .map_err(|e| format!("block compression failed: {e:?}"))
    };
    match format {
        PixelFormat::Rgba8 | PixelFormat::Rgba8Srgb => Ok(rgba),
        PixelFormat::Bc7 | PixelFormat::Bc7Srgb => encode(
            ImageView::rgba8(&rgba, w, h, w as usize * 4),
            Settings::new(Format::Bc7, Effort::Quality),
        ),
        PixelFormat::Bc5 => {
            let rg: Vec<u8> = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1]])
                .collect();
            encode(
                ImageView::rg8(&rg, w, h, w as usize * 2),
                Settings::new(Format::Bc5, Effort::Balanced),
            )
        }
        PixelFormat::Bc4 => {
            let r: Vec<u8> = rgba.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
            encode(
                ImageView::r8(&r, w, h, w as usize),
                Settings::new(Format::Bc4, Effort::Balanced),
            )
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A cooked 256² virtual texture (BC7, 4 tiles) and its tiles' uncompressed bytes.
    pub(crate) fn streamed_texture() -> (Vec<u8>, Vec<Vec<u8>>) {
        let settings = TextureSettings {
            virtual_texture: true,
            ..TextureSettings::for_usage(TextureUsage::Linear)
        };
        let (texture, section) =
            process(&source(256, 256, settings), &png(256, 256, pattern)).expect("process");
        let vt = texture.virtual_texture.as_ref().expect("virtual");
        let tiles = vt
            .tiles
            .iter()
            .map(|t| {
                let start = t.offset as usize;
                fe_io::gdeflate::decompress(
                    &section[start..start + t.stored as usize],
                    t.size as usize,
                )
                .expect("tile")
            })
            .collect();
        (texture::encode_with_tiles(&texture, &section), tiles)
    }

    fn plane(width: u32, height: u32, f: impl Fn(u32, u32) -> [f32; 4]) -> Plane {
        let texels = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| f(x, y))
            .collect();
        Plane {
            width,
            height,
            texels,
        }
    }

    /// Decodes BC4 blocks (tests): one byte per texel.
    fn decode_bc4(data: &[u8], width: u32, height: u32) -> Vec<u8> {
        let mut out = vec![0u8; (width * height) as usize];
        for (b, block) in data.chunks(8).enumerate() {
            let (bx, by) = (b as u32 % (width / 4), b as u32 / (width / 4));
            let (e0, e1) = (f32::from(block[0]), f32::from(block[1]));
            let palette: Vec<f32> = (0..8)
                .map(|i| match i {
                    0 => e0,
                    1 => e1,
                    _ if e0 > e1 => (e0 * (8 - i) as f32 + e1 * (i - 1) as f32) / 7.0,
                    6 => 0.0,
                    7 => 255.0,
                    _ => (e0 * (6 - i) as f32 + e1 * (i - 1) as f32) / 5.0,
                })
                .collect();
            let bits = block[2..8]
                .iter()
                .enumerate()
                .fold(0u64, |acc, (k, v)| acc | (u64::from(*v) << (8 * k)));
            for t in 0..16u32 {
                let index = ((bits >> (3 * t)) & 7) as usize;
                let (x, y) = (bx * 4 + t % 4, by * 4 + t / 4);
                out[(y * width + x) as usize] = palette[index].round() as u8;
            }
        }
        out
    }

    #[test]
    fn normal_maps_carry_the_roughness_of_their_spread() {
        let normal = TextureSettings::for_usage(TextureUsage::Normal);
        // Flat: no companion roughness anywhere.
        let flat = png(32, 32, |_, _| [128, 128, 255, 255]);
        let (texture, _) = process(&source(32, 32, normal), &flat).expect("flat");
        let c = texture.roughness.as_ref().expect("companion");
        assert_eq!((c.format, c.width, c.height), (PixelFormat::Bc4, 16, 16));
        assert_eq!(c.mips.len(), texture.mips.len() - 1);
        assert!(decode_bc4(&c.mips[0], 16, 16).iter().all(|v| *v == 0));
        // Columns tilted ±45° about Y: level 1 averages two directions (r = cos 45°).
        let tilted = png(32, 32, |x, _| {
            let s = std::f32::consts::FRAC_1_SQRT_2;
            let nx = if x % 2 == 0 { s } else { -s };
            [unorm8(nx * 0.5 + 0.5), 128, unorm8(s * 0.5 + 0.5), 255]
        });
        let (texture, _) = process(&source(32, 32, normal), &tilted).expect("tilted");
        let c = texture.roughness.as_ref().expect("companion");
        let level1 = decode_bc4(&c.mips[0], 16, 16);
        let expected = fe_asset::texture::spread_alpha2(std::f32::consts::FRAC_1_SQRT_2)
            .sqrt()
            .sqrt();
        // 8-bit quantization of both the normals and the companion.
        for v in level1 {
            assert!(
                (f32::from(v) / 255.0 - expected).abs() < 0.02,
                "{v} vs {expected}"
            );
        }
        // Color and linear textures have none; neither do textures without mips.
        let (color, _) = process(
            &source(32, 32, TextureSettings::for_usage(TextureUsage::Color)),
            &flat,
        )
        .expect("color");
        assert!(color.roughness.is_none());
        let no_mips = TextureSettings {
            mips: false,
            ..normal
        };
        let (single, _) = process(&source(32, 32, no_mips), &flat).expect("single");
        assert!(single.roughness.is_none());
        texture.validate().expect("valid");
    }

    #[test]
    fn downsampling_averages_in_linear_light_and_renormalizes_normals() {
        // A black/white checkerboard averages to linear 0.5, i.e. sRGB code 188, not 128.
        let checker = plane(4, 4, |x, y| {
            let v = ((x + y) % 2) as f32;
            [v, v, v, 1.0]
        });
        let mip = downsample(&checker, false);
        assert_eq!((mip.width, mip.height), (2, 2));
        assert!(mip.texels.iter().all(|t| t[0] == 0.5 && t[3] == 1.0));
        assert_eq!(linear_to_srgb8(mip.texels[0][0]), 188);
        // Normals tilted ±X average to +Z, unit length.
        let tilted = plane(2, 2, |x, _| {
            let s = std::f32::consts::FRAC_1_SQRT_2;
            [if x == 0 { s } else { -s }, 0.0, s, 1.0]
        });
        let n = downsample(&tilted, true).texels[0];
        assert!(n[0].abs() < 1e-6 && (n[2] - 1.0).abs() < 1e-6);
        // Odd sizes: floor, never below 1.
        let odd = downsample(&plane(5, 1, |_, _| [1.0; 4]), false);
        assert_eq!((odd.width, odd.height), (2, 1));
    }

    /// A texture source for `image` (PNG bytes) with `settings`.
    fn source(width: u32, height: u32, settings: TextureSettings) -> TextureSource {
        use crate::bulk::BulkRef;
        use crate::imported::{ImageInfo, SCHEMA_VERSION, TEXTURE_FORMAT};
        TextureSource {
            format: TEXTURE_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(5),
            name: "t".into(),
            image: ImageInfo {
                container: ImageContainer::Png,
                width,
                height,
                channels: 4,
                bits: 8,
            },
            settings,
            bulk: vec![BulkRef {
                file: "t.ftex.png".into(),
                hash: crate::hash::ContentHash::of(b""),
            }],
        }
    }

    fn png(width: u32, height: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let image = image::RgbaImage::from_fn(width, height, |x, y| image::Rgba(f(x, y)));
        let mut bytes = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("png");
        bytes
    }

    /// Smooth color with some detail: a realistic encode, not a worst case.
    fn pattern(x: u32, y: u32) -> [u8; 4] {
        let (fx, fy) = (x as f32, y as f32);
        let r = 128.0 + 100.0 * (fx * 0.031).sin() * (fy * 0.017).cos();
        let g = 128.0 + 90.0 * ((fx + fy) * 0.023).sin();
        let b = 128.0 + 60.0 * (fy * 0.05).sin();
        [r as u8, g as u8, b as u8, 255]
    }

    fn virtual_settings(usage: TextureUsage) -> TextureSettings {
        TextureSettings {
            virtual_texture: true,
            ..TextureSettings::for_usage(usage)
        }
    }

    #[test]
    fn tile_borders_repeat_their_neighbours_and_wrap_at_the_edges() {
        // Every texel distinct: its coordinates.
        let level = plane(512, 256, |x, y| [x as f32, y as f32, 0.0, 1.0]);
        let b = TILE_BORDER as usize;
        let s = TILE_STRIDE as usize;
        let at = |p: &Plane, x: usize, y: usize| p.texels[y * p.width as usize + x];
        let t00 = tile_plane(&level, 0, 0);
        let t10 = tile_plane(&level, 1, 0);
        let t01 = tile_plane(&level, 0, 1);
        assert_eq!(t00.texels.len(), s * s);
        for y in 0..s {
            for k in 0..2 * b {
                // The last 2B columns of tile (0, 0) are the first 2B of tile (1, 0): both
                // borders hold the neighbour's interior texels.
                assert_eq!(at(&t00, s - 2 * b + k, y), at(&t10, k, y));
            }
        }
        for x in 0..s {
            for k in 0..2 * b {
                assert_eq!(at(&t00, x, s - 2 * b + k), at(&t01, x, k));
            }
        }
        // The interior starts at the tile's corner; the left and top borders wrap around.
        assert_eq!(at(&t00, b, b), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(at(&t00, 0, b), [508.0, 0.0, 0.0, 1.0]);
        assert_eq!(at(&t00, b, 0), [0.0, 252.0, 0.0, 1.0]);
        let last = tile_plane(&level, 3, 1);
        assert_eq!(
            at(&last, s - 1, s - 1),
            [3.0, 3.0, 0.0, 1.0],
            "wraps right and down"
        );
    }

    #[test]
    fn virtual_textures_tile_the_large_levels_and_keep_the_tail() {
        let image = png(512, 512, pattern);
        let (texture, section) = process(
            &source(512, 512, virtual_settings(TextureUsage::Color)),
            &image,
        )
        .expect("process");
        assert_eq!(texture.format, PixelFormat::Bc7Srgb);
        let vt = texture.virtual_texture.as_ref().expect("virtual");
        assert_eq!(vt.tail_level, 2);
        // Levels 0 (4 x 4 tiles) and 1 (2 x 2) are tiled; 128 down to 1 are the tail.
        assert_eq!(vt.tiles.len(), 16 + 4);
        assert_eq!(texture.mips.len(), 8);
        assert_eq!(
            texture.mips[0].len(),
            PixelFormat::Bc7Srgb.image_size(128, 128)
        );
        assert_eq!(vt.tile_section, section.len() as u64);
        assert!(
            vt.tiles
                .iter()
                .all(|t| t.size as usize == texture.tile_bytes())
        );
        // The tail equals the same levels of the texture cooked regular.
        let (regular, none) = process(
            &source(512, 512, TextureSettings::for_usage(TextureUsage::Color)),
            &image,
        )
        .expect("regular");
        assert!(none.is_empty() && regular.virtual_texture.is_none());
        assert_eq!(texture.mips[..], regular.mips[2..]);
        // Deterministic, tile section included.
        let again = process(
            &source(512, 512, virtual_settings(TextureUsage::Color)),
            &image,
        )
        .expect("again");
        assert_eq!(again.1, section);
        // Sizes a virtual texture cannot have are refused.
        let wide = png(512, 256, pattern);
        let err = process(
            &source(512, 256, virtual_settings(TextureUsage::Color)),
            &wide,
        )
        .expect_err("not square");
        assert!(err.contains("square"), "{err}");
    }

    #[test]
    fn tiles_decode_close_to_their_source_texels() {
        // One tile of level 0 of a BC7 sRGB and a BC5 normal texture, decoded and compared
        // with the texels it was encoded from (border included).
        let level = plane(256, 256, |x, y| {
            let p = pattern(x, y);
            [0, 1, 2, 3].map(|c| srgb8_to_linear(p[c]))
        });
        let tile = tile_plane(&level, 1, 0);
        let color = TextureSettings::for_usage(TextureUsage::Color);
        let bc7 = encode_level(&tile, PixelFormat::Bc7Srgb, color).expect("encode");
        let s = TILE_STRIDE as usize;
        let mut decoded = vec![0u8; s * s * 4];
        for (i, block) in bc7.as_chunks::<16>().0.iter().enumerate() {
            let (bx, by) = (i % (s / 4), i / (s / 4));
            let at = (by * 4 * s + bx * 4) * 4;
            bcdec_rs::bc7(block, &mut decoded[at..], s * 4);
        }
        let mut worst = 0i32;
        let mut sum = 0f64;
        for (t, d) in tile.texels.iter().zip(decoded.as_chunks::<4>().0) {
            for c in 0..3 {
                let e = (i32::from(linear_to_srgb8(t[c])) - i32::from(d[c])).abs();
                worst = worst.max(e);
                sum += f64::from(e * e);
            }
        }
        let rmse = (sum / (s * s * 3) as f64).sqrt();
        assert!(
            rmse < 1.5 && worst <= 12,
            "BC7 tile: RMSE {rmse:.3}, worst {worst}"
        );
    }

    #[test]
    fn format_follows_usage_size_and_content() {
        let gray = plane(8, 8, |x, _| {
            let v = x as f32 / 8.0;
            [v, v, v, 1.0]
        });
        let colorful = plane(8, 8, |x, _| [x as f32 / 8.0, 0.0, 1.0, 1.0]);
        let gray_with_alpha = plane(8, 8, |x, _| [0.5, 0.5, 0.5, x as f32 / 8.0]);
        let linear = TextureSettings::for_usage(TextureUsage::Linear);
        assert_eq!(choose_format(&gray, linear), PixelFormat::Bc4);
        assert_eq!(choose_format(&gray_with_alpha, linear), PixelFormat::Bc4);
        assert_eq!(choose_format(&colorful, linear), PixelFormat::Bc7);
        let color = TextureSettings::for_usage(TextureUsage::Color);
        assert_eq!(choose_format(&colorful, color), PixelFormat::Bc7Srgb);
        let normal = TextureSettings::for_usage(TextureUsage::Normal);
        assert_eq!(choose_format(&gray, normal), PixelFormat::Bc5);
        let odd = plane(6, 8, |_, _| [1.0; 4]);
        assert_eq!(choose_format(&odd, color), PixelFormat::Rgba8Srgb);
        assert_eq!(choose_format(&odd, normal), PixelFormat::Rgba8);
    }
}
