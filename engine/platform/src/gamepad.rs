//! Gamepads: polled state turned into [`InputEvent`]s on the platform event queue.
//!
//! Win64 backend: **XInput** (4 slots; Xbox-compatible controllers). The engine-facing model
//! (events, per-tick state in `InputCommand`) does not depend on it, so a GameInput backend can
//! replace it without touching games (docs/features/platform.md).
//!
//! The state → event logic ([`diff`], [`normalize_stick`], [`normalize_trigger`]) is platform
//! independent and unit tested.

use std::time::{Duration, Instant};

use crate::{EventQueue, GamepadAxis, GamepadButton, InputEvent};

/// Gamepad slots polled.
pub const MAX_PADS: usize = 4;
/// Axis changes smaller than this are not reported (avoids event spam from noise).
pub const AXIS_EPSILON: f32 = 0.01;
/// How often an empty slot is probed (probing a disconnected XInput slot is slow).
const PROBE_INTERVAL: Duration = Duration::from_millis(1000);

/// State of one pad at one poll.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PadSnapshot {
    pub connected: bool,
    /// Bit `i` set = `GamepadButton::ALL[i]` held.
    pub buttons: u16,
    /// Indexed by [`GamepadAxis::index`].
    pub axes: [f32; 6],
}

impl PadSnapshot {
    pub fn held(&self, button: GamepadButton) -> bool {
        self.buttons & bit(button) != 0
    }
}

pub fn bit(button: GamepadButton) -> u16 {
    let index = GamepadButton::ALL
        .iter()
        .position(|b| *b == button)
        .unwrap_or(0);
    1 << index
}

/// Radial deadzone: inside `deadzone` → 0; outside, the magnitude is rescaled to 0..1 (so small
/// deflections just outside the deadzone start near 0). +Y means up, as XInput reports it.
pub fn normalize_stick(x: i16, y: i16, deadzone: i16) -> (f32, f32) {
    let (fx, fy) = (f32::from(x), f32::from(y));
    let magnitude = (fx * fx + fy * fy).sqrt();
    let deadzone = f32::from(deadzone);
    if magnitude <= deadzone {
        return (0.0, 0.0);
    }
    let max = 32767.0;
    let scaled = ((magnitude.min(max) - deadzone) / (max - deadzone)).clamp(0.0, 1.0);
    let (nx, ny) = (fx / magnitude * scaled, fy / magnitude * scaled);
    (nx.clamp(-1.0, 1.0), ny.clamp(-1.0, 1.0))
}

/// Trigger 0..255 with a threshold → 0..1.
pub fn normalize_trigger(value: u8, threshold: u8) -> f32 {
    if value <= threshold {
        0.0
    } else {
        f32::from(value - threshold) / f32::from(255 - threshold)
    }
}

/// Events that turn `prev` into `next` for slot `pad`.
pub fn diff(pad: u8, prev: &PadSnapshot, next: &PadSnapshot) -> Vec<InputEvent> {
    let mut events = Vec::new();
    if !prev.connected && next.connected {
        events.push(InputEvent::GamepadConnected { pad });
    }
    // A disconnect releases everything first, so nothing stays "held" in the game.
    let target = if next.connected {
        *next
    } else {
        PadSnapshot::default()
    };
    if prev.connected || next.connected {
        for button in GamepadButton::ALL {
            match (prev.held(button), target.held(button)) {
                (false, true) => events.push(InputEvent::GamepadButtonDown { pad, button }),
                (true, false) => events.push(InputEvent::GamepadButtonUp { pad, button }),
                _ => {}
            }
        }
        for axis in GamepadAxis::ALL {
            let (old, new) = (prev.axes[axis.index()], target.axes[axis.index()]);
            let reached_rest = new == 0.0 && old != 0.0;
            if (new - old).abs() >= AXIS_EPSILON || reached_rest {
                events.push(InputEvent::GamepadAxisMoved {
                    pad,
                    axis,
                    value: new,
                });
            }
        }
    }
    if prev.connected && !next.connected {
        events.push(InputEvent::GamepadDisconnected { pad });
    }
    events
}

/// Polls the OS gamepad API and pushes events for changes.
#[derive(Debug)]
pub struct Gamepads {
    last: [PadSnapshot; MAX_PADS],
    next_probe: [Instant; MAX_PADS],
}

