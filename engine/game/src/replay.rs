//! Session recording and replay (`.fereplay`, docs/features/agent-control-mcp.md §5).
//!
//! The simulation only consumes one [`InputCommand`] per tick (networking rule N2), so a session
//! is reproduced by replaying those commands. Recordings store the commands that differ from
//! "nothing new happened", plus **checkpoints** of the game's simulation state
//! ([`crate::Game::checkpoint`]). Replay feeds the recorded commands instead of live input and
//! compares every checkpoint; the first divergence is reported with both states.
//!
//! Checkpoints exclude run mode and presentation, so a session recorded in editor-standalone can
//! be replayed in a packaged build (cross-mode determinism).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::InputCommand;

pub const FORMAT: &str = "fe.replay";
pub const VERSION: u32 = 1;
/// Ticks between recorded checkpoints (plus one at the end of the session).
pub const CHECKPOINT_INTERVAL: u64 = 30;

/// One recorded tick input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputEntry {
    pub tick: u64,
    pub command: InputCommand,
}

/// Simulation state after `tick` ticks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub tick: u64,
    pub state: Value,
}

/// A `.fereplay` file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Replay {
    pub format: String,
    pub version: u32,
    pub engine: String,
    pub project: String,
    pub map_name: String,
    pub map_guid: String,
    pub tick_rate_hz: u32,
    pub recorded_mode: String,
    pub recorded_build: String,
    /// Ticks simulated in the recorded session.
    pub end_tick: u64,
    pub inputs: Vec<InputEntry>,
    pub checkpoints: Vec<Checkpoint>,
}

/// What must match between a recording and the run replaying it.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub project: String,
    pub map_name: String,
    pub map_guid: String,
    pub tick_rate_hz: u32,
    pub mode: String,
    pub build: String,
}

/// The command a tick sees when nothing new happened: held state carries over, edges, text,
/// motion and wheel are empty (exactly what the live accumulator produces).
fn continuation(previous: &InputCommand) -> InputCommand {
    InputCommand {
        keys_held: previous.keys_held.clone(),
        buttons_held: previous.buttons_held.clone(),
        cursor: previous.cursor,
        ..InputCommand::default()
    }
}

impl Replay {
    pub fn load(path: &Path) -> Result<Replay, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let replay: Replay =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        if replay.format != FORMAT || replay.version != VERSION {
            return Err(format!(
                "{}: not a {FORMAT} v{VERSION} file ({} v{})",
                path.display(),
                replay.format,
                replay.version
            ));
        }
        Ok(replay)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let mut text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        text.push('\n');
        std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Checks that this recording can be replayed in a run described by `info`.
    pub fn check_compatible(&self, info: &SessionInfo) -> Result<(), String> {
        let mismatch = |what: &str, recorded: &str, now: &str| {
            Err(format!(
                "replay was recorded with {what} '{recorded}', this run has '{now}'"
            ))
        };
        if self.project != info.project {
            return mismatch("project", &self.project, &info.project);
        }
        if self.map_guid != info.map_guid {
            return mismatch("map", &self.map_name, &info.map_name);
        }
        if self.tick_rate_hz != info.tick_rate_hz {
            return mismatch(
                "tick rate",
                &self.tick_rate_hz.to_string(),
                &info.tick_rate_hz.to_string(),
            );
        }
        Ok(())
    }
}

/// Records a session.
#[derive(Debug)]
pub struct Recorder {
    path: PathBuf,
    info: SessionInfo,
    inputs: Vec<InputEntry>,
    checkpoints: Vec<Checkpoint>,
    last: InputCommand,
}

impl Recorder {
    pub fn new(path: PathBuf, info: SessionInfo) -> Recorder {
        Recorder {
            path,
            info,
            inputs: Vec::new(),
            checkpoints: Vec::new(),
            last: InputCommand::default(),
        }
    }

    /// Call with the command simulated at `tick`.
    pub fn record_input(&mut self, tick: u64, command: &InputCommand) {
        if *command != continuation(&self.last) {
            self.inputs.push(InputEntry {
                tick,
                command: command.clone(),
            });
        }
        self.last = command.clone();
    }

    /// Call after each tick with the tick count and the game's checkpoint state.
    pub fn after_tick(&mut self, ticks: u64, state: impl FnOnce() -> Option<Value>) {
        if ticks.is_multiple_of(CHECKPOINT_INTERVAL) {
            self.checkpoint(ticks, state());
        }
    }

    fn checkpoint(&mut self, tick: u64, state: Option<Value>) {
        if self.checkpoints.last().is_some_and(|c| c.tick == tick) {
            return;
        }
        self.checkpoints.push(Checkpoint {
            tick,
            state: state.unwrap_or(Value::Null),
        });
    }

    /// Adds the final checkpoint and writes the file.
    pub fn finish(mut self, end_tick: u64, state: Option<Value>) -> Result<PathBuf, String> {
        self.checkpoint(end_tick, state);
        let replay = Replay {
            format: FORMAT.to_owned(),
            version: VERSION,
            engine: env!("CARGO_PKG_VERSION").to_owned(),
            project: self.info.project,
            map_name: self.info.map_name,
            map_guid: self.info.map_guid,
            tick_rate_hz: self.info.tick_rate_hz,
            recorded_mode: self.info.mode,
            recorded_build: self.info.build,
            end_tick,
            inputs: self.inputs,
            checkpoints: self.checkpoints,
        };
        replay.save(&self.path)?;
        Ok(self.path)
    }
}

/// The first point where a replay diverged.
#[derive(Debug, Clone, PartialEq)]
pub struct Divergence {
    pub tick: u64,
    pub expected: Value,
    pub actual: Value,
}

impl std::fmt::Display for Divergence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "replay diverged at tick {}: expected {} but the game has {}",
            self.tick, self.expected, self.actual
        )
    }
}

