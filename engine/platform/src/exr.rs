//! OpenEXR images for linear HDR data (GPU captures, golden tests, reference renders; D-024).
//!
//! Writes and reads the simplest valid form: single-part scanline files, no compression, one
//! scanline per block, `HALF` or `FLOAT` channels. Any EXR reader opens them (`fetools.golden`
//! reads them through FLIP's loader, which checks this writer independently). The reader here
//! only accepts files of this form.

use std::path::Path;

/// Bits per channel value in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExrPixel {
    /// 16-bit float (exact for `Rgba16Float` GPU data).
    Half,
    /// 32-bit float.
    Float,
}

/// A linear float image (top-down rows, `channels` interleaved values per pixel).
#[derive(Debug, Clone, PartialEq)]
pub struct ImageF32 {
    pub width: u32,
    pub height: u32,
    /// Channel names in pixel order, e.g. `["R", "G", "B", "A"]` or `["Y"]`.
    pub channels: Vec<String>,
    pub data: Vec<f32>,
}

impl ImageF32 {
    pub fn rgba(width: u32, height: u32, data: Vec<f32>) -> ImageF32 {
        assert_eq!(data.len(), (width * height * 4) as usize);
        ImageF32 {
            width,
            height,
            channels: ["R", "G", "B", "A"].map(str::to_owned).to_vec(),
            data,
        }
    }

    pub fn luminance(width: u32, height: u32, data: Vec<f32>) -> ImageF32 {
        assert_eq!(data.len(), (width * height) as usize);
        ImageF32 {
            width,
            height,
            channels: vec!["Y".to_owned()],
            data,
        }
    }

    /// The value of channel `c` at `(x, y)`.
    pub fn get(&self, x: u32, y: u32, c: usize) -> f32 {
        self.data[((y * self.width + x) as usize) * self.channels.len() + c]
    }
}

/// `f32` → IEEE 754 binary16, round to nearest even (overflow → infinity, NaN kept).
pub fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mantissa = bits & 0x007F_FFFF;
    if exp == 0xFF {
        let nan = if mantissa != 0 { 0x0200 } else { 0 };
        return sign | 0x7C00 | nan;
    }
    let e = exp - 127 + 15;
    if e >= 0x1F {
        return sign | 0x7C00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        // Subnormal half: shift the full mantissa (with its implicit bit) into place.
        let m = mantissa | 0x0080_0000;
        let shift = (14 - e) as u32;
        let half = m >> shift;
        let rest = m & ((1 << shift) - 1);
        let midpoint = 1 << (shift - 1);
        let round = u32::from(rest > midpoint || (rest == midpoint && half & 1 == 1));
        return sign | (half + round) as u16;
    }
    let half = ((e as u32) << 10) | (mantissa >> 13);
    let rest = mantissa & 0x1FFF;
    let round = u32::from(rest > 0x1000 || (rest == 0x1000 && half & 1 == 1));
    // A carry out of the mantissa correctly bumps the exponent (up to infinity).
    sign | (half + round) as u16
}

/// IEEE 754 binary16 → `f32` (exact).
pub fn f16_to_f32(half: u16) -> f32 {
    let sign = u32::from(half & 0x8000) << 16;
    let exp = u32::from((half >> 10) & 0x1F);
    let mantissa = u32::from(half & 0x03FF);
    let bits = match (exp, mantissa) {
        (0, 0) => sign,
        (0, m) => {
            // Subnormal: normalize.
            let shift = m.leading_zeros() - 21;
            sign | ((113 - shift) << 23) | ((m << shift) & 0x03FF) << 13
        }
        (0x1F, m) => sign | 0x7F80_0000 | (m << 13),
        (e, m) => sign | ((e + 112) << 23) | (m << 13),
    };
    f32::from_bits(bits)
}

fn attribute(out: &mut Vec<u8>, name: &str, kind: &str, value: &[u8]) {
    out.extend(name.as_bytes());
    out.push(0);
    out.extend(kind.as_bytes());
    out.push(0);
    out.extend((value.len() as u32).to_le_bytes());
    out.extend(value);
}

