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
//!   data from its source directory, cooked on the fly by `fe_cook`.
//! - **packaged**: built without `editor`; reads only staged cooked data next to the executable.
//!
//! Both modes load the startup map in its cooked form. The loop is headless for a fixed number
//! of ticks until the window arrives (M1.2).

mod args;
mod config;
mod content;
mod data;
mod run_mode;

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use fe_core::build_info::BUILD;
use fe_core::time::{FixedStep, Tick};

pub use args::{ArgError, LaunchArgs, USAGE};
pub use config::{ConfigError, GameConfig};
pub use content::{Content, ContentError};
pub use data::{DataError, DataRoots, PACKAGED_CONTENT_MANIFEST};
pub use fe_asset;
pub use fe_asset::map::MapAsset;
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
    /// The loaded startup map (cooked form, identical in every run mode).
    pub map: &'a MapAsset,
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
    Content(ContentError),
    Config(ConfigError),
    Environment(String),
}

impl RunError {
    /// Process exit code for this error.
    pub fn exit_code(&self) -> u8 {
        match self {
            RunError::Data(_) | RunError::Content(_) => exit_code::DATA,
            RunError::Config(_) => exit_code::CONFIG,
            RunError::Environment(_) => exit_code::ENVIRONMENT,
        }
    }
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::Data(e) => write!(f, "{e}"),
            RunError::Content(e) => write!(f, "{e}"),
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
        tracing::info!(cooker = fe_cook::VERSION, "cook-on-the-fly linked");
    }

    let config = config::load(&roots.config_dir).map_err(RunError::Config)?;
    let step = FixedStep::new(config.tick_rate_hz)
        .ok_or(RunError::Config(ConfigError::InvalidTickRate))?;

    let content = Content::open(mode, &roots).map_err(RunError::Content)?;
    let map_name = content.startup_map().to_owned();
    let map = content.load_map(&map_name).map_err(RunError::Content)?;
    // Smoke tests compare this line across run modes (parity).
    tracing::info!(
        map = %map_name,
        guid = %map.guid,
        clear_color = ?map.settings.clear_color,
        "map loaded"
    );

    game.init(&InitContext {
        mode,
        project,
        step,
        map: &map,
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

    /// A staged packaged layout with a cooked `Maps/Boot` and its manifest.
    fn staged_dir() -> tempfile::TempDir {
        use fe_asset::Guid;
        use fe_asset::manifest::{AssetKind, ContentManifest, ManifestEntry};
        use fe_asset::map::MapSettings;

        let dir = tempfile::tempdir().expect("tempdir");
        let content = dir.path().join("Content");
        fs::create_dir_all(dir.path().join("Config")).expect("config dir");
        fs::create_dir_all(content.join("Maps")).expect("content dir");
        let map = MapAsset {
            guid: Guid::from_u128(2),
            name: "Boot".to_owned(),
            settings: MapSettings {
                clear_color: [0.1, 0.2, 0.3],
            },
        };
        fs::write(content.join("Maps/Boot.cmap"), fe_asset::map::encode(&map)).expect("map");
        let manifest = ContentManifest {
            format_version: fe_asset::manifest::FORMAT_VERSION,
            project: "TestGame".to_owned(),
            project_guid: Guid::from_u128(1),
            platform: "Win64".to_owned(),
            config: "test".to_owned(),
            startup_map: "Maps/Boot".to_owned(),
            assets: vec![ManifestEntry {
                guid: map.guid,
                kind: AssetKind::Map,
                name: "Maps/Boot".to_owned(),
                file: "Maps/Boot.cmap".to_owned(),
            }],
        };
        fs::write(content.join(PACKAGED_CONTENT_MANIFEST), manifest.to_toml()).expect("manifest");
        dir
    }

    #[test]
    fn packaged_run_loads_the_startup_map() {
        #[derive(Default)]
        struct MapGame(Option<String>);
        impl Game for MapGame {
            fn init(&mut self, ctx: &InitContext<'_>) {
                self.0 = Some(ctx.map.name.clone());
            }
            fn simulate(&mut self, _: &SimContext) {}
        }
        let staged = staged_dir();
        let mut game = MapGame::default();
        run_in_mode(
            &mut game,
            &PROJECT,
            &LaunchArgs::default(),
            RunMode::Packaged,
            staged.path(),
        )
        .expect("runs");
        assert_eq!(game.0.as_deref(), Some("Boot"));
    }

    #[test]
    fn packaged_run_with_corrupt_map_fails_with_data_error() {
        let staged = staged_dir();
        fs::write(staged.path().join("Content/Maps/Boot.cmap"), b"garbage").expect("corrupt");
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

    impl<G: Game> Game for &mut G {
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
