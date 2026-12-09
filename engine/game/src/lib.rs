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
mod camera_path;
mod config;
mod content;
mod data;
mod gpu;
mod hot_reload;
mod input;
mod perf;
pub mod physics_debug;
pub mod placement;
mod present;
pub mod replay;
mod run_mode;
mod shaders;
mod stability;
#[cfg(all(windows, feature = "editor"))]
pub mod view;
pub mod view_lines;

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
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
/// Math for presentation (glam), re-exported for games.
pub use fe_math as math;
pub use fe_physics as physics;
pub use fe_platform;
pub use fe_platform::{DrawList, GamepadAxis, GamepadButton, Key, LinearRgb, MouseButton};
pub use fe_render::atmosphere::TimeOfDay;
pub use fe_render::debug::DebugDraw;
pub use fe_render::mesh::{BuiltinMesh, MeshId};
pub use fe_render::scene::{InstanceDesc, InstanceField, Scene};
pub use gpu::GpuArg;
pub use input::{GamepadState, InputAccumulator, InputCommand};
pub use placement::PlacedNode;
pub use run_mode::RunMode;
pub use serde_json;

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
    /// A panic escaped the run; a crash report was written.
    pub const CRASH: u8 = 7;
    /// A replay diverged from its recording (or ended at a different tick).
    pub const REPLAY_MISMATCH: u8 = 8;
}

/// Most ticks run back to back in one frame before the loop gives up catching up (a long stall
/// then slows the simulation down instead of fast-forwarding it).
const MAX_TICKS_PER_FRAME: u32 = 8;

/// Longest wait for virtual geometry streaming to settle before an exit capture (WARP reads
/// and renders slowly).
const SETTLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Virtual texture streaming counters as JSON (`engine_stats.vt_streaming`).
#[cfg(feature = "automation")]
fn vt_report(s: &fe_render::vtex_stream::VtStats) -> serde_json::Value {
    serde_json::json!({
        "tiles": s.tiles,
        "resident": s.resident,
        "slots": s.slots,
        "queued": s.queued,
        "in_flight": s.in_flight,
        "missing": s.missing,
        "settled": s.settled(),
        "loads": s.loads,
        "evictions": s.evictions,
        "failures": s.failures,
        "dropped": s.dropped,
    })
}

/// Virtual geometry streaming counters as JSON (`engine_stats.streaming`).
#[cfg(feature = "automation")]
fn streaming_report(s: &fe_render::vgeo_stream::StreamStats) -> serde_json::Value {
    serde_json::json!({
        "pages": s.pages,
        "resident": s.resident,
        "slots": s.slots,
        "queued": s.queued,
        "in_flight": s.in_flight,
        "missing": s.missing,
        "stand_ins": s.stand_ins,
        "settled": s.settled(),
        "loads": s.loads,
        "evictions": s.evictions,
        "failures": s.failures,
        "dropped": s.dropped,
    })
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
    /// World bounds of the scene assets the map places (`None` if it places none), e.g. to
    /// frame a camera.
    pub placed_bounds: Option<fe_math::Sphere>,
    /// The scene nodes the map placed as instances (M7.9), to find one by name and move it.
    pub placed_nodes: &'a [placement::PlacedNode],
    /// The engine's job system (every core but the main thread's), for game systems that run
    /// jobs, such as a physics world's step.
    pub jobs: &'a Arc<fe_core::jobs::JobSystem>,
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
    /// The frame's 2D draw list, drawn over the scene.
    pub draw: &'a mut DrawList,
    /// The 3D scene (persistent across frames; a map's `instance_field` populates it; its
    /// `debug` lines are emptied before each call, so add them every frame). Change
    /// only what changed: per-frame cost follows the number of changes. Its background is the
    /// map's clear color; set the camera every frame you want it to move. While the scene is
    /// active, the draw list's clears are ignored.
    pub scene: &'a mut Scene,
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

    /// Game state exposed to agents and tests (`game_state` tool). Read-only, JSON.
    fn debug_state(&self) -> Option<serde_json::Value> {
        None
    }

    /// **Simulation** state for replay verification (`--record` / `--replay`). Include only
    /// what the simulation produces from its inputs; never run mode, timing or presentation
    /// data, so recordings verify across run modes and machines. `None` disables checks.
    fn checkpoint(&self) -> Option<serde_json::Value> {
        None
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
    /// An agent or test asked to quit (automation builds).
    Automation,
    /// A `--replay` recording reached its end (or diverged).
    ReplayEnd,
}

impl QuitReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            QuitReason::Frames => "frames",
            QuitReason::CloseRequested => "close-requested",
            QuitReason::Game => "game",
            QuitReason::Automation => "automation",
            QuitReason::ReplayEnd => "replay-end",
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
    /// No usable GPU, or the GPU failed (hang, device removed).
    Gpu(String),
    /// A replay could not be used, or diverged from its recording.
    Replay {
        message: String,
        diverged: bool,
    },
}

