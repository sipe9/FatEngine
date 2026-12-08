//! Viewport input, routed by the host (D-018: a round trip through the web UI costs a frame).
//!
//! - **Who gets the mouse:** a press or a wheel turn inside a visible viewport, outside the
//!   UI's popups and floating panels, is the viewport's, and so is everything after it until
//!   every button is up (a gesture). A gesture that starts in the page stays the page's even
//!   when it crosses a viewport (a dock drag, a slider). Moves with no button down go to the
//!   page, which keeps its hover states right.
//! - **Keyboard:** a viewport that takes a press takes the keyboard focus from the page, so
//!   W A S D fly (while looking) and F frames there rather than typing into a field; not
//!   looking, Q W E R pick the gizmo's tool and X its axes; the next press in the
//!   page gives the focus back. Ctrl shortcuts (undo, save) still reach the page's handler.
//! - **Drags** hide the cursor and put it back where the press was after each move, so they
//!   never run out of screen (not in automated runs, which post their own positions).
//!
//! The window procedure routes; the main loop takes the events and applies them to the
//! viewports' cameras (viewport.rs).

use std::cell::RefCell;
use std::collections::HashSet;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_CONTROL, VK_DELETE, VK_F11, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SetCursorPos, ShowCursor, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// What a drag does to the camera (camera.rs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Drag {
    Look,
    Orbit,
    Pan,
    Dolly,
}

/// Input for one viewport, in window pixels.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Event {
    Drag {
        viewport: String,
        drag: Drag,
        dx: f32,
        dy: f32,
    },
    /// Wheel notches (positive: away from the user, towards the scene).
    Wheel { viewport: String, notches: f32 },
    /// F: look at the selection, or the whole map.
    Frame { viewport: String },
    /// A left click (press and release without moving): pick what is at `x`, `y` (client
    /// pixels). It comes before its gesture's `Release`.
    Click {
        viewport: String,
        x: i32,
        y: i32,
        pick: Pick,
    },
    /// The left button went down without Alt, at `x`, `y` (client pixels): on a gizmo handle
    /// it starts a drag (and its click picks nothing).
    Press { viewport: String, x: i32, y: i32 },
    /// The cursor moved while that button is down (`snap`: Ctrl is down).
    Move {
        viewport: String,
        x: i32,
        y: i32,
        snap: bool,
    },
    /// That button came up.
    Release { viewport: String },
    /// A gizmo key (Q W E R, X), when the viewport is not flying.
    Gizmo { viewport: String, key: GizmoKey },
}

/// What a gizmo key does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GizmoKey {
    Tool(fe_editor_ipc::GizmoTool),
    /// X: World and Local axes.
    ToggleSpace,
}

/// The gizmo key `vk` is, if any.
fn gizmo_key(vk: u16) -> Option<GizmoKey> {
    use fe_editor_ipc::GizmoTool;
    match u8::try_from(vk).ok()? {
        b'Q' => Some(GizmoKey::Tool(GizmoTool::Select)),
        b'W' => Some(GizmoKey::Tool(GizmoTool::Move)),
        b'E' => Some(GizmoKey::Tool(GizmoTool::Rotate)),
        b'R' => Some(GizmoKey::Tool(GizmoTool::Scale)),
        b'X' => Some(GizmoKey::ToggleSpace),
        _ => None,
    }
}

/// What a click does to the selection (as clicks in the Outliner do).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pick {
    /// Selects what was clicked alone (nothing: clears the selection).
    Replace,
    /// Ctrl: adds it, or takes it out.
    Toggle,
    /// Shift: the run from the last selected.
    Range,
}

/// How far a left press may move and still be a click, in pixels.
const CLICK_SLOP: i32 = 4;

/// A press that went to a viewport, until every button is up.
struct Gesture {
    viewport: String,
    /// `None`: the left button without Alt, which clicks to pick.
    drag: Option<Drag>,
    /// Where the press was (client pixels), and how a click picks; `None` once it moved
    /// too far to be a click.
    click: Option<((i32, i32), Pick)>,
    /// Where the drag measures from, in client pixels.
    last: (i32, i32),
    /// Where the cursor goes back to after each move, in screen pixels (`None`: automated).
    anchor: Option<POINT>,
    hidden: bool,
}

