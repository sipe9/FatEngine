//! Platform events. Keys are **physical** (named by their US-layout position), so WASD stays
//! WASD on every keyboard layout; typed text arrives separately as [`InputEvent::Text`].

use serde::{Deserialize, Serialize};

/// A physical key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Key {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Escape,
    Enter,
    Space,
    Tab,
    Backspace,
    CapsLock,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
    LeftShift,
    RightShift,
    LeftControl,
    RightControl,
    LeftAlt,
    RightAlt,
    Minus,
    Equals,
    LeftBracket,
    RightBracket,
    Backslash,
    Semicolon,
    Apostrophe,
    Grave,
    Comma,
    Period,
    Slash,
    /// Any other key: platform scancode (Win64: set-1 scancode, `| 0xE000` if extended).
    Other(u16),
}

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// User input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    /// `repeat` is set for auto-repeat while the key is held.
    KeyDown {
        key: Key,
        repeat: bool,
    },
    KeyUp {
        key: Key,
    },
    /// Typed text (layout- and IME-aware), separate from physical keys.
    Text(String),
    /// Cursor position in client-area pixels.
    MouseMove {
        x: i32,
        y: i32,
    },
    /// Relative mouse motion (raw, unaccelerated where the platform provides it).
    MouseDelta {
        dx: i32,
        dy: i32,
    },
    MouseDown {
        button: MouseButton,
    },
    MouseUp {
        button: MouseButton,
    },
    /// Wheel motion in notches (positive = away from the user).
    MouseWheel {
        delta: f32,
    },
}

/// Window state changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WindowEvent {
    /// The user (or automation) asked to close the window. The app decides what to do.
    CloseRequested,
    /// New client-area size in pixels.
    Resized {
        width: u32,
        height: u32,
    },
    FocusChanged {
        focused: bool,
    },
    /// New DPI scale factor (1.0 = 96 DPI).
    ScaleChanged {
        scale: f32,
    },
}

/// Where an input event came from. Downstream code must not treat the two differently; the tag
/// exists for diagnostics and recording only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputOrigin {
    Device,
    Synthetic,
}

/// One event in the platform event queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PlatformEvent {
    Input {
        event: InputEvent,
        origin: InputOrigin,
    },
    Window(WindowEvent),
}
