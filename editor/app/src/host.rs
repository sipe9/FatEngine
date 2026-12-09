//! The editor's window on Win64: a DirectComposition tree whose top visual is the web UI's
//! (a WebView2 composition controller), as the D-018 spike measured it. Composition hosting
//! forwards the window's mouse input to WebView2; keyboard and IME work natively.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fe_editor_ipc::{ServerMessage, Session, WindowRequest};
use fe_editor_model::{DocId, EditorModel};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_COLOR, COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
    COREWEBVIEW2_MOUSE_EVENT_KIND, COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS,
    COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC, CreateCoreWebView2EnvironmentWithOptions,
    GetAvailableCoreWebView2BrowserVersionString, ICoreWebView2, ICoreWebView2_3,
    ICoreWebView2CompositionController, ICoreWebView2Controller, ICoreWebView2Controller2,
    ICoreWebView2Environment, ICoreWebView2Environment3,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler,
    CreateCoreWebView2CompositionControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
    WebMessageReceivedEventHandler,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionTarget,
    IDCompositionVisual2,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GWL_STYLE, GetClientRect, GetWindowLongPtrW,
    GetWindowPlacement, HTCLIENT, HWND_TOP, IDC_ARROW, IDNO, IDYES, LoadCursorW, MB_ICONERROR,
    MB_ICONWARNING, MB_OK, MB_YESNOCANCEL, MSG, MessageBoxW, MsgWaitForMultipleObjects, PM_REMOVE,
    PeekMessageW, PostQuitMessage, QS_ALLINPUT, RegisterClassExW, SM_CXICON, SM_CXSMICON, SW_SHOW,
    SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetCursor,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPlacement, SetWindowPos, ShowWindow,
    TranslateMessage, WINDOWPLACEMENT, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_KEYDOWN,
    WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, Interface, PCWSTR, w};

use crate::args::{Args, Ui};
use crate::auto::Auto;
use crate::recovery::{self, AUTOSAVE_INTERVAL, Report, Start};
use crate::viewport::Viewports;
use crate::viewport_input::{self, KeyRouted, Routed};
use crate::watch::ContentWatch;
use crate::{BoxError, EXIT_NO_WEBVIEW2};

/// The virtual host the UI's build is served from (`.example` is reserved: never a real site).
const UI_HOST: &str = "fe-editor.example";

/// WM_MOUSELEAVE, which the windows crate files under another feature.
const WM_MOUSELEAVE: u32 = 0x02A3;

/// The automated run's mouse input: a window mouse message (`wparam`'s high 16 bits), its
/// button state (low 16 bits) and position. The window procedure forwards it as that message,
/// and in an automated run drops real mouse input, so a hand on the mouse cannot interfere.
pub(crate) const WM_AUTO_MOUSE: u32 = 0x8000 + 1; // WM_APP + 1

thread_local! {
    /// The composition controller, for the window procedure's input forwarding.
    static COMPOSITION: RefCell<Option<ICoreWebView2CompositionController>> = const { RefCell::new(None) };
    static RESIZED: Cell<bool> = const { Cell::new(true) };
    static CLOSE_REQUESTED: Cell<bool> = const { Cell::new(false) };
    /// An automated run: real mouse input is ignored (see [`WM_AUTO_MOUSE`]).
    static AUTOMATED: Cell<bool> = const { Cell::new(false) };
    /// The window's style and placement before it went fullscreen (`None`: it is not).
    static WINDOWED: Cell<Option<(isize, WINDOWPLACEMENT)>> = const { Cell::new(None) };
}

/// The result of an asynchronous WebView2 call: `None` until it completes.
pub(crate) type Pending = Rc<RefCell<Option<Result<String, String>>>>;