#[derive(Default)]
struct Router {
    /// Visible viewports in client pixels: id, x, y, width, height.
    viewports: Vec<(String, i32, i32, i32, i32)>,
    /// The UI's popups and floating panels, which sit over viewports.
    occluders: Vec<(i32, i32, i32, i32)>,
    gesture: Option<Gesture>,
    /// A gesture the page has (pressed in the page, not released yet).
    page_gesture: bool,
    /// The viewport with the keyboard focus.
    focus: Option<String>,
    /// Keys held while a viewport has the focus (virtual-key codes).
    keys: HashSet<u16>,
    events: Vec<Event>,
    /// The viewport under the cursor and where (client pixels), while no button is down.
    hover: Option<(String, i32, i32)>,
    /// Windows was asked for the next `WM_MOUSELEAVE`.
    leave_tracked: bool,
}

/// WM_MOUSELEAVE, which the windows crate files under another feature.
const WM_MOUSELEAVE: u32 = 0x02A3;

thread_local! {
    static ROUTER: RefCell<Router> = RefCell::new(Router::default());
}

fn inside(x: i32, y: i32, (rx, ry, rw, rh): (i32, i32, i32, i32)) -> bool {
    x >= rx && x < rx + rw && y >= ry && y < ry + rh
}

impl Router {
    fn viewport_at(&self, x: i32, y: i32) -> Option<String> {
        if self.occluders.iter().any(|&r| inside(x, y, r)) {
            return None;
        }
        self.viewports
            .iter()
            .find(|(_, vx, vy, w, h)| inside(x, y, (*vx, *vy, *w, *h)))
            .map(|(id, ..)| id.clone())
    }
}

/// Where the viewports and the UI's occluders are, in client pixels.
pub(crate) fn set_layout(
    viewports: Vec<(String, i32, i32, i32, i32)>,
    occluders: Vec<(i32, i32, i32, i32)>,
) {
    ROUTER.with(|r| {
        let mut r = r.borrow_mut();
        r.viewports = viewports;
        r.occluders = occluders;
        // A popup that opened under a still cursor ends the hover, a moved viewport changes it.
        if let Some((_, x, y)) = r.hover.take() {
            r.hover = r.viewport_at(x, y).map(|id| (id, x, y));
        }
    });
}

/// What became of a mouse message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Routed {
    /// A viewport's: do not forward it.
    Viewport,
    /// The page's: forward it.
    Page,
    /// The page's, and the page should take the keyboard focus back from a viewport.
    PageTakesFocus,
}

fn point_of(lparam: LPARAM) -> (i32, i32) {
    (
        (lparam.0 & 0xFFFF) as i16 as i32,
        ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    )
}

