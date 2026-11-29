//! SampleGame: the dummy game project used to test FatEngine in every run mode.
//!
//! Gameplay follows the networking ground rules from day one (docs/features/networking.md):
//! state only advances in `simulate`, from the tick's `InputCommand` and tick time, never from
//! devices or wall-clock time.

use fe_game::{Game, InitContext, InputCommand, Key, SimContext};

/// SampleGame state.
#[derive(Debug, Default)]
pub struct SampleGame {
    /// Number of simulation ticks run so far.
    pub ticks_simulated: u64,
    /// Simulated seconds, accumulated from the fixed step.
    pub sim_time: f64,
    /// Boot map input echo: what the player did most recently (shown on screen from M1.4 and
    /// queryable by agents from M1.5).
    pub echo: InputEcho,
    /// Clear color of the loaded map.
    pub clear_color: [f32; 3],
    quit: bool,
}

/// Summary of recent input, for the Boot map's on-screen echo.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct InputEcho {
    pub keys_pressed: u64,
    pub last_key: Option<Key>,
    pub keys_held: Vec<Key>,
    pub text: String,
    pub cursor: Option<(i32, i32)>,
    pub buttons_pressed: u64,
}

impl InputEcho {
    const MAX_TEXT: usize = 64;

    fn record(&mut self, input: &InputCommand) {
        self.keys_pressed += input.keys_pressed.len() as u64;
        if let Some(key) = input.keys_pressed.iter().next_back() {
            self.last_key = Some(*key);
        }
        self.keys_held = input.keys_held.iter().copied().collect();
        self.text.push_str(&input.text);
        if self.text.len() > Self::MAX_TEXT {
            let cut = self.text.len() - Self::MAX_TEXT;
            let cut = (cut..=self.text.len())
                .find(|i| self.text.is_char_boundary(*i))
                .unwrap_or(self.text.len());
            self.text.drain(..cut);
        }
        self.cursor = input.cursor;
        self.buttons_pressed += input.buttons_pressed.len() as u64;
    }
}

impl Game for SampleGame {
    fn init(&mut self, ctx: &InitContext<'_>) {
        self.clear_color = ctx.map.settings.clear_color;
    }

    fn simulate(&mut self, ctx: &SimContext<'_>) {
        self.ticks_simulated += 1;
        self.sim_time += ctx.dt;
        self.echo.record(ctx.input);
        if ctx.input.pressed(Key::Escape) {
            self.quit = true;
        }
    }

    fn wants_quit(&self) -> bool {
        self.quit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_game::InputAccumulator;
    use fe_game::fe_core::time::Tick;
    use fe_game::fe_platform::InputEvent;

    fn tick(game: &mut SampleGame, i: u64, input: &InputCommand) {
        game.simulate(&SimContext {
            tick: Tick(i),
            dt: 1.0 / 60.0,
            input,
        });
    }

    #[test]
    fn simulate_advances_by_fixed_steps() {
        let mut game = SampleGame::default();
        let idle = InputCommand::default();
        for i in 0..60 {
            tick(&mut game, i, &idle);
        }
        assert_eq!(game.ticks_simulated, 60);
        assert!((game.sim_time - 1.0).abs() < 1e-9);
        assert!(!game.wants_quit());
    }

    #[test]
    fn echo_records_input_and_escape_quits() {
        let mut game = SampleGame::default();
        let mut acc = InputAccumulator::default();
        acc.apply(&InputEvent::KeyDown {
            key: Key::W,
            repeat: false,
        });
        acc.apply(&InputEvent::Text("w".to_owned()));
        tick(&mut game, 0, &acc.take_tick());
        assert_eq!(game.echo.keys_pressed, 1);
        assert_eq!(game.echo.last_key, Some(Key::W));
        assert_eq!(game.echo.keys_held, vec![Key::W]);
        assert_eq!(game.echo.text, "w");

        acc.apply(&InputEvent::KeyDown {
            key: Key::Escape,
            repeat: false,
        });
        tick(&mut game, 1, &acc.take_tick());
        assert!(game.wants_quit());
    }
}