impl RunError {
    /// Process exit code for this error.
    pub fn exit_code(&self) -> u8 {
        match self {
            RunError::Data(_) | RunError::Content(_) => exit_code::DATA,
            RunError::Config(_) => exit_code::CONFIG,
            RunError::Platform(_) => exit_code::PLATFORM,
            RunError::Environment(_) | RunError::Gpu(_) => exit_code::ENVIRONMENT,
            RunError::Replay { diverged: true, .. } => exit_code::REPLAY_MISMATCH,
            RunError::Replay {
                diverged: false, ..
            } => exit_code::DATA,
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
            RunError::Gpu(e) => write!(f, "GPU error: {e}"),
            RunError::Replay { message, .. } => write!(f, "{message}"),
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

    for (requested, flag) in [
        (args.screenshot_on_exit.is_some(), "--screenshot-on-exit"),
        (args.capture_frames.is_some(), "--capture-frames"),
        (args.gpu_capture_on_exit.is_some(), "--gpu-capture-on-exit"),
        (args.agent, "--agent"),
    ] {
        if requested && !BUILD.automation {
            eprintln!("{}: {flag} requires a build with automation", project.name);
            return ExitCode::from(exit_code::USAGE);
        }
    }
    for (requested, flag) in [
        (args.crash_test.is_some(), "--crash-test"),
        (args.record.is_some(), "--record"),
        (args.replay.is_some(), "--replay"),
        (args.gpu_debug.is_some(), "--gpu-debug"),
        (args.perf_report.is_some(), "--perf-report"),
        (args.camera_path.is_some(), "--camera-path"),
        (args.stability_report.is_some(), "--stability-report"),
    ] {
        if requested && !(BUILD.dev_tools || BUILD.automation) {
            eprintln!(
                "{}: {flag} requires a dev or automation build",
                project.name
            );
            return ExitCode::from(exit_code::USAGE);
        }
    }
    if args.record.is_some() && args.replay.is_some() {
        eprintln!("{}: --record and --replay cannot be combined", project.name);
        return ExitCode::from(exit_code::USAGE);
    }

    fe_core::log::init(args.log_filter.as_deref());
    install_crash_handler(&project, &args);
    if fe_core::profile::init() {
        fe_core::profile::set_thread_name("main");
        tracing::info!("Tracy profiler client running (localhost; connect a Tracy 0.15 viewer)");
    }

    let exe_dir = match executable_dir() {
        Ok(dir) => dir,
        Err(e) => {
            tracing::error!("{e}");
            return ExitCode::from(e.exit_code());
        }
    };

    #[allow(unused_mut, reason = "only automation builds attach hooks")]
    let mut hooks = Hooks::default();
    #[cfg(feature = "automation")]
    let _agent_server = if args.agent {
        match start_agent_server(&project, &args) {
            Ok((server, hub)) => {
                hooks.automation = Some(hub);
                Some(server)
            }
            Err(e) => {
                tracing::error!("cannot start the agent server: {e}");
                return ExitCode::from(exit_code::USAGE);
            }
        }
    } else {
        None
    };

    let queue = EventQueue::new();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_in_mode(
            game,
            &project,
            &args,
            RunMode::current(),
            &exe_dir,
            &queue,
            hooks,
        )
    }));
    let Ok(result) = outcome else {
        // A panic escaped: that is a crash. The panic hook already captured the details.
        fe_platform::crash::report_panic();
        return ExitCode::from(exit_code::CRASH);
    };
    match result {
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

/// Installs crash reporting (all builds, shipping included) with the run's context.
fn install_crash_handler(project: &ProjectInfo, args: &LaunchArgs) {
    let dir = args
        .crash_dir
        .clone()
        .unwrap_or_else(|| fe_platform::crash::default_dir(project.name));
    match fe_platform::crash::install(fe_platform::crash::CrashConfig {
        app: project.name.to_owned(),
        dir,
    }) {
        Ok(()) => {
            fe_platform::crash::set_context("project", project.name);
            fe_platform::crash::set_context("mode", RunMode::current().as_str());
            fe_platform::crash::set_context("build", BUILD.to_string());
        }
        Err(e) => tracing::warn!("crash reporting unavailable: {e}"),
    }
}

/// Starts the MCP agent server (D-020) and returns it with the main-loop side of automation.
#[cfg(feature = "automation")]
fn start_agent_server(
    project: &ProjectInfo,
    args: &LaunchArgs,
) -> Result<(fe_mcp::McpServer, fe_automation::AutomationHub), String> {
    let tier = fe_automation::Tier::parse(&args.agent_tier)
        .ok_or_else(|| format!("unknown --agent-tier '{}'", args.agent_tier))?;
    let (hub, handle) = fe_automation::channel();
    let server = fe_mcp::start(
        handle,
        fe_mcp::McpConfig {
            port: args.agent_port,
            tier,
            discovery_file: args.agent_file.clone(),
            project: project.name.to_owned(),
            mode: RunMode::current().as_str().to_owned(),
        },
    )?;
    // The token is in the discovery file only; never log it.
    tracing::info!(
        url = %server.url,
        discovery = %server.discovery_file.display(),
        tier = tier.as_str(),
        "agent server listening"
    );
    Ok((server, hub))
}

/// Optional services attached to a run.
#[derive(Debug, Default)]
pub struct Hooks {
    /// Agent/test automation (D-020): commands run at the frame's automation point.
    #[cfg(feature = "automation")]
    pub automation: Option<fe_automation::AutomationHub>,
}

impl Hooks {
    fn automation_active(&self) -> bool {
        #[cfg(feature = "automation")]
        {
            self.automation.is_some()
        }
        #[cfg(not(feature = "automation"))]
        {
            false
        }
    }

    /// Ticks allowed now (`None` = unlimited; `Some(n)` while stepping).
    fn allowed_ticks(&self) -> Option<u64> {
        #[cfg(feature = "automation")]
        {
            self.automation
                .as_ref()
                .and_then(fe_automation::AutomationHub::allowed_ticks)
        }
        #[cfg(not(feature = "automation"))]
        {
            None
        }
    }

    fn on_tick(&mut self, _tick: Tick) {
        #[cfg(feature = "automation")]
        if let Some(hub) = &mut self.automation {
            hub.on_tick(_tick.0);
        }
    }
}

/// Recording or replay of the current run.
#[derive(Debug, Default)]
struct ReplaySession {
    recorder: Option<replay::Recorder>,
    replayer: Option<replay::Replayer>,
}

impl ReplaySession {
    fn from_args(args: &LaunchArgs, info: &RunInfo<'_>) -> Result<ReplaySession, RunError> {
        let session_info = replay::SessionInfo {
            project: info.project.name.to_owned(),
            map_name: info.map_name.to_owned(),
            map_guid: info.map.guid.to_string(),
            tick_rate_hz: info.step.rate_hz(),
            mode: info.mode.as_str().to_owned(),
            build: BUILD.to_string(),
        };
        let mut session = ReplaySession::default();
        if let Some(path) = &args.record {
            tracing::info!(path = %path.display(), "recording session");
            session.recorder = Some(replay::Recorder::new(path.clone(), session_info));
        } else if let Some(path) = &args.replay {
            let unusable = |message| RunError::Replay {
                message,
                diverged: false,
            };
            let recording = replay::Replay::load(path).map_err(unusable)?;
            recording
                .check_compatible(&session_info)
                .map_err(unusable)?;
            tracing::info!(
                path = %path.display(),
                ticks = recording.end_tick,
                checkpoints = recording.checkpoints.len(),
                recorded_mode = %recording.recorded_mode,
                "replaying session"
            );
            session.replayer = Some(replay::Replayer::new(recording));
        }
        Ok(session)
    }

    /// Writes the recording, or returns the replay verdict.
    fn finish(self, ticks: u64, final_state: Option<serde_json::Value>) -> Result<(), RunError> {
        if let Some(recorder) = self.recorder {
            let path = recorder
                .finish(ticks, final_state)
                .map_err(RunError::Environment)?;
            tracing::info!(path = %path.display(), ticks, "session recorded");
            return Ok(());
        }
        if let Some(mut replayer) = self.replayer {
            replayer.verify(ticks, || final_state);
            match replayer.result(ticks) {
                Ok(verified) => tracing::info!(checkpoints = verified, ticks, "replay verified"),
                Err(message) => {
                    return Err(RunError::Replay {
                        message,
                        diverged: true,
                    });
                }
            }
        }
        Ok(())
    }
}

/// Rolling window of presented-frame timings (for `engine_stats` and perf tests).
#[derive(Debug, Default)]
struct FrameTimes {
    /// Time between consecutive presents.
    intervals_us: std::collections::VecDeque<u64>,
    /// Work time of a frame (loop start to present done; excludes pacing sleep and waits for
    /// the GPU).
    cpu_us: std::collections::VecDeque<u64>,
    frames: u64,
    last_present: Option<Instant>,
}

impl FrameTimes {
    const WINDOW: usize = 240;

    fn push(window: &mut std::collections::VecDeque<u64>, value: u64) {
        if window.len() == Self::WINDOW {
            window.pop_front();
        }
        window.push_back(value);
    }

    fn record(&mut self, cpu: Duration, presented: Instant) {
        Self::push(&mut self.cpu_us, cpu.as_micros() as u64);
        if let Some(last) = self.last_present {
            Self::push(
                &mut self.intervals_us,
                (presented - last).as_micros() as u64,
            );
        }
        self.last_present = Some(presented);
        self.frames += 1;
    }

    /// `{last, avg, min, max, p95}` in milliseconds.
    #[cfg_attr(
        not(feature = "automation"),
        allow(dead_code, reason = "automation only")
    )]
    fn summarize(window: &std::collections::VecDeque<u64>) -> serde_json::Value {
        if window.is_empty() {
            return serde_json::Value::Null;
        }
        let mut sorted: Vec<u64> = window.iter().copied().collect();
        sorted.sort_unstable();
        let ms = |us: u64| us as f64 / 1000.0;
        let p95 = sorted[((sorted.len() - 1) as f64 * 0.95).round() as usize];
        serde_json::json!({
            "last": ms(*window.back().unwrap_or(&0)),
            "avg": ms(sorted.iter().sum::<u64>() / sorted.len() as u64),
            "min": ms(sorted[0]),
            "max": ms(sorted[sorted.len() - 1]),
            "p95": ms(p95),
        })
    }
}

