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
//! The main loop pumps the [`Surface`] (window or headless), folds platform events into one
//! [`InputCommand`] per fixed tick (networking rule N2) and runs the simulation at the configured
//! tick rate: paced in real time with a window, unpaced when headless.

mod args;
mod config;
mod content;
mod data;
mod input;
mod run_mode;

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use fe_core::build_info::BUILD;
use fe_core::time::{FixedStep, Tick};
use fe_platform::{
    EventQueue, HeadlessSurface, PlatformError, PlatformEvent, Surface, WindowConfig, WindowEvent,
};

pub use args::{ArgError, LaunchArgs, USAGE};
pub use config::{ConfigError, GameConfig};
pub use content::{Content, ContentError};
pub use data::{DataError, DataRoots, PACKAGED_CONTENT_MANIFEST};
pub use fe_asset;
pub use fe_asset::map::MapAsset;
pub use fe_core;
pub use fe_platform;
pub use fe_platform::{DrawList, Key, LinearRgb, MouseButton};
pub use input::{InputAccumulator, InputCommand};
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
    /// The platform layer failed (e.g. the window could not be created).
    pub const PLATFORM: u8 = 6;
}

/// Most ticks run back to back in one frame before the loop gives up catching up (a long stall
/// then slows the simulation down instead of fast-forwarding it).
const MAX_TICKS_PER_FRAME: u32 = 8;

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
/// Simulation must use only this for time and input (networking rules N2/N3): never wall-clock
/// time, never devices.
#[derive(Debug, Clone, Copy)]
pub struct SimContext<'a> {
    pub tick: Tick,
    /// Fixed step length in seconds.
    pub dt: f64,
    /// The input of this tick.
    pub input: &'a InputCommand,
}

/// Information available when presenting a frame.
#[derive(Debug)]
pub struct PresentContext<'a> {
    /// Surface size in physical pixels.
    pub size: (u32, u32),
    /// DPI scale (1.0 = 96 DPI); scale UI sizes by this.
    pub scale: f32,
    /// Ticks simulated so far.
    pub tick: Tick,
    /// The frame's draw list (temporary 2D presenter until the M2 renderer).
    pub draw: &'a mut DrawList,
}

/// A game built on FatEngine.
pub trait Game {
    /// Called once after data roots, config and the startup map are loaded.
    fn init(&mut self, _ctx: &InitContext<'_>) {}

    /// One fixed simulation step. Simulation only: no rendering, audio or device access
    /// (networking rule N1).
    fn simulate(&mut self, ctx: &SimContext<'_>);

    /// Checked after every tick; returning `true` ends the run cleanly.
    fn wants_quit(&self) -> bool {
        false
    }

    /// Describes the frame to show, from the current simulation state. Presentation only:
    /// `&self` means it cannot change simulation state (networking rule N1).
    fn present(&self, ctx: &mut PresentContext<'_>) {
        ctx.draw.clear([0.0, 0.0, 0.0]);
    }

    /// Called once after the last tick.
    fn shutdown(&mut self) {}
}

/// Why the main loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitReason {
    /// `--frames N` reached.
    Frames,
    /// The window (or automation) requested close.
    CloseRequested,
    /// [`Game::wants_quit`] returned true.
    Game,
}

impl QuitReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            QuitReason::Frames => "frames",
            QuitReason::CloseRequested => "close-requested",
            QuitReason::Game => "game",
        }
    }
}

/// Result of a completed run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSummary {
    pub ticks: u64,
    pub reason: QuitReason,
}

/// Why a run could not start.
#[derive(Debug)]
pub enum RunError {
    Data(DataError),
    Content(ContentError),
    Config(ConfigError),
    Platform(PlatformError),
    Environment(String),
}

