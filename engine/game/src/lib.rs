//! FatEngine application framework.
//!
//! A game crate implements [`Game`] and calls [`run`] from its `main`:
//!
//! ```ignore
//! fn main() -> std::process::ExitCode {
//!     fe_game::run(MyGame::default(), fe_game::project!("MyGame"))
//! }
//! ```
//!
//! The same game code runs in every run mode (docs/features/build-targets.md):
//! - **editor-standalone**: built with the `editor` feature; reads the project's intermediate
//!   data from its source directory (cook-on-the-fly from M3).
//! - **packaged**: built without `editor`; reads only staged data next to the executable.
//!
//! M0 runs headless for a fixed number of ticks. The window arrives in M1.

mod args;
mod config;
mod data;
mod run_mode;

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use fe_core::build_info::BUILD;
use fe_core::time::{FixedStep, Tick};

pub use args::{ArgError, LaunchArgs, USAGE};
pub use config::{ConfigError, GameConfig};
pub use data::{DataError, DataRoots, PACKAGED_CONTENT_MANIFEST};
pub use fe_core;
pub use run_mode::RunMode;

/// Process exit codes shared with the test tooling (`tools/py/src/fetools`).
pub mod exit_code {
    /// Clean shutdown.
    pub const OK: u8 = 0;
    /// Invalid command line.
    pub const USAGE: u8 = 2;
    /// Required data (project, config or content) missing or not allowed in this mode.
    pub const DATA: u8 = 3;
    /// Invalid configuration file.
    pub const CONFIG: u8 = 4;
    /// The process environment could not be queried (e.g. executable path).
    pub const ENVIRONMENT: u8 = 5;
}

/// Static description of the game project, created with [`project!`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectInfo {
    /// Project name (also the executable name).
    pub name: &'static str,
    /// Project source directory. Only known to editor builds; always `None` in packaged builds,
    /// so packaged binaries cannot depend on the source tree.
    pub source_dir: Option<&'static str>,
}

/// Creates the [`ProjectInfo`] of the calling game crate.
#[cfg(feature = "editor")]
#[macro_export]
macro_rules! project {
    ($name:expr) => {
        $crate::ProjectInfo {
            name: $name,
            source_dir: ::core::option::Option::Some(::core::env!("CARGO_MANIFEST_DIR")),
        }
    };
}

/// Creates the [`ProjectInfo`] of the calling game crate.
#[cfg(not(feature = "editor"))]
#[macro_export]
macro_rules! project {
    ($name:expr) => {
        $crate::ProjectInfo {
            name: $name,
            source_dir: ::core::option::Option::None,
        }
    };
}

/// Information available to [`Game::init`].
#[derive(Debug, Clone, Copy)]
pub struct InitContext<'a> {
    pub mode: RunMode,
    pub project: &'a ProjectInfo,
    pub step: FixedStep,
}

/// Information available to one simulation step.
///
/// Simulation must use only this for time (networking rule N3), never wall-clock time.
#[derive(Debug, Clone, Copy)]
pub struct SimContext {
    pub tick: Tick,
    /// Fixed step length in seconds.
    pub dt: f64,
}

/// A game built on FatEngine.
pub trait Game {
    /// Called once after data roots and config are resolved, before the first tick.
    fn init(&mut self, _ctx: &InitContext<'_>) {}

    /// One fixed simulation step. Simulation only: no rendering, audio or device access
    /// (networking rule N1).
    fn simulate(&mut self, ctx: &SimContext);

    /// Called once after the last tick.
    fn shutdown(&mut self) {}
}

/// Result of a completed run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSummary {
    pub ticks: u64,
}

/// Why a run could not start.
#[derive(Debug)]
pub enum RunError {
    Data(DataError),
    Config(ConfigError),
    Environment(String),
}

impl RunError {
    /// Process exit code for this error.
    pub fn exit_code(&self) -> u8 {
        match self {
            RunError::Data(_) => exit_code::DATA,
            RunError::Config(_) => exit_code::CONFIG,
            RunError::Environment(_) => exit_code::ENVIRONMENT,
        }
    }
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::Data(e) => write!(f, "{e}"),
            RunError::Config(e) => write!(f, "{e}"),
            RunError::Environment(e) => write!(f, "environment error: {e}"),
        }
    }
}

impl std::error::Error for RunError {}

/// Entry point for game executables: parses the command line, runs, and maps the outcome to an
/// exit code.
pub fn run<G: Game>(game: G, project: ProjectInfo) -> ExitCode {
    let args = match args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{}: {e}\n\n{USAGE}", project.name);
            return ExitCode::from(exit_code::USAGE);
        }
    };
    if args.help {
        println!(
            "{} ({})\n\n{USAGE}",
            project.name,
            RunMode::current().as_str()
        );
        return ExitCode::from(exit_code::OK);
    }

    fe_core::log::init(args.log_filter.as_deref());

    let exe_dir = match executable_dir() {
        Ok(dir) => dir,
        Err(e) => {
            tracing::error!("{e}");
            return ExitCode::from(e.exit_code());
        }
    };

    match run_in_mode(game, &project, &args, RunMode::current(), &exe_dir) {
        Ok(summary) => {
            tracing::info!(ticks = summary.ticks, "shutdown complete");
            ExitCode::from(exit_code::OK)
        }
        Err(e) => {
            tracing::error!("{e}");
            ExitCode::from(e.exit_code())
        }
    }
}

