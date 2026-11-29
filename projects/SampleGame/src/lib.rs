//! SampleGame: the dummy game project used to test FatEngine in every run mode.
//!
//! Gameplay follows the networking ground rules from day one (docs/features/networking.md):
//! state only advances in `simulate`, from the tick's `InputCommand` and tick time, never from
//! devices or wall-clock time. `present` only reads state (rule N1).

use fe_game::{
    Game, GamepadAxis, InitContext, InputCommand, Key, LinearRgb, PresentContext, SimContext,
};

/// Boot map layout constants, shared with screenshot tests (and agents, M1.5).
pub mod boot_layout {
    /// The input indicator square: top-right corner, inset by `INDICATOR_MARGIN` logical px.
    pub const INDICATOR_SIZE: f32 = 24.0;
    pub const INDICATOR_MARGIN: f32 = 16.0;
    /// Linear colors of the indicator.
    pub const INDICATOR_IDLE: [f32; 3] = [0.03, 0.03, 0.04];
    pub const INDICATOR_ACTIVE: [f32; 3] = [0.1, 0.8, 0.2];

    /// Indicator rectangle `(x, y, size)` in physical pixels for a surface of `width` px at
    /// `scale`.
    pub fn indicator_rect(width: u32, scale: f32) -> (i32, i32, u32) {
        let scale = scale.max(1.0);
        let size = (INDICATOR_SIZE * scale) as u32;
        let margin = (INDICATOR_MARGIN * scale) as i32;
        (width as i32 - margin - size as i32, margin, size)
    }
}

const TEXT: LinearRgb = [0.85, 0.87, 0.9];
const ACCENT: LinearRgb = [0.95, 0.55, 0.1];
const DIM: LinearRgb = [0.35, 0.37, 0.42];
const HEADER: LinearRgb = [0.01, 0.012, 0.018];

/// SampleGame state.
#[derive(Debug, Default)]
pub struct SampleGame {
    /// Number of simulation ticks run so far.
    pub ticks_simulated: u64,
    /// Simulated seconds, accumulated from the fixed step.
    pub sim_time: f64,
    /// Boot map input echo: what the player did most recently.
    pub echo: InputEcho,
    /// Clear color of the loaded map.
    pub clear_color: [f32; 3],
    /// Map and run mode names, for the on-screen header.
    pub map_name: String,
    pub mode: &'static str,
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
    pub buttons_held: usize,
    pub buttons_pressed: u64,
    pub wheel: f32,
    /// Pad 0: buttons held (names) and every axis, indexed by `GamepadAxis::index`
    /// (left stick X/Y, right stick X/Y, left/right trigger).
    pub pad_buttons: Vec<String>,
    pub pad_axes: [f32; 6],
    pub pad_connected: bool,
}

impl InputEcho {
    const MAX_TEXT: usize = 48;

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
        self.buttons_held = input.buttons_held.len();
        self.buttons_pressed += input.buttons_pressed.len() as u64;
        self.wheel += input.wheel;
        if let Some(pad) = input.gamepad(0) {
            self.pad_connected = pad.connected;
            self.pad_buttons = pad.buttons_held.iter().map(|b| format!("{b:?}")).collect();
            self.pad_axes = GamepadAxis::ALL.map(|axis| pad.axis(axis));
        }
    }

    pub fn pad_axis(&self, axis: GamepadAxis) -> f32 {
        self.pad_axes[axis.index()]
    }

    /// Whether any key or mouse button is held right now.
    pub fn active(&self) -> bool {
        !self.keys_held.is_empty() || self.buttons_held > 0 || !self.pad_buttons.is_empty()
    }
}