impl RunError {
    /// Process exit code for this error.
    pub fn exit_code(&self) -> u8 {
        match self {
            RunError::Data(_) | RunError::Content(_) => exit_code::DATA,
            RunError::Config(_) => exit_code::CONFIG,
            RunError::Platform(_) => exit_code::PLATFORM,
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
            RunError::Platform(e) => write!(f, "{e}"),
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

    if args.screenshot_on_exit.is_some() && !BUILD.automation {
        eprintln!(
            "{}: --screenshot-on-exit requires a build with automation",
            project.name
        );
        return ExitCode::from(exit_code::USAGE);
    }

    fe_core::log::init(args.log_filter.as_deref());

    let exe_dir = match executable_dir() {
        Ok(dir) => dir,
        Err(e) => {
            tracing::error!("{e}");
            return ExitCode::from(e.exit_code());
        }
    };

    let queue = EventQueue::new();
    match run_in_mode(game, &project, &args, RunMode::current(), &exe_dir, &queue) {
        Ok(summary) => {
            tracing::info!(
                ticks = summary.ticks,
                reason = summary.reason.as_str(),
                "shutdown complete"
            );
            ExitCode::from(exit_code::OK)
        }
        Err(e) => {
            tracing::error!("{e}");
            ExitCode::from(e.exit_code())
        }
    }
}

/// Runs `game` in an explicit run mode with an explicit event queue (tests and automation
/// inject input through `queue.synthetic()`).
pub fn run_in_mode<G: Game>(
    mut game: G,
    project: &ProjectInfo,
    args: &LaunchArgs,
    mode: RunMode,
    exe_dir: &Path,
    queue: &EventQueue,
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

    let mut surface = create_surface(project, mode, args, queue)?;
    tracing::info!(
        surface = surface.kind(),
        size = ?surface.client_size(),
        scale = surface.scale_factor(),
        tick_rate_hz = step.rate_hz(),
        "surface ready"
    );

    game.init(&InitContext {
        mode,
        project,
        step,
        map: &map,
    });
    let summary = main_loop(&mut game, surface.as_mut(), queue, step, args);
    game.shutdown();
    if let Some(path) = &args.screenshot_on_exit {
        save_screenshot(surface.as_mut(), path)?;
    }
    Ok(summary)
}

fn save_screenshot(surface: &mut dyn Surface, path: &Path) -> Result<(), RunError> {
    let Some(image) = surface.capture() else {
        tracing::warn!("no frame was presented; screenshot not written");
        return Ok(());
    };
    image
        .save_png(path)
        .map_err(|e| RunError::Environment(format!("cannot write {}: {e}", path.display())))?;
    tracing::info!(
        path = %path.display(),
        width = image.width,
        height = image.height,
        "screenshot saved"
    );
    Ok(())
}

fn create_surface(
    project: &ProjectInfo,
    mode: RunMode,
    args: &LaunchArgs,
    queue: &EventQueue,
) -> Result<Box<dyn Surface>, RunError> {
    if args.headless {
        return Ok(Box::new(HeadlessSurface::new(args.width, args.height)));
    }
    let config = WindowConfig {
        title: format!("{} ({})", project.name, mode.as_str()),
        width: args.width,
        height: args.height,
        mode: args.window,
    };
    fe_platform::create_window(&config, queue.clone()).map_err(RunError::Platform)
}

/// Pump → events → fixed ticks. With a window, ticks are paced to real time; headless runs one
/// tick per iteration as fast as possible (the tick count, not wall time, defines a run).
fn main_loop<G: Game>(
    game: &mut G,
    surface: &mut dyn Surface,
    queue: &EventQueue,
    step: FixedStep,
    args: &LaunchArgs,
) -> RunSummary {
    let paced = !args.headless;
    let tick_duration = Duration::from_secs_f64(step.dt());
    let mut input = InputAccumulator::default();
    let mut draw = DrawList::default();
    let mut tick = Tick::ZERO;
    let mut next_tick_at = Instant::now();
    let mut needs_present = true;

    let finish = |tick: Tick, reason| RunSummary {
        ticks: tick.0,
        reason,
    };

    loop {
        surface.pump();
        for event in queue.drain() {
            match event {
                PlatformEvent::Input { event, .. } => input.apply(&event),
                PlatformEvent::Window(WindowEvent::CloseRequested) => {
                    return finish(tick, QuitReason::CloseRequested);
                }
                PlatformEvent::Window(event) => {
                    needs_present |= matches!(event, WindowEvent::Resized { .. });
                    tracing::debug!(?event, "window event");
                }
            }
        }

        let mut ran = 0;
        while ran < MAX_TICKS_PER_FRAME && (!paced || Instant::now() >= next_tick_at) {
            if args.frames.is_some_and(|limit| tick.0 >= limit) {
                return finish(tick, QuitReason::Frames);
            }
            let command = input.take_tick();
            G::simulate(
                game,
                &SimContext {
                    tick,
                    dt: step.dt(),
                    input: &command,
                },
            );
            tick = tick.next();
            ran += 1;
            next_tick_at += tick_duration;
            if G::wants_quit(game) {
                return finish(tick, QuitReason::Game);
            }
            if !paced {
                break; // headless: interleave one pump/drain per tick
            }
        }

        if ran > 0 || needs_present {
            draw.reset();
            G::present(
                game,
                &mut PresentContext {
                    size: surface.client_size(),
                    scale: surface.scale_factor(),
                    tick,
                    draw: &mut draw,
                },
            );
            surface.present(&draw);
            needs_present = false;
        }

        if paced {
            let now = Instant::now();
            if ran == MAX_TICKS_PER_FRAME && next_tick_at < now {
                next_tick_at = now; // stalled: drop the backlog instead of fast-forwarding
            }
            if next_tick_at > now {
                std::thread::sleep(next_tick_at - now);
            }
        }
    }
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
    use fe_platform::InputEvent;
    use std::fs;

    #[derive(Default)]
    struct CountingGame {
        inits: u32,
        ticks: Vec<u64>,
        shutdowns: u32,
        inputs: Vec<InputCommand>,
        quit_on_escape: bool,
        quit: bool,
    }

    impl Game for CountingGame {
        fn init(&mut self, _ctx: &InitContext<'_>) {
            self.inits += 1;
        }
        fn simulate(&mut self, ctx: &SimContext<'_>) {
            self.ticks.push(ctx.tick.0);
            self.inputs.push(ctx.input.clone());
            if self.quit_on_escape && ctx.input.pressed(Key::Escape) {
                self.quit = true;
            }
        }
        fn wants_quit(&self) -> bool {
            self.quit
        }
        fn shutdown(&mut self) {
            self.shutdowns += 1;
        }
    }

    impl<G: Game> Game for &mut G {
        fn init(&mut self, ctx: &InitContext<'_>) {
            (**self).init(ctx);
        }
        fn simulate(&mut self, ctx: &SimContext<'_>) {
            (**self).simulate(ctx);
        }
        fn wants_quit(&self) -> bool {
            (**self).wants_quit()
        }
        fn present(&self, ctx: &mut PresentContext<'_>) {
            (**self).present(ctx);
        }
        fn shutdown(&mut self) {
            (**self).shutdown();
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

    fn run_packaged<G: Game>(
        game: G,
        args: &LaunchArgs,
        staged: &Path,
        queue: &EventQueue,
    ) -> Result<RunSummary, RunError> {
        run_in_mode(game, &PROJECT, args, RunMode::Packaged, staged, queue)
    }

    #[test]
    fn headless_run_executes_exact_tick_count() {
        let staged = staged_dir();
        let mut game = CountingGame::default();
        let summary = run_packaged(
            &mut game,
            &LaunchArgs::headless_ticks(5),
            staged.path(),
            &EventQueue::new(),
        )
        .expect("run succeeds");
        assert_eq!(
            summary,
            RunSummary {
                ticks: 5,
                reason: QuitReason::Frames
            }
        );
        assert_eq!(game.ticks, vec![0, 1, 2, 3, 4]);
        assert_eq!((game.inits, game.shutdowns), (1, 1));
    }

    #[test]
    fn synthetic_input_reaches_the_simulation_as_tick_commands() {
        let staged = staged_dir();
        let queue = EventQueue::new();
        queue.synthetic().send(InputEvent::KeyDown {
            key: Key::W,
            repeat: false,
        });
        let mut game = CountingGame::default();
        run_packaged(
            &mut game,
            &LaunchArgs::headless_ticks(3),
            staged.path(),
            &queue,
        )
        .expect("runs");
        assert!(game.inputs[0].pressed(Key::W));
        assert!(!game.inputs[1].pressed(Key::W) && game.inputs[1].held(Key::W));
        assert!(game.inputs[2].held(Key::W));
    }

    #[test]
    fn game_can_request_quit() {
        let staged = staged_dir();
        let queue = EventQueue::new();
        queue.synthetic().send(InputEvent::KeyDown {
            key: Key::Escape,
            repeat: false,
        });
        let mut game = CountingGame {
            quit_on_escape: true,
            ..CountingGame::default()
        };
        let args = LaunchArgs {
            headless: true,
            ..LaunchArgs::default()
        };
        let summary = run_packaged(&mut game, &args, staged.path(), &queue).expect("runs");
        assert_eq!(summary.reason, QuitReason::Game);
        assert_eq!(summary.ticks, 1);
    }

    #[test]
    fn close_request_ends_an_unbounded_run() {
        let staged = staged_dir();
        let queue = EventQueue::new();
        queue.synthetic().send_window(WindowEvent::CloseRequested);
        let args = LaunchArgs {
            headless: true,
            ..LaunchArgs::default()
        };
        let summary =
            run_packaged(CountingGame::default(), &args, staged.path(), &queue).expect("runs");
        assert_eq!(summary.reason, QuitReason::CloseRequested);
    }

    #[cfg(windows)]
    #[test]
    fn hidden_window_run_is_paced_to_the_tick_rate() {
        let staged = staged_dir();
        let args = LaunchArgs {
            frames: Some(6),
            window: fe_platform::WindowMode::Hidden,
            ..LaunchArgs::default()
        };
        let start = Instant::now();
        let summary = run_packaged(
            CountingGame::default(),
            &args,
            staged.path(),
            &EventQueue::new(),
        )
        .expect("runs");
        let elapsed = start.elapsed();
        assert_eq!(summary.ticks, 6);
        // 6 ticks at 60 Hz: the 6th tick starts 5 steps (~83 ms) after the first.
        assert!(
            elapsed >= Duration::from_millis(75),
            "ran too fast: {elapsed:?}"
        );
    }

    #[test]
    fn headless_frames_are_presented_and_saved_as_screenshot() {
        struct Painter;
        impl Game for Painter {
            fn simulate(&mut self, _: &SimContext<'_>) {}
            fn present(&self, ctx: &mut PresentContext<'_>) {
                ctx.draw.clear([0.0, 0.0, 1.0]);
                ctx.draw.rect(0, 0, 4, 4, [1.0, 1.0, 1.0]);
            }
        }
        let staged = staged_dir();
        let shot = staged.path().join("shot.png");
        let args = LaunchArgs {
            width: 64,
            height: 48,
            screenshot_on_exit: Some(shot.clone()),
            ..LaunchArgs::headless_ticks(2)
        };
        run_packaged(Painter, &args, staged.path(), &EventQueue::new()).expect("runs");

        let decoder =
            png::Decoder::new(std::io::BufReader::new(fs::File::open(&shot).expect("png")));
        let mut reader = decoder.read_info().expect("png header");
        let mut pixels = vec![0; reader.output_buffer_size().expect("size")];
        let info = reader.next_frame(&mut pixels).expect("png data");
        assert_eq!((info.width, info.height), (64, 48));
        assert_eq!(
            &pixels[..4],
            &[255, 255, 255, 255],
            "white rect at the origin"
        );
        let last = pixels.len() - 4;
        assert_eq!(&pixels[last..], &[0, 0, 255, 255], "blue clear elsewhere");
    }

    #[test]
    fn packaged_run_loads_the_startup_map() {
        #[derive(Default)]
        struct MapGame(Option<String>);
        impl Game for MapGame {
            fn init(&mut self, ctx: &InitContext<'_>) {
                self.0 = Some(ctx.map.name.clone());
            }
            fn simulate(&mut self, _: &SimContext<'_>) {}
        }
        let staged = staged_dir();
        let mut game = MapGame::default();
        run_packaged(
            &mut game,
            &LaunchArgs::headless_ticks(1),
            staged.path(),
            &EventQueue::new(),
        )
        .expect("runs");
        assert_eq!(game.0.as_deref(), Some("Boot"));
    }

    #[test]
    fn packaged_run_with_corrupt_map_fails_with_data_error() {
        let staged = staged_dir();
        fs::write(staged.path().join("Content/Maps/Boot.cmap"), b"garbage").expect("corrupt");
        let err = run_packaged(
            CountingGame::default(),
            &LaunchArgs::headless_ticks(1),
            staged.path(),
            &EventQueue::new(),
        )
        .expect_err("must fail");
        assert_eq!(err.exit_code(), exit_code::DATA);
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
        let err = run_packaged(
            CountingGame::default(),
            &LaunchArgs::headless_ticks(1),
            staged.path(),
            &EventQueue::new(),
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
        let err = run_packaged(
            CountingGame::default(),
            &LaunchArgs::headless_ticks(1),
            staged.path(),
            &EventQueue::new(),
        )
        .expect_err("must fail");
        assert_eq!(err.exit_code(), exit_code::CONFIG);
    }
}