fn key_down(vk: u16) -> bool {
    // SAFETY: plain query of this thread's key state.
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

/// Routes a window mouse message (client coordinates, screen for wheels). `automated`: the
/// position is posted by a script, so the cursor is left alone.
pub(crate) fn route_mouse(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    automated: bool,
) -> Routed {
    // A double-click's second press (the window asks for them, for the page) is a press here.
    let msg = match msg {
        WM_LBUTTONDBLCLK => WM_LBUTTONDOWN,
        WM_RBUTTONDBLCLK => WM_RBUTTONDOWN,
        WM_MBUTTONDBLCLK => WM_MBUTTONDOWN,
        m => m,
    };
    ROUTER.with(|r| {
        let mut r = r.borrow_mut();
        let (mut x, mut y) = point_of(lparam);
        let buttons = wparam.0 & 0x0013; // MK_LBUTTON | MK_RBUTTON | MK_MBUTTON
        match msg {
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let mut p = POINT { x, y };
                // SAFETY: valid window and point.
                let _ = unsafe { ScreenToClient(hwnd, &mut p) };
                (x, y) = (p.x, p.y);
                let target = match &r.gesture {
                    Some(g) => Some(g.viewport.clone()),
                    None if r.page_gesture => None,
                    None => r.viewport_at(x, y),
                };
                match target {
                    Some(viewport) if msg == WM_MOUSEWHEEL => {
                        let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                        r.events.push(Event::Wheel {
                            viewport,
                            notches: f32::from(delta) / 120.0,
                        });
                        Routed::Viewport
                    }
                    Some(_) => Routed::Viewport,
                    None => Routed::Page,
                }
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                r.hover = None;
                if r.gesture.is_some() {
                    return Routed::Viewport;
                }
                if r.page_gesture {
                    return Routed::Page;
                }
                let Some(viewport) = r.viewport_at(x, y) else {
                    r.page_gesture = true;
                    // SAFETY: plain Win32 call on the UI thread.
                    unsafe { SetCapture(hwnd) };
                    return if r.focus.take().is_some() {
                        r.keys.clear();
                        Routed::PageTakesFocus
                    } else {
                        Routed::Page
                    };
                };
                let alt = key_down(VK_MENU.0);
                let drag = match (msg, alt) {
                    (WM_RBUTTONDOWN, false) => Some(Drag::Look),
                    (WM_RBUTTONDOWN, true) => Some(Drag::Dolly),
                    (WM_MBUTTONDOWN, _) => Some(Drag::Pan),
                    (_, true) => Some(Drag::Orbit),
                    _ => None,
                };
                let mut anchor = None;
                let mut hidden = false;
                if drag.is_some() && !automated {
                    let mut p = POINT { x, y };
                    // SAFETY: valid window and point; the cursor shows again when the
                    // gesture ends.
                    unsafe {
                        let _ = ClientToScreen(hwnd, &mut p);
                        ShowCursor(false);
                    }
                    anchor = Some(p);
                    hidden = true;
                }
                // SAFETY: plain Win32 calls on the UI thread: the viewport takes the mouse
                // until the buttons are up, and the keyboard from the page.
                unsafe {
                    SetCapture(hwnd);
                    let _ = SetFocus(Some(hwnd));
                }
                r.focus = Some(viewport.clone());
                let pick = if wparam.0 & 0x0008 != 0 {
                    Pick::Toggle // MK_CONTROL
                } else if wparam.0 & 0x0004 != 0 {
                    Pick::Range // MK_SHIFT
                } else {
                    Pick::Replace
                };
                if drag.is_none() && msg == WM_LBUTTONDOWN {
                    r.events.push(Event::Press {
                        viewport: viewport.clone(),
                        x,
                        y,
                    });
                }
                r.gesture = Some(Gesture {
                    viewport,
                    drag,
                    click: (drag.is_none() && msg == WM_LBUTTONDOWN).then_some(((x, y), pick)),
                    last: (x, y),
                    anchor,
                    hidden,
                });
                Routed::Viewport
            }
            WM_MOUSEMOVE => {
                if r.gesture.is_none() {
                    // A move with no viewport gesture: the page's (its hover states), but the
                    // viewport under it hovers what is there.
                    r.hover = if r.page_gesture || buttons != 0 {
                        None
                    } else {
                        r.viewport_at(x, y).map(|id| (id, x, y))
                    };
                    if !r.leave_tracked && !automated {
                        let mut track = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        // SAFETY: a valid structure for our own window.
                        r.leave_tracked = unsafe { TrackMouseEvent(&mut track) }.is_ok();
                    }
                }
                let Some(g) = r.gesture.as_mut() else {
                    return Routed::Page;
                };
                let (dx, dy) = (x - g.last.0, y - g.last.1);
                if let Some(((px, py), _)) = g.click
                    && ((x - px).abs() > CLICK_SLOP || (y - py).abs() > CLICK_SLOP)
                {
                    g.click = None;
                }
                if let Some(anchor) = g.anchor {
                    // The cursor goes back to the press; its own move back reads as none.
                    let mut home = anchor;
                    // SAFETY: valid window and point.
                    let _ = unsafe { ScreenToClient(hwnd, &mut home) };
                    g.last = (home.x, home.y);
                    if (dx, dy) != (0, 0) {
                        // SAFETY: plain Win32 call.
                        let _ = unsafe { SetCursorPos(anchor.x, anchor.y) };
                    }
                } else {
                    g.last = (x, y);
                }
                if let Some(drag) = g.drag
                    && (dx, dy) != (0, 0)
                {
                    let viewport = g.viewport.clone();
                    r.events.push(Event::Drag {
                        viewport,
                        drag,
                        dx: dx as f32,
                        dy: dy as f32,
                    });
                } else if g.drag.is_none() && (dx, dy) != (0, 0) {
                    let viewport = g.viewport.clone();
                    r.events.push(Event::Move {
                        viewport,
                        x,
                        y,
                        snap: wparam.0 & 0x0008 != 0, // MK_CONTROL
                    });
                }
                Routed::Viewport
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                if buttons != 0 {
                    return if r.gesture.is_some() {
                        Routed::Viewport
                    } else {
                        Routed::Page
                    };
                }
                // SAFETY: plain Win32 call.
                let _ = unsafe { ReleaseCapture() };
                if let Some(g) = r.gesture.as_ref() {
                    let viewport = g.viewport.clone();
                    let left = g.drag.is_none();
                    if let Some(((x, y), pick)) = g.click {
                        r.events.push(Event::Click {
                            viewport: viewport.clone(),
                            x,
                            y,
                            pick,
                        });
                    }
                    if left {
                        r.events.push(Event::Release { viewport });
                    }
                    end_gesture(&mut r);
                    Routed::Viewport
                } else {
                    r.page_gesture = false;
                    Routed::Page
                }
            }
            WM_MOUSELEAVE => {
                // The cursor left the window (the page hears it too, for its hover states).
                r.hover = None;
                r.leave_tracked = false;
                if r.gesture.is_some() {
                    Routed::Viewport
                } else {
                    Routed::Page
                }
            }
            _ => {
                if r.gesture.is_some() {
                    Routed::Viewport
                } else {
                    Routed::Page
                }
            }
        }
    })
}

