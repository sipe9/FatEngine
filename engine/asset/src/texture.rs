//! Runtime texture (cooked form): GPU-ready pixel data, block-compressed where possible
//! (D-026), with the full mip chain. The renderer uploads mips as they are; nothing is decoded
//! or converted at load time.

use serde::{Deserialize, Serialize};

use crate::Guid;
use crate::cooked::{self, CookedError, Magic};

/// Cooked texture file extension.
pub const COOKED_EXTENSION: &str = "ctex";
/// Cooked texture magic.
pub const MAGIC: Magic = *b"FETEX\0\0\0";
/// Cooked format version. Bump on any change to [`TextureAsset`]'s layout.
pub const COOKED_VERSION: u32 = 1;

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
    /// Mip 0 first; each tightly packed in rows of blocks (or texels), top row first.
    pub mips: Vec<Vec<u8>>,
}

impl TextureAsset {
    /// Checks that the mip chain is consistent with the format and size.
    pub fn validate(&self) -> Result<(), String> {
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
        Ok(())
    }

    /// Total bytes of pixel data.
    pub fn data_size(&self) -> usize {
        self.mips.iter().map(Vec::len).sum()
    }
}

pub fn encode(texture: &TextureAsset) -> Vec<u8> {
    cooked::encode(&MAGIC, COOKED_VERSION, texture)
}

/// Decodes and validates a cooked texture.
pub fn decode(bytes: &[u8]) -> Result<TextureAsset, CookedError> {
    let texture: TextureAsset = cooked::decode(&MAGIC, COOKED_VERSION, bytes)?;
    texture.validate().map_err(CookedError::Payload)?;
    Ok(texture)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        };
        assert_eq!(decode(&encode(&texture)), Ok(texture.clone()));
        assert_eq!(texture.data_size(), 80);
        texture.mips[1].pop();
        assert!(decode(&encode(&texture)).is_err());
        texture.mips[1].push(0);
        texture.width = 6;
        assert!(texture.validate().unwrap_err().contains("multiple of 4"));
    }
}