impl Default for Gamepads {
    fn default() -> Self {
        let now = Instant::now();
        Gamepads {
            last: [PadSnapshot::default(); MAX_PADS],
            next_probe: [now; MAX_PADS],
        }
    }
}

impl Gamepads {
    pub fn new() -> Gamepads {
        Gamepads::default()
    }

    /// Polls connected pads every call and empty slots once per second.
    pub fn poll(&mut self, queue: &EventQueue) {
        let now = Instant::now();
        for slot in 0..MAX_PADS {
            if !self.last[slot].connected && now < self.next_probe[slot] {
                continue;
            }
            let next = read_pad(slot);
            if !next.connected {
                self.next_probe[slot] = now + PROBE_INTERVAL;
            }
            for event in diff(slot as u8, &self.last[slot], &next) {
                queue.push_device_input(event);
            }
            self.last[slot] = next;
        }
    }
}

#[cfg(windows)]
fn read_pad(slot: usize) -> PadSnapshot {
    use windows::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK, XINPUT_GAMEPAD_DPAD_DOWN,
        XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT, XINPUT_GAMEPAD_DPAD_UP,
        XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB, XINPUT_GAMEPAD_RIGHT_SHOULDER,
        XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START, XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y,
        XINPUT_STATE, XInputGetState,
    };

    // XInput's recommended deadzones (XINPUT_GAMEPAD_*_THUMB_DEADZONE, *_TRIGGER_THRESHOLD).
    const LEFT_DEADZONE: i16 = 7849;
    const RIGHT_DEADZONE: i16 = 8689;
    const TRIGGER_THRESHOLD: u8 = 30;

    let mut state = XINPUT_STATE::default();
    // SAFETY: valid slot index (< 4) and a valid output struct.
    let result = unsafe { XInputGetState(slot as u32, &mut state) };
    if result != 0 {
        return PadSnapshot::default(); // ERROR_DEVICE_NOT_CONNECTED or other failure
    }
    let pad = state.Gamepad;
    let mapping = [
        (XINPUT_GAMEPAD_A, GamepadButton::A),
        (XINPUT_GAMEPAD_B, GamepadButton::B),
        (XINPUT_GAMEPAD_X, GamepadButton::X),
        (XINPUT_GAMEPAD_Y, GamepadButton::Y),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, GamepadButton::LeftShoulder),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, GamepadButton::RightShoulder),
        (XINPUT_GAMEPAD_BACK, GamepadButton::View),
        (XINPUT_GAMEPAD_START, GamepadButton::Menu),
        (XINPUT_GAMEPAD_LEFT_THUMB, GamepadButton::LeftStick),
        (XINPUT_GAMEPAD_RIGHT_THUMB, GamepadButton::RightStick),
        (XINPUT_GAMEPAD_DPAD_UP, GamepadButton::DPadUp),
        (XINPUT_GAMEPAD_DPAD_DOWN, GamepadButton::DPadDown),
        (XINPUT_GAMEPAD_DPAD_LEFT, GamepadButton::DPadLeft),
        (XINPUT_GAMEPAD_DPAD_RIGHT, GamepadButton::DPadRight),
    ];
    let buttons = mapping
        .iter()
        .filter(|(flag, _)| pad.wButtons.0 & flag.0 != 0)
        .fold(0u16, |acc, (_, button)| acc | bit(*button));
    let (lx, ly) = normalize_stick(pad.sThumbLX, pad.sThumbLY, LEFT_DEADZONE);
    let (rx, ry) = normalize_stick(pad.sThumbRX, pad.sThumbRY, RIGHT_DEADZONE);
    PadSnapshot {
        connected: true,
        buttons,
        axes: [
            lx,
            ly,
            rx,
            ry,
            normalize_trigger(pad.bLeftTrigger, TRIGGER_THRESHOLD),
            normalize_trigger(pad.bRightTrigger, TRIGGER_THRESHOLD),
        ],
    }
}

