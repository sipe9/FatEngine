//! Win64 backend: Win32 window + Raw Input.
//!
//! Threading: a window belongs to the thread that created it; [`Win32Window`] is `!Send` (it
//! holds raw pointers). The window procedure runs only inside Win32 calls made on that thread
//! (mostly `pump`), never concurrently with other access to the window state.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::Once;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, EndPaint, GetDC, GetMonitorInfoW, HDC, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromWindow, PAINTSTRUCT, ReleaseDC, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER,
    RID_INPUT, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GWL_STYLE, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW,
    IDC_ARROW, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, RegisterClassExW, SC_KEYMENU, SW_SHOW,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, WM_CHAR, WM_CLOSE, WM_DPICHANGED, WM_INPUT, WM_KILLFOCUS,
    WM_MOUSEMOVE, WM_NCCREATE, WM_SETFOCUS, WM_SIZE, WM_SYSCOMMAND, WNDCLASSEXW, WS_EX_APPWINDOW,
    WS_OVERLAPPEDWINDOW, WS_POPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{WM_ERASEBKGND, WM_PAINT};
use windows::core::{HSTRING, w};

use crate::canvas::Canvas;
use crate::keymap::key_from_scancode;
use crate::{
    DrawList, EventQueue, Image, InputEvent, Key, MouseButton, PlatformError, PlatformEvent,
    RawSurfaceHandle, Surface, WindowConfig, WindowEvent, WindowMode,
};

const CLASS_NAME: windows::core::PCWSTR = w!("FatEngineWindow");
const BASE_DPI: f32 = 96.0;

/// State shared between the window object and the window procedure.
struct WindowState {
    queue: EventQueue,
    client_size: (u32, u32),
    dpi: u32,
    held_keys: BTreeSet<Key>,
    held_buttons: BTreeSet<MouseButton>,
    high_surrogate: Option<u16>,
    /// Last presented frame (temporary GDI presenter); also repaints on WM_PAINT.
    canvas: Option<Canvas>,
}

impl WindowState {
    /// Copies the last frame to the window's device context.
    fn blit(&self, hdc: HDC) {
        if let Some(canvas) = &self.canvas {
            let (w, h) = canvas.size();
            // SAFETY: both DCs are valid for the duration of the call.
            let _ = unsafe {
                BitBlt(
                    hdc,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    Some(canvas.dc()),
                    0,
                    0,
                    SRCCOPY,
                )
            };
        }
    }

    fn push_input(&self, event: InputEvent) {
        self.queue.push_device_input(event);
    }

    fn push_window(&self, event: WindowEvent) {
        self.queue.push(PlatformEvent::Window(event));
    }

    /// Releases everything held: on focus loss the OS stops sending the matching "up" events,
    /// which would otherwise leave keys stuck down.
    fn release_all(&mut self) {
        for key in std::mem::take(&mut self.held_keys) {
            self.push_input(InputEvent::KeyUp { key });
        }
        for button in std::mem::take(&mut self.held_buttons) {
            self.push_input(InputEvent::MouseUp { button });
        }
    }
}

/// A Win32 window.
pub(crate) struct Win32Window {
    hwnd: HWND,
    hinstance: HINSTANCE,
    state: *mut WindowState,
}

fn os_error(what: &str, error: &windows::core::Error) -> PlatformError {
    PlatformError::Os(format!("{what}: {error}"))
}

fn register_class_once(hinstance: HINSTANCE) {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        // SAFETY: process-wide setting, called once before any window exists. Failure (already
        // set, e.g. by an application manifest) is harmless.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        // SAFETY: loading a stock system cursor has no preconditions.
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            hCursor: cursor,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        // SAFETY: `class` is fully initialized and its strings are 'static.
        unsafe { RegisterClassExW(&class) };
    });
}

