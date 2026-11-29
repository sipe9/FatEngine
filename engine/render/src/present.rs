//! GPU presentation: draw list → frame texture (GPU overlay) → swapchain (or offscreen).
//!
//! Per frame (one graphics command list):
//! 1. Wait until this frame-in-flight slot's previous use has finished on the GPU.
//! 2. Render the draw list into the persistent **frame texture** with the GPU overlay (M2.5;
//!    until then the draw list was rasterized on the CPU and uploaded).
//! 3. Window: copy the frame texture into the current back buffer and present.
//!
//! The frame texture outlives the present, so [`GpuPresenter::capture`] reads back exactly
//! what the GPU produced (with `FLIP_DISCARD`, a presented back buffer may not be read).

use std::sync::Arc;

use fe_asset::font::FontAsset;
use fe_asset::shader::ShaderLibrary;
use fe_platform::{DrawList, Image};
use fe_rhi::{Format, MemoryKind, QueueKind, Result, TextureLayout, TextureUsage};
use fe_rhi_d3d12::{
    Buffer, Device, Footprint, PresentStatus, RenderTargetView, Swapchain, SwapchainDesc, Texture,
};

use crate::overlay::OverlayRenderer;
use crate::profiler::{GpuProfiler, PassTiming};

/// Longest wait for a frame slot or a readback before the GPU counts as hung.
const GPU_TIMEOUT_MS: u32 = 10_000;
/// Format of the frame texture and swapchain (values are sRGB-encoded).
const FRAME_FORMAT: Format = Format::Bgra8Unorm;

/// Where frames go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentTarget {
    /// A Win32 window (`HWND` as an integer).
    Window { hwnd: isize },
    /// No window: render offscreen only (headless runs with a GPU).
    Offscreen,
}

/// Presenter settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresenterDesc {
    pub target: PresentTarget,
    pub width: u32,
    pub height: u32,
    /// Wait for vertical blank when presenting (no tearing).
    pub vsync: bool,
    /// Frames the CPU may record ahead of the GPU (2–3).
    pub frames_in_flight: u32,
}

/// Size-dependent GPU resources, recreated on resize.
#[derive(Debug)]
struct Targets {
    frame: Texture,
    frame_rtv: RenderTargetView,
    frame_layout: TextureLayout,
    footprint: Footprint,
    readback: Option<Buffer>,
}

impl Targets {
    fn create(device: &Device, width: u32, height: u32) -> Result<Targets> {
        let frame = device.create_texture(
            width,
            height,
            FRAME_FORMAT,
            TextureUsage {
                render_target: true,
                ..TextureUsage::default()
            },
            "fe.frame",
        )?;
        let frame_rtv = device.create_render_target_view(&frame)?;
        let footprint = device.footprint(&frame);
        Ok(Targets {
            frame_layout: frame.initial_layout(),
            frame,
            frame_rtv,
            footprint,
            readback: None,
        })
    }
}

/// Presents draw lists through the GPU.
#[derive(Debug)]
pub struct GpuPresenter {
    device: Arc<Device>,
    swapchain: Option<Swapchain>,
    targets: Targets,
    overlay: OverlayRenderer,
    /// Graphics fence of the last frame that used each frame-in-flight slot.
    slots: Vec<u64>,
    size: (u32, u32),
    vsync: bool,
    frames: u64,
    occluded: u64,
    profiler: GpuProfiler,
}

impl GpuPresenter {
    /// `overlay_library` is `Engine/Shaders/Overlay`, `font` the overlay text font.
    pub fn new(
        device: Arc<Device>,
        desc: PresenterDesc,
        overlay_library: &ShaderLibrary,
        font: FontAsset,
    ) -> Result<GpuPresenter> {
        let (width, height) = (desc.width.max(1), desc.height.max(1));
        let swapchain = match desc.target {
            PresentTarget::Window { hwnd } => Some(device.create_swapchain(
                hwnd,
                SwapchainDesc {
                    width,
                    height,
                    format: FRAME_FORMAT,
                    buffers: 3,
                },
            )?),
            PresentTarget::Offscreen => None,
        };
        let targets = Targets::create(&device, width, height)?;
        let slots = vec![0; desc.frames_in_flight.clamp(1, 3) as usize];
        let profiler = GpuProfiler::new(&device, slots.len(), 8)?;
        let overlay = OverlayRenderer::new(&device, overlay_library, font, FRAME_FORMAT)?;
        let presenter = GpuPresenter {
            device,
            swapchain,
            targets,
            overlay,
            slots,
            size: (width, height),
            vsync: desc.vsync,
            frames: 0,
            occluded: 0,
            profiler,
        };
        tracing::info!(
            presenter = presenter.name(),
            width,
            height,
            vsync = desc.vsync,
            frames_in_flight = presenter.slots.len(),
            tearing = presenter
                .swapchain
                .as_ref()
                .is_some_and(Swapchain::tearing_supported),
            "presenter ready"
        );
        Ok(presenter)
    }

    /// `d3d12-swapchain` or `d3d12-offscreen`.
    pub fn name(&self) -> &'static str {
        if self.swapchain.is_some() {
            "d3d12-swapchain"
        } else {
            "d3d12-offscreen"
        }
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Frames presented so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Per-pass GPU timings of recent frames (`overlay`, `blit`).
    pub fn gpu_timings(&self) -> Vec<PassTiming> {
        self.profiler.timings()
    }

