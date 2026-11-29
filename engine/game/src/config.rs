//! Game configuration (`Config/Game.toml`).

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The `[game]` section of `Config/Game.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GameConfig {
    /// Fixed simulation rate.
    pub tick_rate_hz: u32,
}

impl Default for GameConfig {
    fn default() -> Self {
        GameConfig { tick_rate_hz: 60 }
    }
}

#[derive(Debug, Default, Deserialize)]
struct GameToml {
    #[serde(default)]
    game: GameConfig,
}

/// Invalid game configuration.
#[derive(Debug)]
pub enum ConfigError {
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    Parse {
        path: PathBuf,
        error: String,
    },
    InvalidTickRate,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Read { path, error } => {
                write!(f, "cannot read {}: {error}", path.display())
            }
            ConfigError::Parse { path, error } => {
                write!(f, "invalid config {}: {error}", path.display())
            }
            ConfigError::InvalidTickRate => write!(f, "game.tick_rate_hz must be greater than 0"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Loads `Game.toml` from `config_dir`; a missing file means defaults.
pub fn load(config_dir: &Path) -> Result<GameConfig, ConfigError> {
    let path = config_dir.join("Game.toml");
    if !path.exists() {
        tracing::info!(path = %path.display(), "no Game.toml, using defaults");
        return Ok(GameConfig::default());
    }
    let text = std::fs::read_to_string(&path).map_err(|error| ConfigError::Read {
        path: path.clone(),
        error,
    })?;
    parse(&text).map_err(|error| ConfigError::Parse { path, error })
}

fn parse(text: &str) -> Result<GameConfig, String> {
    toml::from_str::<GameToml>(text)
        .map(|t| t.game)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(parse(""), Ok(GameConfig::default()));
    }

    #[test]
    fn reads_tick_rate() {
        assert_eq!(
            parse("[game]\ntick_rate_hz = 30\n"),
            Ok(GameConfig { tick_rate_hz: 30 })
        );
    }

    #[test]
    fn unknown_game_keys_are_rejected() {
        assert!(parse("[game]\ntick_rate = 30\n").is_err());
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(load(dir.path()).expect("ok"), GameConfig::default());
    }
}
