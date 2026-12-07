//! Offscreen canvas that rasterizes a [`DrawList`] and can be captured as an [`Image`].
//!
//! Win64: a GDI memory DC with a 32-bit top-down DIB section. Fills are written straight into
//! the DIB, text goes through GDI (`TextOutW`). Other platforms: a plain pixel buffer without
//! text (until the M2 renderer replaces this path everywhere).

use crate::PlatformError;
use crate::draw::{DrawCmd, DrawList, Image, to_srgb8};

/// Packs sRGB8 into the canvas pixel format (BGRA in memory, opaque).
fn pack(rgb: [u8; 3]) -> u32 {
    u32::from(rgb[2]) | (u32::from(rgb[1]) << 8) | (u32::from(rgb[0]) << 16) | 0xFF00_0000
}

fn unpack_to_rgba(px: u32) -> [u8; 4] {
    [(px >> 16) as u8, (px >> 8) as u8, px as u8, 255]
}

/// Fills a clipped rectangle in a `width`×`height` pixel slice.
fn fill(pixels: &mut [u32], width: u32, height: u32, rect: (i32, i32, u32, u32), value: u32) {
    let (x, y, w, h) = rect;
    let x0 = x.clamp(0, width as i32) as usize;
    let y0 = y.clamp(0, height as i32) as usize;
    let x1 = (x.saturating_add(w as i32)).clamp(0, width as i32) as usize;
    let y1 = (y.saturating_add(h as i32)).clamp(0, height as i32) as usize;
    for row in y0..y1 {
        let start = row * width as usize;
        pixels[start + x0..start + x1].fill(value);
    }
}

#[cfg(windows)]
pub use gdi::Canvas;

#[cfg(not(windows))]
pub use software::Canvas;

#[cfg(windows)]
mod gdi {
    use std::ffi::c_void;

    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{
        ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, FF_MODERN, FIXED_PITCH, FW_NORMAL, GdiFlush, HBITMAP, HDC, HFONT,
        HGDIOBJ, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
    };
    use windows::core::w;

    use super::*;

    /// GDI-backed canvas. Owns its DC and bitmap; single-threaded (`!Send`).
    pub struct Canvas {
        width: u32,
        height: u32,
        dc: HDC,
        bitmap: HBITMAP,
        previous: HGDIOBJ,
        bits: *mut u32,
        fonts: Vec<(u32, HFONT)>,
    }