    /// The GPU pass profiler (e.g. to record every sample for a perf report).
    pub fn profiler_mut(&mut self) -> &mut GpuProfiler {
        &mut self.profiler
    }

    /// Frames the window did not show (hidden, minimized, covered).
    pub fn occluded_frames(&self) -> u64 {
        self.occluded
    }

    /// Rebuilds the overlay pipeline from a reloaded `Engine/Shaders/Overlay`; `Ok(false)` if
    /// unchanged. On error the previous pipeline stays.
    pub fn reload_overlay(&mut self, library: &ShaderLibrary) -> Result<bool> {
        self.overlay.reload(&self.device, library)
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.device.wait_idle(GPU_TIMEOUT_MS)?;
        if let Some(swapchain) = &mut self.swapchain {
            swapchain.resize(&self.device, width, height)?;
        }
        // The old frame texture is released once the GPU is done (deferred destruction).
        self.targets = Targets::create(&self.device, width, height)?;
        self.size = (width, height);
        tracing::debug!(width, height, "presenter resized");
        Ok(())
    }

    /// Renders and presents one frame at `size` (the surface's client size). A zero-sized
    /// surface (minimized window) skips the frame.
    pub fn present(&mut self, list: &DrawList, size: (u32, u32)) -> Result<()> {
        fe_core::profile_scope!("gpu present");
        if size.0 == 0 || size.1 == 0 {
            return Ok(());
        }
        if size != self.size {
            self.resize(size.0, size.1)?;
        }
        let slot = (self.frames % self.slots.len() as u64) as usize;
        self.device
            .wait(QueueKind::Graphics, self.slots[slot], GPU_TIMEOUT_MS)?;
        self.profiler.begin_frame(slot);

        let mut cmd = self.device.command_list(QueueKind::Graphics)?;
        let t = &mut self.targets;
        self.profiler.begin(&mut cmd, "overlay");
        cmd.texture_barrier(&t.frame, t.frame_layout, TextureLayout::RenderTarget);
        self.overlay
            .record(&self.device, &mut cmd, list, &t.frame_rtv)?;
        cmd.texture_barrier(
            &t.frame,
            TextureLayout::RenderTarget,
            TextureLayout::CopySource,
        );
        self.profiler.end(&mut cmd);
        t.frame_layout = TextureLayout::CopySource;
        if let Some(swapchain) = &self.swapchain {
            let back = swapchain.current();
            self.profiler.begin(&mut cmd, "blit");
            cmd.texture_barrier(back, TextureLayout::Present, TextureLayout::CopyDest);
            cmd.copy_texture(back, &t.frame);
            cmd.texture_barrier(back, TextureLayout::CopyDest, TextureLayout::Present);
            self.profiler.end(&mut cmd);
        }
        self.profiler.end_frame(&mut cmd);
        let fence = self.device.submit(cmd)?;
        self.slots[slot] = fence;
        self.overlay.submitted(fence);

        if let Some(swapchain) = &self.swapchain
            && swapchain.present(&self.device, self.vsync)? == PresentStatus::Occluded
        {
            self.occluded += 1;
            fe_core::stat_add!("render.occluded", 1);
        }
        self.frames += 1;
        fe_core::stat_add!("render.frames", 1);
        self.device.collect_retired();
        Ok(())
    }

    /// The last presented frame, read back from the GPU (`None` before the first frame).
    pub fn capture(&mut self) -> Result<Option<Image>> {
        if self.frames == 0 {
            return Ok(None);
        }
        fe_core::profile_scope!("gpu capture");
        let t = &mut self.targets;
        if t.readback.is_none() {
            t.readback = Some(self.device.create_buffer(
                t.footprint.total_bytes,
                MemoryKind::Readback,
                "fe.frame.readback",
            )?);
        }
        let readback = t.readback.as_ref().expect("created above");
        let mut cmd = self.device.command_list(QueueKind::Graphics)?;
        debug_assert_eq!(t.frame_layout, TextureLayout::CopySource);
        cmd.copy_texture_to_buffer(&t.frame, readback, &t.footprint);
        let done = self.device.submit(cmd)?;
        self.device
            .wait(QueueKind::Graphics, done, GPU_TIMEOUT_MS)?;

        let (width, height) = self.size;
        let bytes = readback.readback();
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height as usize {
            let row =
                &bytes[y * t.footprint.row_pitch as usize..][..t.footprint.row_bytes as usize];
            for bgra in row.as_chunks::<4>().0 {
                rgba.extend_from_slice(&[bgra[2], bgra[1], bgra[0], 255]);
            }
        }
        Ok(Some(Image {
            width,
            height,
            rgba,
        }))
    }
}

impl Drop for GpuPresenter {
    fn drop(&mut self) {
        // Resources (and the swapchain) must outlive the GPU work that uses them.
        if let Err(e) = self.device.wait_idle(GPU_TIMEOUT_MS) {
            tracing::warn!("GPU did not go idle before the presenter shut down: {e}");
        }
    }
}