impl Win32Window {
    pub(crate) fn create(
        config: &WindowConfig,
        queue: EventQueue,
    ) -> Result<Win32Window, PlatformError> {
        // SAFETY: querying the current module handle has no preconditions.
        let module =
            unsafe { GetModuleHandleW(None) }.map_err(|e| os_error("GetModuleHandleW", &e))?;
        let hinstance = HINSTANCE::from(module);
        register_class_once(hinstance);

        let state = Box::into_raw(Box::new(WindowState {
            queue,
            client_size: (config.width, config.height),
            dpi: 96,
            held_keys: BTreeSet::new(),
            held_buttons: BTreeSet::new(),
            high_surrogate: None,
            canvas: None,
        }));
        let title = HSTRING::from(config.title.as_str());
        // SAFETY: the class is registered; `state` stays valid until `Drop`, which destroys the
        // window before freeing it. WM_NCCREATE stores the pointer in GWLP_USERDATA.
        let created = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                CLASS_NAME,
                &title,
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                config.width as i32,
                config.height as i32,
                None,
                None,
                Some(hinstance),
                Some(state as *const c_void),
            )
        };
        let hwnd = match created {
            Ok(hwnd) => hwnd,
            Err(e) => {
                // SAFETY: the window was not created, so nothing else references `state`.
                drop(unsafe { Box::from_raw(state) });
                return Err(os_error("CreateWindowExW", &e));
            }
        };
        let window = Win32Window {
            hwnd,
            hinstance,
            state,
        };
        window.register_raw_input()?;
        window.apply_mode(config)?;
        window.refresh_metrics();
        Ok(window)
    }

    fn state(&self) -> &WindowState {
        // SAFETY: `state` is valid for the lifetime of `self`, and the window procedure only
        // runs inside Win32 calls on this thread, none of which are in progress here.
        unsafe { &*self.state }
    }

    fn register_raw_input(&self) -> Result<(), PlatformError> {
        let devices = [
            // Generic desktop page: mouse (2) and keyboard (6).
            RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x02,
                dwFlags: RAWINPUTDEVICE_FLAGS(0),
                hwndTarget: self.hwnd,
            },
            RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x06,
                dwFlags: RAWINPUTDEVICE_FLAGS(0),
                hwndTarget: self.hwnd,
            },
        ];
        // SAFETY: `devices` is a valid array of initialized structs for a live window.
        unsafe { RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32) }
            .map_err(|e| os_error("RegisterRawInputDevices", &e))
    }

    /// Applies style, size and visibility for `config.mode`.
    fn apply_mode(&self, config: &WindowConfig) -> Result<(), PlatformError> {
        let hwnd = self.hwnd;
        match config.mode {
            WindowMode::Windowed | WindowMode::Hidden => {
                // SAFETY: valid window handle owned by this thread.
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let mut rect = RECT {
                    left: 0,
                    top: 0,
                    right: config.width as i32,
                    bottom: config.height as i32,
                };
                // SAFETY: `rect` is a valid, initialized RECT.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWL_STYLE, WS_OVERLAPPEDWINDOW.0 as isize);
                    AdjustWindowRectExForDpi(
                        &mut rect,
                        WS_OVERLAPPEDWINDOW,
                        false,
                        WS_EX_APPWINDOW,
                        dpi,
                    )
                    .map_err(|e| os_error("AdjustWindowRectExForDpi", &e))?;
                    SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    )
                    .map_err(|e| os_error("SetWindowPos", &e))?;
                }
            }
            WindowMode::Borderless => {
                // SAFETY: valid window handle; MONITORINFO is initialized with its size.
                unsafe {
                    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut info = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                        return Err(PlatformError::Os("GetMonitorInfoW failed".to_owned()));
                    }
                    let area = info.rcMonitor;
                    SetWindowLongPtrW(hwnd, GWL_STYLE, WS_POPUP.0 as isize);
                    SetWindowPos(
                        hwnd,
                        None,
                        area.left,
                        area.top,
                        area.right - area.left,
                        area.bottom - area.top,
                        SWP_NOZORDER | SWP_FRAMECHANGED,
                    )
                    .map_err(|e| os_error("SetWindowPos", &e))?;
                }
            }
        }
        if config.mode != WindowMode::Hidden {
            // SAFETY: valid window handle. The return value is the previous visibility.
            let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
        }
        Ok(())
    }

    /// Re-reads client size and DPI (creation-time messages may predate the final style).
    fn refresh_metrics(&self) {
        let mut rect = RECT::default();
        // SAFETY: valid window handle and RECT; `state` access as in `state()`, no Win32 call
        // that could re-enter the window procedure is in progress while we write.
        unsafe {
            if GetClientRect(self.hwnd, &mut rect).is_ok() {
                (*self.state).client_size = (
                    (rect.right - rect.left).max(0) as u32,
                    (rect.bottom - rect.top).max(0) as u32,
                );
            }
            (*self.state).dpi = GetDpiForWindow(self.hwnd).max(1);
        }
    }

    #[cfg(test)]
    fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Surface for Win32Window {
    fn pump(&mut self) {
        let mut msg = MSG::default();
        // SAFETY: standard message loop on the thread that owns the window; the window
        // procedure accesses `state` only through GWLP_USERDATA while we hold no reference.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn client_size(&self) -> (u32, u32) {
        self.state().client_size
    }

    fn scale_factor(&self) -> f32 {
        self.state().dpi as f32 / BASE_DPI
    }

    fn raw_handle(&self) -> RawSurfaceHandle {
        RawSurfaceHandle::Win32 {
            hwnd: self.hwnd.0 as isize,
            hinstance: self.hinstance.0 as isize,
        }
    }

    fn kind(&self) -> &'static str {
        "window"
    }

    fn present(&mut self, list: &DrawList) {
        let (width, height) = self.state().client_size;
        // SAFETY: as in `state()`; no Win32 call that re-enters the window procedure is made
        // while this exclusive reference is alive (GetDC/BitBlt/ReleaseDC do not send messages
        // to this window).
        let state = unsafe { &mut *self.state };
        let canvas = match &mut state.canvas {
            Some(canvas) => {
                if canvas.resize(width, height).is_err() {
                    return;
                }
                canvas
            }
            None => match Canvas::new(width, height) {
                Ok(canvas) => state.canvas.insert(canvas),
                Err(_) => return,
            },
        };
        canvas.render(list);
        // SAFETY: window DC of our own window, released right after use.
        unsafe {
            let hdc = GetDC(Some(self.hwnd));
            if !hdc.is_invalid() {
                state.blit(hdc);
                ReleaseDC(Some(self.hwnd), hdc);
            }
        }
    }

    fn capture(&mut self) -> Option<Image> {
        // SAFETY: as in `present`.
        let state = unsafe { &mut *self.state };
        state.canvas.as_mut().map(Canvas::capture)
    }
}