impl Game for SampleGame {
    fn init(&mut self, ctx: &InitContext<'_>) {
        self.clear_color = ctx.map.settings.clear_color;
        self.map_name = ctx.map.name.clone();
        self.mode = ctx.mode.as_str();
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

    fn debug_state(&self) -> Option<fe_game::serde_json::Value> {
        let echo = &self.echo;
        Some(fe_game::serde_json::json!({
            "map": self.map_name,
            "mode": self.mode,
            "ticks": self.ticks_simulated,
            "sim_time": self.sim_time,
            "indicator_active": echo.active(),
            "echo": {
                "keys_held": echo.keys_held.iter().map(|k| format!("{k:?}")).collect::<Vec<_>>(),
                "last_key": echo.last_key.map(|k| format!("{k:?}")),
                "keys_pressed": echo.keys_pressed,
                "text": echo.text,
                "cursor": echo.cursor.map(|(x, y)| [x, y]),
                "buttons_held": echo.buttons_held,
                "buttons_pressed": echo.buttons_pressed,
                "wheel": echo.wheel,
                "pad": {
                    "connected": echo.pad_connected,
                    "buttons_held": echo.pad_buttons,
                    "left_stick": [
                        echo.pad_axis(GamepadAxis::LeftX),
                        echo.pad_axis(GamepadAxis::LeftY)
                    ],
                    "right_stick": [
                        echo.pad_axis(GamepadAxis::RightX),
                        echo.pad_axis(GamepadAxis::RightY)
                    ],
                    "left_trigger": echo.pad_axis(GamepadAxis::LeftTrigger),
                    "right_trigger": echo.pad_axis(GamepadAxis::RightTrigger),
                },
            },
        }))
    }

    fn checkpoint(&self) -> Option<fe_game::serde_json::Value> {
        // Simulation state only (no run mode, map metadata or presentation): replays recorded
        // in one run mode must verify in the others.
        let echo = &self.echo;
        Some(fe_game::serde_json::json!({
            "ticks": self.ticks_simulated,
            "sim_time": self.sim_time,
            "quit": self.quit,
            "keys_held": echo.keys_held.iter().map(|k| format!("{k:?}")).collect::<Vec<_>>(),
            "last_key": echo.last_key.map(|k| format!("{k:?}")),
            "keys_pressed": echo.keys_pressed,
            "text": echo.text,
            "cursor": echo.cursor.map(|(x, y)| [x, y]),
            "buttons_held": echo.buttons_held,
            "buttons_pressed": echo.buttons_pressed,
            "wheel": echo.wheel,
            "pad_buttons": echo.pad_buttons,
            "pad_axes": echo.pad_axes,
        }))
    }

    fn present(&self, ctx: &mut PresentContext<'_>) {
        let scale = ctx.scale.max(1.0);
        let text_size = (18.0 * scale) as u32;
        let line = (text_size as f32 * 1.45) as i32;
        let margin = (16.0 * scale) as i32;
        let (width, _) = ctx.size;
        let draw = &mut *ctx.draw;

        draw.clear(self.clear_color);
        draw.rect(0, 0, width, (line + 2 * margin) as u32, HEADER);
        draw.text(
            margin,
            margin,
            text_size,
            ACCENT,
            format!("FatEngine  ·  SampleGame  ·  {}", self.map_name),
        );

        let echo = &self.echo;
        let held = if echo.keys_held.is_empty() {
            "-".to_owned()
        } else {
            echo.keys_held
                .iter()
                .map(|k| format!("{k:?}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let lines = [
            format!(
                "mode {}   tick {}   sim {:.2}s",
                self.mode, self.ticks_simulated, self.sim_time
            ),
            format!("keys held   {held}"),
            format!(
                "last key    {}   ({} presses)",
                echo.last_key.map_or("-".to_owned(), |k| format!("{k:?}")),
                echo.keys_pressed
            ),
            format!(
                "text        {}",
                if echo.text.is_empty() {
                    "-"
                } else {
                    &echo.text
                }
            ),
            format!(
                "mouse       {}   buttons held {}   clicks {}   wheel {:+.1}",
                echo.cursor
                    .map_or("-".to_owned(), |(x, y)| format!("{x}, {y}")),
                echo.buttons_held,
                echo.buttons_pressed,
                echo.wheel
            ),
            format!(
                "gamepad     {}   buttons {}",
                if echo.pad_connected { "pad 0" } else { "-" },
                if echo.pad_buttons.is_empty() {
                    "-".to_owned()
                } else {
                    echo.pad_buttons.join(" ")
                },
            ),
            format!(
                "            L {:+.2} {:+.2}   R {:+.2} {:+.2}   LT {:.2}   RT {:.2}",
                echo.pad_axis(GamepadAxis::LeftX),
                echo.pad_axis(GamepadAxis::LeftY),
                echo.pad_axis(GamepadAxis::RightX),
                echo.pad_axis(GamepadAxis::RightY),
                echo.pad_axis(GamepadAxis::LeftTrigger),
                echo.pad_axis(GamepadAxis::RightTrigger),
            ),
        ];
        let mut y = line + 3 * margin;
        for text in lines {
            draw.text(margin, y, text_size, TEXT, text);
            y += line;
        }
        draw.text(margin, y + line / 2, text_size, DIM, "Esc quits");

        let (x, y, size) = boot_layout::indicator_rect(width, scale);
        let color = if echo.active() {
            boot_layout::INDICATOR_ACTIVE
        } else {
            boot_layout::INDICATOR_IDLE
        };
        draw.rect(x, y, size, size, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_game::fe_core::time::Tick;
    use fe_game::fe_platform::{DrawCmd, InputEvent};
    use fe_game::{DrawList, InputAccumulator};

    fn tick(game: &mut SampleGame, i: u64, input: &InputCommand) {
        game.simulate(&SimContext {
            tick: Tick(i),
            dt: 1.0 / 60.0,
            input,
        });
    }

    fn frame(game: &SampleGame) -> DrawList {
        let mut draw = DrawList::default();
        game.present(&mut PresentContext {
            size: (1280, 720),
            scale: 1.0,
            tick: Tick(0),
            draw: &mut draw,
        });
        draw
    }

    fn indicator_color(draw: &DrawList) -> [f32; 3] {
        let (x, y, size) = boot_layout::indicator_rect(1280, 1.0);
        draw.cmds
            .iter()
            .find_map(|c| match c {
                DrawCmd::Rect {
                    x: rx,
                    y: ry,
                    width,
                    color,
                    ..
                } if (*rx, *ry, *width) == (x, y, size) => Some(*color),
                _ => None,
            })
            .expect("indicator drawn")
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

    #[test]
    fn every_gamepad_axis_reaches_the_echo() {
        use fe_game::fe_platform::GamepadAxis as Axis;
        let mut game = SampleGame::default();
        let mut acc = InputAccumulator::default();
        for (i, axis) in Axis::ALL.into_iter().enumerate() {
            acc.apply(&InputEvent::GamepadAxisMoved {
                pad: 0,
                axis,
                value: 0.1 * (i + 1) as f32,
            });
        }
        tick(&mut game, 0, &acc.take_tick());
        for (i, axis) in Axis::ALL.into_iter().enumerate() {
            assert_eq!(game.echo.pad_axis(axis), 0.1 * (i + 1) as f32, "{axis:?}");
        }
        let texts: Vec<String> = frame(&game)
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("R +0.30 +0.40")),
            "right stick shown on screen: {texts:?}"
        );
    }

    #[test]
    fn frame_clears_to_map_color_and_echoes_input() {
        let mut game = SampleGame {
            clear_color: [0.05, 0.07, 0.1],
            map_name: "Boot".to_owned(),
            ..SampleGame::default()
        };
        let idle = frame(&game);
        assert_eq!(idle.cmds[0], DrawCmd::Clear([0.05, 0.07, 0.1]));
        assert_eq!(indicator_color(&idle), boot_layout::INDICATOR_IDLE);

        let mut acc = InputAccumulator::default();
        acc.apply(&InputEvent::KeyDown {
            key: Key::W,
            repeat: false,
        });
        tick(&mut game, 0, &acc.take_tick());
        let active = frame(&game);
        assert_eq!(indicator_color(&active), boot_layout::INDICATOR_ACTIVE);
        let texts: Vec<&str> = active
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("keys held   W")),
            "{texts:?}"
        );
    }
}
