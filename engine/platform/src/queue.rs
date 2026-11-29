//! The platform event queue: a single ordered stream fed by OS devices and by the synthetic
//! input source, drained once per frame by the main loop.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use crate::{InputEvent, InputOrigin, PlatformEvent, WindowEvent};

/// Thread-safe, cloneable handle to the event queue.
#[derive(Debug, Clone, Default)]
pub struct EventQueue {
    events: Arc<Mutex<VecDeque<PlatformEvent>>>,
}

impl EventQueue {
    pub fn new() -> EventQueue {
        EventQueue::default()
    }

    /// Appends an event (any thread).
    pub fn push(&self, event: PlatformEvent) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(event);
    }

    /// Appends device input.
    pub fn push_device_input(&self, event: InputEvent) {
        self.push(PlatformEvent::Input {
            event,
            origin: InputOrigin::Device,
        });
    }

    /// Takes all queued events, in arrival order.
    pub fn drain(&self) -> Vec<PlatformEvent> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    /// A handle for injecting input as if it came from a device (automation, agents, tests).
    pub fn synthetic(&self) -> SyntheticInput {
        SyntheticInput {
            queue: self.clone(),
        }
    }
}

/// The synthetic input source. Events injected here are indistinguishable downstream from device
/// input (apart from the diagnostic [`InputOrigin`] tag).
#[derive(Debug, Clone)]
pub struct SyntheticInput {
    queue: EventQueue,
}

impl SyntheticInput {
    pub fn send(&self, event: InputEvent) {
        self.queue.push(PlatformEvent::Input {
            event,
            origin: InputOrigin::Synthetic,
        });
    }

    /// Injects a window event (e.g. a close request from automation).
    pub fn send_window(&self, event: WindowEvent) {
        self.queue.push(PlatformEvent::Window(event));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Key;

    #[test]
    fn device_and_synthetic_events_share_one_ordered_stream() {
        let queue = EventQueue::new();
        let synthetic = queue.synthetic();
        queue.push_device_input(InputEvent::KeyDown {
            key: Key::W,
            repeat: false,
        });
        let handle = std::thread::spawn(move || {
            synthetic.send(InputEvent::KeyUp { key: Key::W });
        });
        handle.join().expect("thread");
        let events = queue.drain();
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events[0],
            PlatformEvent::Input {
                origin: InputOrigin::Device,
                ..
            }
        ));
        assert_eq!(
            events[1],
            PlatformEvent::Input {
                event: InputEvent::KeyUp { key: Key::W },
                origin: InputOrigin::Synthetic
            }
        );
        assert!(queue.drain().is_empty());
    }
}