    impl std::fmt::Debug for Canvas {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Canvas")
                .field("width", &self.width)
                .field("height", &self.height)
                .finish_non_exhaustive()
        }
    }

    fn create_bitmap(
        dc: HDC,
        width: u32,
        height: u32,
    ) -> Result<(HBITMAP, *mut u32), PlatformError> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // negative: top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        // SAFETY: `info` describes a 32-bit DIB; `bits` receives the pixel pointer owned by the
        // returned bitmap.
        let bitmap =
            unsafe { CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
                .map_err(|e| PlatformError::Os(format!("CreateDIBSection: {e}")))?;
        if bits.is_null() {
            return Err(PlatformError::Os(
                "CreateDIBSection returned no pixels".to_owned(),
            ));
        }
        Ok((bitmap, bits.cast()))
    }

    impl Canvas {
        pub fn new(width: u32, height: u32) -> Result<Canvas, PlatformError> {
            let (width, height) = (width.max(1), height.max(1));
            // SAFETY: a memory DC compatible with the screen; released in Drop.
            let dc = unsafe { CreateCompatibleDC(None) };
            if dc.is_invalid() {
                return Err(PlatformError::Os("CreateCompatibleDC failed".to_owned()));
            }
            let (bitmap, bits) = match create_bitmap(dc, width, height) {
                Ok(b) => b,
                Err(e) => {
                    // SAFETY: deleting the DC created above.
                    let _ = unsafe { DeleteDC(dc) };
                    return Err(e);
                }
            };
            // SAFETY: selecting our bitmap into our DC; the previous object is restored in Drop.
            let previous = unsafe { SelectObject(dc, bitmap.into()) };
            // SAFETY: plain DC state setters on our DC.
            unsafe {
                SetBkMode(dc, TRANSPARENT);
            }
            Ok(Canvas {
                width,
                height,
                dc,
                bitmap,
                previous,
                bits,
                fonts: Vec::new(),
            })
        }

        pub fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        pub(crate) fn dc(&self) -> HDC {
            self.dc
        }

        /// Resizes (contents are discarded when the size changes).
        pub fn resize(&mut self, width: u32, height: u32) -> Result<(), PlatformError> {
            let (width, height) = (width.max(1), height.max(1));
            if (width, height) == (self.width, self.height) {
                return Ok(());
            }
            let (bitmap, bits) = create_bitmap(self.dc, width, height)?;
            // SAFETY: swap the selected bitmap, then delete the old one (no longer selected).
            unsafe {
                SelectObject(self.dc, bitmap.into());
                let _ = DeleteObject(self.bitmap.into());
            }
            self.bitmap = bitmap;
            self.bits = bits;
            self.width = width;
            self.height = height;
            Ok(())
        }

        fn pixels(&mut self) -> &mut [u32] {
            // SAFETY: GDI may still be drawing into the DIB; flush before direct access. `bits`
            // points to width*height u32 pixels owned by `bitmap`, which lives as long as self.
            unsafe {
                let _ = GdiFlush();
                std::slice::from_raw_parts_mut(self.bits, (self.width * self.height) as usize)
            }
        }

        fn font(&mut self, size: u32) -> HFONT {
            if let Some((_, font)) = self.fonts.iter().find(|(s, _)| *s == size) {
                return *font;
            }
            // SAFETY: creating a font object; deleted in Drop.
            let font = unsafe {
                CreateFontW(
                    -(size as i32),
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    (FF_MODERN.0 | FIXED_PITCH.0) as u32,
                    w!("Consolas"),
                )
            };
            self.fonts.push((size, font));
            font
        }

        pub fn render(&mut self, list: &DrawList) {
            let (width, height) = (self.width, self.height);
            for cmd in &list.cmds {
                match cmd {
                    DrawCmd::Clear(color) => self.pixels().fill(pack(to_srgb8(*color))),
                    DrawCmd::Rect {
                        x,
                        y,
                        width: w,
                        height: h,
                        color,
                    } => fill(
                        self.pixels(),
                        width,
                        height,
                        (*x, *y, *w, *h),
                        pack(to_srgb8(*color)),
                    ),
                    DrawCmd::Text {
                        x,
                        y,
                        size,
                        color,
                        text,
                    } => {
                        let font = self.font((*size).max(1));
                        let [r, g, b] = to_srgb8(*color);
                        let wide: Vec<u16> = text.encode_utf16().collect();
                        // SAFETY: drawing into our own DC with a font we own.
                        unsafe {
                            SelectObject(self.dc, font.into());
                            SetTextColor(
                                self.dc,
                                COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)),
                            );
                            let _ = TextOutW(self.dc, *x, *y, &wide);
                        }
                    }
                    // Lines and triangles are for the GPU overlay (editor gizmos).
                    DrawCmd::Line { .. } | DrawCmd::Triangle { .. } => {}
                }
            }
            // SAFETY: make sure all GDI drawing has landed before anyone reads or blits.
            let _ = unsafe { GdiFlush() };
        }

        /// The rasterized frame: `width * height` pixels, rows top-down, BGRA8 in memory
        /// (`DXGI_FORMAT_B8G8R8A8_UNORM`), sRGB-encoded, opaque.
        pub fn pixels_bgra(&mut self) -> &[u32] {
            self.pixels()
        }

        pub fn capture(&mut self) -> Image {
            let (width, height) = (self.width, self.height);
            let rgba = self
                .pixels()
                .iter()
                .flat_map(|px| unpack_to_rgba(*px))
                .collect();
            Image {
                width,
                height,
                rgba,
            }
        }
    }

    impl Drop for Canvas {
        fn drop(&mut self) {
            // SAFETY: restore the original bitmap, then delete everything we created.
            unsafe {
                SelectObject(self.dc, self.previous);
                let _ = DeleteObject(self.bitmap.into());
                for (_, font) in self.fonts.drain(..) {
                    let _ = DeleteObject(font.into());
                }
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

#[cfg(not(windows))]
mod software {
    use super::*;

    /// Pixel-buffer canvas (no text).
    #[derive(Debug)]
    pub struct Canvas {
        width: u32,
        height: u32,
        pixels: Vec<u32>,
    }

    impl Canvas {
        pub fn new(width: u32, height: u32) -> Result<Canvas, PlatformError> {
            let (width, height) = (width.max(1), height.max(1));
            Ok(Canvas {
                width,
                height,
                pixels: vec![0xFF00_0000; (width * height) as usize],
            })
        }

        pub fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        pub fn resize(&mut self, width: u32, height: u32) -> Result<(), PlatformError> {
            *self = Canvas::new(width, height)?;
            Ok(())
        }

        pub fn render(&mut self, list: &DrawList) {
            for cmd in &list.cmds {
                match cmd {
                    DrawCmd::Clear(color) => self.pixels.fill(pack(to_srgb8(*color))),
                    DrawCmd::Rect {
                        x,
                        y,
                        width,
                        height,
                        color,
                    } => fill(
                        &mut self.pixels,
                        self.width,
                        self.height,
                        (*x, *y, *width, *height),
                        pack(to_srgb8(*color)),
                    ),
                    DrawCmd::Text { .. } | DrawCmd::Line { .. } | DrawCmd::Triangle { .. } => {}
                }
            }
        }

        /// The rasterized frame: `width * height` pixels, rows top-down, BGRA8 in memory,
        /// sRGB-encoded, opaque.
        pub fn pixels_bgra(&mut self) -> &[u32] {
            &self.pixels
        }

        pub fn capture(&mut self) -> Image {
            Image {
                width: self.width,
                height: self.height,
                rgba: self
                    .pixels
                    .iter()
                    .flat_map(|px| unpack_to_rgba(*px))
                    .collect(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_rect_and_capture() {
        let mut canvas = Canvas::new(64, 32).expect("canvas");
        let mut list = DrawList::default();
        list.clear([0.05, 0.07, 0.1]);
        list.rect(-5, 10, 20, 5, [1.0, 0.0, 0.0]); // clipped on the left
        canvas.render(&list);
        let image = canvas.capture();
        assert_eq!((image.width, image.height), (64, 32));
        assert_eq!(image.pixel(40, 2), [63, 75, 89, 255]);
        assert_eq!(image.pixel(0, 12), [255, 0, 0, 255]);
        assert_eq!(
            image.pixel(15, 12),
            [63, 75, 89, 255],
            "rect ends at x = 15"
        );
    }

    #[test]
    fn resize_changes_capture_size() {
        let mut canvas = Canvas::new(10, 10).expect("canvas");
        canvas.resize(0, 7).expect("resize"); // zero clamps to 1
        assert_eq!(canvas.size(), (1, 7));
        assert_eq!(canvas.capture().rgba.len(), 7 * 4);
    }

    #[cfg(windows)]
    #[test]
    fn text_draws_pixels() {
        let mut canvas = Canvas::new(200, 40).expect("canvas");
        let mut list = DrawList::default();
        list.clear([0.0, 0.0, 0.0]);
        list.text(4, 4, 24, [1.0, 1.0, 1.0], "FatEngine");
        canvas.render(&list);
        let image = canvas.capture();
        let lit = image.rgba.chunks(4).filter(|p| p[0] > 128).count();
        assert!(lit > 50, "expected glyph pixels, found {lit}");
    }
}
