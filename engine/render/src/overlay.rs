//! GPU 2D overlay (M2.5): a `DrawList` (clears, rectangles, text, lines, triangles) rendered with one instanced
//! draw of `Engine/Shaders/Overlay`, with text from a cooked distance-field font.

use std::sync::Arc;

use fe_asset::font::FontAsset;
use fe_asset::shader::{ShaderLibrary, ShaderStage};
use fe_gpu_types::{GpuType, bytes_of};
use fe_platform::{DrawCmd, DrawList};
use fe_rhi::{
    AddressMode, BlendMode, BufferView, CullMode, Filter, Format, MemoryKind, QueueKind, Result,
    RhiError, TextureLayout,
};
use fe_rhi_d3d12::{
    CommandList, Descriptor, Device, GraphicsPipeline, GraphicsPipelineDesc, GraphicsShaders,
    RenderTargetView, Texture, UploadRing,
};

use crate::types::{OverlayInstance, OverlayParams};

/// Shader library of the overlay.
pub const OVERLAY_LIBRARY: &str = "Engine/Shaders/Overlay";
/// Font of the overlay's text.
pub const OVERLAY_FONT: &str = "Engine/Fonts/Mono";
/// Upload memory for overlay instances (all frames in flight): 64 K quads.
const RING_BYTES: u64 = 4 * 1024 * 1024;
const KIND_SOLID: u32 = 0;
const KIND_GLYPH: u32 = 1;
/// `rect`: the ends; `uv.x`: half the width.
const KIND_LINE: u32 = 2;
/// `rect.xy`, `rect.zw`, `uv.xy`: the corners.
const KIND_TRIANGLE: u32 = 3;

fn invalid(message: String) -> RhiError {
    RhiError::Api {
        call: "overlay",
        code: 0,
        message,
    }
}

fn entry<'a>(library: &'a ShaderLibrary, name: &str, stage: ShaderStage) -> Result<&'a [u8]> {
    let e = library
        .entry(name, 0)
        .ok_or_else(|| invalid(format!("{OVERLAY_LIBRARY} has no entry '{name}'")))?;
    if e.stage != stage {
        return Err(invalid(format!(
            "{OVERLAY_LIBRARY} entry '{name}' is not a {stage:?} shader"
        )));
    }
    Ok(&e.bytecode)
}

fn build_pipeline(
    device: &Device,
    library: &ShaderLibrary,
    format: Format,
) -> Result<GraphicsPipeline> {
    device.create_graphics_pipeline(&GraphicsPipelineDesc {
        name: OVERLAY_LIBRARY,
        shaders: GraphicsShaders::Vertex {
            vertex: entry(library, "vs", ShaderStage::Vertex)?,
            pixel: entry(library, "ps", ShaderStage::Pixel)?,
        },
        color_formats: &[format],
        blend: BlendMode::Alpha,
        cull: CullMode::None,
        depth: None,
    })
}

/// Lays a draw list out as overlay quads for a `width × height` target.
/// Lays out `list` as quads. With `background`, the frame starts black and `Clear` commands
/// fill it; without (drawing over the 3D scene), clears are skipped.
pub fn layout(
    list: &DrawList,
    font: &FontAsset,
    size: (u32, u32),
    background: bool,
    out: &mut Vec<OverlayInstance>,
) {
    out.clear();
    let solid = |rect: [f32; 4], color: [f32; 3]| OverlayInstance {
        rect,
        uv: [0.0; 4],
        color: [color[0], color[1], color[2], 1.0],
        kind: KIND_SOLID,
        reserved: [0; 3],
    };
    // Every frame starts black: a quad instead of a render target clear (no optimized clear
    // value needed, and draw lists usually begin with their own clear anyway).
    if background {
        out.push(solid([0.0, 0.0, size.0 as f32, size.1 as f32], [0.0; 3]));
    }
    for cmd in &list.cmds {
        match cmd {
            DrawCmd::Clear(color) => {
                if background {
                    out.push(solid([0.0, 0.0, size.0 as f32, size.1 as f32], *color));
                }
            }
            DrawCmd::Rect {
                x,
                y,
                width,
                height,
                color,
            } => {
                let (x, y) = (*x as f32, *y as f32);
                out.push(solid([x, y, x + *width as f32, y + *height as f32], *color));
            }
            DrawCmd::Text {
                x,
                y,
                size: em,
                color,
                text,
            } => {
                let scale = *em as f32 / font.raster_size;
                let baseline = *y as f32 + font.ascent * scale;
                let mut pen = *x as f32;
                for ch in text.chars() {
                    let Some(glyph) = font.glyph_or_fallback(ch) else {
                        continue;
                    };
                    if glyph.size[0] > 0.0 {
                        let x0 = pen + glyph.offset[0] * scale;
                        let y0 = baseline + glyph.offset[1] * scale;
                        out.push(OverlayInstance {
                            rect: [
                                x0,
                                y0,
                                x0 + glyph.size[0] * scale,
                                y0 + glyph.size[1] * scale,
                            ],
                            uv: glyph.uv,
                            color: [color[0], color[1], color[2], 1.0],
                            kind: KIND_GLYPH,
                            reserved: [0; 3],
                        });
                    }
                    pen += glyph.advance * scale;
                }
            }
            DrawCmd::Line {
                a,
                b,
                width,
                color,
                alpha,
            } => out.push(OverlayInstance {
                rect: [a[0], a[1], b[0], b[1]],
                uv: [width.max(0.0) * 0.5, 0.0, 0.0, 0.0],
                color: [color[0], color[1], color[2], *alpha],
                kind: KIND_LINE,
                reserved: [0; 3],
            }),
            DrawCmd::Triangle {
                points: [p0, p1, p2],
                color,
                alpha,
            } => out.push(OverlayInstance {
                rect: [p0[0], p0[1], p1[0], p1[1]],
                uv: [p2[0], p2[1], 0.0, 0.0],
                color: [color[0], color[1], color[2], *alpha],
                kind: KIND_TRIANGLE,
                reserved: [0; 3],
            }),
        }
    }
}