/// Static facts about a run, reported to automation.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(
    not(feature = "automation"),
    allow(dead_code, reason = "read by automation only")
)]
struct RunInfo<'a> {
    project: &'a ProjectInfo,
    mode: RunMode,
    map_name: &'a str,
    map: &'a MapAsset,
    step: FixedStep,
    gpu: Option<&'a gpu::Gpu>,
}

/// What the main loop drives besides the game.
#[derive(Debug)]
struct Services<'a> {
    presenter: present::Presenter,
    shaders: shaders::Shaders,
    content: &'a Content,
    assets: &'a fe_io::AssetLoader,
    /// Hot reload of changed assets the map's scenes use (when the content can change).
    asset_reload: Option<hot_reload::AssetReload>,
    /// The 3D scene presented under the draw list.
    scene: Scene,
    /// Compute pipelines from shader libraries (GPU runs).
    #[cfg(windows)]
    pipelines: Option<fe_render::PipelineCache>,
    /// `--perf-report` samples.
    perf: Option<perf::PerfRecorder>,
    /// `--camera-path`: the camera follows it instead of the game.
    camera_path: Option<camera_path::CameraPath>,
    /// `--stability-report` measurements.
    stability: Option<stability::StabilityRecorder>,
}

impl Services<'_> {
    /// Hot reload changed libraries: rebuild (or drop) the pipelines built from them.
    fn apply_shader_changes(&mut self, changes: Vec<shaders::ShaderChange>) {
        #[cfg(windows)]
        if let Some(cache) = &mut self.pipelines {
            for change in changes {
                match change {
                    shaders::ShaderChange::Reloaded(name) => {
                        let Some(library) = self.shaders.get(&name) else {
                            continue;
                        };
                        if name == fe_render::overlay::OVERLAY_LIBRARY {
                            self.presenter.reload_overlay(library);
                        }
                        if name == fe_render::scene_gpu::SCENE_LIBRARY {
                            self.presenter.reload_scene(library);
                        }
                        if name == fe_render::scene_gpu::VISIBILITY_LIBRARY {
                            self.presenter.reload_visibility(library);
                        }
                        if name == fe_render::scene_gpu::SHADOWS_LIBRARY {
                            self.presenter.reload_shadows(library);
                        }
                        if name == fe_render::scene_gpu::DEBUG_LIBRARY {
                            self.presenter.enable_debug_lines(Some(library));
                        }
                        if name == fe_render::scene_gpu::COMPOSE_LIBRARY {
                            self.presenter.enable_compose(Some(library));
                        }
                        match cache.refresh(&name, library) {
                            Ok(0) => {}
                            Ok(count) => {
                                tracing::info!(library = %name, count, "pipelines rebuilt");
                            }
                            Err(e) => tracing::error!(
                                library = %name,
                                "pipeline rebuild failed, keeping the previous pipelines: {e}"
                            ),
                        }
                    }
                    shaders::ShaderChange::Removed(name) => cache.forget(&name),
                }
            }
        }
        #[cfg(not(windows))]
        let _ = changes;
    }
}

/// What automation sees of the running loop (built fresh at each automation point).
#[cfg(feature = "automation")]
struct LoopAccess<'a, G: Game> {
    tick: Tick,
    queue: &'a EventQueue,
    surface: &'a mut dyn Surface,
    presenter: &'a mut present::Presenter,
    shaders: &'a shaders::Shaders,
    asset_reload: Option<&'a hot_reload::AssetReload>,
    game: &'a G,
    info: &'a RunInfo<'a>,
    frame_times: &'a FrameTimes,
    /// The last presented draw list (GPU capture re-records it).
    draw: &'a DrawList,
    scene: &'a mut Scene,
}

