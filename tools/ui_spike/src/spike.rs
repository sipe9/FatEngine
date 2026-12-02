//! The spike host (see `main.rs`).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fe_asset::Guid;
use fe_asset::font::FontAsset;
use fe_asset::shader::{ShaderEntry, ShaderLibrary, ShaderStage};
use fe_math::{Camera, Vec3};
use fe_platform::{DrawList, Image};
use fe_render::scene::{InstanceField, Scene};
use fe_render::{GpuPresenter, PresentTarget, PresenterDesc};
use fe_rhi::{AdapterSelect, DebugLevel, InstanceDesc};
use fe_rhi_d3d12::{Device, Instance};
use fe_shader::{Dxc, EntryRequest, Stage};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_COLOR, COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
    COREWEBVIEW2_MOUSE_EVENT_KIND, COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS,
    COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC, CreateCoreWebView2EnvironmentWithOptions,
    GetAvailableCoreWebView2BrowserVersionString, ICoreWebView2, ICoreWebView2_3,
    ICoreWebView2CompositionController, ICoreWebView2Controller, ICoreWebView2Controller2,
    ICoreWebView2Environment, ICoreWebView2Environment3,
};
use webview2_com::{
    CreateCoreWebView2CompositionControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
    WebMessageReceivedEventHandler,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionTarget,
    IDCompositionVisual2,
};
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BitBlt, ClientToScreen, CreateCompatibleBitmap,
    CreateCompatibleDC, DEVMODEW, DIB_RGB_COLORS, DeleteDC, DeleteObject, ENUM_CURRENT_SETTINGS,
    EnumDisplaySettingsW, GetDC, GetDIBits, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST,
    MONITORINFOEXW, MonitorFromWindow, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    GWL_STYLE, GetClientRect, HTCLIENT, IDC_ARROW, LoadCursorW, MSG, PM_REMOVE, PeekMessageW,
    PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOW, SWP_FRAMECHANGED, SWP_NOZORDER,
    SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    WM_DESTROY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS,
    WM_SIZE, WNDCLASSW, WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{HSTRING, Interface, PCWSTR, w};

type BoxError = Box<dyn std::error::Error>;

thread_local! {
    /// The composition controller, for the window procedure's input forwarding.
    static COMPOSITION: RefCell<Option<ICoreWebView2CompositionController>> = const { RefCell::new(None) };
    static RESIZED: Cell<bool> = const { Cell::new(true) };
    /// Mouse messages as the window received them, for host-side viewport input.
    static DIRECT: RefCell<Vec<(u32, i32, i32)>> = const { RefCell::new(Vec::new()) };
}

#[derive(Debug, Clone)]
struct Args {
    auto: bool,
    report: PathBuf,
    capture: PathBuf,
    width: i32,
    height: i32,
    gpu: AdapterSelect,
    debug: DebugLevel,
    instances: u32,
}