/// Encodes `image` as an uncompressed scanline EXR.
pub fn encode(image: &ImageF32, pixel: ExrPixel) -> Vec<u8> {
    let (w, h) = (image.width as usize, image.height as usize);
    let count = image.channels.len();
    // EXR stores channels sorted by name.
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|&a, &b| image.channels[a].cmp(&image.channels[b]));
    let (type_id, size) = match pixel {
        ExrPixel::Half => (1i32, 2usize),
        ExrPixel::Float => (2i32, 4usize),
    };

    let mut out = Vec::new();
    out.extend([0x76, 0x2F, 0x31, 0x01]);
    out.extend(2u32.to_le_bytes()); // version 2, single-part scanline
    let mut chlist = Vec::new();
    for &c in &order {
        chlist.extend(image.channels[c].as_bytes());
        chlist.push(0);
        chlist.extend(type_id.to_le_bytes());
        chlist.extend([0, 0, 0, 0]); // pLinear + reserved
        chlist.extend(1i32.to_le_bytes());
        chlist.extend(1i32.to_le_bytes());
    }
    chlist.push(0);
    attribute(&mut out, "channels", "chlist", &chlist);
    attribute(&mut out, "compression", "compression", &[0]);
    let window: Vec<u8> = [0i32, 0, w as i32 - 1, h as i32 - 1]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    attribute(&mut out, "dataWindow", "box2i", &window);
    attribute(&mut out, "displayWindow", "box2i", &window);
    attribute(&mut out, "lineOrder", "lineOrder", &[0]);
    attribute(&mut out, "pixelAspectRatio", "float", &1f32.to_le_bytes());
    attribute(&mut out, "screenWindowCenter", "v2f", &[0; 8]);
    attribute(&mut out, "screenWindowWidth", "float", &1f32.to_le_bytes());
    out.push(0);

    let line_bytes = w * count * size;
    let table_start = out.len();
    let first_block = table_start + h * 8;
    for y in 0..h {
        out.extend(((first_block + y * (8 + line_bytes)) as u64).to_le_bytes());
    }
    for y in 0..h {
        out.extend((y as i32).to_le_bytes());
        out.extend((line_bytes as i32).to_le_bytes());
        for &c in &order {
            for x in 0..w {
                let v = image.data[(y * w + x) * count + c];
                match pixel {
                    ExrPixel::Half => out.extend(f32_to_f16(v).to_le_bytes()),
                    ExrPixel::Float => out.extend(v.to_le_bytes()),
                }
            }
        }
    }
    out
}

/// Writes `image` to `path` (see [`encode`]).
pub fn save(path: &Path, image: &ImageF32, pixel: ExrPixel) -> std::io::Result<()> {
    std::fs::write(path, encode(image, pixel))
}

/// Why a file could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExrError(pub String);

impl std::fmt::Display for ExrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EXR: {}", self.0)
    }
}

impl std::error::Error for ExrError {}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ExrError> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.bytes.len());
        let end = end.ok_or_else(|| ExrError("truncated file".to_owned()))?;
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }

    fn string(&mut self) -> Result<&'a str, ExrError> {
        let len = self.bytes[self.at..]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| ExrError("unterminated string".to_owned()))?;
        let s =
            std::str::from_utf8(self.take(len)?).map_err(|_| ExrError("bad name".to_owned()))?;
        self.take(1)?;
        Ok(s)
    }

    fn i32(&mut self) -> Result<i32, ExrError> {
        Ok(i32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }
}

/// Decodes an EXR written by [`encode`] (uncompressed scanline `HALF`/`FLOAT`).
pub fn decode(bytes: &[u8]) -> Result<ImageF32, ExrError> {
    let mut r = Reader { bytes, at: 0 };
    if r.take(4)? != [0x76, 0x2F, 0x31, 0x01] {
        return Err(ExrError("not an EXR file".to_owned()));
    }
    if r.i32()? & 0xFFFF_FE00u32 as i32 != 0 || bytes[4] != 2 {
        return Err(ExrError(
            "only single-part scanline files are supported".to_owned(),
        ));
    }
    let mut channels: Vec<(String, i32)> = Vec::new();
    let mut window = None;
    loop {
        let name = r.string()?;
        if name.is_empty() {
            break;
        }
        let _kind = r.string()?;
        let size = r.i32()? as usize;
        let value = r.take(size)?;
        match name {
            "channels" => {
                let mut c = Reader {
                    bytes: value,
                    at: 0,
                };
                loop {
                    let channel = c.string()?;
                    if channel.is_empty() {
                        break;
                    }
                    let pixel_type = c.i32()?;
                    c.take(12)?;
                    channels.push((channel.to_owned(), pixel_type));
                }
            }
            "compression" if value != [0] => {
                return Err(ExrError("compressed files are not supported".to_owned()));
            }
            "dataWindow" => {
                let mut c = Reader {
                    bytes: value,
                    at: 0,
                };
                window = Some([c.i32()?, c.i32()?, c.i32()?, c.i32()?]);
            }
            _ => {}
        }
    }
    let [x0, y0, x1, y1] = window.ok_or_else(|| ExrError("no dataWindow".to_owned()))?;
    let (w, h) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize);
    if channels.is_empty() || channels.iter().any(|(_, t)| !matches!(t, 1 | 2)) {
        return Err(ExrError(
            "only HALF and FLOAT channels are supported".to_owned(),
        ));
    }
    let offsets: Vec<usize> = (0..h)
        .map(|_| Ok(u64::from_le_bytes(r.take(8)?.try_into().expect("8 bytes")) as usize))
        .collect::<Result<_, ExrError>>()?;
    let count = channels.len();
    let mut data = vec![0f32; w * h * count];
    for offset in offsets {
        let mut b = Reader { bytes, at: offset };
        let y = (b.i32()? - y0) as usize;
        let _size = b.i32()?;
        if y >= h {
            return Err(ExrError("scanline out of range".to_owned()));
        }
        for (c, (_, pixel_type)) in channels.iter().enumerate() {
            for x in 0..w {
                data[(y * w + x) * count + c] = if *pixel_type == 1 {
                    f16_to_f32(u16::from_le_bytes(b.take(2)?.try_into().expect("2 bytes")))
                } else {
                    f32::from_le_bytes(b.take(4)?.try_into().expect("4 bytes"))
                };
            }
        }
    }
    Ok(ImageF32 {
        width: w as u32,
        height: h as u32,
        channels: channels.into_iter().map(|(n, _)| n).collect(),
        data,
    })
}