#[cfg(feature = "automation")]
impl<G: Game> fe_automation::FrameAccess for LoopAccess<'_, G> {
    fn tick(&self) -> u64 {
        self.tick.0
    }

    fn inject(&mut self, event: fe_platform::InputEvent) {
        self.queue.synthetic().send(event);
    }

    fn capture(&mut self) -> Option<fe_platform::Image> {
        self.presenter.capture(self.surface)
    }

    fn gpu_capture(&mut self, label: Option<&str>) -> Result<serde_json::Value, String> {
        let dir = present::capture_dir(self.info.project.name, self.tick.0, label);
        self.presenter.gpu_capture(self.draw, self.scene, &dir)
    }

    fn game_state(&self) -> Option<serde_json::Value> {
        G::debug_state(self.game)
    }

    fn stats(&self) -> serde_json::Value {
        let times = self.frame_times;
        let avg_interval_ms = FrameTimes::summarize(&times.intervals_us)["avg"].as_f64();
        let counters: serde_json::Map<String, serde_json::Value> = fe_core::stats::snapshot()
            .into_iter()
            .map(|(name, _, value)| (name.to_owned(), value.into()))
            .collect();
        serde_json::json!({
            "tick": self.tick.0,
            "frames_presented": times.frames,
            "window_frames": times.cpu_us.len(),
            "fps": avg_interval_ms.filter(|ms| *ms > 0.0).map(|ms| 1000.0 / ms),
            "frame_interval_ms": FrameTimes::summarize(&times.intervals_us),
            "frame_cpu_ms": FrameTimes::summarize(&times.cpu_us),
            "counters": counters,
            "gpu_pass_ms": self.presenter.gpu_timings(),
            "streaming": self.presenter.streaming().map(|s| streaming_report(&s)),
            "vt_streaming": self.presenter.vt_streaming().map(|s| vt_report(&s)),
            "profiling": fe_core::profile::ENABLED,
        })
    }

    fn info(&self) -> serde_json::Value {
        let (width, height) = self.surface.client_size();
        serde_json::json!({
            "engine": env!("CARGO_PKG_VERSION"),
            "project": self.info.project.name,
            "mode": self.info.mode.as_str(),
            "build": BUILD.to_string(),
            "tick": self.tick.0,
            "tick_rate_hz": self.info.step.rate_hz(),
            "presenter": self.presenter.name(),
            "shaders": self.shaders.report(),
            "assets": hot_reload::AssetReload::report(self.asset_reload),
            "surface": {
                "kind": self.surface.kind(),
                "width": width,
                "height": height,
                "scale": self.surface.scale_factor(),
            },
            "map": { "name": self.info.map_name, "guid": self.info.map.guid.to_string() },
            "gpu": self.info.gpu.map(gpu::Gpu::report),
        })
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
    mut hooks: Hooks,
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

    if args.performance_cores {
        match fe_platform::cpu::use_performance_cores() {
            Ok(Some(cores)) => tracing::info!(?cores, "threads kept on the performance cores"),
            Ok(None) => tracing::info!("--cpu-cores performance: every core is alike"),
            Err(e) => tracing::warn!("--cpu-cores performance: {e}"),
        }
    }
    let content = Arc::new(Content::open(mode, &roots).map_err(RunError::Content)?);
    tracing::info!(content = content.describe(), "content opened");
    // Engine jobs (asset loads now; more systems later): every core but the main thread's.
    let jobs = Arc::new(fe_core::jobs::JobSystem::with_reserved(1));
    let assets = fe_io::AssetLoader::new(
        Arc::clone(&content) as Arc<dyn fe_io::AssetSource>,
        Arc::clone(&jobs),
    );
    let map_name = args
        .map
        .clone()
        .unwrap_or_else(|| content.startup_map().to_owned());
    let map = content.load_map(&map_name).map_err(RunError::Content)?;
    fe_platform::crash::set_context("map", map_name.as_str());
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
    let gpu = match gpu::plan(args, |key| std::env::var(key).ok()).map_err(RunError::Gpu)? {
        Some(plan) => Some(gpu::Gpu::create(plan).map_err(RunError::Gpu)?),
        None => {
            tracing::info!("gpu disabled (headless or --gpu none)");
            None
        }
    };

    let shaders = shaders::Shaders::load(&content).map_err(RunError::Content)?;
    let overlay = overlay_resources(&content, &shaders, gpu.is_some())?;
    let presenter = present::Presenter::create(
        gpu.as_ref(),
        surface.as_ref(),
        args,
        overlay
            .as_ref()
            .map(|(library, font)| (*library, font.clone())),
    )?;
    drop(overlay);
    let mut scene = Scene::new();
    map_scene(&mut scene, &map);
    apply_sky_args(&mut scene, &map.settings.lighting, args);
    let mut placed_bounds = None;
    // How long placing the map's scenes took (perf reports).
    let mut scenes_load_ms = None;
    let mut asset_reload = None;
    let mut placed_nodes = Vec::new();
    if !map.settings.scenes.is_empty() {
        let started = std::time::Instant::now();
        let (placement, placed) = placement::Placement::place(&assets, &map, &mut scene)
            .map_err(|e| RunError::Content(ContentError::Io(e)))?;
        let stats = assets.stats();
        // Smoke tests compare this line across run modes (parity).
        tracing::info!(
            scenes = placed.scenes,
            instances = placed.instances,
            meshes = placed.meshes,
            materials = placed.materials,
            textures = placed.textures,
            ms = started.elapsed().as_secs_f64() * 1000.0,
            reads = stats.reads,
            mib = stats.bytes as f64 / (1024.0 * 1024.0),
            "scenes placed"
        );
        placed_bounds = placed.bounds;
        scenes_load_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
        scene.activate();
        placed_nodes = placement.nodes();
        asset_reload = hot_reload::AssetReload::new(&content, placement);
    }
    let mut presenter = presenter;
    presenter.enable_scene(
        shaders.get(fe_render::scene_gpu::SCENE_LIBRARY),
        scene.is_active(),
    );
    presenter.enable_debug_lines(shaders.get(fe_render::scene_gpu::DEBUG_LIBRARY));
    presenter.enable_compose(shaders.get(fe_render::scene_gpu::COMPOSE_LIBRARY));
    // `--vt-debug mip` is the debug view `vt-mip` (and so on).
    #[cfg(windows)]
    let vt_debug_view = args
        .vt_debug
        .as_ref()
        .map(|view| format!("vt-{view}"))
        // `--light-debug count` is `light-count`, `--shadow-debug levels` `shadow-levels`.
        .or_else(|| {
            args.light_debug
                .as_ref()
                .map(|view| format!("light-{view}"))
        })
        .or_else(|| {
            args.shadow_debug
                .as_ref()
                .map(|view| format!("shadow-{view}"))
        })
        // `--rt-debug instances` is `rt`, `shading` `rt-shading`, `reference` `reference`.
        .or_else(|| {
            args.rt_debug.as_deref().map(|view| {
                match view {
                    "instances" => "rt",
                    "shading" => "rt-shading",
                    _ => "reference",
                }
                .to_owned()
            })
        })
        // `--gi-debug irradiance` is `gi`, `screen-probes` `screen-probes`.
        .or_else(|| {
            args.gi_debug
                .as_deref()
                .map(|view| if view == "screen-probes" { view } else { "gi" }.to_owned())
        });
    #[cfg(windows)]
    presenter.configure_scene(
        shaders.get(fe_render::scene_gpu::VISIBILITY_LIBRARY),
        scene_options(
            args,
            &map,
            &shaders,
            vt_debug_view.as_deref().or(args.vgeo_debug.as_deref()),
        ),
    )?;
    let mut services = Services {
        presenter,
        shaders,
        content: &content,
        assets: &assets,
        asset_reload,
        scene,
        #[cfg(windows)]
        pipelines: None,
        perf: args
            .perf_report
            .as_ref()
            .map(|_| perf::PerfRecorder::default()),
        camera_path: args
            .camera_path
            .as_deref()
            .map(camera_path::CameraPath::load)
            .transpose()
            .map_err(RunError::Environment)?,
        stability: args
            .stability_report
            .as_ref()
            .map(|_| stability::StabilityRecorder::default()),
    };
    if services.perf.is_some() {
        services.presenter.record_gpu_samples();
    }
    #[cfg(windows)]
    if let Some(gpu) = gpu.as_ref() {
        let mut cache = fe_render::PipelineCache::new(std::sync::Arc::clone(gpu.device()));
        match services.shaders.get(fe_render::selftest::SELF_TEST_LIBRARY) {
            Some(library) => {
                let values = fe_render::selftest::run(gpu.device(), &mut cache, library)
                    .map_err(|e| RunError::Gpu(format!("GPU self-test failed: {e}")))?;
                tracing::info!(
                    shader = fe_render::selftest::SELF_TEST_LIBRARY,
                    values,
                    "gpu self-test passed"
                );
            }
            // Cooked projects always contain engine content (smoke tests assert the pass);
            // minimal test fixtures may not.
            None => tracing::warn!(
                shader = fe_render::selftest::SELF_TEST_LIBRARY,
                "gpu self-test skipped: shader not in the content"
            ),
        }
        services.pipelines = Some(cache);
    }

    game.init(&InitContext {
        mode,
        project,
        step,
        map: &map,
        placed_bounds,
        placed_nodes: &placed_nodes,
        jobs: &jobs,
    });
    let info = RunInfo {
        project,
        mode,
        map_name: &map_name,
        map: &map,
        step,
        gpu: gpu.as_ref(),
    };
    let mut session = ReplaySession::from_args(args, &info)?;
    // The last presented draw list stays available for an exit capture.
    let mut draw = DrawList::default();
    let summary = main_loop(
        &mut game,
        surface.as_mut(),
        &mut services,
        queue,
        args,
        &info,
        &mut hooks,
        &mut session,
        &mut draw,
    );
    let summary = match summary {
        Ok(summary) => summary,
        Err(e) => {
            game.shutdown();
            return Err(e);
        }
    };
    let replay_result = session.finish(summary.ticks, G::checkpoint(&game));
    game.shutdown();
    if args.screenshot_on_exit.is_some() || args.gpu_capture_on_exit.is_some() {
        // Captures show the complete LOD cut, not whatever streaming had reached.
        let (frames, settled) = services.presenter.settle_streaming(
            surface.as_mut(),
            &draw,
            &mut services.scene,
            SETTLE_TIMEOUT,
        )?;
        if !settled {
            tracing::warn!(frames, "streaming did not settle before the exit capture");
        } else if frames > 0 {
            tracing::info!(frames, "streaming settled for the exit capture");
        }
    }
    let screenshot = args
        .screenshot_on_exit
        .as_ref()
        .map(|path| save_screenshot(&mut services.presenter, surface.as_mut(), path));
    let gpu_capture = args.gpu_capture_on_exit.as_ref().map(|dir| {
        let summary = services
            .presenter
            .gpu_capture(&draw, &mut services.scene, dir)
            .map_err(RunError::Environment)?;
        tracing::info!(dir = %dir.display(), files = %summary["files"], "gpu capture saved");
        Ok::<(), RunError>(())
    });
    if let (Some(path), Some(recorder)) = (&args.perf_report, &services.perf) {
        let (width, height) = surface.client_size();
        let context = serde_json::json!({
            "engine": env!("CARGO_PKG_VERSION"),
            "project": project.name,
            "mode": mode.as_str(),
            "build": BUILD.to_string(),
            "map": map_name,
            "instances": services.scene.len(),
            "scenes_load_ms": scenes_load_ms,
            "presenter": services.presenter.name(),
            "width": width,
            "height": height,
            "window": format!("{:?}", args.window).to_lowercase(),
            "headless": args.headless,
            "ticks": summary.ticks,
            "tick_rate_hz": step.rate_hz(),
            "logical_cpus": std::thread::available_parallelism().map_or(0, std::num::NonZero::get),
        });
        let report = recorder.report(
            context,
            gpu.as_ref().map(gpu::Gpu::report),
            &services.presenter.gpu_samples(),
        );
        perf::write(path, &report)
            .map_err(|e| RunError::Environment(format!("cannot write {}: {e}", path.display())))?;
        tracing::info!(path = %path.display(), "perf report written");
    }
    if let (Some(path), Some(recorder)) = (&args.stability_report, &services.stability) {
        let (width, height) = surface.client_size();
        let context = serde_json::json!({
            "engine": env!("CARGO_PKG_VERSION"),
            "project": project.name,
            "build": BUILD.to_string(),
            "map": map_name,
            "presenter": services.presenter.name(),
            "width": width,
            "height": height,
            "ticks": summary.ticks,
            "camera_path": args.camera_path.as_ref().map(|p| p.display().to_string()),
        });
        perf::write(path, &recorder.report(context))
            .map_err(|e| RunError::Environment(format!("cannot write {}: {e}", path.display())))?;
        tracing::info!(path = %path.display(), "stability report written");
    }
    drop(services); // the presenter waits for its frames before the GPU shuts down
    if let Some(gpu) = gpu {
        gpu.shutdown().map_err(RunError::Gpu)?;
    }
    replay_result?;
    screenshot.transpose()?;
    gpu_capture.transpose()?;
    Ok(summary)
}