/// Plays a recording back and verifies its checkpoints.
#[derive(Debug)]
pub struct Replayer {
    replay: Replay,
    next_input: usize,
    next_checkpoint: usize,
    last: InputCommand,
    divergence: Option<Divergence>,
    verified: usize,
}

impl Replayer {
    pub fn new(replay: Replay) -> Replayer {
        Replayer {
            replay,
            next_input: 0,
            next_checkpoint: 0,
            last: InputCommand::default(),
            divergence: None,
            verified: 0,
        }
    }

    pub fn end_tick(&self) -> u64 {
        self.replay.end_tick
    }

    /// The command to simulate at `tick`.
    pub fn command_for(&mut self, tick: u64) -> InputCommand {
        let command = match self.replay.inputs.get(self.next_input) {
            Some(entry) if entry.tick == tick => {
                self.next_input += 1;
                entry.command.clone()
            }
            _ => continuation(&self.last),
        };
        self.last = command.clone();
        command
    }

    /// Call after each tick (and once at the end) with the tick count and the game's state.
    pub fn verify(&mut self, ticks: u64, state: impl FnOnce() -> Option<Value>) {
        let Some(checkpoint) = self.replay.checkpoints.get(self.next_checkpoint) else {
            return;
        };
        if checkpoint.tick != ticks {
            return;
        }
        self.next_checkpoint += 1;
        let actual = state().unwrap_or(Value::Null);
        if actual == checkpoint.state {
            self.verified += 1;
        } else if self.divergence.is_none() {
            self.divergence = Some(Divergence {
                tick: ticks,
                expected: checkpoint.state.clone(),
                actual,
            });
        }
    }

    /// Final verdict once the run ended after `ticks` ticks.
    pub fn result(&self, ticks: u64) -> Result<usize, String> {
        if let Some(d) = &self.divergence {
            return Err(d.to_string());
        }
        if ticks != self.replay.end_tick {
            return Err(format!(
                "replay ended after {ticks} ticks, the recording after {}",
                self.replay.end_tick
            ));
        }
        let missed = self.replay.checkpoints.len() - self.next_checkpoint;
        if missed > 0 {
            return Err(format!("{missed} checkpoint(s) were never reached"));
        }
        Ok(self.verified)
    }

    pub fn has_divergence(&self) -> bool {
        self.divergence.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InputAccumulator;
    use fe_platform::{InputEvent, Key};
    use serde_json::json;

    fn info() -> SessionInfo {
        SessionInfo {
            project: "Game".to_owned(),
            map_name: "Maps/Boot".to_owned(),
            map_guid: "g".to_owned(),
            tick_rate_hz: 60,
            mode: "packaged".to_owned(),
            build: "test".to_owned(),
        }
    }

    /// A toy deterministic "game": state is a running sum over held keys.
    fn simulate(state: &mut i64, command: &InputCommand) {
        *state += command.keys_held.len() as i64 * 10 + command.keys_pressed.len() as i64;
    }

    fn record_session(path: &Path) -> (Vec<InputCommand>, i64) {
        let mut recorder = Recorder::new(path.to_path_buf(), info());
        let mut acc = InputAccumulator::default();
        let mut state = 0;
        let mut commands = Vec::new();
        for tick in 0..100u64 {
            if tick == 5 {
                acc.apply(&InputEvent::KeyDown {
                    key: Key::W,
                    repeat: false,
                });
            }
            if tick == 40 {
                acc.apply(&InputEvent::KeyUp { key: Key::W });
            }
            let command = acc.take_tick();
            recorder.record_input(tick, &command);
            simulate(&mut state, &command);
            commands.push(command);
            recorder.after_tick(tick + 1, || Some(json!(state)));
        }
        recorder.finish(100, Some(json!(state))).expect("save");
        (commands, state)
    }

    #[test]
    fn recording_stores_only_changes_and_replays_exactly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.fereplay");
        let (commands, final_state) = record_session(&path);

        let replay = Replay::load(&path).expect("load");
        assert!(
            replay.inputs.len() <= 4,
            "only changes stored: {}",
            replay.inputs.len()
        );
        assert_eq!(replay.checkpoints.len(), 4, "every 30 ticks + end");
        replay.check_compatible(&info()).expect("compatible");

        let mut replayer = Replayer::new(replay);
        let mut state = 0;
        for (tick, expected) in commands.iter().enumerate() {
            let command = replayer.command_for(tick as u64);
            assert_eq!(&command, expected, "tick {tick}");
            simulate(&mut state, &command);
            replayer.verify(tick as u64 + 1, || Some(json!(state)));
        }
        assert_eq!(state, final_state);
        assert_eq!(replayer.result(100), Ok(4));
    }

    #[test]
    fn divergence_and_early_end_are_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.fereplay");
        record_session(&path);
        let mut replayer = Replayer::new(Replay::load(&path).expect("load"));
        for tick in 0..100u64 {
            let _ = replayer.command_for(tick);
            replayer.verify(tick + 1, || Some(json!(-1)));
        }
        let error = replayer.result(100).expect_err("diverged");
        assert!(error.contains("tick 30"), "{error}");

        let replayer = Replayer::new(Replay::load(&path).expect("load"));
        assert!(
            replayer
                .result(10)
                .expect_err("short")
                .contains("after 10 ticks")
        );
    }

    #[test]
    fn incompatible_recordings_are_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.fereplay");
        record_session(&path);
        let replay = Replay::load(&path).expect("load");
        let mut other = info();
        other.map_guid = "other".to_owned();
        assert!(replay.check_compatible(&other).is_err());
        other = info();
        other.tick_rate_hz = 30;
        assert!(replay.check_compatible(&other).is_err());
    }
}
