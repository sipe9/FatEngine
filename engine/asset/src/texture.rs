//! Runtime texture (cooked form): GPU-ready pixel data, block-compressed where possible
//! (D-026), with the full mip chain. The renderer uploads mips as they are; nothing is decoded
//! or converted at load time.
//!
//! **Virtual textures** (M5, virtual-texturing.md) are cut into tiles of [`TILE_SIZE`]² texels
//! plus a [`TILE_BORDER`]-texel border on every side ([`TILE_STRIDE`]² stored), so filtering at
//! a tile's edge reads the right neighbours; the border wraps around the texture's edges
//! (materials repeat their textures). Each tile is block-compressed on its own and stored as a
//! GDeflate stream in a *tile section* after the payload ([`crate::stream`]), levels from mip 0
//! up, each level's tiles row by row. The levels that fit in one tile (the *mip tail*, from
//! [`VirtualTexture::tail_level`]) stay in [`TextureAsset::mips`]: always resident, so there is
//! always something to sample.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::Guid;
use crate::cooked::{self, CookedError, Magic};
use crate::stream::{self, StreamedPage};

/// Cooked texture file extension.
pub const COOKED_EXTENSION: &str = "ctex";
/// Cooked texture magic.
pub const MAGIC: Magic = *b"FETEX\0\0\0";
/// Cooked format version. Bump on any change to [`TextureAsset`]'s layout.
/// 2: optional virtual texture tiles in a tile section (M5.1).
pub const COOKED_VERSION: u32 = 3;

/// Texels across a virtual texture tile, without its border.
pub const TILE_SIZE: u32 = 128;
/// Border texels on each side of a tile.
pub const TILE_BORDER: u32 = 4;
/// Texels across a stored tile (with its borders).
pub const TILE_STRIDE: u32 = TILE_SIZE + 2 * TILE_BORDER;
/// Smallest virtual texture (its mip 0 spans 2 × 2 tiles).
pub const MIN_VIRTUAL_SIZE: u32 = 2 * TILE_SIZE;

/// Pixel format of every mip (DXGI names in the docs; the RHI maps them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelFormat {
    /// `R8G8B8A8_UNORM`: uncompressed fallback (sizes that are not a multiple of 4).
    Rgba8,
    /// `R8G8B8A8_UNORM_SRGB`.
    Rgba8Srgb,
    /// `BC4_UNORM`: one channel (masks, roughness, occlusion, height).
    Bc4,
    /// `BC5_UNORM`: two channels (tangent-space normal X and Y; Z is reconstructed).
    Bc5,
    /// `BC7_UNORM`: linear RGBA.
    Bc7,
    /// `BC7_UNORM_SRGB`: sRGB color with linear alpha.
    Bc7Srgb,
}

impl PixelFormat {
    /// Whether the format is block-compressed (4×4 texel blocks).
    pub const fn is_block_compressed(self) -> bool {
        !matches!(self, PixelFormat::Rgba8 | PixelFormat::Rgba8Srgb)
    }

    /// Whether sampling converts from sRGB to linear.
    pub const fn is_srgb(self) -> bool {
        matches!(self, PixelFormat::Rgba8Srgb | PixelFormat::Bc7Srgb)
    }

    /// Bytes per 4×4 block (block-compressed) or per texel (uncompressed).
    pub const fn bytes_per_element(self) -> usize {
        match self {
            PixelFormat::Bc4 => 8,
            PixelFormat::Bc5 | PixelFormat::Bc7 | PixelFormat::Bc7Srgb => 16,
            PixelFormat::Rgba8 | PixelFormat::Rgba8Srgb => 4,
        }
    }

    /// Bytes of one row of elements (a row of blocks, or of texels) at `width`.
    pub const fn row_pitch(self, width: u32) -> usize {
        let elements = if self.is_block_compressed() {
            width.div_ceil(4)
        } else {
            width
        };
        elements as usize * self.bytes_per_element()
    }

    /// Bytes of a `width` × `height` image (partial blocks round up).
    pub const fn image_size(self, width: u32, height: u32) -> usize {
        let rows = if self.is_block_compressed() {
            height.div_ceil(4)
        } else {
            height
        };
        self.row_pitch(width) * rows as usize
    }
}