fn parse_args() -> Result<Args, BoxError> {
    let out = std::env::temp_dir().join("FatEngine").join("ui-spike");
    let mut args = Args {
        auto: false,
        report: out.join("report.json"),
        capture: out.join("overlap.png"),
        width: 1600,
        height: 900,
        gpu: AdapterSelect::Auto,
        debug: DebugLevel::Off,
        instances: 10_000,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--auto" => args.auto = true,
            "--report" => args.report = PathBuf::from(value()?),
            "--capture" => args.capture = PathBuf::from(value()?),
            "--width" => args.width = value()?.parse()?,
            "--height" => args.height = value()?.parse()?,
            "--instances" => args.instances = value()?.parse()?,
            "--gpu" => {
                args.gpu = match value()?.as_str() {
                    "warp" => AdapterSelect::Warp,
                    "auto" => AdapterSelect::Auto,
                    n => AdapterSelect::Index(n.parse()?),
                }
            }
            "--gpu-debug" => {
                args.debug = DebugLevel::parse(&value()?).ok_or("--gpu-debug: off, layer or gbv")?
            }
            "-h" | "--help" => {
                println!(
                    "fe-ui-spike [--auto] [--report FILE] [--capture PNG] [--width PX] [--height PX]\n\
                     \x20           [--instances N] [--gpu auto|warp|INDEX] [--gpu-debug off|layer|gbv]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    Ok(args)
}

/// Engine shaders compiled from the repository (the spike is a dev tool; no cooked content).
fn library(name: &str, entries: &[(&str, Stage, ShaderStage)]) -> Result<ShaderLibrary, BoxError> {
    let content = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content");
    let main = format!("Engine/Shaders/{name}.hlsl");
    let sources = fe_shader::resolve(&main, |logical| {
        let rest = logical
            .strip_prefix("Engine/")
            .ok_or("not engine content")?;
        std::fs::read(content.join(rest)).map_err(|e| e.to_string())
    })?;
    let dxc = Dxc::shared()?;
    let mut out = Vec::new();
    for &(entry, stage, runtime) in entries {
        let request = EntryRequest {
            entry: entry.to_owned(),
            stage,
            defines: BTreeMap::new(),
        };
        out.push(ShaderEntry {
            name: entry.to_owned(),
            function: entry.to_owned(),
            stage: runtime,
            permutation: 0,
            bytecode: dxc.compile(&sources, &request)?.bytecode,
        });
    }
    Ok(ShaderLibrary {
        guid: Guid::from_u128(0x5b1e_0000 + name.len() as u128),
        name: name.to_owned(),
        compiler: "fe-ui-spike".to_owned(),
        features: Vec::new(),
        entries: out,
        digest: [name.len() as u8; 32],
    })
}

fn font() -> Result<FontAsset, BoxError> {
    use fe_cook::font_source::{FontSource, build_font};
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content/Fonts");
    let source = FontSource::parse(
        &std::fs::read_to_string(dir.join("Mono.ffont"))?,
        Path::new("Mono.ffont"),
    )?;
    Ok(build_font(
        &std::fs::read(dir.join(&source.source))?,
        &source,
    )?)
}

/// One engine viewport: a composition presenter, its scene and camera, and its visual.
struct Viewport {
    presenter: GpuPresenter,
    scene: Scene,
    visual: IDCompositionVisual2,
    /// Physical pixels in the window: x, y, width, height (width 0 = hidden).
    rect: (f32, f32, u32, u32),
    yaw: f32,
    pitch: f32,
    distance: f32,
    top_down: bool,
}

impl Viewport {
    fn camera(&self, extent: f32) -> Camera {
        let target = Vec3::new(0.0, 4.0, 0.0);
        let (yaw, pitch) = if self.top_down {
            (self.yaw, 1.45)
        } else {
            (self.yaw, self.pitch)
        };
        let dir = Vec3::new(
            yaw.cos() * pitch.cos(),
            pitch.sin(),
            yaw.sin() * pitch.cos(),
        );
        Camera {
            position: target + dir * self.distance,
            target,
            up: if self.top_down {
                Vec3::new(-yaw.cos(), 0.0, -yaw.sin())
            } else {
                Vec3::Y
            },
            fov_y: 55f32.to_radians(),
            near: 0.5,
            far: extent * 2.0 + 400.0,
        }
    }
}

#[derive(Debug, Default)]
struct Stats {
    frames: u64,
    frame_ms: Vec<f64>,
    latencies_ms: Vec<f64>,
    resizes: u32,
    last_present: Option<Instant>,
}

/// What the automated run is doing.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Warmup {
        until: u64,
    },
    /// `direct`: the host routes viewport input itself (hit test against the viewport and open
    /// popup rectangles); otherwise the web UI routes it back (`postMessage`).
    Latency {
        direct: bool,
        remaining: u32,
        waiting_since: Option<Instant>,
        injected_at: Option<Instant>,
        x: i32,
    },
    OpenMenu {
        at: u64,
    },
    Capture {
        at: u64,
    },
    Resize {
        until: Instant,
    },
    Fullscreen {
        until: Instant,
        started: Instant,
        frames_at_start: u64,
    },
    Done,
}

struct App {
    args: Args,
    hwnd: HWND,
    device: Arc<Device>,
    dcomp: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    viewports: Vec<Viewport>,
    extent: f32,
    inbox: Rc<RefCell<Vec<String>>>,
    stats: Stats,
    dirty_visuals: bool,
    menu_rect: Option<(f64, f64, f64, f64)>,
    dpr: f64,
    report: serde_json::Map<String, serde_json::Value>,
    phase: Phase,
    rng: u64,
    pending_latency: Option<Instant>,
    resize_frame_ms: Vec<f64>,
    fullscreen_intervals: Vec<f64>,
    /// CPU milliseconds per frame spent recording and presenting (no waiting), native phase.
    fullscreen_cpu_ms: Vec<f64>,
    /// Host-side viewport drag in progress: viewport index and last position.
    direct_drag: Option<(usize, i32, i32)>,
    latencies_direct_ms: Vec<f64>,
    /// Resize phase: time in SetWindowPos (window, DWM, WebView2) and in our frame (viewport
    /// swapchain resizes and rendering).
    resize_setwindowpos_ms: Vec<f64>,
    resize_render_ms: Vec<f64>,
    /// Frames whose frame-latency wait timed out (100 ms).
    wait_timeouts: u32,
    /// The viewport that presented last frame (its swapchain paces the next one).
    paced_by: Option<usize>,
}

fn wide(s: &str) -> HSTRING {
    HSTRING::from(s)
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_DESTROY => {
            // SAFETY: plain Win32 call on the UI thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_SIZE => {
            RESIZED.with(|r| r.set(true));
            LRESULT(0)
        }
        WM_SETFOCUS => LRESULT(0),
        WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
            let handled = COMPOSITION.with(|c| {
                let c = c.borrow();
                let Some(c) = c.as_ref() else { return false };
                let mut cursor = Default::default();
                // SAFETY: valid controller on its UI thread.
                if unsafe { c.Cursor(&mut cursor) }.is_ok() {
                    // SAFETY: a cursor handle WebView2 owns.
                    unsafe { SetCursor(Some(cursor)) };
                    return true;
                }
                false
            });
            if handled {
                LRESULT(1)
            } else {
                // SAFETY: default handling.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        m if (WM_MOUSEMOVE..=WM_MOUSEHWHEEL).contains(&m) || m == 0x02A3 => {
            forward_mouse(hwnd, m, wparam, lparam);
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Sends a window mouse message to WebView2 (composition hosting forwards all mouse input).
fn forward_mouse(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) {
    let mut point = POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    let mut data = 0u32;
    if msg == WM_MOUSEWHEEL || msg == WM_MOUSEHWHEEL {
        // Wheel positions are in screen coordinates.
        // SAFETY: valid window and point.
        let _ = unsafe { ScreenToClient(hwnd, &mut point) };
        data = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32 as u32;
    }
    match msg {
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            // SAFETY: plain Win32 calls on the UI thread.
            unsafe { SetCapture(hwnd) };
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            // SAFETY: as above.
            let _ = unsafe { ReleaseCapture() };
        }
        _ => {}
    }
    DIRECT.with(|d| d.borrow_mut().push((msg, point.x, point.y)));
    COMPOSITION.with(|c| {
        if let Some(c) = c.borrow().as_ref() {
            // SAFETY: valid controller; the mouse kinds equal the window message ids.
            let _ = unsafe {
                c.SendMouseInput(
                    COREWEBVIEW2_MOUSE_EVENT_KIND(msg as i32),
                    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS((wparam.0 & 0xFFFF) as i32),
                    data,
                    point,
                )
            };
        }
    });
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rect = RECT::default();
    // SAFETY: valid window.
    let _ = unsafe { GetClientRect(hwnd, &mut rect) };
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// The monitor under the window: physical size and refresh rate.
fn monitor(hwnd: HWND) -> (RECT, u32, String) {
    // SAFETY: plain queries with valid out-structures.
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let _ = GetMonitorInfoW(mon, (&raw mut info).cast());
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let _ = EnumDisplaySettingsW(
            PCWSTR(info.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        );
        let name = String::from_utf16_lossy(&info.szDevice)
            .trim_end_matches('\0')
            .to_owned();
        (info.monitorInfo.rcMonitor, mode.dmDisplayFrequency, name)
    }
}

/// The window's client area as shown on screen (composited output, DirectComposition content
/// included), read from the desktop.
fn capture_client(hwnd: HWND) -> Option<Image> {
    let (w, h) = client_size(hwnd);
    let mut origin = POINT::default();
    // SAFETY: GDI calls with handles created and released here.
    unsafe {
        let _ = ClientToScreen(hwnd, &mut origin);
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bitmap.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), origin.x, origin.y, SRCCOPY).is_ok();
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(
            mem,
            bitmap,
            0,
            h as u32,
            Some(bgra.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !ok || lines == 0 {
            return None;
        }
        let rgba = bgra
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[2], p[1], p[0], 255])
            .collect();
        Some(Image {
            width: w as u32,
            height: h as u32,
            rgba,
        })
    }
}

fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn summary(values: &[f64]) -> serde_json::Value {
    serde_json::json!({
        "samples": values.len(),
        "median": percentile(values, 0.5),
        "p95": percentile(values, 0.95),
        "p99": percentile(values, 0.99),
        "max": values.iter().copied().fold(0.0, f64::max),
    })
}

pub fn run() -> Result<i32, BoxError> {
    let args = parse_args()?;
    // SAFETY: process-wide setup before any window exists; WebView2 needs an STA thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let mut app = App::create(args)?;
    app.main_loop()
}

impl App {
    fn create(args: Args) -> Result<App, BoxError> {
        // Window: no redirection bitmap, so only DirectComposition content shows.
        // SAFETY: standard window class registration and creation on this thread.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: w!("FatEngineUiSpike"),
                ..Default::default()
            };
            RegisterClassW(&class);
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                w!("FatEngineUiSpike"),
                w!("FatEngine editor UI host spike (WebView2 composition)"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                args.width,
                args.height,
                None,
                None,
                Some(instance.into()),
                None,
            )?
        };
        // SAFETY: valid window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }

        // GPU + the two viewports.
        let device = Arc::new(
            Instance::new(InstanceDesc {
                debug: args.debug,
                dred: true,
            })?
            .create_device(args.gpu)?,
        );
        let overlay = library(
            "Overlay",
            &[
                ("vs", Stage::Vertex, ShaderStage::Vertex),
                ("ps", Stage::Pixel, ShaderStage::Pixel),
            ],
        )?;
        let scene_lib = library(
            "Scene",
            &[
                ("clear", Stage::Compute, ShaderStage::Compute),
                ("scatter", Stage::Compute, ShaderStage::Compute),
                ("cull_reset", Stage::Compute, ShaderStage::Compute),
                ("cull", Stage::Compute, ShaderStage::Compute),
                ("vs", Stage::Vertex, ShaderStage::Vertex),
                ("ps", Stage::Pixel, ShaderStage::Pixel),
                ("ps_motion", Stage::Pixel, ShaderStage::Pixel),
                ("background_vs", Stage::Vertex, ShaderStage::Vertex),
                ("background_ps", Stage::Pixel, ShaderStage::Pixel),
                (
                    "background_motion_ps",
                    Stage::Pixel,
                    ShaderStage::Pixel,
                ),
                ("resolve_ps", Stage::Pixel, ShaderStage::Pixel),
            ],
        )?;
        let font = font()?;

        // SAFETY: DirectComposition device for this thread; no rendering device needed.
        let dcomp: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice2(None::<&windows::core::IUnknown>)? };
        // SAFETY: valid window; topmost target.
        let target = unsafe { dcomp.CreateTargetForHwnd(hwnd, true)? };
        // SAFETY: plain object creation and tree assembly.
        let root = unsafe { dcomp.CreateVisual()? };
        // SAFETY: valid target and visual.
        unsafe { target.SetRoot(&root)? };

        let field = InstanceField {
            count: args.instances,
            seed: 2027,
            spacing: 3.0,
        };
        let mut viewports = Vec::new();
        for i in 0..2 {
            let mut presenter = GpuPresenter::new(
                Arc::clone(&device),
                PresenterDesc {
                    target: PresentTarget::Composition,
                    width: 640,
                    height: 360,
                    vsync: true,
                    frames_in_flight: 2,
                },
                &overlay,
                font.clone(),
            )?;
            presenter.enable_scene(&scene_lib)?;
            let mut scene = Scene::new();
            scene.background = [0.32, 0.45, 0.62];
            field.populate(&mut scene);
            // SAFETY: plain object creation; the swapchain becomes the visual's content.
            let visual = unsafe { dcomp.CreateVisual()? };
            let swapchain = presenter
                .swapchain()
                .ok_or("composition presenter without swapchain")?;
            // SAFETY: the swapchain outlives the visual's use of it (both live in this App).
            unsafe {
                visual.SetContent(swapchain.raw())?;
                // FALSE + no reference: on top of the existing children.
                root.AddVisual(&visual, false, None)?;
            }
            viewports.push(Viewport {
                presenter,
                scene,
                visual,
                rect: (0.0, 0.0, 0, 0),
                yaw: 0.6 + i as f32,
                pitch: 0.35,
                distance: field.extent() * 0.55 + 20.0,
                top_down: i == 1,
            });
        }
        // The web UI's visual, above both viewports.
        // SAFETY: as above.
        let web_visual = unsafe { dcomp.CreateVisual()? };
        // SAFETY: valid visuals.
        unsafe { root.AddVisual(&web_visual, false, None)? };

        // WebView2 in composition mode.
        let data_dir = std::env::temp_dir()
            .join("FatEngine")
            .join("ui-spike-webview2");
        std::fs::create_dir_all(&data_dir)?;
        let (tx, rx) = mpsc::channel();
        let data_dir_w = wide(&data_dir.to_string_lossy());
        CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                // SAFETY: valid handler; default browser and options.
                unsafe {
                    CreateCoreWebView2EnvironmentWithOptions(
                        PCWSTR::null(),
                        &data_dir_w,
                        None,
                        &handler,
                    )
                }
                .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |result, environment| {
                result?;
                let _ = tx.send(environment);
                Ok(())
            }),
        )?;
        let environment: ICoreWebView2Environment = rx.recv()?.ok_or("no WebView2 environment")?;
        let environment3: ICoreWebView2Environment3 = environment.cast()?;
        let (tx, rx) = mpsc::channel();
        CreateCoreWebView2CompositionControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                // SAFETY: valid window and handler.
                unsafe { environment3.CreateCoreWebView2CompositionController(hwnd, &handler) }
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |result, controller| {
                result?;
                let _ = tx.send(controller);
                Ok(())
            }),
        )?;
        let composition: ICoreWebView2CompositionController =
            rx.recv()?.ok_or("no composition controller")?;
        let controller: ICoreWebView2Controller = composition.cast()?;
        // SAFETY: valid objects on the UI thread.
        unsafe {
            composition.SetRootVisualTarget(&web_visual)?;
            let controller2: ICoreWebView2Controller2 = controller.cast()?;
            controller2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                A: 0,
                R: 0,
                G: 0,
                B: 0,
            })?;
            let (w, h) = client_size(hwnd);
            controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            })?;
            controller.SetIsVisible(true)?;
            let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        }
        COMPOSITION.with(|c| *c.borrow_mut() = Some(composition.clone()));
        // SAFETY: as above.
        let webview = unsafe { controller.CoreWebView2()? };
        let inbox = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&inbox);
        let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut message = windows::core::PWSTR::null();
                // SAFETY: valid event args; the string is freed by take_pwstr. Messages are JSON
                // objects (postMessage of an object), read as JSON text.
                if unsafe { args.WebMessageAsJson(&mut message) }.is_ok() {
                    sink.borrow_mut().push(webview2_com::take_pwstr(message));
                }
            }
            Ok(())
        }));
        let mut token = Default::default();
        let ui_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        // SAFETY: valid webview and handler.
        unsafe {
            webview.add_WebMessageReceived(&handler, &mut token)?;
            let webview3: ICoreWebView2_3 = webview.cast()?;
            webview3.SetVirtualHostNameToFolderMapping(
                w!("fe-ui.example"),
                &wide(&ui_dir.to_string_lossy()),
                COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
            )?;
            webview.Navigate(w!("https://fe-ui.example/index.html"))?;
            dcomp.Commit()?;
        }

        let mut report = serde_json::Map::new();
        let mut version = windows::core::PWSTR::null();
        // SAFETY: plain query; the string is freed by take_pwstr.
        if unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) }
            .is_ok()
        {
            report.insert("webview2".into(), webview2_com::take_pwstr(version).into());
        }
        let info = device.info();
        report.insert("adapter".into(), info.name.clone().into());
        let (mon_rect, refresh, mon_name) = monitor(hwnd);
        report.insert(
            "monitor".into(),
            serde_json::json!({
                "name": mon_name,
                "width": mon_rect.right - mon_rect.left,
                "height": mon_rect.bottom - mon_rect.top,
                "refresh_hz": refresh,
            }),
        );
        report.insert("instances_per_viewport".into(), args.instances.into());

        Ok(App {
            extent: field.extent(),
            args,
            hwnd,
            device,
            dcomp,
            _target: target,
            root,
            controller,
            webview,
            viewports,
            inbox,
            stats: Stats::default(),
            dirty_visuals: true,
            menu_rect: None,
            dpr: 1.0,
            report,
            phase: Phase::Warmup { until: 120 },
            rng: 0x9E37_79B9_7F4A_7C15,
            pending_latency: None,
            resize_frame_ms: Vec::new(),
            fullscreen_intervals: Vec::new(),
            fullscreen_cpu_ms: Vec::new(),
            direct_drag: None,
            latencies_direct_ms: Vec::new(),
            resize_setwindowpos_ms: Vec::new(),
            resize_render_ms: Vec::new(),
            wait_timeouts: 0,
            paced_by: None,
        })
    }

    fn post_json(&self, value: &serde_json::Value) {
        // SAFETY: valid webview on its UI thread.
        let _ = unsafe { self.webview.PostWebMessageAsJson(&wide(&value.to_string())) };
    }

    fn execute(&self, script: &str) {
        let handler = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
        // SAFETY: as above.
        let _ = unsafe { self.webview.ExecuteScript(&wide(script), &handler) };
    }

    fn handle_messages(&mut self) {
        let messages: Vec<String> = std::mem::take(&mut *self.inbox.borrow_mut());
        for text in messages {
            let Ok(m) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            match m["type"].as_str() {
                Some("layout") => {
                    self.dpr = m["dpr"].as_f64().unwrap_or(1.0);
                    if let Some(list) = m["viewports"].as_array() {
                        for v in list {
                            let id = v["id"].as_u64().unwrap_or(0) as usize;
                            let Some(vp) = self.viewports.get_mut(id) else {
                                continue;
                            };
                            let f = |k: &str| v[k].as_f64().unwrap_or(0.0) * self.dpr;
                            vp.rect = (
                                f("x").round() as f32,
                                f("y").round() as f32,
                                f("w").round() as u32,
                                f("h").round() as u32,
                            );
                        }
                    }
                    self.dirty_visuals = true;
                }
                Some("drag") if self.direct_mode() => {}
                Some("ready") => {
                    self.report
                        .insert("pointerrawupdate".into(), m["rawupdate"].clone());
                }
                Some("drag") => {
                    let id = m["id"].as_u64().unwrap_or(0) as usize;
                    if let Some(vp) = self.viewports.get_mut(id) {
                        vp.yaw += m["dx"].as_f64().unwrap_or(0.0) as f32 * 0.005;
                        vp.pitch = (vp.pitch + m["dy"].as_f64().unwrap_or(0.0) as f32 * 0.005)
                            .clamp(0.05, 1.5);
                    }
                    if let Phase::Latency {
                        injected_at: Some(t0),
                        ..
                    } = self.phase
                    {
                        self.pending_latency.get_or_insert(t0);
                    }
                }
                Some("wheel") => {
                    let id = m["id"].as_u64().unwrap_or(0) as usize;
                    if let Some(vp) = self.viewports.get_mut(id) {
                        let s = 1.0 + m["dy"].as_f64().unwrap_or(0.0) as f32 * 0.001;
                        vp.distance = (vp.distance * s).clamp(5.0, self.extent * 3.0);
                    }
                }
                Some("menu") => {
                    self.menu_rect = m["rect"].as_object().map(|r| {
                        let g =
                            |k: &str| r.get(k).and_then(serde_json::Value::as_f64).unwrap_or(0.0);
                        (g("x"), g("y"), g("w"), g("h"))
                    });
                }
                _ => {}
            }
        }
    }

    fn direct_mode(&self) -> bool {
        matches!(self.phase, Phase::Latency { direct: true, .. })
    }

    /// Host-side viewport input: drags that start inside a viewport, outside any open popup,
    /// orbit its camera without a round trip through the web UI.
    fn handle_direct_input(&mut self) {
        let events: Vec<(u32, i32, i32)> = DIRECT.with(|d| std::mem::take(&mut *d.borrow_mut()));
        if !self.direct_mode() {
            self.direct_drag = None;
            return;
        }
        let d = self.dpr;
        let menu = self
            .menu_rect
            .map(|(x, y, w, h)| (x * d, y * d, w * d, h * d));
        for (msg, x, y) in events {
            match msg {
                WM_LBUTTONDOWN => {
                    let (fx, fy) = (f64::from(x), f64::from(y));
                    let in_menu = menu.is_some_and(|(mx, my, mw, mh)| {
                        fx >= mx && fx < mx + mw && fy >= my && fy < my + mh
                    });
                    self.direct_drag = self
                        .viewports
                        .iter()
                        .position(|v| {
                            let (vx, vy, vw, vh) = v.rect;
                            !in_menu
                                && x as f32 >= vx
                                && (x as f32) < vx + vw as f32
                                && y as f32 >= vy
                                && (y as f32) < vy + vh as f32
                        })
                        .map(|i| (i, x, y));
                }
                WM_LBUTTONUP => self.direct_drag = None,
                WM_MOUSEMOVE => {
                    if let Some((i, lx, ly)) = self.direct_drag {
                        let vp = &mut self.viewports[i];
                        vp.yaw += (x - lx) as f32 / d as f32 * 0.005;
                        vp.pitch = (vp.pitch + (y - ly) as f32 / d as f32 * 0.005).clamp(0.05, 1.5);
                        self.direct_drag = Some((i, x, y));
                        if let Phase::Latency {
                            injected_at: Some(t0),
                            ..
                        } = self.phase
                        {
                            self.pending_latency.get_or_insert(t0);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn update_visuals(&mut self) -> Result<(), BoxError> {
        if !self.dirty_visuals {
            return Ok(());
        }
        for vp in &self.viewports {
            let (x, y, w, _) = vp.rect;
            // Hidden viewports move off-screen (their content stays).
            let (x, y) = if w == 0 {
                (-100_000.0, -100_000.0)
            } else {
                (x, y)
            };
            // SAFETY: valid visuals; committed below.
            unsafe {
                vp.visual.SetOffsetX2(x)?;
                vp.visual.SetOffsetY2(y)?;
            }
        }
        // SAFETY: valid device.
        unsafe { self.dcomp.Commit()? };
        self.dirty_visuals = false;
        let _ = &self.root;
        Ok(())
    }

    fn render(&mut self) -> Result<(), BoxError> {
        let work = Instant::now();
        let list = DrawList::default();
        let extent = self.extent;
        self.paced_by = None;
        for (i, vp) in self.viewports.iter_mut().enumerate() {
            let (_, _, w, h) = vp.rect;
            if w == 0 || h == 0 {
                continue;
            }
            self.paced_by.get_or_insert(i);
            vp.scene.camera = vp.camera(extent);
            vp.presenter
                .present_scene(&list, Some(&mut vp.scene), (w, h.max(1)))?;
        }
        let now = Instant::now();
        if matches!(self.phase, Phase::Fullscreen { .. }) {
            self.fullscreen_cpu_ms
                .push((now - work).as_secs_f64() * 1000.0);
        }
        if matches!(self.phase, Phase::Resize { .. }) {
            self.resize_render_ms
                .push((now - work).as_secs_f64() * 1000.0);
        }
        if let Some(last) = self.stats.last_present {
            let ms = (now - last).as_secs_f64() * 1000.0;
            self.stats.frame_ms.push(ms);
            if self.stats.frame_ms.len() > 2000 {
                self.stats.frame_ms.drain(..1000);
            }
            if matches!(self.phase, Phase::Resize { .. }) {
                self.resize_frame_ms.push(ms);
            }
            if matches!(self.phase, Phase::Fullscreen { .. }) {
                self.fullscreen_intervals.push(ms);
            }
        }
        self.stats.last_present = Some(now);
        self.stats.frames += 1;
        if let Some(t0) = self.pending_latency.take() {
            let ms = (now - t0).as_secs_f64() * 1000.0;
            if let Phase::Latency {
                direct,
                remaining,
                x,
                ..
            } = self.phase
            {
                if direct {
                    self.latencies_direct_ms.push(ms);
                } else {
                    self.stats.latencies_ms.push(ms);
                }
                self.phase = Phase::Latency {
                    direct,
                    remaining: remaining.saturating_sub(1),
                    waiting_since: Some(now),
                    injected_at: None,
                    x,
                };
            }
        }
        Ok(())
    }

    fn inject(&self, msg: u32, x: i32, y: i32, buttons: usize) {
        let lparam = LPARAM(((y as u16 as isize) << 16) | (x as u16 as isize));
        // SAFETY: posting to our own window.
        let _ = unsafe { PostMessageW(Some(self.hwnd), msg, WPARAM(buttons), lparam) };
    }

    fn next_random(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    /// The automated measurements, one step per frame.
    fn auto_step(&mut self) -> Result<bool, BoxError> {
        let frames = self.stats.frames;
        let vp0 = self.viewports[0].rect;
        let center = (
            (vp0.0 + vp0.2 as f32 / 2.0) as i32,
            (vp0.1 + vp0.3 as f32 / 2.0) as i32,
        );
        match self.phase {
            Phase::Warmup { until } => {
                if frames >= until && vp0.2 > 0 {
                    self.inject(WM_LBUTTONDOWN, center.0, center.1, 0x0001);
                    self.phase = Phase::Latency {
                        direct: false,
                        remaining: 60,
                        waiting_since: Some(Instant::now()),
                        injected_at: None,
                        x: center.0,
                    };
                }
            }
            Phase::Latency {
                direct,
                remaining,
                waiting_since,
                injected_at,
                x,
            } => {
                if remaining == 0 {
                    self.inject(WM_LBUTTONUP, x, center.1, 0);
                    if direct {
                        self.report.insert(
                            "input_latency_direct_ms".into(),
                            summary(&self.latencies_direct_ms),
                        );
                        self.phase = Phase::OpenMenu { at: frames + 10 };
                    } else {
                        self.report
                            .insert("input_latency_ms".into(), summary(&self.stats.latencies_ms));
                        // Then the same through host-side routing.
                        self.inject(WM_LBUTTONDOWN, center.0, center.1, 0x0001);
                        self.phase = Phase::Latency {
                            direct: true,
                            remaining: 60,
                            waiting_since: Some(Instant::now()),
                            injected_at: None,
                            x: center.0,
                        };
                    }
                } else if injected_at.is_none()
                    && waiting_since.is_some_and(|t| t.elapsed() > Duration::from_millis(40))
                {
                    // One move at a time: inject, wait for the frame that shows it.
                    let nx = x + 3;
                    self.inject(WM_MOUSEMOVE, nx, center.1, 0x0001);
                    self.phase = Phase::Latency {
                        direct,
                        remaining,
                        waiting_since: None,
                        injected_at: Some(Instant::now()),
                        x: nx,
                    };
                } else if injected_at.is_some_and(|t| t.elapsed() > Duration::from_millis(500)) {
                    self.report.insert(
                        "input_latency_error".into(),
                        "a drag did not reach the camera within 500 ms".into(),
                    );
                    self.phase = Phase::Latency {
                        direct,
                        remaining: remaining - 1,
                        waiting_since: Some(Instant::now()),
                        injected_at: None,
                        x,
                    };
                }
            }
            Phase::OpenMenu { at } => {
                if frames == at {
                    self.execute("window.feOpenMenu()");
                }
                if frames >= at + 20 && self.menu_rect.is_some() {
                    self.phase = Phase::Capture { at: frames + 5 };
                }
                if frames > at + 300 {
                    self.report
                        .insert("overlap_error".into(), "the menu did not open".into());
                    self.phase = Phase::Resize {
                        until: Instant::now() + Duration::from_secs(6),
                    };
                }
            }
            Phase::Capture { at } => {
                if frames >= at {
                    self.check_overlap();
                    self.execute("window.feCloseMenu()");
                    self.phase = Phase::Resize {
                        until: Instant::now() + Duration::from_secs(6),
                    };
                }
            }
            Phase::Resize { until } => {
                if Instant::now() >= until {
                    self.report.insert(
                        "resize_stress".into(),
                        serde_json::json!({
                            "seconds": 6,
                            "window_resizes": self.stats.resizes,
                            "frame_ms": summary(&self.resize_frame_ms),
                            "setwindowpos_ms": summary(&self.resize_setwindowpos_ms),
                            "render_ms": summary(&self.resize_render_ms),
                        }),
                    );
                    self.go_fullscreen();
                    self.phase = Phase::Fullscreen {
                        until: Instant::now() + Duration::from_secs(8),
                        started: Instant::now(),
                        frames_at_start: frames,
                    };
                } else {
                    let w = 700 + (self.next_random() % 1900) as i32;
                    let h = 450 + (self.next_random() % 1000) as i32;
                    let t = Instant::now();
                    // SAFETY: resizing our own window.
                    let _ = unsafe { SetWindowPos(self.hwnd, None, 40, 40, w, h, SWP_NOZORDER) };
                    self.resize_setwindowpos_ms
                        .push(t.elapsed().as_secs_f64() * 1000.0);
                    self.stats.resizes += 1;
                }
            }
            Phase::Fullscreen {
                until,
                started,
                frames_at_start,
            } => {
                // The first second settles the new size.
                if started.elapsed() < Duration::from_secs(1) {
                    self.fullscreen_intervals.clear();
                }
                if Instant::now() >= until {
                    let (rect, refresh, _) = monitor(self.hwnd);
                    let fps = 1000.0 / percentile(&self.fullscreen_intervals, 0.5).max(1e-6);
                    let (w, h) = client_size(self.hwnd);
                    self.report.insert(
                        "native_pacing".into(),
                        serde_json::json!({
                            "client": [w, h],
                            "monitor": [rect.right - rect.left, rect.bottom - rect.top],
                            "refresh_hz": refresh,
                            "frames": frames - frames_at_start,
                            "fps_median": fps,
                            "interval_ms": summary(&self.fullscreen_intervals),
                            "keeps_refresh": fps >= f64::from(refresh) * 0.97,
                            "viewports": self.viewports.iter().map(|v| [v.rect.2, v.rect.3]).collect::<Vec<_>>(),
                            "cpu_ms_per_frame": summary(&self.fullscreen_cpu_ms),
                            "gpu_ms_per_viewport": self.viewports.iter().map(|v| {
                                v.presenter.gpu_timings().iter().map(|t| t.median_ms).sum::<f64>()
                            }).collect::<Vec<_>>(),
                        }),
                    );
                    self.phase = Phase::Done;
                }
            }
            Phase::Done => return Ok(false),
        }
        Ok(true)
    }

    fn go_fullscreen(&self) {
        let (rect, _, _) = monitor(self.hwnd);
        // SAFETY: restyling and resizing our own window to cover its monitor.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_FRAMECHANGED,
            );
        }
    }

    /// The menu (web content) must be drawn over viewport 0 (engine content) in the composited
    /// window: its pixels show the menu color, and the viewport beside it shows the 3D scene.
    fn check_overlap(&mut self) {
        let Some((mx, my, mw, mh)) = self.menu_rect else {
            return;
        };
        let Some(image) = capture_client(self.hwnd) else {
            self.report
                .insert("overlap_error".into(), "screen capture failed".into());
            return;
        };
        if let Some(parent) = self.args.capture.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = image.save_png(&self.args.capture);
        let d = self.dpr;
        let (vx, vy, vw, vh) = self.viewports[0].rect;
        let menu = (mx * d, my * d, mw * d, mh * d);
        let inside_menu = (
            (menu.0 + menu.2 * 0.5) as u32,
            (menu.1 + menu.3 * 0.75) as u32,
        );
        let beside = (
            (menu.0 + menu.2 + 40.0) as u32,
            (menu.1 + menu.3 * 0.75) as u32,
        );
        let overlaps = menu.1 + menu.3 > f64::from(vy)
            && menu.0 < f64::from(vx) + f64::from(vw)
            && menu.1 < f64::from(vy) + f64::from(vh);
        let px = |p: (u32, u32)| -> [u8; 4] {
            if p.0 < image.width && p.1 < image.height {
                image.pixel(p.0, p.1)
            } else {
                [0; 4]
            }
        };
        let menu_px = px(inside_menu);
        let scene_px = px(beside);
        // The menu background is #2c3138; the viewport shows the sky (about 154,180,206) or
        // instances, never the UI panel color #23272c.
        let menu_ok = menu_px[..3]
            .iter()
            .zip([0x2c, 0x31, 0x38])
            .all(|(a, b)| (i32::from(*a) - b).abs() <= 6);
        let scene_ok = !scene_px[..3]
            .iter()
            .zip([0x23, 0x27, 0x2c])
            .all(|(a, b)| (i32::from(*a) - b).abs() <= 6)
            && (f64::from(beside.1) > f64::from(vy));
        self.report.insert(
            "overlap".into(),
            serde_json::json!({
                "menu_rect_px": [menu.0, menu.1, menu.2, menu.3],
                "viewport0_rect_px": [vx, vy, vw, vh],
                "menu_overlaps_viewport": overlaps,
                "menu_pixel": menu_px[..3],
                "viewport_pixel_beside_menu": scene_px[..3],
                "pass": overlaps && menu_ok && scene_ok,
                "capture": self.args.capture.to_string_lossy(),
            }),
        );
    }

    fn main_loop(&mut self) -> Result<i32, BoxError> {
        let mut last_stats = Instant::now();
        let started = Instant::now();
        'outer: loop {
            // Frame latency 1: start the frame when viewport 0 may render.
            // Frame latency 1: wait on a swapchain that presented last frame. A viewport the
            // layout collapsed presents nothing, and its waitable would never signal.
            match self
                .paced_by
                .and_then(|i| self.viewports[i].presenter.swapchain())
            {
                Some(sc) => {
                    if !sc.wait_for_frame(100) {
                        self.wait_timeouts += 1;
                    }
                }
                None => std::thread::sleep(Duration::from_millis(4)),
            }
            let mut msg = MSG::default();
            // SAFETY: standard message pump on the UI thread.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        break 'outer;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if RESIZED.with(|r| r.replace(false)) {
                let (w, h) = client_size(self.hwnd);
                // SAFETY: valid controller.
                unsafe {
                    self.controller.SetBounds(RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    })?
                };
            }
            self.handle_messages();
            self.handle_direct_input();
            self.update_visuals()?;
            self.render()?;
            if self.args.auto && !self.auto_step()? {
                break;
            }
            if self.args.auto && started.elapsed() > Duration::from_secs(120) {
                self.report
                    .insert("error".into(), "the automated run timed out".into());
                break;
            }
            if last_stats.elapsed() > Duration::from_millis(250) {
                last_stats = Instant::now();
                let recent = &self.stats.frame_ms[self.stats.frame_ms.len().saturating_sub(60)..];
                let frame_ms = if recent.is_empty() {
                    0.0
                } else {
                    recent.iter().sum::<f64>() / recent.len() as f64
                };
                self.post_json(&serde_json::json!({
                    "type": "stats",
                    "fps": if frame_ms > 0.0 { 1000.0 / frame_ms } else { 0.0 },
                    "frame_ms": frame_ms,
                    "latency_ms": self.stats.latencies_ms.last(),
                    "resizes": self.stats.resizes,
                }));
            }
        }
        if self.args.auto {
            let v = self.device.validation();
            self.report.insert("validation".into(), serde_json::json!({ "errors": v.errors, "warnings": v.warnings, "corruption": v.corruption }));
            self.report
                .insert("frames".into(), self.stats.frames.into());
            self.report
                .insert("frame_wait_timeouts".into(), self.wait_timeouts.into());
            if let Some(parent) = self.args.report.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let text =
                serde_json::to_string_pretty(&serde_json::Value::Object(self.report.clone()))?;
            std::fs::write(&self.args.report, format!("{text}\n"))?;
            println!("{text}");
            println!(
                "fe-ui-spike: report written to {}",
                self.args.report.display()
            );
        }
        Ok(0)
    }
}