pub(crate) struct Host {
    pub(crate) hwnd: HWND,
    dcomp: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
    /// The web UI's visual; the viewports' go under it.
    web_visual: IDCompositionVisual2,
    pub(crate) viewports: Viewports,
    controller: ICoreWebView2Controller,
    pub(crate) webview: ICoreWebView2,
    /// Messages the UI posted, in order, waiting for [`Host::serve`].
    inbox: Rc<RefCell<Vec<String>>>,
    pub(crate) model: EditorModel,
    session: Session,
    /// Material thumbnails baking in the background.
    previews: crate::previews::Previews,
    pub(crate) webview2_version: String,
}

pub fn run(args: Args) -> Result<i32, BoxError> {
    let Some(version) = webview2_version() else {
        eprintln!(
            "fe-editor: the WebView2 runtime is not installed \
             (https://developer.microsoft.com/microsoft-edge/webview2/)"
        );
        return Ok(EXIT_NO_WEBVIEW2);
    };
    let project = std::path::absolute(&args.project)?;
    let name = fe_cook::ProjectFile::load(&project)
        .map_err(|e| format!("{}: not a project: {e}", project.display()))?
        .project
        .name;
    if let Ui::Dir(dir) = &args.ui
        && !dir.join("index.html").is_file()
    {
        return Err(format!(
            "no UI build in {}: run `npm run build` in editor/ui (`fe editor` does)",
            dir.display()
        )
        .into());
    }
    // The automated run edits and saves: it works on a copy of the content, in a folder
    // that also holds a fresh browser profile.
    let scratch = tempfile::Builder::new().prefix("fe-editor-").tempdir()?;
    let model = crate::kinds::editor_model();
    let (content, saved) = if args.auto.is_some() {
        let copy = scratch.path().join("Content");
        crate::kinds::copy_assets(&model, &project.join("Content"), &copy)?;
        let saved = scratch.path().join("Saved/Editor");
        // As if the last session crashed with unsaved changes: the scenario recovers them.
        crate::auto::seed_crash(&copy, &saved)?;
        (copy, saved)
    } else {
        (project.join("Content"), project.join("Saved/Editor"))
    };
    let data_dir = saved.join("WebView2");
    let interval = if args.auto.is_some() {
        Duration::from_millis(500)
    } else {
        AUTOSAVE_INTERVAL
    };
    let start = recovery::start(&saved, interval)?;
    // SAFETY: process-wide setup before any window exists; WebView2 needs an STA thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let gpu = match args.gpu.clone().or_else(|| std::env::var("FE_GPU").ok()) {
        None => Some(fe_game::GpuArg::Use(fe_rhi::AdapterSelect::Auto)),
        Some(text) => match fe_game::GpuArg::parse(&text) {
            Some(fe_game::GpuArg::Off) => None,
            Some(gpu) => Some(gpu),
            None => {
                return Err(
                    format!("--gpu: auto, warp, none or an adapter index, not {text}").into(),
                );
            }
        },
    };
    let title = format!("{name}: FatEngine Editor");
    AUTOMATED.with(|a| a.set(args.auto.is_some()));
    let mut host = Host::create(
        &args,
        &title,
        &data_dir,
        model,
        {
            let mut session = Session::with_content(&content);
            session.set_engine_content(fe_cook::default_engine_content_dir());
            session
        },
        crate::previews::Previews::new(
            content.parent().unwrap_or(&project),
            Some(&fe_cook::default_engine_content_dir()),
        ),
        Viewports::new(
            &project,
            gpu,
            fe_game::view::ViewGi {
                cache: args.gi_cache,
                screen_probes: args.gi_screen_probes,
            },
        ),
    )?;
    host.webview2_version = version;
    // Deleted content goes to the recycle bin; an automated run works on a copy of the
    // project, so it deletes for good rather than filling the bin.
    if args.auto.is_none() {
        host.session.set_trash(crate::trash::to_recycle_bin);
    }
    let mut autosave = match start {
        Start::Owned {
            autosave,
            recovery,
            recoverable,
        } => {
            host.session.set_recovery(recovery, recoverable);
            Some(autosave)
        }
        Start::Busy => {
            host.session.notify(
                "Another editor has this project open: autosave is off in this one",
                true,
            );
            None
        }
    };
    let mut watch = match ContentWatch::new(&content, &host.model) {
        Ok(w) => Some(w),
        Err(e) => {
            host.session.notify(
                format!("Files changed outside the editor will not be noticed: {e}"),
                true,
            );
            None
        }
    };
    let mut auto = args
        .auto
        .as_ref()
        .map(|report| Auto::new(report.clone(), content.clone()));

    'outer: loop {
        // A rendering viewport paces the loop by presenting (a frame slot per display refresh),
        // or after a slow frame by waiting as long for input.
        let timeout = if let Some(wait) = host.viewports.wait() {
            u32::try_from(wait.as_millis()).unwrap_or(u32::MAX)
        } else if auto.is_some() {
            10
        } else {
            100
        };
        let handles = watch.as_ref().map(ContentWatch::handles);
        // SAFETY: waits on this thread's message queue and the watch's own handles.
        unsafe {
            MsgWaitForMultipleObjects(
                handles.as_ref().map(|h| &h[..]),
                false,
                timeout,
                QS_ALLINPUT,
            )
        };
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
            host.fit()?;
        }
        host.serve();
        host.frame_viewports()?;
        host.bake_previews();
        let now = Instant::now();
        if let Some(w) = watch.as_mut() {
            w.track(&host.model);
            let changes = w.poll(&host.model, now);
            if changes.files {
                let out = host.session.files_changed();
                host.post_all(&out);
            }
            if !changes.docs.is_empty() {
                host.check_disk(&changes.docs);
            }
        }
        if let Some(report) = autosave.as_mut().and_then(|a| a.tick(&mut host.model, now)) {
            let out = match report {
                Report::Failed(e) => host.session.notify(format!("Autosave failed: {e}"), true),
                Report::Recovered => host.session.notify("Autosave works again", false),
            };
            host.post_all(&out);
        }
        let quit = match host.session.take_window() {
            Some(WindowRequest::Close) => {
                CLOSE_REQUESTED.with(|c| c.set(true));
                false
            }
            Some(WindowRequest::Quit) => true,
            Some(WindowRequest::Fullscreen(on)) => {
                set_fullscreen(host.hwnd, on);
                false
            }
            None => false,
        };
        if quit || (CLOSE_REQUESTED.with(|c| c.replace(false)) && host.confirm_close()) {
            // SAFETY: our window; WM_DESTROY posts the quit message.
            unsafe { DestroyWindow(host.hwnd)? };
        }
        if let Some(a) = auto.as_mut()
            && !a.step(&mut host)
        {
            break;
        }
    }
    let code = match auto {
        Some(a) => a.finish(&host)?,
        None => 0,
    };
    // A clean exit: what was unsaved was saved or discarded on purpose.
    if let Some(a) = autosave {
        a.finish()?;
    }
    drop(watch);
    drop(host);
    drop(scratch);
    Ok(code)
}

