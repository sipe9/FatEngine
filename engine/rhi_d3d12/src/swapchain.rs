//! Flip-model swapchains: for a Win32 window, or for composition (a DirectComposition visual's
//! content, e.g. editor viewports under a web UI; D-018).

use fe_rhi::{ColorSpace, Format, Result, RhiError};
use windows::Win32::Foundation::{DXGI_STATUS_OCCLUDED, HWND};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_FEATURE_PRESENT_ALLOW_TEARING, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
    DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory5, IDXGISwapChain4,
};
use windows::core::{BOOL, Interface};

use crate::Device;
use crate::resource::{Texture, dxgi_format};
use crate::util::{api, set_name};

/// Swapchain parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapchainDesc {
    pub width: u32,
    pub height: u32,
    pub format: Format,
    /// Back buffers (2–3). Frames in flight are paced separately with fences.
    pub buffers: u32,
}

/// Whether a presented frame reached the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentStatus {
    Shown,
    /// Window hidden, minimized or covered; the frame was still processed.
    Occluded,
}

/// A flip-model (`FLIP_DISCARD`) swapchain. Back buffers start and end each frame in
/// `TextureLayout::Present`.
#[derive(Debug)]
pub struct Swapchain {
    raw: IDXGISwapChain4,
    buffers: Vec<Texture>,
    desc: SwapchainDesc,
    flags: DXGI_SWAP_CHAIN_FLAG,
    tearing: bool,
    /// Frame-latency waitable (composition swapchains), as a raw handle.
    waitable: Option<isize>,
    /// Set by a resize: `ResizeBuffers` leaves the waitable unsignaled for the next frame, so
    /// that frame does not wait.
    skip_wait: std::cell::Cell<bool>,
}

fn tearing_supported(device: &Device) -> bool {
    let Ok(factory5) = device.factory().cast::<IDXGIFactory5>() else {
        return false;
    };
    let mut allowed = BOOL(0);
    // SAFETY: the feature takes a BOOL out-parameter of the given size.
    let ok = unsafe {
        factory5.CheckFeatureSupport(
            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
            (&raw mut allowed).cast(),
            size_of::<BOOL>() as u32,
        )
    };
    ok.is_ok() && allowed.as_bool()
}