/// Reads an EXR file (see [`decode`]).
pub fn load(path: &Path) -> Result<ImageF32, ExrError> {
    let bytes = std::fs::read(path).map_err(|e| ExrError(format!("{}: {e}", path.display())))?;
    decode(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_conversion_matches_ieee_reference_values() {
        for (value, bits) in [
            (0.0f32, 0x0000u16),
            (-0.0, 0x8000),
            (1.0, 0x3C00),
            (-2.0, 0xC000),
            (0.5, 0x3800),
            (65504.0, 0x7BFF),
            (65520.0, 0x7C00), // rounds to infinity
            (f32::INFINITY, 0x7C00),
            (6.103_515_6e-5, 0x0400), // smallest normal
            (5.960_464_5e-8, 0x0001), // smallest subnormal
            (2.980_232_2e-8, 0x0000), // half of it: ties to even (0)
            (1.000_488_3, 0x3C00),    // halfway between 1 and next: ties to even
            (1.000_976_6, 0x3C01),
            (0.333_333_34, 0x3555),
        ] {
            assert_eq!(f32_to_f16(value), bits, "{value}");
        }
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
        // Every finite half survives a round trip exactly.
        for bits in 0..=u16::MAX {
            let v = f16_to_f32(bits);
            if v.is_finite() {
                assert_eq!(f32_to_f16(v), bits, "{bits:#06x}");
            }
        }
    }

    fn sample() -> ImageF32 {
        let (w, h) = (7, 5);
        let data = (0..w * h * 4)
            .map(|i| (i as f32 * 0.37).sin() * 40.0 + if i % 9 == 0 { 1e-6 } else { 0.0 })
            .collect();
        ImageF32::rgba(w, h, data)
    }

    #[test]
    fn float_files_round_trip_exactly() {
        let image = sample();
        let back = decode(&encode(&image, ExrPixel::Float)).expect("decode");
        // Channels come back in EXR (sorted) order.
        assert_eq!(back.channels, ["A", "B", "G", "R"]);
        for y in 0..image.height {
            for x in 0..image.width {
                for (c, name) in ["R", "G", "B", "A"].iter().enumerate() {
                    let bc = back
                        .channels
                        .iter()
                        .position(|n| n == name)
                        .expect("channel");
                    assert_eq!(back.get(x, y, bc).to_bits(), image.get(x, y, c).to_bits());
                }
            }
        }
    }

    #[test]
    fn half_files_round_trip_within_half_precision() {
        let image = sample();
        let back = decode(&encode(&image, ExrPixel::Half)).expect("decode");
        let r = back.channels.iter().position(|n| n == "R").expect("R");
        for y in 0..image.height {
            for x in 0..image.width {
                let (a, b) = (image.get(x, y, 0), back.get(x, y, r));
                assert!((a - b).abs() <= a.abs() / 1024.0 + 1e-7, "{a} vs {b}");
            }
        }
        let gray = ImageF32::luminance(3, 2, vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        let back = decode(&encode(&gray, ExrPixel::Half)).expect("decode");
        assert_eq!(back, gray, "small integers are exact in half");
    }

    #[test]
    fn foreign_or_damaged_files_are_rejected() {
        assert!(decode(b"not an exr").is_err());
        let mut bytes = encode(&sample(), ExrPixel::Float);
        bytes.truncate(bytes.len() - 10);
        assert!(decode(&bytes).is_err());
        let mut compressed = encode(&sample(), ExrPixel::Float);
        let at = compressed
            .windows(12)
            .position(|w| w == b"compression\0")
            .expect("attribute");
        let value = at + 12 + "compression".len() + 1 + 4;
        compressed[value] = 3; // ZIP
        assert!(decode(&compressed).is_err());
    }
}