fn webview2_version() -> Option<String> {
    let mut version = windows::core::PWSTR::null();
    // SAFETY: plain query; the string is freed by take_pwstr.
    unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) }.ok()?;
    Some(webview2_com::take_pwstr(version)).filter(|v| !v.is_empty())
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => {
            // The main loop asks about unsaved changes first.
            CLOSE_REQUESTED.with(|c| c.set(true));
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: plain Win32 call on the UI thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_SIZE => {
            RESIZED.with(|r| r.set(true));
            LRESULT(0)
        }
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
        m if (WM_MOUSEMOVE..=WM_MOUSEHWHEEL).contains(&m) || m == WM_MOUSELEAVE => {
            if !AUTOMATED.with(Cell::get) {
                route_mouse(hwnd, m, wparam, lparam, false);
            }
            LRESULT(0)
        }
        WM_AUTO_MOUSE => {
            let m = (wparam.0 >> 16) as u32;
            route_mouse(hwnd, m, WPARAM(wparam.0 & 0xFFFF), lparam, true);
            LRESULT(0)
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            match viewport_input::route_key(msg, wparam) {
                KeyRouted::Viewport => LRESULT(0),
                KeyRouted::Shortcut(key, shift) => {
                    page_key(&key.to_string(), true, shift);
                    LRESULT(0)
                }
                KeyRouted::Delete => {
                    page_key("Delete", false, false);
                    LRESULT(0)
                }
                KeyRouted::PageKey { viewport, key } => {
                    viewport_key(&viewport, key);
                    LRESULT(0)
                }
                // SAFETY: default handling.
                KeyRouted::Window => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            }
        }
        WM_CAPTURECHANGED => {
            viewport_input::capture_lost();
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            viewport_input::focus_lost();
            // SAFETY: default handling.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Routes a window mouse message: to a viewport (viewport_input.rs) or to WebView2.
fn route_mouse(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, automated: bool) {
    match viewport_input::route_mouse(hwnd, msg, wparam, lparam, automated) {
        Routed::Viewport => {}
        Routed::Page => forward_mouse(hwnd, msg, wparam, lparam),
        Routed::PageTakesFocus => {
            COMPOSITION.with(|c| {
                if let Some(controller) = c
                    .borrow()
                    .as_ref()
                    .and_then(|c| c.cast::<ICoreWebView2Controller>().ok())
                {
                    // SAFETY: valid controller on its UI thread.
                    let _ = unsafe {
                        controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
                    };
                }
            });
            forward_mouse(hwnd, msg, wparam, lparam);
        }
    }
}

/// Hands a shortcut pressed in a viewport (a Ctrl letter, Delete) to the page's shortcut
/// handler (it listens for `keydown` on the window).
fn page_key(key: &str, ctrl: bool, shift: bool) {
    run_script(&format!(
        "window.dispatchEvent(new KeyboardEvent('keydown', {{key: '{key}', ctrlKey: {ctrl}, shiftKey: {shift}}}))"
    ));
}

/// Tells the page that viewport `viewport` had key `key` (`fe-viewport-key`: G and F11, which
/// the page handles for its viewports).
fn viewport_key(viewport: &str, key: &str) {
    let detail = serde_json::json!({ "viewport": viewport, "key": key });
    run_script(&format!(
        "window.dispatchEvent(new CustomEvent('fe-viewport-key', {{detail: {detail}}}))"
    ));
}

/// Makes the window fill its monitor without a frame (`on`), keeping its style and placement,
/// or puts them back. Asking for what it already is changes nothing.
pub(crate) fn set_fullscreen(hwnd: HWND, on: bool) {
    match (on, WINDOWED.with(Cell::get)) {
        (true, None) => {
            let mut placement = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            // SAFETY: our window, on its thread; `monitor` is filled in by the call.
            unsafe {
                let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                let mut monitor = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetWindowPlacement(hwnd, &mut placement).is_err()
                    || !GetMonitorInfoW(
                        MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                        &mut monitor,
                    )
                    .as_bool()
                {
                    return;
                }
                WINDOWED.with(|w| w.set(Some((style, placement))));
                SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW.0 as isize));
                let r = monitor.rcMonitor;
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOP),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
            }
        }
        (false, Some((style, placement))) => {
            WINDOWED.with(|w| w.set(None));
            // SAFETY: our window, on its thread.
            unsafe {
                SetWindowLongPtrW(hwnd, GWL_STYLE, style);
                let _ = SetWindowPlacement(hwnd, &placement);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
            }
        }
        _ => {}
    }
}