/// The viewport under the cursor and the cursor's place in it (client pixels), while no
/// button is down and nothing covers it.
pub(crate) fn hover() -> Option<(String, i32, i32)> {
    ROUTER.with(|r| r.borrow().hover.clone())
}

fn end_gesture(r: &mut Router) {
    if let Some(g) = r.gesture.take()
        && g.hidden
    {
        // SAFETY: balances the ShowCursor(false) at the press.
        unsafe { ShowCursor(true) };
    }
}

/// The capture went elsewhere (another window, a system dialog): any gesture ends. Our own
/// `ReleaseCapture` sends this while routing (the router is borrowed then): that one is ignored.
pub(crate) fn capture_lost() {
    ROUTER.with(|r| {
        if let Ok(mut r) = r.try_borrow_mut() {
            // A left gesture's end still reaches the viewport (a gizmo drag ends).
            if let Some(g) = r.gesture.as_ref().filter(|g| g.drag.is_none()) {
                let viewport = g.viewport.clone();
                r.events.push(Event::Release { viewport });
            }
            end_gesture(&mut r);
            r.page_gesture = false;
        }
    });
}

/// The window lost the keyboard: no key stays held.
pub(crate) fn focus_lost() {
    ROUTER.with(|r| {
        if let Ok(mut r) = r.try_borrow_mut() {
            r.keys.clear();
        }
    });
}

/// What became of a key message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyRouted {
    /// Not a viewport's: the window's default handling.
    Window,
    Viewport,
    /// A Ctrl shortcut (the key's lower-case letter, and whether Shift is down) for the page's
    /// shortcut handler.
    Shortcut(char, bool),
    /// Delete (the selection) for the page's shortcut handler.
    Delete,
    /// A key the page handles for this viewport: `g` (game view) or `F11` (fullscreen).
    PageKey {
        viewport: String,
        key: &'static str,
    },
}

