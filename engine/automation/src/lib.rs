//! Automation core (D-020, docs/features/agent-control-mcp.md).
//!
//! Transports (the MCP server in `fe_mcp`, later others) turn requests into [`Command`]s and send
//! them through an [`AutomationHandle`] from any thread. The main loop owns the
//! [`AutomationHub`] and runs commands at one defined point per frame (after pumping the
//! platform, before simulation), so automation never races the simulation:
//!
//! ```text
//! pump → hub.process() → drain events → ticks (hub.allowed_ticks / hub.on_tick) → present
//! ```
//!
//! Input is injected through the platform's synthetic input source, i.e. exactly the path real
//! device input takes.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use fe_platform::{GamepadAxis, GamepadButton, Image, InputEvent, Key, MouseButton};
use serde_json::{Value, json};
use tracing::Level;

/// What a session may do (docs/features/agent-control-mcp.md, "Security and safety").
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Captures, queries, logs.
    Observe,
    /// Plus input injection, stepping and quitting.
    Interact,
}

impl Tier {
    pub fn parse(text: &str) -> Option<Tier> {
        match text {
            "observe" => Some(Tier::Observe),
            "interact" => Some(Tier::Interact),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Observe => "observe",
            Tier::Interact => "interact",
        }
    }
}

/// How a key or button is actuated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actuation {
    /// Down now, up after `hold_frames` ticks (at least 1, so the press is seen by a tick).
    Press {
        hold_frames: u32,
    },
    Down,
    Up,
}

/// One automation request.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Info,
    /// Frame timing and engine counters.
    Stats,
    Logs {
        max: usize,
        min_level: Level,
    },
    Screenshot,
    /// Native GPU frame capture (D-025) of the last presented frame. `label` is appended to
    /// the capture's directory name (the engine picks the directory).
    GpuCapture {
        label: Option<String>,
    },
    GameState,
    Key {
        key: Key,
        actuation: Actuation,
    },
    Text(String),
    MouseMove {
        x: i32,
        y: i32,
    },
    MouseButton {
        button: MouseButton,
        actuation: Actuation,
    },
    MouseWheel(f32),
    GamepadButton {
        pad: u8,
        button: GamepadButton,
        actuation: Actuation,
    },
    /// Sets an axis (clamped to its range); persists until changed.
    GamepadAxis {
        pad: u8,
        axis: GamepadAxis,
        value: f32,
    },
    /// Reply after `n` more ticks have been simulated.
    WaitFrames(u64),
    /// Pause the simulation (`true`) so it only advances through [`Command::Step`].
    StepMode(bool),
    /// In step mode: simulate `n` ticks, reply when done.
    Step(u64),
    /// Request a clean shutdown.
    Quit,
}

impl Command {
    /// The tier required to run this command.
    pub fn required_tier(&self) -> Tier {
        match self {
            Command::Info
            | Command::Stats
            | Command::Logs { .. }
            | Command::Screenshot
            | Command::GpuCapture { .. }
            | Command::GameState => Tier::Observe,
            _ => Tier::Interact,
        }
    }
}

/// Successful result of a command.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Info(Value),
    Stats(Value),
    Logs(Vec<String>),
    Screenshot(Image),
    /// Where a GPU capture was written and what it contains.
    GpuCapture(Value),
    GameState(Value),
    /// Command finished; the simulation is at `tick` (ticks simulated so far).
    Done {
        tick: u64,
    },
}

/// Result of a command (`Err` is a message for the caller).
pub type Response = Result<Reply, String>;

#[derive(Debug)]
struct Request {
    command: Command,
    reply: Sender<Response>,
}

/// Thread-safe, cloneable sender used by transports.
#[derive(Debug, Clone)]
pub struct AutomationHandle {
    requests: Sender<Request>,
}

impl AutomationHandle {
    /// Sends `command` and blocks until the main loop answers or `timeout` passes.
    pub fn call(&self, command: Command, timeout: Duration) -> Response {
        let (reply, answer) = mpsc::channel();
        self.requests
            .send(Request { command, reply })
            .map_err(|_| "the engine is shutting down".to_owned())?;
        match answer.recv_timeout(timeout) {
            Ok(response) => response,
            Err(RecvTimeoutError::Timeout) => {
                Err(format!("timed out after {} s", timeout.as_secs_f32()))
            }
            Err(RecvTimeoutError::Disconnected) => Err("the engine is shutting down".to_owned()),
        }
    }
}