/// Size of mip `level` of a `width` × `height` texture (never below 1).
pub const fn mip_extent(width: u32, height: u32, level: u32) -> (u32, u32) {
    let w = width >> level;
    let h = height >> level;
    (if w == 0 { 1 } else { w }, if h == 0 { 1 } else { h })
}

/// Number of mips of a full chain down to 1×1.
pub const fn full_mip_count(width: u32, height: u32) -> u32 {
    let largest = if width > height { width } else { height };
    u32::BITS - largest.leading_zeros()
}

/// A cooked 2D texture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureAsset {
    pub guid: Guid,
    pub name: String,
    pub format: PixelFormat,
    /// Size of mip 0 in texels.
    pub width: u32,
    pub height: u32,
    /// Mip 0 first; each tightly packed in rows of blocks (or texels), top row first. For a
    /// virtual texture only the mip tail: levels [`VirtualTexture::tail_level`] and up.
    pub mips: Vec<Vec<u8>>,
    /// Tiles of a virtual texture (`None`: a regular texture).
    pub virtual_texture: Option<VirtualTexture>,
    /// A normal map's roughness companion (M6.2; `None` for other textures, virtual ones and
    /// those without mips).
    pub roughness: Option<RoughnessCompanion>,
}

/// The roughness a normal map's mips add (cook-time specular antialiasing, M6.2;
/// lighting-and-shadows.md): averaging normals into a mip loses how spread out they were, so
/// each companion texel stores the GGX roughness that spread is worth. It starts at the normal
/// map's level 1 (level 0 has no spread: one normal per texel), so it is half the normal map's
/// size and sampling it with the normal map's coordinates and gradients picks the matching
/// level.
///
/// A texel holds `(Δα²)^¼` (8 bits keep small values): `Δα² = ROUGHNESS_FROM_SPREAD / κ`, with
/// κ the von Mises–Fisher concentration of the normals under the texel, estimated from their
/// mean's length `r` as `(3r − r³) / (1 − r²)` (Banerjee et al. 2005).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoughnessCompanion {
    /// [`PixelFormat::Bc4`], or [`PixelFormat::Rgba8`] (value in R) when the size is not a
    /// multiple of 4.
    pub format: PixelFormat,
    /// Size of its first level (the normal map's level 1).
    pub width: u32,
    pub height: u32,
    pub mips: Vec<Vec<u8>>,
}

/// `Δα² = ROUGHNESS_FROM_SPREAD / κ`. Matching the lobe shape alone (the average GGX
/// distribution over vMF-spread normals against one GGX lobe) gives 2 to 2.9, but that ignores
/// masking, which grows with α and dims a widened lobe at grazing views. Against a
/// supersampled reference of a glossy bumpy plane at a grazing view
/// (`tools/gpu_tests/tests/lighting.rs`) the per-pixel error is lowest at 0.5 (0.52 of the
/// reference, against 0.59 at 0.3, 0.61 at 1.0, 0.82 at 2.5 and 2.34 without the companion).
pub const ROUGHNESS_FROM_SPREAD: f32 = 0.5;

/// The GGX `α²` the spread of unit normals whose mean has length `r` adds (0 for `r` = 1).
pub fn spread_alpha2(r: f32) -> f32 {
    let r = r.clamp(0.0, 1.0);
    if r >= 1.0 - 1e-6 {
        return 0.0;
    }
    let kappa = (3.0 * r - r * r * r) / (1.0 - r * r);
    if kappa <= 0.0 {
        return 1.0;
    }
    (ROUGHNESS_FROM_SPREAD / kappa).min(1.0)
}

/// The tiled levels of a virtual texture (see the module docs). Virtual textures are square,
/// a power of two and at least [`MIN_VIRTUAL_SIZE`] texels across (v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualTexture {
    /// The first level in [`TextureAsset::mips`]: the largest that fits in one tile.
    pub tail_level: u32,
    /// Every tile of levels `0..tail_level` in the tile section, in [`tile_index`] order.
    pub tiles: Vec<StreamedPage>,
    /// Length of the tile section at the end of the cooked file.
    pub tile_section: u64,
    /// The tile section's bytes, when the cooked file was decoded from memory (not
    /// serialized; see [`decode`]).
    #[serde(skip)]
    pub section: Option<Arc<[u8]>>,
}