/// Routes a key message while the window has the keyboard.
pub(crate) fn route_key(msg: u32, wparam: WPARAM) -> KeyRouted {
    ROUTER.with(|r| {
        let mut r = r.borrow_mut();
        let Some(viewport) = r.focus.clone() else {
            return KeyRouted::Window;
        };
        let vk = wparam.0 as u16;
        let ctrl = key_down(VK_CONTROL.0);
        match msg {
            WM_KEYDOWN if ctrl && (u16::from(b'A')..=u16::from(b'Z')).contains(&vk) => {
                KeyRouted::Shortcut(
                    char::from(vk as u8).to_ascii_lowercase(),
                    key_down(VK_SHIFT.0),
                )
            }
            WM_KEYDOWN if vk == VK_DELETE.0 && !ctrl => KeyRouted::Delete,
            // Game view and fullscreen, the page's (it keeps the viewport's choices). Not while
            // looking around (G is not a flying key, but a stray press should not change the
            // view), nor for the key's repeats.
            WM_KEYDOWN if vk == u16::from(b'G') || vk == VK_F11.0 => {
                let looking = r
                    .gesture
                    .as_ref()
                    .is_some_and(|g| g.drag == Some(Drag::Look));
                let repeat = !r.keys.insert(vk);
                if repeat || (looking && vk != VK_F11.0) {
                    KeyRouted::Viewport
                } else {
                    KeyRouted::PageKey {
                        viewport,
                        key: if vk == VK_F11.0 { "F11" } else { "g" },
                    }
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let looking = r
                    .gesture
                    .as_ref()
                    .is_some_and(|g| g.drag == Some(Drag::Look));
                if vk == u16::from(b'F') && !r.keys.contains(&vk) {
                    r.events.push(Event::Frame { viewport });
                } else if msg == WM_KEYDOWN
                    && !looking
                    && !r.keys.contains(&vk)
                    && let Some(key) = gizmo_key(vk)
                {
                    r.events.push(Event::Gizmo { viewport, key });
                }
                r.keys.insert(vk);
                // Alt alone would open the window menu: the viewport keeps it (Alt + F4 and
                // the other system keys still reach the window).
                if msg == WM_KEYDOWN || vk == VK_MENU.0 {
                    KeyRouted::Viewport
                } else {
                    KeyRouted::Window
                }
            }
            WM_KEYUP | WM_SYSKEYUP => {
                r.keys.remove(&vk);
                if msg == WM_KEYUP || vk == VK_MENU.0 {
                    KeyRouted::Viewport
                } else {
                    KeyRouted::Window
                }
            }
            _ => KeyRouted::Window,
        }
    })
}

/// The events since the last call.
pub(crate) fn take_events() -> Vec<Event> {
    ROUTER.with(|r| std::mem::take(&mut r.borrow_mut().events))
}

/// Whether a click waits to be taken, in viewport `id` (the automated run waits for it).
pub(crate) fn click_queued(id: &str) -> bool {
    ROUTER.with(|r| {
        r.borrow()
            .events
            .iter()
            .any(|e| matches!(e, Event::Click { viewport, .. } if viewport == id))
    })
}

/// While a viewport is looking (right button), where W A S D Q E fly it: the viewport, the
/// direction (x right, y up, z forward) and the speed boost (Shift: 4 times as fast).
pub(crate) fn flying() -> Option<(String, fe_math::Vec3, f32)> {
    ROUTER.with(|r| {
        let r = r.borrow();
        let g = r.gesture.as_ref()?;
        if g.drag != Some(Drag::Look) {
            return None;
        }
        let held = |c: u8| r.keys.contains(&u16::from(c));
        let axis = |plus: u8, minus: u8| {
            f32::from(u8::from(held(plus))) - f32::from(u8::from(held(minus)))
        };
        let dir = fe_math::Vec3::new(axis(b'D', b'A'), axis(b'E', b'Q'), axis(b'W', b'S'));
        let boost = if key_down(VK_SHIFT.0) { 4.0 } else { 1.0 };
        Some((g.viewport.clone(), dir, boost))
    })
}