/// What the hub needs from the running engine during [`AutomationHub::process`].
pub trait FrameAccess {
    /// Ticks simulated so far.
    fn tick(&self) -> u64;
    /// Injects input through the synthetic input source.
    fn inject(&mut self, event: InputEvent);
    /// The last presented frame.
    fn capture(&mut self) -> Option<Image>;
    /// Native GPU capture of the last presented frame (see [`Command::GpuCapture`]).
    fn gpu_capture(&mut self, label: Option<&str>) -> Result<Value, String> {
        let _ = label;
        Err("GPU frame capture is not available here".to_owned())
    }
    /// The game's debug state, if it provides one.
    fn game_state(&self) -> Option<Value>;
    /// Engine/run information.
    fn info(&self) -> Value;
    /// Frame timing and engine statistics.
    fn stats(&self) -> Value;
}

/// Main-thread side: owns pending work and the step-mode state.
#[derive(Debug)]
pub struct AutomationHub {
    requests: Receiver<Request>,
    /// Input to inject once the given tick count is reached (e.g. key releases).
    scheduled: Vec<(u64, InputEvent)>,
    /// Replies to send once the given tick count is reached.
    waits: Vec<(u64, Sender<Response>)>,
    step_mode: bool,
    step_budget: u64,
    quit_requested: bool,
}

/// Creates a connected hub (main thread) and handle (transports).
pub fn channel() -> (AutomationHub, AutomationHandle) {
    let (requests_tx, requests_rx) = mpsc::channel();
    (
        AutomationHub {
            requests: requests_rx,
            scheduled: Vec::new(),
            waits: Vec::new(),
            step_mode: false,
            step_budget: 0,
            quit_requested: false,
        },
        AutomationHandle {
            requests: requests_tx,
        },
    )
}

impl AutomationHub {
    /// The frame's automation point: releases due scheduled input, then runs queued commands.
    pub fn process(&mut self, frame: &mut dyn FrameAccess) {
        self.release_scheduled(frame);
        while let Ok(request) = self.requests.try_recv() {
            let tick = frame.tick();
            if let Some(response) = self.handle(request.command, tick, frame, &request.reply) {
                let _ = request.reply.send(response);
            }
        }
    }

    /// Ticks the main loop may simulate now: `None` = unlimited, `Some(n)` in step mode.
    pub fn allowed_ticks(&self) -> Option<u64> {
        self.step_mode.then_some(self.step_budget)
    }

    /// Call after every simulated tick with the new tick count.
    pub fn on_tick(&mut self, tick: u64) {
        if self.step_mode {
            self.step_budget = self.step_budget.saturating_sub(1);
        }
        self.waits.retain(|(target, reply)| {
            if *target <= tick {
                let _ = reply.send(Ok(Reply::Done { tick }));
                false
            } else {
                true
            }
        });
    }

    pub fn step_mode(&self) -> bool {
        self.step_mode
    }

    pub fn quit_requested(&self) -> bool {
        self.quit_requested
    }

    fn release_scheduled(&mut self, frame: &mut dyn FrameAccess) {
        let tick = frame.tick();
        let mut due = Vec::new();
        self.scheduled.retain(|(at, event)| {
            if *at <= tick {
                due.push(event.clone());
                false
            } else {
                true
            }
        });
        for event in due {
            frame.inject(event);
        }
    }

    fn actuate(
        &mut self,
        tick: u64,
        frame: &mut dyn FrameAccess,
        down: InputEvent,
        up: InputEvent,
        actuation: Actuation,
    ) {
        match actuation {
            Actuation::Down => frame.inject(down),
            Actuation::Up => frame.inject(up),
            Actuation::Press { hold_frames } => {
                frame.inject(down);
                self.scheduled
                    .push((tick + u64::from(hold_frames.max(1)), up));
            }
        }
    }

