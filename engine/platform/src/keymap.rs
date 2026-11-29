//! Scancode (set 1, as delivered by Win32 Raw Input) to physical [`Key`] mapping. Platform
//! agnostic so it can be unit-tested everywhere.

use crate::Key;

/// Maps a set-1 make code (with the `E0` extended flag) to a physical key.
pub fn key_from_scancode(code: u16, extended: bool) -> Key {
    if extended {
        return match code {
            0x1C => Key::Enter, // keypad enter
            0x1D => Key::RightControl,
            0x38 => Key::RightAlt,
            0x47 => Key::Home,
            0x48 => Key::Up,
            0x49 => Key::PageUp,
            0x4B => Key::Left,
            0x4D => Key::Right,
            0x4F => Key::End,
            0x50 => Key::Down,
            0x51 => Key::PageDown,
            0x52 => Key::Insert,
            0x53 => Key::Delete,
            _ => Key::Other(code | 0xE000),
        };
    }
    match code {
        0x01 => Key::Escape,
        0x02 => Key::Digit1,
        0x03 => Key::Digit2,
        0x04 => Key::Digit3,
        0x05 => Key::Digit4,
        0x06 => Key::Digit5,
        0x07 => Key::Digit6,
        0x08 => Key::Digit7,
        0x09 => Key::Digit8,
        0x0A => Key::Digit9,
        0x0B => Key::Digit0,
        0x0C => Key::Minus,
        0x0D => Key::Equals,
        0x0E => Key::Backspace,
        0x0F => Key::Tab,
        0x10 => Key::Q,
        0x11 => Key::W,
        0x12 => Key::E,
        0x13 => Key::R,
        0x14 => Key::T,
        0x15 => Key::Y,
        0x16 => Key::U,
        0x17 => Key::I,
        0x18 => Key::O,
        0x19 => Key::P,
        0x1A => Key::LeftBracket,
        0x1B => Key::RightBracket,
        0x1C => Key::Enter,
        0x1D => Key::LeftControl,
        0x1E => Key::A,
        0x1F => Key::S,
        0x20 => Key::D,
        0x21 => Key::F,
        0x22 => Key::G,
        0x23 => Key::H,
        0x24 => Key::J,
        0x25 => Key::K,
        0x26 => Key::L,
        0x27 => Key::Semicolon,
        0x28 => Key::Apostrophe,
        0x29 => Key::Grave,
        0x2A => Key::LeftShift,
        0x2B => Key::Backslash,
        0x2C => Key::Z,
        0x2D => Key::X,
        0x2E => Key::C,
        0x2F => Key::V,
        0x30 => Key::B,
        0x31 => Key::N,
        0x32 => Key::M,
        0x33 => Key::Comma,
        0x34 => Key::Period,
        0x35 => Key::Slash,
        0x36 => Key::RightShift,
        0x38 => Key::LeftAlt,
        0x39 => Key::Space,
        0x3A => Key::CapsLock,
        0x3B => Key::F1,
        0x3C => Key::F2,
        0x3D => Key::F3,
        0x3E => Key::F4,
        0x3F => Key::F5,
        0x40 => Key::F6,
        0x41 => Key::F7,
        0x42 => Key::F8,
        0x43 => Key::F9,
        0x44 => Key::F10,
        0x57 => Key::F11,
        0x58 => Key::F12,
        _ => Key::Other(code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wasd_and_modifiers() {
        assert_eq!(key_from_scancode(0x11, false), Key::W);
        assert_eq!(key_from_scancode(0x1E, false), Key::A);
        assert_eq!(key_from_scancode(0x1F, false), Key::S);
        assert_eq!(key_from_scancode(0x20, false), Key::D);
        assert_eq!(key_from_scancode(0x2A, false), Key::LeftShift);
        assert_eq!(key_from_scancode(0x36, false), Key::RightShift);
        assert_eq!(key_from_scancode(0x1D, false), Key::LeftControl);
        assert_eq!(key_from_scancode(0x1D, true), Key::RightControl);
    }

    #[test]
    fn key_names_parse() {
        assert_eq!(Key::from_name("w"), Some(Key::W));
        assert_eq!(Key::from_name("Escape"), Some(Key::Escape));
        assert_eq!(Key::from_name("esc"), Some(Key::Escape));
        assert_eq!(Key::from_name("7"), Some(Key::Digit7));
        assert_eq!(Key::from_name("leftshift"), Some(Key::LeftShift));
        assert_eq!(Key::from_name("ArrowUp"), Some(Key::Up));
        assert_eq!(Key::from_name("nope"), None);
        for key in Key::ALL {
            assert_eq!(Key::from_name(&format!("{key:?}")), Some(*key), "{key:?}");
        }
    }

    #[test]
    fn extended_navigation_keys_differ_from_numpad() {
        assert_eq!(key_from_scancode(0x48, true), Key::Up);
        assert_eq!(key_from_scancode(0x48, false), Key::Other(0x48)); // numpad 8
        assert_eq!(key_from_scancode(0x5B, true), Key::Other(0xE05B)); // left Windows key
    }
}