impl Drop for Win32Window {
    fn drop(&mut self) {
        // SAFETY: destroying our own window on its thread; messages sent during destruction
        // still see a valid `state`. Afterwards no window references `state`, so freeing it is
        // sound.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.state));
        }
    }
}

fn loword(value: usize) -> u32 {
    (value & 0xFFFF) as u32
}

fn hiword(value: usize) -> u32 {
    ((value >> 16) & 0xFFFF) as u32
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: for WM_NCCREATE, lparam points to the CREATESTRUCTW whose lpCreateParams is
        // the `WindowState` pointer passed to CreateWindowExW.
        unsafe {
            let create = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
    }
    // SAFETY: GWLP_USERDATA is either 0 or the live `WindowState` pointer of this window.
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowState;
    if state.is_null() {
        // SAFETY: default handling for messages before WM_NCCREATE.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: the pointer is live (freed only after DestroyWindow) and no other reference to
    // the state exists while the window procedure runs (single-threaded, see module docs).
    let state = unsafe { &mut *state };

    match msg {
        WM_CLOSE => {
            // The application decides whether to close; never destroy here.
            state.push_window(WindowEvent::CloseRequested);
            return LRESULT(0);
        }
        WM_SIZE => {
            let size = (loword(lparam.0 as usize), hiword(lparam.0 as usize));
            if size != state.client_size {
                state.client_size = size;
                state.push_window(WindowEvent::Resized {
                    width: size.0,
                    height: size.1,
                });
            }
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            state.dpi = loword(wparam.0).max(1);
            // SAFETY: for WM_DPICHANGED, lparam points to the suggested window RECT.
            unsafe {
                let r = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            state.push_window(WindowEvent::ScaleChanged {
                scale: state.dpi as f32 / BASE_DPI,
            });
            return LRESULT(0);
        }
        WM_SETFOCUS => state.push_window(WindowEvent::FocusChanged { focused: true }),
        WM_KILLFOCUS => {
            state.release_all();
            state.push_window(WindowEvent::FocusChanged { focused: false });
        }
        WM_INPUT => handle_raw_input(state, lparam),
        WM_CHAR => handle_char(state, wparam.0 as u16),
        WM_MOUSEMOVE => {
            let x = loword(lparam.0 as usize) as u16 as i16 as i32;
            let y = hiword(lparam.0 as usize) as u16 as i16 as i32;
            state.push_input(InputEvent::MouseMove { x, y });
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1), // the presenter covers the whole client area
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            // SAFETY: standard paint bracket for this window; repaints the last frame.
            unsafe {
                let hdc = BeginPaint(hwnd, &mut paint);
                state.blit(hdc);
                let _ = EndPaint(hwnd, &paint);
            }
            return LRESULT(0);
        }
        WM_SYSCOMMAND if (wparam.0 & 0xFFF0) == SC_KEYMENU as usize => {
            // Alt must not open the system menu (it would steal input from the game).
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: default handling (required for WM_INPUT cleanup and everything not handled).
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn handle_char(state: &mut WindowState, unit: u16) {
    let text = match unit {
        0xD800..=0xDBFF => {
            state.high_surrogate = Some(unit);
            return;
        }
        0xDC00..=0xDFFF => match state.high_surrogate.take() {
            Some(high) => String::from_utf16(&[high, unit]).ok(),
            None => None,
        },
        _ => char::from_u32(u32::from(unit)).map(String::from),
    };
    if let Some(text) = text.filter(|t| t.chars().all(|c| !c.is_control())) {
        state.push_input(InputEvent::Text(text));
    }
}

fn handle_raw_input(state: &mut WindowState, lparam: LPARAM) {
    let handle = HRAWINPUT(lparam.0 as *mut c_void);
    let header_size = size_of::<RAWINPUTHEADER>() as u32;
    let mut size = 0u32;
    // SAFETY: querying the required buffer size for a valid HRAWINPUT.
    unsafe { GetRawInputData(handle, RID_INPUT, None, &mut size, header_size) };
    if size == 0 {
        return;
    }
    // u64 storage keeps the buffer suitably aligned for RAWINPUT.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: the buffer holds at least `size` bytes.
    let copied = unsafe {
        GetRawInputData(
            handle,
            RID_INPUT,
            Some(buffer.as_mut_ptr().cast()),
            &mut size,
            header_size,
        )
    };
    if copied == u32::MAX || (copied as usize) < size_of::<RAWINPUTHEADER>() {
        return;
    }
    // SAFETY: GetRawInputData filled a complete, aligned RAWINPUT.
    let raw = unsafe { &*(buffer.as_ptr().cast::<RAWINPUT>()) };
    if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
        // SAFETY: dwType says the union holds keyboard data.
        let kb = unsafe { raw.data.keyboard };
        let extended = kb.Flags & 0x02 != 0; // RI_KEY_E0
        let e1 = kb.Flags & 0x04 != 0; // RI_KEY_E1 (Pause)
        let up = kb.Flags & 0x01 != 0; // RI_KEY_BREAK
        if kb.VKey == 0xFF || (extended && kb.MakeCode == 0x2A) {
            return; // fake keys generated around Print Screen / Pause sequences
        }
        let key = if e1 {
            Key::Other(0xE100 | kb.MakeCode)
        } else {
            key_from_scancode(kb.MakeCode, extended)
        };
        if up {
            state.held_keys.remove(&key);
            state.push_input(InputEvent::KeyUp { key });
        } else {
            let repeat = !state.held_keys.insert(key);
            state.push_input(InputEvent::KeyDown { key, repeat });
        }
    } else if raw.header.dwType == RIM_TYPEMOUSE.0 {
        // SAFETY: dwType says the union holds mouse data.
        let mouse = unsafe { raw.data.mouse };
        let absolute = mouse.usFlags.0 & 0x01 != 0; // MOUSE_MOVE_ABSOLUTE (remote desktop, pens)
        if !absolute && (mouse.lLastX != 0 || mouse.lLastY != 0) {
            state.push_input(InputEvent::MouseDelta {
                dx: mouse.lLastX,
                dy: mouse.lLastY,
            });
        }
        // SAFETY: the button fields are valid for every mouse report.
        let (flags, data) = unsafe {
            (
                mouse.Anonymous.Anonymous.usButtonFlags,
                mouse.Anonymous.Anonymous.usButtonData,
            )
        };
        const BUTTONS: [(u16, u16, MouseButton); 5] = [
            (0x0001, 0x0002, MouseButton::Left),
            (0x0004, 0x0008, MouseButton::Right),
            (0x0010, 0x0020, MouseButton::Middle),
            (0x0040, 0x0080, MouseButton::Back),
            (0x0100, 0x0200, MouseButton::Forward),
        ];
        for (down, up, button) in BUTTONS {
            if flags & down != 0 {
                state.held_buttons.insert(button);
                state.push_input(InputEvent::MouseDown { button });
            }
            if flags & up != 0 {
                state.held_buttons.remove(&button);
                state.push_input(InputEvent::MouseUp { button });
            }
        }
        if flags & 0x0400 != 0 {
            // RI_MOUSE_WHEEL: usButtonData is a signed multiple of WHEEL_DELTA (120).
            state.push_input(InputEvent::MouseWheel {
                delta: f32::from(data as i16) / 120.0,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_KEYDOWN};

    fn hidden(width: u32, height: u32) -> (Win32Window, EventQueue) {
        let queue = EventQueue::new();
        let config = WindowConfig {
            title: "fe_platform test".to_owned(),
            width,
            height,
            mode: WindowMode::Hidden,
        };
        (
            Win32Window::create(&config, queue.clone()).expect("window"),
            queue,
        )
    }

    #[test]
    fn hidden_window_has_requested_client_size() {
        let (window, _) = hidden(640, 360);
        assert_eq!(window.client_size(), (640, 360));
        assert!(window.scale_factor() > 0.0);
        assert!(matches!(
            window.raw_handle(),
            RawSurfaceHandle::Win32 { .. }
        ));
    }

    #[test]
    fn hidden_window_presents_and_captures_frames() {
        // Above the Windows minimum window width (smaller client widths get clamped up).
        let (mut window, _) = hidden(320, 180);
        assert!(window.capture().is_none());
        let mut list = DrawList::default();
        list.clear([0.0, 1.0, 0.0]);
        list.text(4, 4, 16, [1.0, 1.0, 1.0], "hello");
        window.present(&list);
        let image = window.capture().expect("frame");
        assert_eq!((image.width, image.height), (320, 180));
        assert_eq!(image.pixel(310, 170), [0, 255, 0, 255]);
    }

    #[test]
    fn close_request_is_an_event_not_a_destroy() {
        let (mut window, queue) = hidden(320, 200);
        queue.drain();
        // SAFETY: posting a message to our own live window.
        unsafe { PostMessageW(Some(window.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0)) }.expect("post");
        window.pump();
        assert!(
            queue
                .drain()
                .contains(&PlatformEvent::Window(WindowEvent::CloseRequested))
        );
        // Still alive: pumping again works and the size query still answers.
        window.pump();
        assert_eq!(window.client_size(), (320, 200));
    }

    #[test]
    fn resize_produces_a_resized_event() {
        let (mut window, queue) = hidden(320, 200);
        queue.drain();
        window
            .apply_mode(&WindowConfig {
                title: String::new(),
                width: 500,
                height: 300,
                mode: WindowMode::Hidden,
            })
            .expect("resize");
        window.pump();
        assert!(
            queue
                .drain()
                .contains(&PlatformEvent::Window(WindowEvent::Resized {
                    width: 500,
                    height: 300
                }))
        );
        assert_eq!(window.client_size(), (500, 300));
    }

    #[test]
    fn legacy_key_messages_do_not_duplicate_raw_input() {
        // Keys come from Raw Input only; a posted WM_KEYDOWN must not produce a KeyDown.
        let (mut window, queue) = hidden(320, 200);
        queue.drain();
        // SAFETY: posting a message to our own live window.
        unsafe {
            PostMessageW(
                Some(window.hwnd()),
                WM_KEYDOWN,
                WPARAM(0x57),
                LPARAM(0x0011_0001),
            )
        }
        .expect("post");
        window.pump();
        assert!(!queue.drain().iter().any(|e| matches!(
            e,
            PlatformEvent::Input {
                event: InputEvent::KeyDown { .. },
                ..
            }
        )));
    }

    #[test]
    fn surrogate_pairs_become_one_text_event() {
        let mut state = WindowState {
            queue: EventQueue::new(),
            client_size: (0, 0),
            dpi: 96,
            held_keys: BTreeSet::new(),
            held_buttons: BTreeSet::new(),
            high_surrogate: None,
            canvas: None,
        };
        handle_char(&mut state, 0xD83D);
        handle_char(&mut state, 0xDE00); // U+1F600
        handle_char(&mut state, 0x08); // backspace: control, ignored
        handle_char(&mut state, u16::from(b'a'));
        let texts: Vec<String> = state
            .queue
            .drain()
            .into_iter()
            .filter_map(|e| match e {
                PlatformEvent::Input {
                    event: InputEvent::Text(t),
                    ..
                } => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["\u{1F600}".to_owned(), "a".to_owned()]);
    }

    #[test]
    fn focus_loss_releases_held_keys_and_buttons() {
        let mut state = WindowState {
            queue: EventQueue::new(),
            client_size: (0, 0),
            dpi: 96,
            held_keys: [Key::W, Key::LeftShift].into_iter().collect(),
            held_buttons: [MouseButton::Left].into_iter().collect(),
            high_surrogate: None,
            canvas: None,
        };
        state.release_all();
        let events = state.queue.drain();
        assert_eq!(events.len(), 3);
        assert!(state.held_keys.is_empty() && state.held_buttons.is_empty());
    }
}