/// Whether the window is fullscreen ([`set_fullscreen`]).
pub(crate) fn fullscreen() -> bool {
    WINDOWED.with(Cell::get).is_some()
}

/// Runs `script` in the page, not waiting for its result.
fn run_script(script: &str) {
    COMPOSITION.with(|c| {
        let webview = c
            .borrow()
            .as_ref()
            .and_then(|c| c.cast::<ICoreWebView2Controller>().ok())
            // SAFETY: valid controller on its UI thread.
            .and_then(|controller| unsafe { controller.CoreWebView2() }.ok());
        if let Some(webview) = webview {
            // SAFETY: valid webview on its UI thread; the result is not needed.
            let _ = unsafe { webview.ExecuteScript(&HSTRING::from(script), None) };
        }
    });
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
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK
        | WM_MBUTTONDBLCLK => {
            // SAFETY: plain Win32 calls on the UI thread.
            unsafe { SetCapture(hwnd) };
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            // SAFETY: as above.
            let _ = unsafe { ReleaseCapture() };
        }
        _ => {}
    }
    COMPOSITION.with(|c| {
        if let Some(c) = c.borrow().as_ref() {
            // SAFETY: valid controller; the mouse kinds equal the window message ids (a
            // double-click's second press too, which the page counts as one).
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

fn client_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY: valid window.
    let _ = unsafe { GetClientRect(hwnd, &mut rect) };
    rect
}

impl Host {
    fn create(
        args: &Args,
        title: &str,
        data_dir: &Path,
        model: EditorModel,
        session: Session,
        previews: crate::previews::Previews,
        viewports: Viewports,
    ) -> Result<Host, BoxError> {
        // Window: no redirection bitmap, so only DirectComposition content shows.
        // SAFETY: standard window class registration and creation on this thread.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                // Double-clicks for the page (Content opens a file on one).
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hIcon: fe_platform::app_icon(SM_CXICON),
                hIconSm: fe_platform::app_icon(SM_CXSMICON),
                lpszClassName: w!("FatEngineEditor"),
                ..Default::default()
            };
            RegisterClassExW(&class);
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                w!("FatEngineEditor"),
                &HSTRING::from(title),
                WS_OVERLAPPEDWINDOW,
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

        // SAFETY: DirectComposition device for this thread; no rendering device needed.
        let dcomp: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice2(None::<&windows::core::IUnknown>)? };
        // SAFETY: valid window and objects; the web UI's visual is the root's only child
        // until viewports arrive (under it).
        let (target, root, web_visual) = unsafe {
            let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let root = dcomp.CreateVisual()?;
            target.SetRoot(&root)?;
            let web_visual = dcomp.CreateVisual()?;
            root.AddVisual(&web_visual, false, None)?;
            (target, root, web_visual)
        };

        // WebView2 in composition mode.
        std::fs::create_dir_all(data_dir)?;
        let (tx, rx) = mpsc::channel();
        let data_dir_w = HSTRING::from(data_dir.as_os_str());
        CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                // SAFETY: valid handler; the installed runtime and default options.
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
        // SAFETY: valid objects on the UI thread. The UI paints its own background; the
        // transparent default lets viewports show through where it leaves holes.
        unsafe {
            composition.SetRootVisualTarget(&web_visual)?;
            let controller2: ICoreWebView2Controller2 = controller.cast()?;
            controller2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                A: 0,
                R: 0,
                G: 0,
                B: 0,
            })?;
            controller.SetBounds(client_rect(hwnd))?;
            controller.SetIsVisible(true)?;
        }
        COMPOSITION.with(|c| *c.borrow_mut() = Some(composition.clone()));
        // SAFETY: as above.
        let webview = unsafe { controller.CoreWebView2()? };

        let inbox = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&inbox);
        let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut message = windows::core::PWSTR::null();
                // SAFETY: valid event args; the string is freed by take_pwstr. IPC messages
                // are strings; anything else fails here and is dropped.
                if unsafe { args.TryGetWebMessageAsString(&mut message) }.is_ok() {
                    sink.borrow_mut().push(webview2_com::take_pwstr(message));
                }
            }
            Ok(())
        }));
        let mut token = Default::default();
        // SAFETY: valid webview and handler.
        unsafe {
            webview.add_WebMessageReceived(&handler, &mut token)?;
            match &args.ui {
                Ui::Dir(dir) => {
                    let webview3: ICoreWebView2_3 = webview.cast()?;
                    webview3.SetVirtualHostNameToFolderMapping(
                        &HSTRING::from(UI_HOST),
                        &HSTRING::from(std::path::absolute(dir)?.as_os_str()),
                        COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
                    )?;
                    webview.Navigate(&HSTRING::from(format!("https://{UI_HOST}/index.html")))?;
                }
                Ui::Url(url) => webview.Navigate(&HSTRING::from(url.as_str()))?,
            }
            dcomp.Commit()?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        }

        Ok(Host {
            hwnd,
            dcomp,
            _target: target,
            root,
            web_visual,
            viewports,
            controller,
            webview,
            inbox,
            model,
            session,
            previews,
            webview2_version: String::new(),
        })
    }

    /// Sizes the web UI to the client area.
    fn fit(&self) -> Result<(), BoxError> {
        // SAFETY: valid controller and device on the UI thread.
        unsafe {
            self.controller.SetBounds(client_rect(self.hwnd))?;
            self.dcomp.Commit()?;
        }
        Ok(())
    }

    /// Starts the material thumbnails the UI asked for, from the documents as they stand, and
    /// sends those that finished.
    fn bake_previews(&mut self) {
        for ask in self.session.take_previews() {
            let job = self.model.file(ask.doc).and_then(|file| {
                let value = serde_json::to_value(self.model.root(ask.doc)?)
                    .map_err(|e| fe_editor_model::EditError::Failed(e.to_string()))?;
                Ok(crate::previews::Job {
                    ask,
                    file: file.to_path_buf(),
                    value,
                })
            });
            match job {
                Ok(job) => self.previews.ask(job),
                // Closed since it asked.
                Err(e) => {
                    let out = self.session.material_previews(ask, Err(e.to_string()));
                    self.post_all(&out);
                }
            }
        }
        for (ask, result) in self.previews.poll() {
            let out = self.session.material_previews(ask, result);
            self.post_all(&out);
        }
    }

    /// Places the viewports where the UI last said, renders them, and tells the UI what the
    /// renderer is doing.
    fn frame_viewports(&mut self) -> Result<(), BoxError> {
        let mut commit = false;
        if let Some(layout) = self.session.take_viewports() {
            self.viewports
                .layout(layout, &self.dcomp, &self.root, &self.web_visual)?;
            commit = true;
        }
        let outcome = self.viewports.frame(&mut self.model);
        // A gizmo drag edited the map: the UI hears it as any change.
        if outcome.edited {
            for events in self.session.pump_text(&mut self.model) {
                self.post(&events);
            }
        }
        for (viewport, gizmo) in &outcome.gizmo {
            let out = self.session.viewport_gizmo(viewport, *gizmo);
            self.post_all(&out);
        }
        if let Some(state) = outcome.renderer {
            let out = self.session.set_renderer(state);
            self.post_all(&out);
        }
        for problem in outcome.problems {
            let out = self.session.notify(problem, true);
            self.post_all(&out);
        }
        for (viewport, stats) in &outcome.stats {
            let out = self.session.viewport_stats(viewport, *stats);
            self.post_all(&out);
        }
        // A click in a viewport selected something: the UI hears the selection as from any
        // change, then that a viewport made it (Details shows it).
        if let Some((doc, pointers)) = outcome.select {
            match self.model.select(crate::viewport::items(doc, &pointers)) {
                Ok(()) => {
                    for events in self.session.pump_text(&mut self.model) {
                        self.post(&events);
                    }
                    let out = self.session.picked(doc);
                    self.post_all(&out);
                }
                Err(e) => {
                    let out = self.session.notify(format!("Viewport: {e}"), true);
                    self.post_all(&out);
                }
            }
        }
        if commit || outcome.commit {
            // SAFETY: valid device on the UI thread.
            unsafe { self.dcomp.Commit()? };
        }
        Ok(())
    }

    /// Runs the UI's requests, and forwards changes made outside them.
    pub(crate) fn serve(&mut self) {
        let messages = std::mem::take(&mut *self.inbox.borrow_mut());
        for text in messages {
            for reply in self.session.handle_text(&mut self.model, &text) {
                self.post(&reply);
            }
        }
        for events in self.session.pump_text(&mut self.model) {
            self.post(&events);
        }
    }

    fn post_all(&self, messages: &[ServerMessage]) {
        for m in messages {
            self.post(&m.to_text());
        }
    }

    /// The watcher saw these documents' files change.
    pub(crate) fn check_disk(&mut self, docs: &[DocId]) {
        let out = self.session.check_disk(&mut self.model, docs);
        self.post_all(&out);
    }

    fn post(&self, text: &str) {
        // SAFETY: valid webview on its UI thread.
        let _ = unsafe { self.webview.PostWebMessageAsString(&HSTRING::from(text)) };
    }

    /// Runs a script in the page; its result is JSON text.
    pub(crate) fn script(&self, js: &str) -> Pending {
        let slot: Pending = Rc::new(RefCell::new(None));
        let sink = Rc::clone(&slot);
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |result, json| {
            *sink.borrow_mut() = Some(result.map(|()| json).map_err(|e| e.to_string()));
            Ok(())
        }));
        // SAFETY: valid webview on its UI thread.
        if let Err(e) = unsafe { self.webview.ExecuteScript(&HSTRING::from(js), &handler) } {
            *slot.borrow_mut() = Some(Err(e.to_string()));
        }
        slot
    }

    /// Calls a DevTools protocol method (trusted input, screenshots); its result is JSON
    /// text.
    pub(crate) fn devtools(&self, method: &str, params: &serde_json::Value) -> Pending {
        let slot: Pending = Rc::new(RefCell::new(None));
        let sink = Rc::clone(&slot);
        let handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, json| {
                *sink.borrow_mut() = Some(result.map(|()| json).map_err(|e| e.to_string()));
                Ok(())
            }));
        // SAFETY: as above.
        if let Err(e) = unsafe {
            self.webview.CallDevToolsProtocolMethod(
                &HSTRING::from(method),
                &HSTRING::from(params.to_string()),
                &handler,
            )
        } {
            *slot.borrow_mut() = Some(Err(e.to_string()));
        }
        slot
    }

    /// Before the window closes: true when nothing is unsaved. Otherwise a connected UI asks
    /// in the page (it answers with `quit`, or nothing to stay open); without one, the system's
    /// box asks here and saves, discards or keeps the changes as the user says.
    fn confirm_close(&mut self) -> bool {
        let dirty: Vec<PathBuf> = self
            .model
            .documents()
            .into_iter()
            .filter(|&d| self.model.is_dirty(d).unwrap_or(false))
            .filter_map(|d| self.model.file(d).ok().map(Path::to_path_buf))
            .collect();
        if dirty.is_empty() {
            return true;
        }
        if self.session.greeted() {
            let out = self.session.confirm_close(dirty);
            self.post_all(&out);
            return false;
        }
        let names: Vec<String> = dirty
            .iter()
            .map(|f| {
                f.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        let text = format!("Save changes before closing?\n\n{}", names.join("\n"));
        // SAFETY: valid window; a modal box on the UI thread.
        let answer = unsafe {
            MessageBoxW(
                Some(self.hwnd),
                &HSTRING::from(text),
                w!("FatEngine Editor"),
                MB_YESNOCANCEL | MB_ICONWARNING,
            )
        };
        if answer == IDNO {
            return true;
        }
        if answer != IDYES {
            return false;
        }
        match self.model.save_all() {
            Ok(_) => {
                self.serve();
                true
            }
            Err(e) => {
                self.serve();
                // SAFETY: as above.
                unsafe {
                    MessageBoxW(
                        Some(self.hwnd),
                        &HSTRING::from(format!("Saving failed, so the editor stays open:\n\n{e}")),
                        w!("FatEngine Editor"),
                        MB_OK | MB_ICONERROR,
                    )
                };
                false
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        COMPOSITION.with(|c| c.borrow_mut().take());
        // SAFETY: valid controller; closing it ends the browser process cleanly.
        let _ = unsafe { self.controller.Close() };
    }
}