/// The mip tail's first level of a virtual texture `size` texels across.
pub const fn tail_level(size: u32) -> u32 {
    let mut level = 0;
    while (size >> level) > TILE_SIZE {
        level += 1;
    }
    level
}

/// Tiles across level `level` of a virtual texture `size` texels across.
pub const fn tiles_across(size: u32, level: u32) -> u32 {
    let n = (size >> level) / TILE_SIZE;
    if n == 0 { 1 } else { n }
}

/// Index of tile (`x`, `y`) of level `level` among a virtual texture's tiles.
pub fn tile_index(size: u32, level: u32, x: u32, y: u32) -> usize {
    let before: u32 = (0..level).map(|l| tiles_across(size, l).pow(2)).sum();
    (before + y * tiles_across(size, level) + x) as usize
}

/// Tiles of every tiled level of a virtual texture `size` texels across.
pub fn tile_count(size: u32) -> usize {
    (0..tail_level(size))
        .map(|l| tiles_across(size, l).pow(2) as usize)
        .sum()
}

/// Whether a texture of this size can be virtual (v1: square powers of two, two tiles or more).
pub fn can_be_virtual(width: u32, height: u32) -> bool {
    width == height && width.is_power_of_two() && width >= MIN_VIRTUAL_SIZE
}

impl TextureAsset {
    /// Checks that the mip chain is consistent with the format and size.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(vt) = &self.virtual_texture {
            return self.validate_virtual(vt);
        }
        if self.width == 0 || self.height == 0 {
            return Err("texture has no texels".into());
        }
        if self.format.is_block_compressed()
            && (!self.width.is_multiple_of(4) || !self.height.is_multiple_of(4))
        {
            return Err(format!(
                "{:?} needs a mip 0 size that is a multiple of 4, is {}x{}",
                self.format, self.width, self.height
            ));
        }
        let full = full_mip_count(self.width, self.height) as usize;
        if self.mips.is_empty() || self.mips.len() > full {
            return Err(format!(
                "{} mips for a {}x{} texture (1 to {full})",
                self.mips.len(),
                self.width,
                self.height
            ));
        }
        for (level, mip) in self.mips.iter().enumerate() {
            let (w, h) = mip_extent(self.width, self.height, level as u32);
            let expected = self.format.image_size(w, h);
            if mip.len() != expected {
                return Err(format!(
                    "mip {level} ({w}x{h}) has {} bytes, expected {expected}",
                    mip.len()
                ));
            }
        }
        if let Some(c) = &self.roughness {
            let (w, h) = mip_extent(self.width, self.height, 1);
            if (c.width, c.height) != (w, h) || c.mips.len() + 1 != self.mips.len() {
                return Err("the roughness companion does not match mips 1 and up".into());
            }
            if !matches!(c.format, PixelFormat::Bc4 | PixelFormat::Rgba8)
                || (c.format.is_block_compressed()
                    && (!w.is_multiple_of(4) || !h.is_multiple_of(4)))
            {
                return Err(format!("roughness companion in {:?}", c.format));
            }
            for (level, mip) in c.mips.iter().enumerate() {
                let (cw, ch) = mip_extent(w, h, level as u32);
                if mip.len() != c.format.image_size(cw, ch) {
                    return Err(format!(
                        "roughness companion mip {level} has the wrong size"
                    ));
                }
            }
        }
        Ok(())
    }

    fn validate_virtual(&self, vt: &VirtualTexture) -> Result<(), String> {
        if !can_be_virtual(self.width, self.height) {
            return Err(format!(
                "a virtual texture must be square, a power of two and at least \
                 {MIN_VIRTUAL_SIZE} texels across, is {}x{}",
                self.width, self.height
            ));
        }
        if !self.format.is_block_compressed() {
            return Err(format!(
                "virtual textures are block compressed, not {:?}",
                self.format
            ));
        }
        let size = self.width;
        let tail = tail_level(size);
        if vt.tail_level != tail {
            return Err(format!(
                "mip tail at level {}, expected {tail}",
                vt.tail_level
            ));
        }
        let levels = full_mip_count(size, size);
        if self.mips.len() != (levels - tail) as usize {
            return Err(format!(
                "{} tail mips, expected {} (levels {tail} to {})",
                self.mips.len(),
                levels - tail,
                levels - 1
            ));
        }
        for (i, mip) in self.mips.iter().enumerate() {
            let level = tail + i as u32;
            let (w, h) = mip_extent(size, size, level);
            if mip.len() != self.format.image_size(w, h) {
                return Err(format!("tail mip {level} ({w}x{h}) has the wrong size"));
            }
        }
        if vt.tiles.len() != tile_count(size) {
            return Err(format!(
                "{} tiles, expected {}",
                vt.tiles.len(),
                tile_count(size)
            ));
        }
        let tile_bytes = self.tile_bytes();
        stream::check_section(&vt.tiles, vt.tile_section, tile_bytes, |_| Some(tile_bytes))
            .map_err(|e| format!("tile section: {e}"))
    }

    /// Total bytes of pixel data (resident: a virtual texture's mip tail).
    pub fn data_size(&self) -> usize {
        self.mips.iter().map(Vec::len).sum()
    }

    /// Bytes of one stored tile (with borders) in this texture's format.
    pub fn tile_bytes(&self) -> usize {
        self.format.image_size(TILE_STRIDE, TILE_STRIDE)
    }

    /// Size of the first level in [`TextureAsset::mips`]: mip 0, or a virtual texture's tail.
    pub fn tail_extent(&self) -> (u32, u32) {
        let level = self.virtual_texture.as_ref().map_or(0, |v| v.tail_level);
        mip_extent(self.width, self.height, level)
    }
}

