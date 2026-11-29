//! Flip-model swapchain for a Win32 window.

use fe_rhi::{Format, Result, RhiError};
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
        })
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
