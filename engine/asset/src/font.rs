//! Runtime font (cooked form): a signed-distance-field glyph atlas plus metrics. Text renders
//! crisply at any size from one atlas; shipping builds never parse font files.

use serde::{Deserialize, Serialize};

use crate::Guid;
use crate::cooked::{self, CookedError, Magic};

/// Cooked font file extension.
pub const COOKED_EXTENSION: &str = "cfont";
/// Cooked font magic.
pub const MAGIC: Magic = *b"FEFONT\0\0";
/// Cooked format version. Bump on any change to [`FontAsset`]'s layout.
pub const COOKED_VERSION: u32 = 1;

/// One glyph. All lengths are in raster pixels (scale by `size / raster_size` to draw).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Glyph {
    pub ch: char,
    /// Pen advance after this glyph.
    pub advance: f32,
    /// Top-left of the glyph's atlas cell relative to the pen on the baseline (y down).
    pub offset: [f32; 2],
    /// Cell size (zero for glyphs without ink, e.g. space).
    pub size: [f32; 2],
    /// Atlas cell in normalized coordinates: `[u0, v0, u1, v1]`.
    pub uv: [f32; 4],
}

/// A cooked font.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontAsset {
    pub guid: Guid,
    pub name: String,
    /// Em size the glyphs were rasterized at.
    pub raster_size: f32,
    /// Distance field range in raster pixels on each side of the edge (value 0.5 = edge).
    pub spread: f32,
    /// Baseline-relative line metrics at `raster_size` (ascent > 0, descent < 0).
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    pub atlas_width: u32,
    pub atlas_height: u32,
    /// Single-channel distance field, row-major, `atlas_width * atlas_height` bytes.
    pub atlas: Vec<u8>,
    /// Sorted by `ch` (binary search).
    pub glyphs: Vec<Glyph>,
}

impl FontAsset {
    pub fn glyph(&self, ch: char) -> Option<&Glyph> {
        self.glyphs
            .binary_search_by(|g| g.ch.cmp(&ch))
            .ok()
            .map(|i| &self.glyphs[i])
    }

    /// The glyph for `ch`, or `?` (always present) for characters not in the font.
    pub fn glyph_or_fallback(&self, ch: char) -> Option<&Glyph> {
        self.glyph(ch).or_else(|| self.glyph('?'))
    }

    /// Width of `text` at em size `size` (single line).
    pub fn measure(&self, text: &str, size: f32) -> f32 {
        let scale = size / self.raster_size;
        text.chars()
            .filter_map(|c| self.glyph_or_fallback(c))
            .map(|g| g.advance * scale)
            .sum()
    }
}

pub fn encode(font: &FontAsset) -> Vec<u8> {
    cooked::encode(&MAGIC, COOKED_VERSION, font)
}

pub fn decode(bytes: &[u8]) -> Result<FontAsset, CookedError> {
    cooked::decode(&MAGIC, COOKED_VERSION, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font() -> FontAsset {
        let glyph = |ch, advance| Glyph {
            ch,
            advance,
            offset: [0.0, -10.0],
            size: [8.0, 12.0],
            uv: [0.0, 0.0, 0.5, 0.5],
        };
        FontAsset {
            guid: Guid::from_u128(3),
            name: "Mono".to_owned(),
            raster_size: 48.0,
            spread: 6.0,
            ascent: 40.0,
            descent: -10.0,
            line_gap: 0.0,
            atlas_width: 2,
            atlas_height: 1,
            atlas: vec![0, 255],
            glyphs: vec![glyph('?', 20.0), glyph('A', 24.0)],
        }
    }

    #[test]
    fn round_trip_lookup_and_measure() {
        let f = font();
        assert_eq!(decode(&encode(&f)), Ok(f.clone()));
        assert_eq!(f.glyph('A').map(|g| g.advance), Some(24.0));
        assert!(f.glyph('B').is_none());
        assert_eq!(f.glyph_or_fallback('B').map(|g| g.ch), Some('?'));
        assert_eq!(f.measure("AB", 24.0), 12.0 + 10.0);
    }
}