/// Encodes a regular cooked texture.
pub fn encode(texture: &TextureAsset) -> Vec<u8> {
    encode_with_tiles(texture, &[])
}

/// Encodes a cooked texture; a virtual texture's tile section follows the payload.
pub fn encode_with_tiles(texture: &TextureAsset, tile_section: &[u8]) -> Vec<u8> {
    let mut out = cooked::encode(&MAGIC, COOKED_VERSION, texture);
    out.extend_from_slice(tile_section);
    out
}

/// Where the tile section is in a cooked texture file of `file_len` bytes (an empty range
/// when it has none).
pub fn tile_section(texture: &TextureAsset, file_len: u64) -> std::ops::Range<u64> {
    let len = texture
        .virtual_texture
        .as_ref()
        .map_or(0, |v| v.tile_section);
    file_len.saturating_sub(len)..file_len
}

/// Decodes and validates a cooked texture; a virtual texture keeps its tile section's bytes
/// ([`VirtualTexture::section`]) for in-memory streaming.
pub fn decode(bytes: &[u8]) -> Result<TextureAsset, CookedError> {
    let mut texture: TextureAsset = cooked::decode(&MAGIC, COOKED_VERSION, bytes)?;
    texture.validate().map_err(CookedError::Payload)?;
    if let Some(vt) = &mut texture.virtual_texture
        && vt.tile_section > 0
    {
        let start = bytes
            .len()
            .checked_sub(vt.tile_section as usize)
            .ok_or(CookedError::Truncated)?;
        vt.section = Some(Arc::from(&bytes[start..]));
    }
    Ok(texture)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_spread_becomes_roughness() {
        assert_eq!(spread_alpha2(1.0), 0.0, "aligned normals add nothing");
        assert_eq!(spread_alpha2(0.0), 1.0, "opposed normals: fully rough");
        // ±45° normals average to cos 45°: κ = (3r − r³) / (1 − r²) ≈ 3.54.
        let r = std::f32::consts::FRAC_1_SQRT_2;
        let kappa = (3.0 * r - r * r * r) / (1.0 - r * r);
        assert!((spread_alpha2(r) - ROUGHNESS_FROM_SPREAD / kappa).abs() < 1e-6);
        // More spread, more roughness.
        let values: Vec<f32> = [0.999, 0.99, 0.9, 0.7].map(spread_alpha2).to_vec();
        assert!(values.windows(2).all(|w| w[0] < w[1]), "{values:?}");
    }

    #[test]
    fn sizes_and_mip_chains() {
        assert_eq!(PixelFormat::Bc7.image_size(4096, 4096), 4096 * 4096);
        assert_eq!(PixelFormat::Bc4.image_size(8, 8), 4 * 8);
        // Mips below 4x4 still take one whole block.
        assert_eq!(PixelFormat::Bc5.image_size(1, 2), 16);
        assert_eq!(PixelFormat::Rgba8.image_size(3, 5), 60);
        assert_eq!(full_mip_count(4096, 4096), 13);
        assert_eq!(full_mip_count(640, 360), 10);
        assert_eq!(full_mip_count(1, 1), 1);
        assert_eq!(mip_extent(640, 360, 9), (1, 1));
        assert_eq!(mip_extent(640, 360, 8), (2, 1));
    }

    #[test]
    fn round_trip_and_validation() {
        let mut texture = TextureAsset {
            guid: Guid::from_u128(7),
            name: "T".into(),
            format: PixelFormat::Bc7Srgb,
            width: 8,
            height: 4,
            mips: vec![vec![1; 32], vec![2; 16], vec![3; 16], vec![4; 16]],
            virtual_texture: None,
            roughness: None,
        };
        assert_eq!(decode(&encode(&texture)), Ok(texture.clone()));
        assert_eq!(texture.data_size(), 80);
        texture.mips[1].pop();
        assert!(decode(&encode(&texture)).is_err());
        texture.mips[1].push(0);
        texture.width = 6;
        assert!(texture.validate().unwrap_err().contains("multiple of 4"));
    }

    #[test]
    fn virtual_texture_tiles_and_tail() {
        assert_eq!(tail_level(256), 1);
        assert_eq!(tail_level(16384), 7);
        assert_eq!(tiles_across(16384, 0), 128);
        assert_eq!(tiles_across(512, 2), 1);
        assert_eq!(tile_count(512), 16 + 4);
        assert_eq!(tile_index(512, 0, 3, 2), 11);
        assert_eq!(tile_index(512, 1, 1, 1), 19);
        assert!(can_be_virtual(1024, 1024));
        assert!(!can_be_virtual(1024, 512));
        assert!(!can_be_virtual(128, 128));
        assert!(!can_be_virtual(768, 768));
    }

    /// A 512² BC4 virtual texture (20 tiles, levels 2 to 9 in the tail) and its tile section.
    fn virtual_bc4() -> (TextureAsset, Vec<u8>) {
        let mut texture = TextureAsset {
            guid: Guid::from_u128(9),
            name: "V".into(),
            format: PixelFormat::Bc4,
            width: 512,
            height: 512,
            mips: (2..10)
                .map(|l| {
                    let (w, h) = mip_extent(512, 512, l);
                    vec![l as u8; PixelFormat::Bc4.image_size(w, h)]
                })
                .collect(),
            virtual_texture: None,
            roughness: None,
        };
        let tile = texture.tile_bytes();
        assert_eq!(tile, 34 * 34 * 8);
        let tiles: Vec<Vec<u8>> = (0..20u8).map(|k| vec![k; tile]).collect();
        let (streams, section) =
            stream::build_section(tiles.iter().map(Vec::as_slice), |b| Ok(b[..9].to_vec()))
                .expect("section");
        texture.virtual_texture = Some(VirtualTexture {
            tail_level: 2,
            tiles: streams,
            tile_section: section.len() as u64,
            section: None,
        });
        (texture, section)
    }

    #[test]
    fn virtual_textures_round_trip_with_their_tile_section() {
        let (texture, section) = virtual_bc4();
        texture.validate().expect("valid");
        assert_eq!(texture.tail_extent(), (128, 128));
        let bytes = encode_with_tiles(&texture, &section);
        let decoded = decode(&bytes).expect("decode");
        let vt = decoded.virtual_texture.as_ref().expect("virtual");
        assert_eq!(vt.section.as_deref(), Some(section.as_slice()));
        let range = tile_section(&decoded, bytes.len() as u64);
        assert_eq!(&bytes[range.start as usize..], section.as_slice());
        let mut wrong = texture.clone();
        wrong.mips.pop();
        assert!(wrong.validate().unwrap_err().contains("tail mips"));
        let mut wrong = texture.clone();
        wrong.virtual_texture.as_mut().expect("virtual").tiles.pop();
        assert!(wrong.validate().unwrap_err().contains("tiles"));
        let mut wrong = texture;
        wrong.width = 1024;
        assert!(wrong.validate().is_err());
    }
}