    /// Runs a command. `None` means the reply is deferred (sent later from `on_tick`).
    fn handle(
        &mut self,
        command: Command,
        tick: u64,
        frame: &mut dyn FrameAccess,
        reply: &Sender<Response>,
    ) -> Option<Response> {
        let done = Ok(Reply::Done { tick });
        Some(match command {
            Command::Info => {
                let mut info = frame.info();
                if let Value::Object(map) = &mut info {
                    map.insert(
                        "automation".to_owned(),
                        json!({ "step_mode": self.step_mode, "step_budget": self.step_budget }),
                    );
                }
                Ok(Reply::Info(info))
            }
            Command::Stats => Ok(Reply::Stats(frame.stats())),
            Command::Logs { max, min_level } => Ok(Reply::Logs(
                fe_core::log::recent(max, min_level)
                    .into_iter()
                    .map(|l| l.text)
                    .collect(),
            )),
            Command::Screenshot => frame
                .capture()
                .map(Reply::Screenshot)
                .ok_or_else(|| "no frame has been presented yet".to_owned()),
            Command::GpuCapture { label } => {
                frame.gpu_capture(label.as_deref()).map(Reply::GpuCapture)
            }
            Command::GameState => Ok(Reply::GameState(frame.game_state().unwrap_or(Value::Null))),
            Command::Key { key, actuation } => {
                self.actuate(
                    tick,
                    frame,
                    InputEvent::KeyDown { key, repeat: false },
                    InputEvent::KeyUp { key },
                    actuation,
                );
                done
            }
            Command::Text(text) => {
                frame.inject(InputEvent::Text(text));
                done
            }
            Command::MouseMove { x, y } => {
                frame.inject(InputEvent::MouseMove { x, y });
                done
            }
            Command::MouseButton { button, actuation } => {
                self.actuate(
                    tick,
                    frame,
                    InputEvent::MouseDown { button },
                    InputEvent::MouseUp { button },
                    actuation,
                );
                done
            }
            Command::MouseWheel(delta) => {
                frame.inject(InputEvent::MouseWheel { delta });
                done
            }
            Command::GamepadButton {
                pad,
                button,
                actuation,
            } => {
                self.actuate(
                    tick,
                    frame,
                    InputEvent::GamepadButtonDown { pad, button },
                    InputEvent::GamepadButtonUp { pad, button },
                    actuation,
                );
                done
            }
            Command::GamepadAxis { pad, axis, value } => {
                frame.inject(InputEvent::GamepadAxisMoved { pad, axis, value });
                done
            }
            Command::WaitFrames(0) => done,
            Command::WaitFrames(n) => {
                if self.step_mode && self.step_budget < n {
                    Err("the simulation is paused (step mode); use sync_step to advance".to_owned())
                } else {
                    self.waits.push((tick + n, reply.clone()));
                    return None;
                }
            }
            Command::StepMode(enabled) => {
                self.step_mode = enabled;
                self.step_budget = 0;
                done
            }
            Command::Step(_) if !self.step_mode => {
                Err("step mode is off; enable it with sync_step_mode first".to_owned())
            }
            Command::Step(0) => done,
            Command::Step(n) => {
                self.step_budget += n;
                self.waits.push((tick + self.step_budget, reply.clone()));
                return None;
            }
            Command::Quit => {
                self.quit_requested = true;
                done
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeFrame {
        tick: u64,
        injected: Vec<InputEvent>,
    }

    impl FrameAccess for FakeFrame {
        fn tick(&self) -> u64 {
            self.tick
        }
        fn inject(&mut self, event: InputEvent) {
            self.injected.push(event);
        }
        fn capture(&mut self) -> Option<Image> {
            Some(Image {
                width: 1,
                height: 1,
                rgba: vec![1, 2, 3, 255],
            })
        }
        fn game_state(&self) -> Option<Value> {
            Some(json!({ "score": 3 }))
        }
        fn info(&self) -> Value {
            json!({ "project": "Test" })
        }
        fn stats(&self) -> Value {
            json!({ "frames_presented": 3 })
        }
    }

    /// Sends a command from another thread, processing the hub until it answers.
    fn call(
        hub: &mut AutomationHub,
        handle: &AutomationHandle,
        frame: &mut FakeFrame,
        command: Command,
        ticks_per_round: u64,
    ) -> Response {
        let handle = handle.clone();
        let worker = std::thread::spawn(move || handle.call(command, Duration::from_secs(5)));
        for _ in 0..500 {
            hub.process(frame);
            if worker.is_finished() {
                break;
            }
            for _ in 0..ticks_per_round {
                if hub.allowed_ticks() == Some(0) {
                    break;
                }
                frame.tick += 1;
                hub.on_tick(frame.tick);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        worker.join().expect("caller thread")
    }

    #[test]
    fn observe_commands_reply_immediately() {
        let (mut hub, handle) = channel();
        let mut frame = FakeFrame::default();
        let info = call(&mut hub, &handle, &mut frame, Command::Info, 0).expect("info");
        let Reply::Info(info) = info else { panic!() };
        assert_eq!(info["project"], "Test");
        assert_eq!(info["automation"]["step_mode"], false);
        assert_eq!(
            call(&mut hub, &handle, &mut frame, Command::Stats, 0),
            Ok(Reply::Stats(json!({ "frames_presented": 3 })))
        );
        assert!(matches!(
            call(&mut hub, &handle, &mut frame, Command::Screenshot, 0),
            Ok(Reply::Screenshot(_))
        ));
        assert_eq!(
            call(&mut hub, &handle, &mut frame, Command::GameState, 0),
            Ok(Reply::GameState(json!({ "score": 3 })))
        );
    }

    #[test]
    fn key_press_releases_after_hold_frames() {
        let (mut hub, handle) = channel();
        let mut frame = FakeFrame::default();
        let press = Command::Key {
            key: Key::W,
            actuation: Actuation::Press { hold_frames: 3 },
        };
        call(&mut hub, &handle, &mut frame, press, 0).expect("press");
        assert_eq!(
            frame.injected,
            vec![InputEvent::KeyDown {
                key: Key::W,
                repeat: false
            }]
        );
        for _ in 0..2 {
            frame.tick += 1;
            hub.process(&mut frame);
        }
        assert_eq!(frame.injected.len(), 1, "still held after 2 ticks");
        frame.tick += 1;
        hub.process(&mut frame);
        assert_eq!(frame.injected[1], InputEvent::KeyUp { key: Key::W });
    }

    #[test]
    fn wait_frames_replies_after_ticks() {
        let (mut hub, handle) = channel();
        let mut frame = FakeFrame::default();
        // The request may reach the hub a tick or two after the call starts (another thread);
        // the guarantee is "5 ticks after the hub received it", hence `>=`. Exact counts are
        // what step mode is for (see the next test).
        let reply = call(&mut hub, &handle, &mut frame, Command::WaitFrames(5), 1);
        let Ok(Reply::Done { tick }) = reply else {
            panic!("unexpected {reply:?}")
        };
        assert!(tick >= 5, "replied at tick {tick}");
        assert_eq!(
            tick,
            frame.tick.min(tick),
            "reply tick is not in the future"
        );
    }

    #[test]
    fn step_mode_pauses_and_steps_exactly() {
        let (mut hub, handle) = channel();
        let mut frame = FakeFrame::default();
        assert!(call(&mut hub, &handle, &mut frame, Command::Step(1), 1).is_err());
        call(&mut hub, &handle, &mut frame, Command::StepMode(true), 1).expect("enable");
        assert_eq!(hub.allowed_ticks(), Some(0));
        assert!(
            call(&mut hub, &handle, &mut frame, Command::WaitFrames(1), 1).is_err(),
            "waiting while paused must not hang"
        );
        let start = frame.tick;
        let reply = call(&mut hub, &handle, &mut frame, Command::Step(4), 10);
        assert_eq!(reply, Ok(Reply::Done { tick: start + 4 }));
        assert_eq!(frame.tick, start + 4, "exactly four ticks ran");
        assert_eq!(hub.allowed_ticks(), Some(0));
        call(&mut hub, &handle, &mut frame, Command::StepMode(false), 1).expect("disable");
        assert_eq!(hub.allowed_ticks(), None);
    }

    #[test]
    fn quit_and_tiers() {
        let (mut hub, handle) = channel();
        let mut frame = FakeFrame::default();
        call(&mut hub, &handle, &mut frame, Command::Quit, 0).expect("quit");
        assert!(hub.quit_requested());
        assert_eq!(Command::Screenshot.required_tier(), Tier::Observe);
        assert_eq!(
            Command::GpuCapture { label: None }.required_tier(),
            Tier::Observe
        );
        assert_eq!(Command::Quit.required_tier(), Tier::Interact);
        assert_eq!(Tier::parse("observe"), Some(Tier::Observe));
    }

    #[test]
    fn dropped_hub_fails_calls_cleanly() {
        let (hub, handle) = channel();
        drop(hub);
        assert!(handle.call(Command::Info, Duration::from_secs(1)).is_err());
    }
}
