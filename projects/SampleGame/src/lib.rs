//! SampleGame: the dummy game project used to test FatEngine in every run mode.
//!
//! Gameplay follows the networking ground rules from day one (docs/features/networking.md):
//! state only advances in `simulate`, using tick time from `SimContext`, never wall-clock time.

use fe_game::{Game, SimContext};

/// SampleGame state.
#[derive(Debug, Default)]
pub struct SampleGame {
    /// Number of simulation ticks run so far.
    pub ticks_simulated: u64,
    /// Simulated seconds, accumulated from the fixed step.
    pub sim_time: f64,
}

impl Game for SampleGame {
    fn simulate(&mut self, ctx: &SimContext) {
        self.ticks_simulated += 1;
        self.sim_time += ctx.dt;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_game::fe_core::time::Tick;

    #[test]
    fn simulate_advances_by_fixed_steps() {
        let mut game = SampleGame::default();
        for i in 0..60 {
            game.simulate(&SimContext {
                tick: Tick(i),
                dt: 1.0 / 60.0,
            });
        }
        assert_eq!(game.ticks_simulated, 60);
        assert!((game.sim_time - 1.0).abs() < 1e-9);
    }
}
