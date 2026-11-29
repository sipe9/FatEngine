//! Input → per-tick [`InputCommand`] (networking rule N2).
//!
//! Simulation never sees devices or raw events. Each fixed tick receives one `InputCommand`:
//! a serializable snapshot of held state plus the edges (pressed/released), text and motion that
//! happened since the previous tick. The same commands are what replays record and what clients
//! will send to a server (M13).

use std::collections::BTreeSet;

use fe_platform::{InputEvent, Key, MouseButton};
use serde::{Deserialize, Serialize};

/// The input of one simulation tick.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InputCommand {
    pub keys_held: BTreeSet<Key>,
    pub keys_pressed: BTreeSet<Key>,
    pub keys_released: BTreeSet<Key>,
    pub buttons_held: BTreeSet<MouseButton>,
    pub buttons_pressed: BTreeSet<MouseButton>,
    pub buttons_released: BTreeSet<MouseButton>,
    /// Text typed since the previous tick.
    pub text: String,
    /// Last known cursor position (client pixels), if the cursor was ever seen.
    pub cursor: Option<(i32, i32)>,
    /// Accumulated relative mouse motion since the previous tick.
    pub mouse_delta: (i32, i32),
    /// Accumulated wheel notches since the previous tick.
    pub wheel: f32,
}

impl InputCommand {
    pub fn held(&self, key: Key) -> bool {
        self.keys_held.contains(&key)
    }

    pub fn pressed(&self, key: Key) -> bool {
        self.keys_pressed.contains(&key)
    }

    pub fn released(&self, key: Key) -> bool {
        self.keys_released.contains(&key)
    }

    /// Whether anything at all happened this tick (beyond keys staying held).
    pub fn has_activity(&self) -> bool {
        !self.keys_pressed.is_empty()
            || !self.keys_released.is_empty()
            || !self.buttons_pressed.is_empty()
            || !self.buttons_released.is_empty()
            || !self.text.is_empty()
            || self.mouse_delta != (0, 0)
            || self.wheel != 0.0
    }
}

/// Folds events into the next tick's command.
#[derive(Debug, Default)]
pub struct InputAccumulator {
    next: InputCommand,
}

impl InputAccumulator {
    pub fn apply(&mut self, event: &InputEvent) {
        let next = &mut self.next;
        match event {
            InputEvent::KeyDown { key, repeat } => {
                if !*repeat && next.keys_held.insert(*key) {
                    next.keys_pressed.insert(*key);
                }
            }
            InputEvent::KeyUp { key } => {
                if next.keys_held.remove(key) {
                    next.keys_released.insert(*key);
                }
            }
            InputEvent::Text(text) => next.text.push_str(text),
            InputEvent::MouseMove { x, y } => next.cursor = Some((*x, *y)),
            InputEvent::MouseDelta { dx, dy } => {
                next.mouse_delta.0 += dx;
                next.mouse_delta.1 += dy;
            }
            InputEvent::MouseDown { button } => {
                if next.buttons_held.insert(*button) {
                    next.buttons_pressed.insert(*button);
                }
            }
            InputEvent::MouseUp { button } => {
                if next.buttons_held.remove(button) {
                    next.buttons_released.insert(*button);
                }
            }
            InputEvent::MouseWheel { delta } => next.wheel += delta,
        }
    }

    /// The command for the tick being simulated now. Held state carries over; edges, text and
    /// motion start empty for the following tick.
    pub fn take_tick(&mut self) -> InputCommand {
        let command = self.next.clone();
        let next = &mut self.next;
        next.keys_pressed.clear();
        next.keys_released.clear();
        next.buttons_pressed.clear();
        next.buttons_released.clear();
        next.text.clear();
        next.mouse_delta = (0, 0);
        next.wheel = 0.0;
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(key: Key) -> InputEvent {
        InputEvent::KeyDown { key, repeat: false }
    }

    #[test]
    fn edges_belong_to_one_tick_and_held_state_carries_over() {
        let mut acc = InputAccumulator::default();
        acc.apply(&down(Key::W));
        let t0 = acc.take_tick();
        assert!(t0.pressed(Key::W) && t0.held(Key::W));
        let t1 = acc.take_tick();
        assert!(!t1.pressed(Key::W) && t1.held(Key::W));
        acc.apply(&InputEvent::KeyUp { key: Key::W });
        let t2 = acc.take_tick();
        assert!(t2.released(Key::W) && !t2.held(Key::W));
        assert!(!acc.take_tick().has_activity());
    }

    #[test]
    fn tap_within_one_tick_is_pressed_and_released() {
        let mut acc = InputAccumulator::default();
        acc.apply(&down(Key::Space));
        acc.apply(&InputEvent::KeyUp { key: Key::Space });
        let t = acc.take_tick();
        assert!(t.pressed(Key::Space) && t.released(Key::Space) && !t.held(Key::Space));
    }

    #[test]
    fn repeats_do_not_create_new_presses() {
        let mut acc = InputAccumulator::default();
        acc.apply(&down(Key::A));
        acc.take_tick();
        acc.apply(&InputEvent::KeyDown {
            key: Key::A,
            repeat: true,
        });
        assert!(!acc.take_tick().pressed(Key::A));
    }

    #[test]
    fn motion_text_and_wheel_accumulate_per_tick() {
        let mut acc = InputAccumulator::default();
        acc.apply(&InputEvent::MouseDelta { dx: 3, dy: -1 });
        acc.apply(&InputEvent::MouseDelta { dx: 2, dy: -1 });
        acc.apply(&InputEvent::Text("h".to_owned()));
        acc.apply(&InputEvent::Text("i".to_owned()));
        acc.apply(&InputEvent::MouseWheel { delta: 1.0 });
        acc.apply(&InputEvent::MouseMove { x: 10, y: 20 });
        let t = acc.take_tick();
        assert_eq!(
            (t.mouse_delta, t.text.as_str(), t.wheel),
            ((5, -2), "hi", 1.0)
        );
        let t = acc.take_tick();
        assert_eq!((t.mouse_delta, t.text.as_str(), t.wheel), ((0, 0), "", 0.0));
        assert_eq!(t.cursor, Some((10, 20)), "cursor position persists");
    }

    #[test]
    fn commands_serialize() {
        let mut acc = InputAccumulator::default();
        acc.apply(&down(Key::W));
        let command = acc.take_tick();
        let json = serde_json::to_string(&command).expect("serialize");
        assert_eq!(
            serde_json::from_str::<InputCommand>(&json).expect("parse"),
            command
        );
    }
}
