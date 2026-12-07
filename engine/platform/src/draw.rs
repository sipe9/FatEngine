//! Presentation-side 2D drawing: a draw list built by the game each frame and rasterized by the
//! surface's presenter, plus captured images (screenshots).
//!
//! The presenter is a **temporary** CPU/GDI path until the M2 swapchain; the draw-list API stays
//! as the debug-overlay interface afterwards.

use std::io::Write;

/// Linear RGB color, channels in [0, 1].
pub type LinearRgb = [f32; 3];

/// One drawing command. Coordinates are physical pixels, origin top-left.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCmd {
    Clear(LinearRgb),
    Rect {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        color: LinearRgb,
    },
    Text {
        x: i32,
        y: i32,
        /// Glyph cell height in pixels.
        size: u32,
        color: LinearRgb,
        text: String,
    },
    /// An anti-aliased line `width` pixels wide (sub-pixel positions; the GPU overlay only).
    Line {
        a: [f32; 2],
        b: [f32; 2],
        width: f32,
        color: LinearRgb,
        alpha: f32,
    },
    /// A filled triangle (sub-pixel positions; the GPU overlay only).
    Triangle {
        points: [[f32; 2]; 3],
        color: LinearRgb,
        alpha: f32,
    },
}

/// The commands of one frame, in painter's order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DrawList {
    pub cmds: Vec<DrawCmd>,
}

impl DrawList {
    pub fn clear(&mut self, color: LinearRgb) {
        self.cmds.push(DrawCmd::Clear(color));
    }

    pub fn rect(&mut self, x: i32, y: i32, width: u32, height: u32, color: LinearRgb) {
        self.cmds.push(DrawCmd::Rect {
            x,
            y,
            width,
            height,
            color,
        });
    }

    pub fn text(&mut self, x: i32, y: i32, size: u32, color: LinearRgb, text: impl Into<String>) {
        self.cmds.push(DrawCmd::Text {
            x,
            y,
            size,
            color,
            text: text.into(),
        });
    }

    pub fn line(&mut self, a: [f32; 2], b: [f32; 2], width: f32, color: LinearRgb, alpha: f32) {
        self.cmds.push(DrawCmd::Line {
            a,
            b,
            width,
            color,
            alpha,
        });
    }

    pub fn triangle(&mut self, points: [[f32; 2]; 3], color: LinearRgb, alpha: f32) {
        self.cmds.push(DrawCmd::Triangle {
            points,
            color,
            alpha,
        });
    }

    pub fn is_empty(&self) -> bool {
        self.cmds.is_empty()
    }

    pub fn reset(&mut self) {
        self.cmds.clear();
    }
}

/// Linear [0, 1] to 8-bit sRGB (the display encoding of the presented image).
pub fn linear_to_srgb8(value: f32) -> u8 {
    let v = value.clamp(0.0, 1.0);
    let encoded = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0 + 0.5) as u8
}

/// A linear color as 8-bit sRGB.
pub fn to_srgb8(color: LinearRgb) -> [u8; 3] {
    [
        linear_to_srgb8(color[0]),
        linear_to_srgb8(color[1]),
        linear_to_srgb8(color[2]),
    ]
}

/// An 8-bit sRGB RGBA image (top-down rows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }

    /// Encodes as PNG.
    pub fn encode_png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
            let mut writer = encoder.write_header().expect("png header into memory");
            writer
                .write_image_data(&self.rgba)
                .expect("png data into memory");
        }
        out
    }

    /// Writes a PNG file.
    pub fn save_png(&self, path: &std::path::Path) -> std::io::Result<()> {
        std::fs::File::create(path)?.write_all(&self.encode_png())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srgb_encoding_matches_reference_values() {
        assert_eq!(linear_to_srgb8(0.0), 0);
        assert_eq!(linear_to_srgb8(1.0), 255);
        assert_eq!(linear_to_srgb8(0.5), 188);
        assert_eq!(linear_to_srgb8(0.05), 63);
        assert_eq!(linear_to_srgb8(2.0), 255, "clamped");
    }

    #[test]
    fn png_round_trip_header() {
        let image = Image {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 255],
        };
        let png = image.encode_png();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(image.pixel(1, 0), [0, 255, 0, 255]);
    }
}
