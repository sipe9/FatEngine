//! Intermediate font asset (`*.ffont`, canonical JSON, D-008) and its processor: a TTF/OTF
//! rasterized into a signed-distance-field glyph atlas (`fe_asset::font::FontAsset`).
//!
//! ```json
//! {
//!   "format": "fe.font", "schema_version": 1, "guid": "…", "name": "Mono",
//!   "source": "JetBrainsMono-Regular.ttf", "raster_size": 48, "sdf_spread": 6,
//!   "characters": "ascii", "extra_characters": "·±°"
//! }
//! ```
//! Distance fields come from an exact Euclidean distance transform of the glyph's coverage
//! mask (Felzenszwalb–Huttenlocher), refined with the anti-aliased coverage at the edge.

use std::path::Path;

use fe_asset::Guid;
use fe_asset::font::{self, FontAsset, Glyph};
use fe_asset::manifest::AssetKind;
use fe_reflect::Reflect;
use serde::{Deserialize, Serialize};

use crate::CookError;
use crate::session::{CookContext, CookedAsset, Processor};

pub const FORMAT: &str = "fe.font";
pub const SCHEMA_VERSION: u32 = 1;
/// Intermediate font file extension.
pub const FONT_SOURCE_EXTENSION: &str = "ffont";
/// Atlas width; the height grows to fit (power of two).
const ATLAS_WIDTH: u32 = 512;

/// An intermediate font asset. Field order is the canonical serialization order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct FontSource {
    pub format: String,
    pub schema_version: u32,
    pub guid: Guid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// TTF/OTF file, relative to this asset's directory.
    pub source: String,
    /// Em size in pixels the glyphs are rasterized at.
    #[reflect(min = 8, max = 256, unit = "px")]
    pub raster_size: u32,
    /// Distance field range in raster pixels on each side of the edge.
    #[reflect(min = 1, max = 32, unit = "px")]
    pub sdf_spread: u32,
    /// `ascii` (U+0020–U+007E).
    pub characters: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub extra_characters: String,
}

impl FontSource {
    pub fn parse(text: &str, path: &Path) -> Result<FontSource, CookError> {
        serde_json::from_str(text).map_err(|e| CookError::Parse {
            path: path.to_path_buf(),
            error: e.to_string(),
        })
    }