/// Runs `game` in an explicit run mode. Used by [`run`] and by tests.
pub fn run_in_mode<G: Game>(
    mut game: G,
    project: &ProjectInfo,
    args: &LaunchArgs,
    mode: RunMode,
    exe_dir: &Path,
) -> Result<RunSummary, RunError> {
    tracing::info!(
        engine = env!("CARGO_PKG_VERSION"),
        project = project.name,
        mode = mode.as_str(),
        build = %BUILD,
        "FatEngine starting"
    );

    let roots = data::resolve(mode, project, args.project_dir.as_deref(), exe_dir)
        .map_err(RunError::Data)?;
    tracing::info!(
        config = %roots.config_dir.display(),
        content = %roots.content_dir.display(),
        "data roots resolved"
    );

    #[cfg(feature = "editor")]
    if mode == RunMode::EditorStandalone {
        tracing::info!(
            cooker = fe_cook::VERSION,
            processors = fe_cook::PROCESSORS_AVAILABLE,
            "cook-on-the-fly linked"
        );
    }

    let config = config::load(&roots.config_dir).map_err(RunError::Config)?;
    let step = FixedStep::new(config.tick_rate_hz)
        .ok_or(RunError::Config(ConfigError::InvalidTickRate))?;

    game.init(&InitContext {
        mode,
        project,
        step,
    });

    let mut tick = Tick::ZERO;
    for _ in 0..args.frames {
        game.simulate(&SimContext {
            tick,
            dt: step.dt(),
        });
        tick = tick.next();
    }

    game.shutdown();
    Ok(RunSummary { ticks: tick.0 })
}

fn executable_dir() -> Result<PathBuf, RunError> {
    let exe = std::env::current_exe()
        .map_err(|e| RunError::Environment(format!("cannot locate executable: {e}")))?;
    exe.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| RunError::Environment("executable has no parent directory".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[derive(Default)]
    struct CountingGame {
        inits: u32,
        ticks: Vec<u64>,
        shutdowns: u32,
    }

    impl Game for CountingGame {
        fn init(&mut self, _ctx: &InitContext<'_>) {
            self.inits += 1;
        }
        fn simulate(&mut self, ctx: &SimContext) {
            self.ticks.push(ctx.tick.0);
        }
        fn shutdown(&mut self) {
            self.shutdowns += 1;
        }
    }

    const PROJECT: ProjectInfo = ProjectInfo {
        name: "TestGame",
        source_dir: None,
    };

    fn staged_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("Config")).expect("config dir");
        fs::create_dir_all(dir.path().join("Content")).expect("content dir");
        fs::write(
            dir.path().join("Content").join(PACKAGED_CONTENT_MANIFEST),
            "",
        )
        .expect("manifest");
        dir
    }

    #[test]
    fn packaged_run_executes_exact_tick_count() {
        let staged = staged_dir();
        let args = LaunchArgs {
            frames: 5,
            ..LaunchArgs::default()
        };
        let mut game = CountingGame::default();
        let summary = run_in_mode(&mut game, &PROJECT, &args, RunMode::Packaged, staged.path())
            .expect("run succeeds");
        assert_eq!(summary.ticks, 5);
        assert_eq!(game.ticks, vec![0, 1, 2, 3, 4]);
        assert_eq!((game.inits, game.shutdowns), (1, 1));
    }

    #[test]
    fn packaged_run_without_content_fails_with_data_error() {
        let staged = staged_dir();
        fs::remove_file(
            staged
                .path()
                .join("Content")
                .join(PACKAGED_CONTENT_MANIFEST),
        )
        .expect("remove manifest");
        let err = run_in_mode(
            CountingGame::default(),
            &PROJECT,
            &LaunchArgs::default(),
            RunMode::Packaged,
            staged.path(),
        )
        .expect_err("must fail");
        assert_eq!(err.exit_code(), exit_code::DATA);
    }

    #[test]
    fn invalid_tick_rate_is_a_config_error() {
        let staged = staged_dir();
        fs::write(
            staged.path().join("Config").join("Game.toml"),
            "[game]\ntick_rate_hz = 0\n",
        )
        .expect("write config");
        let err = run_in_mode(
            CountingGame::default(),
            &PROJECT,
            &LaunchArgs::default(),
            RunMode::Packaged,
            staged.path(),
        )
        .expect_err("must fail");
        assert_eq!(err.exit_code(), exit_code::CONFIG);
    }

    impl Game for &mut CountingGame {
        fn init(&mut self, ctx: &InitContext<'_>) {
            (**self).init(ctx);
        }
        fn simulate(&mut self, ctx: &SimContext) {
            (**self).simulate(ctx);
        }
        fn shutdown(&mut self) {
            (**self).shutdown();
        }
    }
}
