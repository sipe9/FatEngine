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

use fe_asset::Guid;
use fe_asset::manifest::AssetKind;
use fe_asset::texture::{self, PixelFormat, TextureAsset};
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

    fn version(&self) -> u32 {
        1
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
        let mut cooked = match ddc.get(DDC_BUCKET, &key).map(|b| texture::decode(&b)) {
            Some(Ok(hit)) => {
                fe_core::stat_add!("texture.ddc_hits", 1);
                hit
            }
            // A miss, or an entry this build cannot read: process and (re)write it.
            Some(Err(_)) | None => {
                let processed =
                    process(&source, &image).map_err(|e| CookError::invalid(&display, e))?;
                fe_core::stat_add!("texture.encodes", 1);
                // A failed cache write only costs a re-encode next time.
                let _ = ddc.put(DDC_BUCKET, &key, &texture::encode(&processed));
                processed
            }
        };
        cooked.guid = source.guid;
        cooked.name = source.name.clone();
        Ok(CookedAsset {
            guid: cooked.guid,
            bytes: texture::encode(&cooked),
        })
    }
}

/// An image in linear float RGBA (normal maps: unit XYZ in RGB, A = 1).
#[derive(Debug, Clone)]
struct Plane {
    width: u32,
    height: u32,
    texels: Vec<[f32; 4]>,
}

/// Decodes, builds the mip chain and encodes. The guid and name are left for the caller.
fn process(source: &TextureSource, bytes: &[u8]) -> Result<TextureAsset, String> {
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
    let settings = source.settings;
    let mut plane = to_plane(&image, settings);
    let pixel_format = choose_format(&plane, settings);
    let levels = if settings.mips {
        texture::full_mip_count(plane.width, plane.height)
    } else {
        1
    };
    let mut mips = Vec::with_capacity(levels as usize);
    for level in 0..levels {
        fe_core::profile_scope!("encode mip");
        if level > 0 {
            plane = downsample(&plane, settings.usage == TextureUsage::Normal);
        }
        mips.push(encode_level(&plane, pixel_format, settings)?);
    }
    let cooked = TextureAsset {
        guid: Guid::NIL,
        name: String::new(),
        format: pixel_format,
        width: source.image.width,
        height: source.image.height,
        mips,
    };
    cooked.validate()?;
    Ok(cooked)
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
mod tests {
    use super::*;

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