/// The overlay shader library and font for the GPU presenter (`None` without a GPU, or when
/// minimal test content lacks the engine assets).
#[cfg(windows)]
fn overlay_resources<'s>(
    content: &Content,
    shaders: &'s shaders::Shaders,
    gpu: bool,
) -> Result<
    Option<(
        &'s fe_asset::shader::ShaderLibrary,
        fe_asset::font::FontAsset,
    )>,
    RunError,
> {
    if !gpu {
        return Ok(None);
    }
    let Some(library) = shaders.get(fe_render::overlay::OVERLAY_LIBRARY) else {
        return Ok(None);
    };
    match content.load_font(fe_render::overlay::OVERLAY_FONT) {
        Ok(font) => Ok(Some((library, font))),
        Err(ContentError::NotInManifest(_)) => Ok(None),
        Err(e) => Err(RunError::Content(e)),
    }
}

#[cfg(not(windows))]
fn overlay_resources<'s>(
    _content: &Content,
    _shaders: &'s shaders::Shaders,
    _gpu: bool,
) -> Result<
    Option<(
        &'s fe_asset::shader::ShaderLibrary,
        fe_asset::font::FontAsset,
    )>,
    RunError,
> {
    Ok(None)
}

/// `--capture-frames`: the frame just presented as `frame_<tick>.png` in `dir` (made if needed).
fn save_frame(
    presenter: &mut present::Presenter,
    surface: &mut dyn Surface,
    dir: &Path,
    tick: u64,
) -> Result<(), RunError> {
    let Some(image) = presenter.capture(surface) else {
        return Ok(());
    };
    std::fs::create_dir_all(dir)
        .map_err(|e| RunError::Environment(format!("cannot create {}: {e}", dir.display())))?;
    let path = dir.join(format!("frame_{tick:05}.png"));
    image
        .save_png(&path)
        .map_err(|e| RunError::Environment(format!("cannot write {}: {e}", path.display())))
}