    pub fn to_canonical_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("font source serialization");
        text.push('\n');
        text
    }

    pub fn validate(&self, path: &Path) -> Result<(), CookError> {
        let fail = |m: String| Err(CookError::invalid(path, m));
        if self.format != FORMAT {
            return fail(format!("format is '{}', expected '{FORMAT}'", self.format));
        }
        if self.schema_version != SCHEMA_VERSION {
            return fail(format!(
                "schema_version {} is not supported (expected {SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.guid.is_nil() {
            return fail("guid must not be nil".to_owned());
        }
        if path.file_stem().map(|s| s.to_string_lossy()).as_deref() != Some(self.name.as_str()) {
            return fail(format!("name '{}' must match the file name", self.name));
        }
        if self.source.is_empty()
            || self.source.contains('\\')
            || self.source.starts_with('/')
            || self.source.split('/').any(|p| p == ".." || p.is_empty())
        {
            return fail(format!("source '{}' must be a relative path", self.source));
        }
        if !(8..=256).contains(&self.raster_size) {
            return fail("raster_size must be 8–256".to_owned());
        }
        if !(1..=32).contains(&self.sdf_spread) {
            return fail("sdf_spread must be 1–32".to_owned());
        }
        if self.characters != "ascii" {
            return fail(format!(
                "characters '{}' is not supported (ascii)",
                self.characters
            ));
        }
        Ok(())
    }

    /// The characters to bake, sorted and unique (`?` is always included as the fallback).
    pub fn character_set(&self) -> Vec<char> {
        let mut chars: Vec<char> = (0x20u8..=0x7E).map(char::from).collect();
        chars.extend(self.extra_characters.chars());
        chars.sort_unstable();
        chars.dedup();
        chars
    }
}

/// 1D squared distance transform (Felzenszwalb & Huttenlocher 2004) of `f` into `d`.
fn edt_1d(f: &[f32], d: &mut [f32], v: &mut [usize], z: &mut [f32]) {
    let n = f.len();
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    for q in 1..n {
        let s = |q: usize, p: usize| {
            ((f[q] + (q * q) as f32) - (f[p] + (p * p) as f32)) / (2.0 * q as f32 - 2.0 * p as f32)
        };
        let mut sv = s(q, v[k]);
        while sv <= z[k] {
            k -= 1;
            sv = s(q, v[k]);
        }
        k += 1;
        v[k] = q;
        z[k] = sv;
        z[k + 1] = f32::INFINITY;
    }
    k = 0;
    for (q, out) in d.iter_mut().enumerate() {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let dq = q as f32 - v[k] as f32;
        *out = dq * dq + f[v[k]];
    }
}

/// Squared distance from every pixel to the nearest pixel where `target` is true.
fn edt_2d(width: usize, height: usize, target: impl Fn(usize, usize) -> bool) -> Vec<f32> {
    const INF: f32 = 1e20;
    let n = width.max(height);
    let (mut f, mut d) = (vec![0.0; n], vec![0.0; n]);
    let (mut v, mut z) = (vec![0usize; n], vec![0.0f32; n + 1]);
    let mut grid: Vec<f32> = (0..width * height)
        .map(|i| {
            if target(i % width, i / width) {
                0.0
            } else {
                INF
            }
        })
        .collect();
    for x in 0..width {
        for y in 0..height {
            f[y] = grid[y * width + x];
        }
        edt_1d(&f[..height], &mut d[..height], &mut v, &mut z);
        for y in 0..height {
            grid[y * width + x] = d[y];
        }
    }
    for y in 0..height {
        f[..width].copy_from_slice(&grid[y * width..(y + 1) * width]);
        edt_1d(&f[..width], &mut d[..width], &mut v, &mut z);
        grid[y * width..(y + 1) * width].copy_from_slice(&d[..width]);
    }
    grid
}

/// Signed distance field of a coverage bitmap padded by `spread` on every side: 0.5 = edge,
/// > 0.5 inside, mapped linearly over ±`spread` pixels.
fn distance_field(
    coverage: &[u8],
    width: usize,
    height: usize,
    spread: usize,
) -> (Vec<u8>, usize, usize) {
    let (pw, ph) = (width + 2 * spread, height + 2 * spread);
    let cov = |x: usize, y: usize| -> u8 {
        if x < spread || y < spread || x >= spread + width || y >= spread + height {
            0
        } else {
            coverage[(y - spread) * width + (x - spread)]
        }
    };
    let to_inside = edt_2d(pw, ph, |x, y| cov(x, y) >= 128);
    let to_outside = edt_2d(pw, ph, |x, y| cov(x, y) < 128);
    let mut out = vec![0u8; pw * ph];
    for y in 0..ph {
        for x in 0..pw {
            let i = y * pw + x;
            let c = f32::from(cov(x, y)) / 255.0;
            // Distance to the edge, positive outside. Anti-aliased edge pixels use their
            // coverage for sub-pixel precision; elsewhere the exact transform decides.
            let distance = if c > 0.0 && c < 1.0 {
                0.5 - c
            } else if c >= 0.5 {
                -(to_outside[i].sqrt() - 0.5)
            } else {
                to_inside[i].sqrt() - 0.5
            };
            let value = 0.5 - distance / (2.0 * spread as f32);
            out[i] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    (out, pw, ph)
}

/// Rasterizes `chars` from font file bytes into a distance-field atlas.
pub fn build_font(ttf: &[u8], source: &FontSource) -> Result<FontAsset, String> {
    let face = fontdue::Font::from_bytes(ttf, fontdue::FontSettings::default())
        .map_err(|e| format!("not a usable TTF/OTF font: {e}"))?;
    let px = source.raster_size as f32;
    let spread = source.sdf_spread as usize;
    let line = face
        .horizontal_line_metrics(px)
        .ok_or("the font has no horizontal line metrics")?;
    struct Raster {
        ch: char,
        advance: f32,
        offset: [f32; 2],
        field: Vec<u8>,
        width: usize,
        height: usize,
    }
    let mut rasters = Vec::new();
    for ch in source.character_set() {
        if face.lookup_glyph_index(ch) == 0 && ch != ' ' {
            if ch == '?' {
                return Err("the font has no '?' glyph (required as the fallback)".to_owned());
            }
            continue; // not in the font: drawn as '?'
        }
        let (metrics, coverage) = face.rasterize(ch, px);
        let (field, width, height) = if metrics.width == 0 || metrics.height == 0 {
            (Vec::new(), 0, 0)
        } else {
            distance_field(&coverage, metrics.width, metrics.height, spread)
        };
        rasters.push(Raster {
            ch,
            advance: metrics.advance_width,
            offset: [
                metrics.xmin as f32 - spread as f32,
                -(metrics.ymin as f32 + metrics.height as f32) - spread as f32,
            ],
            field,
            width,
            height,
        });
    }
    // Shelf packing, tallest first (deterministic: ties broken by character).
    let mut order: Vec<usize> = (0..rasters.len()).collect();
    order.sort_by(|&a, &b| {
        rasters[b]
            .height
            .cmp(&rasters[a].height)
            .then(rasters[a].ch.cmp(&rasters[b].ch))
    });
    let mut placements = vec![(0u32, 0u32); rasters.len()];
    let (mut x, mut y, mut shelf) = (1u32, 1u32, 0u32);
    for &i in &order {
        let (w, h) = (rasters[i].width as u32, rasters[i].height as u32);
        if w == 0 {
            continue;
        }
        if w + 2 > ATLAS_WIDTH {
            return Err(format!("glyph '{}' is wider than the atlas", rasters[i].ch));
        }
        if x + w + 1 > ATLAS_WIDTH {
            x = 1;
            y += shelf + 1;
            shelf = 0;
        }
        placements[i] = (x, y);
        x += w + 1;
        shelf = shelf.max(h);
    }
    let height = (y + shelf + 1).next_power_of_two();
    let mut atlas = vec![0u8; (ATLAS_WIDTH * height) as usize];
    let mut glyphs = Vec::with_capacity(rasters.len());
    for (r, &(px0, py0)) in rasters.iter().zip(&placements) {
        for row in 0..r.height {
            let dst = (py0 as usize + row) * ATLAS_WIDTH as usize + px0 as usize;
            atlas[dst..dst + r.width].copy_from_slice(&r.field[row * r.width..(row + 1) * r.width]);
        }
        let (aw, ah) = (ATLAS_WIDTH as f32, height as f32);
        glyphs.push(Glyph {
            ch: r.ch,
            advance: r.advance,
            offset: r.offset,
            size: [r.width as f32, r.height as f32],
            uv: [
                px0 as f32 / aw,
                py0 as f32 / ah,
                (px0 as f32 + r.width as f32) / aw,
                (py0 as f32 + r.height as f32) / ah,
            ],
        });
    }
    glyphs.sort_by_key(|g| g.ch);
    Ok(FontAsset {
        guid: source.guid,
        name: source.name.clone(),
        raster_size: px,
        spread: spread as f32,
        ascent: line.ascent,
        descent: line.descent,
        line_gap: line.line_gap,
        atlas_width: ATLAS_WIDTH,
        atlas_height: height,
        atlas,
        glyphs,
    })
}

/// Intermediate font (`.ffont` + TTF/OTF) → cooked distance-field font (`.cfont`).
#[derive(Debug, Clone, Copy, Default)]
pub struct FontProcessor;

impl Processor for FontProcessor {
    fn id(&self) -> &'static str {
        "fe.font"
    }

    fn version(&self) -> u32 {
        1
    }

    fn format_version(&self) -> u32 {
        font::COOKED_VERSION
    }

    fn source_extension(&self) -> &'static str {
        FONT_SOURCE_EXTENSION
    }

    fn cooked_extension(&self) -> &'static str {
        font::COOKED_EXTENSION
    }

    fn kind(&self) -> AssetKind {
        AssetKind::Font
    }

    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
        fe_core::profile_scope!("cook font", name);
        let asset_path = crate::source_path(name, FONT_SOURCE_EXTENSION);
        let display = ctx.display_path(&asset_path);
        let text = String::from_utf8(ctx.read_source(self, name)?)
            .map_err(|_| CookError::invalid(&display, "not UTF-8"))?;
        let source = FontSource::parse(&text, &display)?;
        source.validate(&display)?;
        let dir = asset_path.rfind('/').map_or("", |i| &asset_path[..i]);
        let ttf_path = if dir.is_empty() {
            source.source.clone()
        } else {
            format!("{dir}/{}", source.source)
        };
        let ttf = ctx.read_file(&ttf_path)?;
        let asset = build_font(&ttf, &source)
            .map_err(|e| CookError::invalid(&ctx.display_path(&ttf_path), e))?;
        Ok(CookedAsset {
            guid: asset.guid,
            bytes: font::encode(&asset),
            derived: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono() -> (Vec<u8>, FontSource) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content/Fonts");
        let text = std::fs::read_to_string(dir.join("Mono.ffont")).expect("descriptor");
        let source = FontSource::parse(&text, Path::new("Mono.ffont")).expect("parse");
        (
            std::fs::read(dir.join(&source.source)).expect("ttf"),
            source,
        )
    }

    #[test]
    fn edt_matches_brute_force() {
        let (w, h) = (9, 7);
        let target = |x: usize, y: usize| (x == 2 && y == 3) || (x == 7 && y == 1);
        let fast = edt_2d(w, h, target);
        for y in 0..h {
            for x in 0..w {
                let brute = [(2i32, 3i32), (7, 1)]
                    .iter()
                    .map(|(tx, ty)| ((x as i32 - tx).pow(2) + (y as i32 - ty).pow(2)) as f32)
                    .fold(f32::INFINITY, f32::min);
                assert_eq!(fast[y * w + x], brute, "({x}, {y})");
            }
        }
    }

    #[test]
    fn engine_font_bakes_every_character_deterministically() {
        let (ttf, source) = mono();
        source
            .validate(Path::new("Content/Fonts/Mono.ffont"))
            .expect("valid");
        let font = build_font(&ttf, &source).expect("build");
        for ch in source.character_set() {
            assert!(font.glyph(ch).is_some(), "missing '{ch}'");
        }
        assert!(font.ascent > 0.0 && font.descent < 0.0);
        assert_eq!(
            font.atlas.len(),
            (font.atlas_width * font.atlas_height) as usize
        );
        // A monospace font: every printable ASCII glyph advances the same.
        let m = font.glyph('M').expect("M").advance;
        assert!(
            font.glyphs
                .iter()
                .filter(|g| g.ch.is_ascii_graphic())
                .all(|g| g.advance == m)
        );
        // Strokes are inside (> 0.5): the deepest point of the 'l' cell is well inside the edge.
        let l = font.glyph('l').expect("l");
        let (w, h) = (font.atlas_width as f32, font.atlas_height as f32);
        let (x0, x1) = ((l.uv[0] * w) as usize, (l.uv[2] * w) as usize);
        let (y0, y1) = ((l.uv[1] * h) as usize, (l.uv[3] * h) as usize);
        let deepest = (y0..y1)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .map(|(x, y)| font.atlas[y * font.atlas_width as usize + x])
            .max()
            .expect("cell");
        assert!(deepest > 160, "deepest point of 'l' is {deepest}");
        assert_eq!(font.atlas[0], 0, "atlas corner is empty");
        assert_eq!(
            build_font(&ttf, &source).expect("again"),
            font,
            "deterministic"
        );
    }

    #[test]
    fn validation_rules() {
        let (_, source) = mono();
        let path = Path::new("Mono.ffont");
        type Break = fn(&mut FontSource);
        let cases: [(&str, Break); 5] = [
            ("format", |s| s.format = "x".to_owned()),
            ("size", |s| s.raster_size = 4),
            ("spread", |s| s.sdf_spread = 0),
            ("charset", |s| s.characters = "all".to_owned()),
            ("source", |s| s.source = "../x.ttf".to_owned()),
        ];
        for (what, f) in cases {
            let mut s = source.clone();
            f(&mut s);
            assert!(s.validate(path).is_err(), "{what}");
        }
        assert!(build_font(b"not a font", &source).is_err());
    }
}