#[cfg(not(windows))]
fn read_pad(_slot: usize) -> PadSnapshot {
    PadSnapshot::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadzones() {
        assert_eq!(normalize_stick(1000, -1000, 7849), (0.0, 0.0));
        let (x, y) = normalize_stick(32767, 0, 7849);
        assert!((x - 1.0).abs() < 1e-6 && y == 0.0);
        let (x, _) = normalize_stick(20000, 0, 7849);
        assert!(x > 0.0 && x < 1.0);
        assert_eq!(normalize_trigger(20, 30), 0.0);
        assert_eq!(normalize_trigger(255, 30), 1.0);
    }

    #[test]
    fn connect_press_move_release_disconnect() {
        let idle = PadSnapshot {
            connected: true,
            ..PadSnapshot::default()
        };
        let events = diff(0, &PadSnapshot::default(), &idle);
        assert_eq!(events, vec![InputEvent::GamepadConnected { pad: 0 }]);

        let mut active = idle;
        active.buttons = bit(GamepadButton::A);
        active.axes[GamepadAxis::LeftX.index()] = 0.5;
        let events = diff(0, &idle, &active);
        assert!(events.contains(&InputEvent::GamepadButtonDown {
            pad: 0,
            button: GamepadButton::A
        }));
        assert!(events.contains(&InputEvent::GamepadAxisMoved {
            pad: 0,
            axis: GamepadAxis::LeftX,
            value: 0.5
        }));

        let mut noisy = active;
        noisy.axes[GamepadAxis::LeftX.index()] = 0.505;
        assert!(
            diff(0, &active, &noisy).is_empty(),
            "sub-epsilon noise ignored"
        );

        let gone = diff(0, &active, &PadSnapshot::default());
        assert!(gone.contains(&InputEvent::GamepadButtonUp {
            pad: 0,
            button: GamepadButton::A
        }));
        assert!(gone.contains(&InputEvent::GamepadAxisMoved {
            pad: 0,
            axis: GamepadAxis::LeftX,
            value: 0.0
        }));
        assert_eq!(
            gone.last(),
            Some(&InputEvent::GamepadDisconnected { pad: 0 })
        );
    }

    #[test]
    fn right_stick_and_left_trigger_produce_events() {
        let idle = PadSnapshot {
            connected: true,
            ..PadSnapshot::default()
        };
        let (rx, ry) = normalize_stick(-32768, 20000, 8689);
        assert!(rx < -0.5 && ry > 0.2, "right stick normalized: {rx} {ry}");
        let mut moved = idle;
        moved.axes[GamepadAxis::RightX.index()] = rx;
        moved.axes[GamepadAxis::RightY.index()] = ry;
        moved.axes[GamepadAxis::LeftTrigger.index()] = normalize_trigger(200, 30);
        let events = diff(2, &idle, &moved);
        for axis in [
            GamepadAxis::RightX,
            GamepadAxis::RightY,
            GamepadAxis::LeftTrigger,
        ] {
            assert!(
                events.iter().any(|e| matches!(
                    e,
                    InputEvent::GamepadAxisMoved { pad: 2, axis: a, .. } if *a == axis
                )),
                "{axis:?} missing from {events:?}"
            );
        }
    }

    #[test]
    fn axis_indices_match_snapshot_layout() {
        // read_pad fills axes as [LX, LY, RX, RY, LT, RT]; the enum order must agree.
        let order: Vec<usize> = GamepadAxis::ALL.iter().map(|a| a.index()).collect();
        assert_eq!(order, vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn names_parse() {
        assert_eq!(GamepadButton::from_name("a"), Some(GamepadButton::A));
        assert_eq!(GamepadButton::from_name("start"), Some(GamepadButton::Menu));
        assert_eq!(
            GamepadButton::from_name("DPadUp"),
            Some(GamepadButton::DPadUp)
        );
        assert_eq!(
            GamepadAxis::from_name("lefttrigger"),
            Some(GamepadAxis::LeftTrigger)
        );
        assert_eq!(GamepadAxis::from_name("nope"), None);
    }

    #[test]
    fn polling_without_pads_is_quiet() {
        let queue = EventQueue::new();
        let mut pads = Gamepads::new();
        pads.poll(&queue);
        // CI machines have no pad; a dev machine might. Either way: no spurious buttons.
        assert!(queue.drain().iter().all(|e| !matches!(
            e,
            crate::PlatformEvent::Input {
                event: InputEvent::GamepadButtonDown { .. },
                ..
            }
        )));
    }
}