fn save_screenshot(
    presenter: &mut present::Presenter,
    surface: &mut dyn Surface,
    path: &Path,
) -> Result<(), RunError> {
    let Some(image) = presenter.capture(surface) else {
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

/// Pump → automation point → events → fixed ticks → present.
///
/// With a window (or an attached agent), ticks are paced to real time; plain headless runs, and
/// any run with `--pace off`, go one tick per iteration as fast as possible (the tick count,
/// not wall time, defines a run).
/// In automation step mode, ticks run only as stepped (unpaced, so steps return quickly).
#[allow(
    clippy::too_many_arguments,
    reason = "the loop's collaborators; a struct around them would only rename them"
)]
fn main_loop<G: Game>(
    game: &mut G,
    surface: &mut dyn Surface,
    services: &mut Services<'_>,
    queue: &EventQueue,
    args: &LaunchArgs,
    info: &RunInfo<'_>,
    hooks: &mut Hooks,
    session: &mut ReplaySession,
    draw: &mut DrawList,
) -> Result<RunSummary, RunError> {
    let step = info.step;
    let paced_by_default = args
        .pace
        .unwrap_or(!args.headless || hooks.automation_active());
    let tick_duration = Duration::from_secs_f64(step.dt());
    let mut input = InputAccumulator::default();
    let mut tick = Tick::ZERO;
    let mut next_tick_at = Instant::now();
    let mut needs_present = true;
    let mut frame_times = FrameTimes::default();
    let mut gamepads = (!args.headless).then(fe_platform::gamepad::Gamepads::new);

    let finish = |tick: Tick, reason| {
        Ok(RunSummary {
            ticks: tick.0,
            reason,
        })
    };

    loop {
        let frame_start = Instant::now();
        {
            fe_core::profile_scope!("pump");
            surface.pump();
            if let Some(gamepads) = &mut gamepads {
                gamepads.poll(queue);
            }
            let changes = services.shaders.poll_hot_reload(services.content);
            services.apply_shader_changes(changes);
            if let Some(reload) = &mut services.asset_reload {
                reload.poll(services.assets, &mut services.scene);
            }
        }

        #[cfg(feature = "automation")]
        if let Some(hub) = &mut hooks.automation {
            fe_core::profile_scope!("automation");
            hub.process(&mut LoopAccess {
                tick,
                queue,
                surface: &mut *surface,
                presenter: &mut services.presenter,
                shaders: &services.shaders,
                asset_reload: services.asset_reload.as_ref(),
                game: &*game,
                info,
                frame_times: &frame_times,
                draw: &*draw,
                scene: &mut services.scene,
            });
            if hub.quit_requested() {
                return finish(tick, QuitReason::Automation);
            }
        }

        let allowed = hooks.allowed_ticks();
        let paused = allowed == Some(0);
        let stepping = allowed.is_some_and(|n| n > 0);
        let paced = paced_by_default && !stepping;

        let events = queue.drain();
        fe_core::stat_add!("frame.events", events.len() as i64);
        for event in events {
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
        while ran < MAX_TICKS_PER_FRAME
            && hooks.allowed_ticks() != Some(0)
            && (!paced || Instant::now() >= next_tick_at)
        {
            if args.frames.is_some_and(|limit| tick.0 >= limit) {
                return finish(tick, QuitReason::Frames);
            }
            let live = input.take_tick();
            let command = match &mut session.replayer {
                Some(replayer) => replayer.command_for(tick.0), // live input is ignored
                None => live,
            };
            if let Some(recorder) = &mut session.recorder {
                recorder.record_input(tick.0, &command);
            }
            {
                fe_core::profile_scope!("simulate");
                G::simulate(
                    game,
                    &SimContext {
                        tick,
                        dt: step.dt(),
                        input: &command,
                    },
                );
            }
            fe_core::stat_add!("frame.ticks", 1);
            tick = tick.next();
            ran += 1;
            next_tick_at += tick_duration;
            hooks.on_tick(tick);
            if let Some(recorder) = &mut session.recorder {
                recorder.after_tick(tick.0, || G::checkpoint(game));
            }
            if let Some(replayer) = &mut session.replayer {
                replayer.verify(tick.0, || G::checkpoint(game));
                if replayer.has_divergence() || tick.0 >= replayer.end_tick() {
                    return finish(tick, QuitReason::ReplayEnd);
                }
            }
            if G::wants_quit(game) {
                return finish(tick, QuitReason::Game);
            }
            if !paced {
                // Unpaced and step mode: one tick per iteration, so the automation point
                // (scheduled input, e.g. key releases) and event draining happen between ticks.
                break;
            }
        }

        if ran > 0 || needs_present {
            {
                fe_core::profile_scope!("present");
                draw.reset();
                // Debug lines are drawn for the frame that adds them (`fe_render::debug`).
                services.scene.debug.clear();
                G::present(
                    game,
                    &mut PresentContext {
                        size: surface.client_size(),
                        scale: surface.scale_factor(),
                        // `--hold-at`: one moment of an animated map, held.
                        tick: args.hold_at.map_or(tick, |hold| Tick(tick.0.min(hold))),
                        draw: &mut *draw,
                        scene: &mut services.scene,
                    },
                );
                if let Some(path) = &services.camera_path {
                    services.scene.camera = path.camera(tick.0, &services.scene.camera);
                }
                if services.stability.is_some() {
                    services.presenter.set_stability_metric(true);
                }
                services
                    .presenter
                    .present(surface, draw, &mut services.scene)?;
                if let Some(recorder) = &mut services.stability {
                    if let Some(frame) = services.presenter.scene_frame() {
                        recorder.presented(frame, tick.0);
                    }
                    recorder.measured(services.presenter.take_stability());
                }
                if let Some(dir) = &args.capture_frames {
                    save_frame(&mut services.presenter, surface, dir, tick.0)?;
                }
            }
            needs_present = false;
            let now = Instant::now();
            // The CPU's own work: an unpaced run waits on the GPU when the GPU is the bottleneck.
            let cpu = (now - frame_start).saturating_sub(services.presenter.take_gpu_wait());
            frame_times.record(cpu, now);
            if let Some(perf) = &mut services.perf {
                perf.record(cpu, now);
                if let Some(stats) = services.presenter.streaming() {
                    perf.record_streaming(&stats, now);
                }
                if let Some(stats) = services.presenter.vt_streaming() {
                    perf.record_vt_streaming(&stats, now);
                }
            }
            fe_core::stat_set!("frame.cpu_us", cpu.as_micros() as i64);
            fe_core::stat_set!("present.draw_cmds", draw.cmds.len() as i64);
            fe_core::profile_plot!("ticks per frame", f64::from(ran));
            fe_core::stats::end_frame();
            fe_core::profile::frame_mark();
            if let Some(kind) = args.crash_test {
                fe_platform::crash::trigger_test_crash(kind);
            }
        }

        if paused {
            // Step mode, nothing to simulate: idle without spinning, and do not accumulate a
            // real-time backlog to catch up on when resumed.
            std::thread::sleep(Duration::from_millis(1));
            next_tick_at = Instant::now();
        } else if paced {
            let now = Instant::now();
            if ran == MAX_TICKS_PER_FRAME && next_tick_at < now {
                next_tick_at = now; // stalled: drop the backlog instead of fast-forwarding
            }
            if next_tick_at > now {
                if args.wait_spin {
                    // `--wait spin` (fe perf): a thread that sleeps most of each frame does
                    // its own work more slowly, and it would show in the CPU frame time.
                    while Instant::now() < next_tick_at {
                        std::hint::spin_loop();
                    }
                } else {
                    std::thread::sleep(next_tick_at - now);
                }
            }
        } else if stepping {
            next_tick_at = Instant::now();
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

/// A map's lighting on the scene (M6.3): sun, sky and exposure where set, its lights and its
/// light field.
/// The parts of `map`'s scene that need no assets: background, lighting and the procedural
/// instance field (placed scenes are [`placement::Placement::place`]'s).
fn map_scene(scene: &mut Scene, map: &MapAsset) {
    scene.background = map.settings.clear_color;
    apply_lighting(scene, &map.settings.lighting);
    if let Some(field) = map.settings.instance_field {
        let started = std::time::Instant::now();
        InstanceField {
            count: field.count,
            seed: field.seed,
            spacing: field.spacing,
        }
        .populate(scene);
        tracing::info!(
            instances = scene.len(),
            ms = started.elapsed().as_secs_f64() * 1000.0,
            "scene populated"
        );
    }
}

/// The 3D scene's settings for `map` under `args`: the game's and the editor's views share them.
/// GI is `--gi`, else on with `--gi-debug` or when the map has GI settings (M7.9). Where it is
/// on, GI v2's screen probes on the world radiance cache light it by default (step 2; the cache
/// turns v1's probe clipmap off); `--gi-screen-probes off` gives v1's probes, `--gi-cache on`
/// the cache alone (step 1), and `--gi-debug irradiance` v1's probes' view;
/// reflections, GTAO and volumetric fog follow it unless their own flags say otherwise, at the
/// quality tier's settings (`--gi-quality`, M7.9).
#[cfg(windows)]
fn scene_options<'a>(
    args: &'a LaunchArgs,
    map: &MapAsset,
    shaders: &'a shaders::Shaders,
    debug_view: Option<&'a str>,
) -> present::SceneOptions<'a> {
    let map_gi = map.settings.lighting.gi;
    let quality = args.gi_quality.unwrap_or_default();
    let map_gi_on = args
        .gi
        .unwrap_or(args.gi_debug.is_some() || map_gi.is_some());
    let screen_probes_on = args.gi_screen_probes.unwrap_or(
        map_gi_on && args.gi_cache != Some(true) && args.gi_debug.as_deref() != Some("irradiance"),
    );
    let cache_on = screen_probes_on || args.gi_cache.unwrap_or(false);
    let gi_on = cache_on || map_gi_on;
    present::SceneOptions {
        path: args.scene_path.as_deref(),
        debug_view,
        occlusion: args.occlusion,
        software_raster: args.software_raster,
        lod_threshold: args.lod_threshold,
        page_pool_mib: args.page_pool_mib,
        shadow_pool_mib: args.shadow_pool_mib,
        vt_cache_mib: args.vt_cache_mib,
        shadows_library: shaders.get(fe_render::scene_gpu::SHADOWS_LIBRARY),
        shadows: args.shadows,
        shadow_cache: args.shadow_cache,
        soft_shadows: args.soft_shadows,
        contact_shadows: args.contact_shadows,
        tonemap: args.tonemap.as_deref(),
        taa: args.taa,
        render_scale: args.render_scale,
        ray_tracing: args.ray_tracing,
        // RT reflections (M7.7): on with probe GI at Medium unless `--reflections` says
        // otherwise.
        reflections: args
            .reflections
            .unwrap_or(gi_on && quality.reflections())
            .then(fe_render::reflections::ReflectionSettings::default),
        // Volumetric fog (M7.8): on with probe GI unless `--volumetric-fog` says otherwise (it
        // needs the map's height fog, or `--fog on`).
        volumetric_fog: args
            .volumetric_fog
            .unwrap_or(gi_on)
            .then(fe_render::fog::VolumetricFogSettings::default),
        // GTAO (M7.6): on with probe GI unless `--ao` says otherwise.
        ao: args.ao.unwrap_or(gi_on).then(|| quality.gtao()),
        gi: gi_on.then(|| {
            let defaults = quality.gi();
            fe_render::gi::GiSettings {
                spacing: args
                    .gi_spacing
                    .or(map_gi.map(|g| g.spacing))
                    .unwrap_or(defaults.spacing),
                cascades: args
                    .gi_cascades
                    .or(map_gi.map(|g| g.cascades))
                    .unwrap_or(defaults.cascades),
                rays: args.gi_rays.unwrap_or(defaults.rays),
                ..defaults
            }
        }),
        // The world radiance cache (GI v2 step 1), in place of the probes: under the screen
        // probes, or alone with `--gi-cache on`.
        radiance_cache: cache_on.then(fe_render::radiance_cache::CacheSettings::default),
        // The screen probes (GI v2 step 2), on top of the cache: the default GI.
        screen_probes: screen_probes_on
            .then(fe_render::screen_probes::ScreenProbeSettings::default),
    }
}

fn apply_lighting(scene: &mut Scene, lighting: &fe_asset::map::MapLighting) {
    use fe_render::lighting::{LightField, LightShape, LocalLight, exposure_from_ev100};
    if let Some(d) = lighting.sun_direction {
        scene.sun.direction = fe_math::Vec3::from(d).normalize_or_zero();
    }
    if let Some(lux) = lighting.sun_lux {
        scene.sun.illuminance = lux;
    }
    if let Some(color) = lighting.sun_color {
        scene.sun.color = color;
    }
    if let Some(degrees) = lighting.sun_angle_degrees {
        scene.sun.angular_diameter = degrees.to_radians();
    }
    if let Some(nits) = lighting.sky_nits {
        scene.sky = [nits; 3];
    }
    if let Some(ev) = lighting.ev100 {
        scene.exposure = exposure_from_ev100(ev);
    }
    scene.auto_exposure = lighting
        .auto_exposure
        .map(|a| fe_render::exposure::AutoExposure {
            min_ev100: a.min_ev100,
            max_ev100: a.max_ev100,
            compensation: a.compensation,
            ..fe_render::exposure::AutoExposure::default()
        });
    scene.lights = lighting
        .lights
        .iter()
        .map(|l| LocalLight {
            position: fe_math::Vec3::from(l.position),
            shape: l.spot.map_or(LightShape::Point, |s| LightShape::Spot {
                direction: fe_math::Vec3::from(s.direction).normalize_or_zero(),
                inner: s.inner_degrees.to_radians(),
                outer: s.outer_degrees.to_radians(),
            }),
            lumens: l.lumens,
            color: l.color,
            range: l.range,
            shadows: l.shadows,
            radius: l.radius,
        })
        .collect();
    // Sky and atmosphere (M6.7).
    if let Some(a) = lighting.atmosphere {
        scene.atmosphere = Some(map_atmosphere(a));
        if lighting.sun_lux.is_none() {
            scene.sun.illuminance = fe_render::atmosphere::SOLAR_ILLUMINANCE;
        }
    }
    if let Some(t) = lighting.time_of_day {
        scene.sun.direction = map_time_of_day(t).sun_direction();
    }
    scene.fog = lighting.fog.map(|f| fe_render::atmosphere::HeightFog {
        density: f.density,
        height: f.height,
        falloff: f.falloff,
        albedo: f.color,
        anisotropy: f.anisotropy,
    });
    if let Some(f) = lighting.light_field {
        scene.lights.extend(
            LightField {
                count: f.count,
                seed: f.seed,
                extent: f.extent,
                height: f.height,
                lumens: f.lumens,
                range: f.range,
            }
            .lights(),
        );
    }
    if !scene.lights.is_empty() {
        tracing::info!(lights = scene.lights.len(), "map lights");
    }
}

fn map_atmosphere(a: fe_asset::map::MapAtmosphere) -> fe_render::atmosphere::Atmosphere {
    let earth = fe_render::atmosphere::Atmosphere::default();
    fe_render::atmosphere::Atmosphere {
        ground_albedo: a.ground_albedo,
        origin_altitude: a.altitude,
        mie_scattering: earth.mie_scattering * a.haze,
        mie_absorption: earth.mie_absorption * a.haze,
        ..earth
    }
}

fn map_time_of_day(t: fe_asset::map::MapTimeOfDay) -> fe_render::atmosphere::TimeOfDay {
    fe_render::atmosphere::TimeOfDay {
        latitude: t.latitude,
        day_of_year: t.day,
        hour: t.hour,
        north: t.north,
    }
}

/// `--atmosphere`, `--fog` and `--time-of-day` over the map's sky.
fn apply_sky_args(scene: &mut Scene, lighting: &fe_asset::map::MapLighting, args: &LaunchArgs) {
    match args.atmosphere {
        Some(true) if scene.atmosphere.is_none() => {
            scene.atmosphere = Some(fe_render::atmosphere::Atmosphere::default());
            if lighting.sun_lux.is_none() {
                scene.sun.illuminance = fe_render::atmosphere::SOLAR_ILLUMINANCE;
            }
        }
        Some(false) => {
            scene.atmosphere = None;
            if lighting.atmosphere.is_some() && lighting.sun_lux.is_none() {
                scene.sun.illuminance = fe_render::lighting::default_sun_lux();
            }
        }
        _ => {}
    }
    match args.fog {
        Some(true) if scene.fog.is_none() => {
            scene.fog = Some(fe_render::atmosphere::HeightFog::default());
        }
        Some(false) => scene.fog = None,
        _ => {}
    }
    use crate::args::ExposureArg;
    match args.exposure {
        Some(ExposureArg::Auto) if scene.auto_exposure.is_none() => {
            scene.auto_exposure = Some(fe_render::exposure::AutoExposure::default());
        }
        Some(ExposureArg::Manual(ev)) => {
            scene.auto_exposure = None;
            scene.exposure = fe_render::lighting::exposure_from_ev100(ev);
        }
        _ => {}
    }
    if let Some(hour) = args.time_of_day {
        let place = lighting.time_of_day.map_or(
            fe_render::atmosphere::TimeOfDay {
                latitude: 45.0,
                day_of_year: 172.0,
                hour,
                north: 0.0,
            },
            map_time_of_day,
        );
        scene.sun.direction = fe_render::atmosphere::TimeOfDay { hour, ..place }.sun_direction();
    }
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
                instance_field: None,
                scenes: Vec::new(),
                lighting: Default::default(),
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
        run_in_mode(
            game,
            &PROJECT,
            args,
            RunMode::Packaged,
            staged,
            queue,
            Hooks::default(),
        )
    }

    /// Drives a real main loop through the automation hub from another thread, the way the
    /// MCP server does: step mode, a key press, state and screenshot queries, quit.
    #[cfg(feature = "automation")]
    #[test]
    fn automation_drives_the_loop_deterministically() {
        use fe_automation::{Actuation, Command, Reply};

        #[derive(Default)]
        struct Probe {
            held_w: bool,
            ticks: u64,
        }
        impl Game for Probe {
            fn simulate(&mut self, ctx: &SimContext<'_>) {
                self.ticks += 1;
                self.held_w = ctx.input.held(Key::W);
            }
            fn present(&self, ctx: &mut PresentContext<'_>) {
                let color = if self.held_w {
                    [0.0, 1.0, 0.0]
                } else {
                    [0.0, 0.0, 0.0]
                };
                ctx.draw.clear(color);
            }
            fn debug_state(&self) -> Option<serde_json::Value> {
                Some(serde_json::json!({ "held_w": self.held_w, "ticks": self.ticks }))
            }
        }

        let staged = staged_dir();
        let (hub, handle) = fe_automation::channel();
        let agent = std::thread::spawn(move || {
            let quit_handle = handle.clone();
            // Always quit, even if an assertion fails, so a failure cannot hang the loop.
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                agent_script(&handle);
            }));
            let _ = quit_handle.call(Command::Quit, Duration::from_secs(10));
            if let Err(panic) = outcome {
                std::panic::resume_unwind(panic);
            }
        });

        fn agent_script(handle: &fe_automation::AutomationHandle) {
            let call = |command| handle.call(command, Duration::from_secs(10));
            let state = |call: &dyn Fn(Command) -> fe_automation::Response| match call(
                Command::GameState,
            ) {
                Ok(Reply::GameState(v)) => v,
                other => panic!("state: {other:?}"),
            };
            call(Command::StepMode(true)).expect("step mode");
            let paused_at = state(&call)["ticks"].as_u64().expect("ticks");
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(state(&call)["ticks"].as_u64(), Some(paused_at), "paused");

            call(Command::Key {
                key: Key::W,
                actuation: Actuation::Press { hold_frames: 3 },
            })
            .expect("press");
            assert_eq!(
                call(Command::Step(1)).expect("step"),
                Reply::Done {
                    tick: paused_at + 1
                }
            );
            let s = state(&call);
            assert_eq!(s["held_w"], true);
            assert_eq!(s["ticks"].as_u64(), Some(paused_at + 1));
            let Ok(Reply::Screenshot(image)) = call(Command::Screenshot) else {
                panic!("screenshot")
            };
            assert_eq!(
                image.pixel(0, 0),
                [0, 255, 0, 255],
                "frame shows the held key"
            );

            call(Command::Step(4)).expect("step");
            assert_eq!(state(&call)["held_w"], false, "released after hold_frames");
        }

        let args = LaunchArgs {
            headless: true,
            width: 64,
            height: 48,
            ..LaunchArgs::default()
        };
        let hooks = Hooks {
            automation: Some(hub),
        };
        let summary = run_in_mode(
            Probe::default(),
            &PROJECT,
            &args,
            RunMode::Packaged,
            staged.path(),
            &EventQueue::new(),
            hooks,
        )
        .expect("runs");
        agent.join().expect("agent assertions");
        assert_eq!(summary.reason, QuitReason::Automation);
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
