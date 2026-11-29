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

impl Key {
    /// Every named key (excludes [`Key::Other`]).
    pub const ALL: &'static [Key] = &[
        Key::A,
        Key::B,
        Key::C,
        Key::D,
        Key::E,
        Key::F,
        Key::G,
        Key::H,
        Key::I,
        Key::J,
        Key::K,
        Key::L,
        Key::M,
        Key::N,
        Key::O,
        Key::P,
        Key::Q,
        Key::R,
        Key::S,
        Key::T,
        Key::U,
        Key::V,
        Key::W,
        Key::X,
        Key::Y,
        Key::Z,
        Key::Digit0,
        Key::Digit1,
        Key::Digit2,
        Key::Digit3,
        Key::Digit4,
        Key::Digit5,
        Key::Digit6,
        Key::Digit7,
        Key::Digit8,
        Key::Digit9,
        Key::F1,
        Key::F2,
        Key::F3,
        Key::F4,
        Key::F5,
        Key::F6,
        Key::F7,
        Key::F8,
        Key::F9,
        Key::F10,
        Key::F11,
        Key::F12,
        Key::Escape,
        Key::Enter,
        Key::Space,
        Key::Tab,
        Key::Backspace,
        Key::CapsLock,
        Key::Insert,
        Key::Delete,
        Key::Home,
        Key::End,
        Key::PageUp,
        Key::PageDown,
        Key::Left,
        Key::Right,
        Key::Up,
        Key::Down,
        Key::LeftShift,
        Key::RightShift,
        Key::LeftControl,
        Key::RightControl,
        Key::LeftAlt,
        Key::RightAlt,
        Key::Minus,
        Key::Equals,
        Key::LeftBracket,
        Key::RightBracket,
        Key::Backslash,
        Key::Semicolon,
        Key::Apostrophe,
        Key::Grave,
        Key::Comma,
        Key::Period,
        Key::Slash,
    ];

    /// Parses a key name (case-insensitive): variant names (`W`, `Escape`, `LeftShift`),
    /// single digits (`1`), and common aliases (`Esc`, `Return`, `Shift`, `Ctrl`, `Alt`).
    pub fn from_name(name: &str) -> Option<Key> {
        let lower = name.trim().to_ascii_lowercase();
        let alias = match lower.as_str() {
            "esc" => Some(Key::Escape),
            "return" => Some(Key::Enter),
            "shift" => Some(Key::LeftShift),
            "ctrl" | "control" => Some(Key::LeftControl),
            "alt" => Some(Key::LeftAlt),
            "arrowleft" => Some(Key::Left),
            "arrowright" => Some(Key::Right),
            "arrowup" => Some(Key::Up),
            "arrowdown" => Some(Key::Down),
            d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                Key::from_name(&format!("Digit{d}"))
            }
            _ => None,
        };
        alias.or_else(|| {
            Key::ALL
                .iter()
                .copied()
                .find(|k| format!("{k:?}").eq_ignore_ascii_case(&lower))
        })
    }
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

impl MouseButton {
    /// Parses `left`, `right`, `middle`, `back` or `forward` (case-insensitive).
    pub fn from_name(name: &str) -> Option<MouseButton> {
        match name.trim().to_ascii_lowercase().as_str() {
            "left" => Some(MouseButton::Left),
            "right" => Some(MouseButton::Right),
            "middle" => Some(MouseButton::Middle),
            "back" => Some(MouseButton::Back),
            "forward" => Some(MouseButton::Forward),
            _ => None,
        }
    }
}

/// A gamepad button (Xbox layout names; other pads map onto the same positions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum GamepadButton {
    A,
    B,
    X,
    Y,
    LeftShoulder,
    RightShoulder,
    /// "Back"/"Select" on older pads.
    View,
    /// "Start" on older pads.
    Menu,
    LeftStick,
    RightStick,
    DPadUp,
    DPadDown,
    DPadLeft,
    DPadRight,
}

impl GamepadButton {
    pub const ALL: [GamepadButton; 14] = [
        GamepadButton::A,
        GamepadButton::B,
        GamepadButton::X,
        GamepadButton::Y,
        GamepadButton::LeftShoulder,
        GamepadButton::RightShoulder,
        GamepadButton::View,
        GamepadButton::Menu,
        GamepadButton::LeftStick,
        GamepadButton::RightStick,
        GamepadButton::DPadUp,
        GamepadButton::DPadDown,
        GamepadButton::DPadLeft,
        GamepadButton::DPadRight,
    ];

    /// Parses a button name (case-insensitive; `back`/`start` alias `View`/`Menu`).
    pub fn from_name(name: &str) -> Option<GamepadButton> {
        let lower = name.trim().to_ascii_lowercase();
        match lower.as_str() {
            "back" | "select" => return Some(GamepadButton::View),
            "start" => return Some(GamepadButton::Menu),
            _ => {}
        }
        GamepadButton::ALL
            .iter()
            .copied()
            .find(|b| format!("{b:?}").eq_ignore_ascii_case(&lower))
    }
}

/// A gamepad axis. Sticks report -1..1 (deadzone applied, +Y up); triggers 0..1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum GamepadAxis {
    LeftX,
    LeftY,
    RightX,
    RightY,
    LeftTrigger,
    RightTrigger,
}

impl GamepadAxis {
    pub const ALL: [GamepadAxis; 6] = [
        GamepadAxis::LeftX,
        GamepadAxis::LeftY,
        GamepadAxis::RightX,
        GamepadAxis::RightY,
        GamepadAxis::LeftTrigger,
        GamepadAxis::RightTrigger,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub fn from_name(name: &str) -> Option<GamepadAxis> {
        GamepadAxis::ALL
            .iter()
            .copied()
            .find(|a| format!("{a:?}").eq_ignore_ascii_case(name.trim()))
    }

    /// Valid value range of the axis.
    pub fn range(self) -> (f32, f32) {
        match self {
            GamepadAxis::LeftTrigger | GamepadAxis::RightTrigger => (0.0, 1.0),
            _ => (-1.0, 1.0),
        }
    }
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
    /// Gamepad slot `pad` connected.
    GamepadConnected {
        pad: u8,
    },
    /// Gamepad slot `pad` disconnected (preceded by releases of everything it held).
    GamepadDisconnected {
        pad: u8,
    },
    GamepadButtonDown {
        pad: u8,
        button: GamepadButton,
    },
    GamepadButtonUp {
        pad: u8,
        button: GamepadButton,
    },
    /// New value of an axis (see [`GamepadAxis`] for ranges).
    GamepadAxisMoved {
        pad: u8,
        axis: GamepadAxis,
        value: f32,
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