impl Swapchain {
    pub(crate) fn create(device: &Device, hwnd: isize, desc: SwapchainDesc) -> Result<Swapchain> {
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        let tearing = tearing_supported(device);
        let flags = if tearing {
            DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING
        } else {
            DXGI_SWAP_CHAIN_FLAG(0)
        };
        let dxgi_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: desc.width.max(1),
            Height: desc.height.max(1),
            Format: dxgi_format(desc.format),
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: desc.buffers.clamp(2, 4),
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: flags.0 as u32,
        };
        let queue = device.queue(fe_rhi::QueueKind::Graphics).raw();
        // SAFETY: valid factory, queue and window; the descriptor outlives the call.
        let swapchain = unsafe {
            device
                .factory()
                .CreateSwapChainForHwnd(queue, hwnd, &dxgi_desc, None, None)
        }
        .map_err(api("IDXGIFactory2::CreateSwapChainForHwnd"))?;
        // The engine owns fullscreen handling (borderless windows); no DXGI Alt+Enter.
        // SAFETY: valid factory and window.
        let _ = unsafe {
            device
                .factory()
                .MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)
        };
        let raw: IDXGISwapChain4 = swapchain.cast().map_err(api("cast IDXGISwapChain4"))?;
        let desc = SwapchainDesc {
            width: dxgi_desc.Width,
            height: dxgi_desc.Height,
            buffers: dxgi_desc.BufferCount,
            ..desc
        };
        let buffers = fetch_buffers(&raw, &desc)?;
        Ok(Swapchain {
            raw,
            buffers,
            desc,
            flags,
            tearing,
            waitable: None,
            skip_wait: std::cell::Cell::new(false),
        })
    }

    /// A swapchain for composition: not bound to a window; the caller sets [`Swapchain::raw`]
    /// as the content of a DirectComposition visual. No tearing (composition presents).
    pub(crate) fn create_for_composition(
        device: &Device,
        desc: SwapchainDesc,
    ) -> Result<Swapchain> {
        // A frame-latency waitable lets a low-latency loop start each frame when a buffer is free.
        let flags =
            windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        let dxgi_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: desc.width.max(1),
            Height: desc.height.max(1),
            Format: dxgi_format(desc.format),
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: desc.buffers.clamp(2, 4),
            Scaling: windows::Win32::Graphics::Dxgi::DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: flags.0 as u32,
        };
        let queue = device.queue(fe_rhi::QueueKind::Graphics).raw();
        // SAFETY: valid factory and queue; the descriptor outlives the call.
        let swapchain = unsafe {
            device
                .factory()
                .CreateSwapChainForComposition(queue, &dxgi_desc, None)
        }
        .map_err(api("IDXGIFactory2::CreateSwapChainForComposition"))?;
        let raw: IDXGISwapChain4 = swapchain.cast().map_err(api("cast IDXGISwapChain4"))?;
        // SAFETY: valid swapchain created with the waitable flag.
        unsafe { raw.SetMaximumFrameLatency(1) }
            .map_err(api("IDXGISwapChain2::SetMaximumFrameLatency"))?;
        // SAFETY: as above; the handle lives as long as the swapchain.
        let waitable = unsafe { raw.GetFrameLatencyWaitableObject() };
        let desc = SwapchainDesc {
            width: dxgi_desc.Width,
            height: dxgi_desc.Height,
            buffers: dxgi_desc.BufferCount,
            ..desc
        };
        let buffers = fetch_buffers(&raw, &desc)?;
        Ok(Swapchain {
            raw,
            buffers,
            desc,
            flags,
            tearing: false,
            waitable: Some(waitable.0 as isize),
            skip_wait: std::cell::Cell::new(false),
        })
    }

    /// Composition swapchains: waits (up to `timeout_ms`) until a back buffer may be rendered
    /// (frame latency 1). `false` on timeout. Window swapchains return at once.
    pub fn wait_for_frame(&self, timeout_ms: u32) -> bool {
        let Some(handle) = self.waitable else {
            return true;
        };
        if self.skip_wait.replace(false) {
            return true;
        }
        // SAFETY: the waitable handle belongs to this live swapchain.
        let r = unsafe {
            windows::Win32::System::Threading::WaitForSingleObjectEx(
                windows::Win32::Foundation::HANDLE(handle as *mut core::ffi::c_void),
                timeout_ms,
                true,
            )
        };
        r == windows::Win32::Foundation::WAIT_OBJECT_0
    }

    /// The DXGI swapchain (for a composition visual's content).
    pub fn raw(&self) -> &IDXGISwapChain4 {
        &self.raw
    }

    pub fn size(&self) -> (u32, u32) {
        (self.desc.width, self.desc.height)
    }

    pub fn desc(&self) -> SwapchainDesc {
        self.desc
    }

    /// Whether `present(false)` can tear (variable refresh rate displays).
    pub fn tearing_supported(&self) -> bool {
        self.tearing
    }

    /// Sets the colour space the back buffers' values are in (HDR output: scRGB with
    /// `Rgba16Float` buffers, HDR10 with `Rgb10A2Unorm`); an error if the display path cannot
    /// present it.
    pub fn set_color_space(&self, space: ColorSpace) -> Result<()> {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        };
        let dxgi = match space {
            ColorSpace::Srgb => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            ColorSpace::ScRgb => DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
            ColorSpace::Hdr10 => DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        };
        // SAFETY: plain query on a live swapchain.
        let support = unsafe { self.raw.CheckColorSpaceSupport(dxgi) }
            .map_err(api("IDXGISwapChain3::CheckColorSpaceSupport"))?;
        let present =
            windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0
                as u32;
        if support & present == 0 {
            return Err(RhiError::Api {
                call: "IDXGISwapChain3::SetColorSpace1",
                code: 0,
                message: format!("the display cannot present {space:?}"),
            });
        }
        // SAFETY: a colour space the swapchain reported it supports.
        unsafe { self.raw.SetColorSpace1(dxgi) }.map_err(api("IDXGISwapChain3::SetColorSpace1"))
    }

    /// The display the window is on, if it has HDR turned on: its peak luminance in nits.
    pub fn hdr_display(&self) -> Option<f32> {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        use windows::Win32::Graphics::Dxgi::IDXGIOutput6;
        // SAFETY: plain queries on live objects.
        let output = unsafe { self.raw.GetContainingOutput() }.ok()?;
        let output6: IDXGIOutput6 = output.cast().ok()?;
        // SAFETY: as above.
        let desc = unsafe { output6.GetDesc1() }.ok()?;
        (desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020).then_some(desc.MaxLuminance)
    }

    /// The back buffer for the frame being recorded.
    pub fn current(&self) -> &Texture {
        // SAFETY: plain query.
        let index = unsafe { self.raw.GetCurrentBackBufferIndex() } as usize;
        &self.buffers[index % self.buffers.len()]
    }

    /// Presents the current back buffer. `vsync: false` presents immediately (tearing where
    /// supported).
    pub fn present(&self, device: &Device, vsync: bool) -> Result<PresentStatus> {
        let (interval, flags) = if vsync {
            (1, DXGI_PRESENT(0))
        } else if self.tearing {
            (0, DXGI_PRESENT_ALLOW_TEARING)
        } else {
            (0, DXGI_PRESENT(0))
        };
        // SAFETY: valid swapchain; the back buffer is in the present layout (caller).
        let hr = unsafe { self.raw.Present(interval, flags) };
        if hr == DXGI_STATUS_OCCLUDED {
            return Ok(PresentStatus::Occluded);
        }
        device
            .removal_aware(hr.ok().map_err(api("IDXGISwapChain::Present")))
            .map(|()| PresentStatus::Shown)
    }

    /// Resizes the back buffers. Waits for the GPU to finish with them first.
    pub fn resize(&mut self, device: &Device, width: u32, height: u32) -> Result<()> {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) == self.size() {
            return Ok(());
        }
        device.wait_idle(10_000)?;
        self.buffers.clear(); // every reference must be gone before ResizeBuffers
        // SAFETY: no outstanding back buffer references; same count, format and flags.
        let resized = unsafe {
            self.raw.ResizeBuffers(
                self.desc.buffers,
                width,
                height,
                DXGI_FORMAT_UNKNOWN,
                self.flags,
            )
        };
        device.removal_aware(resized.map_err(api("IDXGISwapChain::ResizeBuffers")))?;
        self.desc.width = width;
        self.desc.height = height;
        self.buffers = fetch_buffers(&self.raw, &self.desc)?;
        self.skip_wait.set(self.waitable.is_some());
        Ok(())
    }
}

fn fetch_buffers(raw: &IDXGISwapChain4, desc: &SwapchainDesc) -> Result<Vec<Texture>> {
    (0..desc.buffers)
        .map(|i| {
            // SAFETY: `i` is below the buffer count.
            let buffer = unsafe { raw.GetBuffer(i) }.map_err(api("IDXGISwapChain::GetBuffer"))?;
            set_name(&buffer, &format!("fe.backbuffer[{i}]"));
            Ok(Texture::wrap(buffer, desc.width, desc.height, desc.format))
        })
        .collect::<Result<Vec<_>>>()
        .map_err(|e: RhiError| e)
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        if let Some(handle) = self.waitable.take() {
            // SAFETY: the waitable handle was returned by GetFrameLatencyWaitableObject and is
            // closed exactly once.
            let _ = unsafe {
                windows::Win32::Foundation::CloseHandle(windows::Win32::Foundation::HANDLE(
                    handle as *mut core::ffi::c_void,
                ))
            };
        }
    }
}