/// Renders draw lists on the GPU.
#[derive(Debug)]
pub struct OverlayRenderer {
    pipeline: GraphicsPipeline,
    digest: [u8; 32],
    format: Format,
    font: FontAsset,
    _atlas: Texture,
    atlas_srv: Descriptor,
    sampler: Descriptor,
    ring: UploadRing,
    instances_srv: Descriptor,
    scratch: Vec<OverlayInstance>,
    /// HDR targets (M6.8): colours written linear times this; 0: sRGB-encoded.
    linear_scale: f32,
}

impl OverlayRenderer {
    /// Builds the pipeline and uploads the font atlas (waits for the upload).
    pub fn new(
        device: &Arc<Device>,
        library: &ShaderLibrary,
        font: FontAsset,
        format: Format,
    ) -> Result<OverlayRenderer> {
        let pipeline = build_pipeline(device, library, format)?;
        let atlas = device.create_texture_2d(
            font.atlas_width,
            font.atlas_height,
            Format::R8Unorm,
            "fe.overlay.font_atlas",
        )?;
        let footprint = device.footprint(&atlas);
        let mut upload = device.create_buffer(
            footprint.total_bytes,
            MemoryKind::Upload,
            "fe.overlay.font_atlas.upload",
        )?;
        {
            let bytes = upload.upload_mut();
            let width = font.atlas_width as usize;
            for (row, src) in font.atlas.chunks_exact(width).enumerate() {
                let at = row * footprint.row_pitch as usize;
                bytes[at..at + width].copy_from_slice(src);
            }
        }
        let mut cmd = device.command_list(QueueKind::Graphics)?;
        cmd.texture_barrier(&atlas, atlas.initial_layout(), TextureLayout::CopyDest);
        cmd.copy_buffer_to_texture(&upload, &footprint, &atlas);
        cmd.texture_barrier(
            &atlas,
            TextureLayout::CopyDest,
            TextureLayout::ShaderResource,
        );
        let done = device.submit(cmd)?;
        device.wait(QueueKind::Graphics, done, 10_000)?;
        let atlas_srv = device.create_texture_srv(&atlas)?;
        let sampler = device.create_sampler(Filter::Linear, AddressMode::Clamp)?;
        let ring = UploadRing::new(device, RING_BYTES, "fe.overlay.instances")?;
        let instances_srv = device.create_buffer_srv(
            ring.buffer(),
            BufferView::Structured {
                stride: OverlayInstance::SIZE as u32,
            },
        )?;
        Ok(OverlayRenderer {
            pipeline,
            digest: library.digest,
            format,
            font,
            _atlas: atlas,
            atlas_srv,
            sampler,
            ring,
            instances_srv,
            scratch: Vec::new(),
            linear_scale: 0.0,
        })
    }

    /// Draws into targets of `format` from now on, colours linear times `linear_scale` (HDR,
    /// M6.8) or sRGB-encoded (0).
    pub fn set_target(
        &mut self,
        device: &Device,
        library: &ShaderLibrary,
        format: Format,
        linear_scale: f32,
    ) -> Result<()> {
        self.pipeline = build_pipeline(device, library, format)?;
        self.digest = library.digest;
        self.format = format;
        self.linear_scale = linear_scale;
        Ok(())
    }

    pub fn font(&self) -> &FontAsset {
        &self.font
    }

    /// Rebuilds the pipeline from a reloaded shader library; `Ok(false)` if it is unchanged.
    /// On error the previous pipeline stays.
    pub fn reload(&mut self, device: &Device, library: &ShaderLibrary) -> Result<bool> {
        if library.digest == self.digest {
            return Ok(false);
        }
        self.pipeline = build_pipeline(device, library, self.format)?;
        self.digest = library.digest;
        Ok(true)
    }

    /// Records the draw list into `target` (in `RenderTarget` layout): fills it black, then
    /// draws every command in order. Call [`OverlayRenderer::submitted`] after submitting.
    pub fn record(
        &mut self,
        device: &Device,
        cmd: &mut CommandList,
        list: &DrawList,
        target: &RenderTargetView,
        background: bool,
    ) -> Result<()> {
        cmd.begin_render(&[target], None);
        layout(
            list,
            &self.font,
            target.size(),
            background,
            &mut self.scratch,
        );
        fe_core::stat_set!("render.overlay_quads", self.scratch.len() as i64);
        if self.scratch.is_empty() {
            return Ok(());
        }
        let bytes = bytes_of(&self.scratch);
        let slice = self
            .ring
            .alloc(device, bytes.len() as u64, OverlayInstance::SIZE as u64)?;
        slice.bytes.copy_from_slice(bytes);
        let first = (slice.offset / OverlayInstance::SIZE as u64) as u32;
        let (width, height) = target.size();
        cmd.set_graphics_pipeline(&self.pipeline);
        cmd.set_constants(&OverlayParams {
            instances: self.instances_srv.index(),
            first,
            atlas: self.atlas_srv.index(),
            sampler: self.sampler.index(),
            viewport: [width as f32, height as f32],
            linear_scale: self.linear_scale,
            reserved: 0.0,
        })
        .map_err(|e| invalid(e.0))?;
        cmd.draw(6, self.scratch.len() as u32);
        Ok(())
    }

    /// The command list that read this frame's instances ends with `fence` (graphics queue).
    pub fn submitted(&mut self, fence: u64) {
        self.ring.submitted(QueueKind::Graphics, fence);
    }
}
