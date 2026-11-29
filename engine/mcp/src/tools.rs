//! The MCP tool surface (M1: client tools). Names follow docs/features/agent-control-mcp.md,
//! with `_` instead of `.` (MCP tool names).

use std::time::Duration;

use base64::Engine as _;
use fe_automation::{Actuation, AutomationHandle, Command, Reply, Tier};
use fe_platform::{GamepadAxis, GamepadButton, Key, MouseButton};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const WAIT_TIMEOUT: Duration = Duration::from_secs(300);

const INSTRUCTIONS: &str = "FatEngine game instance. Inject input as a user would \
(input_key, input_text, input_mouse_*, input_gamepad), observe with capture_screenshot, game_state, \
engine_info, engine_stats and engine_logs; gpu_capture dumps the whole GPU frame (passes, barriers, \
every buffer and texture) to disk. For deterministic interaction enable sync_step_mode and advance \
with sync_step; otherwise use sync_wait_frames. Input takes effect on the next simulated tick.";

/// One MCP session's tool set.
#[derive(Debug, Clone)]
pub struct FeTools {
    handle: AutomationHandle,
    tier: Tier,
    #[expect(dead_code, reason = "read by the tool_handler macro")]
    tool_router: ToolRouter<Self>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LogsArgs {
    /// Most recent lines to return (default 100).
    pub max_lines: Option<u32>,
    /// Minimum severity: error, warn, info (default), debug or trace.
    pub min_level: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GpuCaptureArgs {
    /// Optional label appended to the capture directory's name (letters, digits, '-', '_').
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct KeyArgs {
    /// Physical key name, e.g. "W", "Space", "Escape", "LeftShift", "Up", "F1", "7".
    pub key: String,
    /// "press" (default: down, then up after hold_frames ticks), "down" or "up".
    pub action: Option<String>,
    /// For "press": ticks to hold before releasing (default 1).
    pub hold_frames: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TextArgs {
    /// Text to type (delivered as text input, as from a keyboard layout/IME).
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MoveArgs {
    /// Cursor x in client-area pixels.
    pub x: i32,
    /// Cursor y in client-area pixels.
    pub y: i32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ButtonArgs {
    /// "left", "right", "middle", "back" or "forward".
    pub button: String,
    /// "press" (default: click), "down" or "up".
    pub action: Option<String>,
    /// For "press": ticks to hold before releasing (default 1).
    pub hold_frames: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WheelArgs {
    /// Wheel notches; positive scrolls away from the user.
    pub delta: f32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GamepadArgs {
    /// Gamepad slot 0-3 (default 0).
    pub pad: Option<u8>,
    /// Button: A, B, X, Y, LeftShoulder, RightShoulder, View (Back), Menu (Start), LeftStick,
    /// RightStick, DPadUp, DPadDown, DPadLeft, DPadRight.
    pub button: Option<String>,
    /// For button: "press" (default), "down" or "up".
    pub action: Option<String>,
    /// For "press": ticks to hold before releasing (default 1).
    pub hold_frames: Option<u32>,
    /// Axis: LeftX, LeftY, RightX, RightY (-1..1, +Y up), LeftTrigger, RightTrigger (0..1).
    pub axis: Option<String>,
    /// Axis value (clamped to the axis range); persists until changed.
    pub value: Option<f32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FramesArgs {
    /// Number of simulation ticks to wait for.
    pub frames: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StepModeArgs {
    /// true pauses the simulation (advance with sync_step); false resumes real time.
    pub enabled: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StepArgs {
    /// Number of ticks to simulate (step mode only).
    pub ticks: u32,
}

fn actuation(action: Option<&str>, hold_frames: Option<u32>) -> Result<Actuation, ErrorData> {
    match action.unwrap_or("press") {
        "press" | "click" => Ok(Actuation::Press {
            hold_frames: hold_frames.unwrap_or(1),
        }),
        "down" => Ok(Actuation::Down),
        "up" => Ok(Actuation::Up),
        other => Err(ErrorData::invalid_params(
            format!("unknown action '{other}' (expected press, down or up)"),
            None,
        )),
    }
}

fn level(name: Option<&str>) -> Result<tracing::Level, ErrorData> {
    match name.unwrap_or("info").to_ascii_lowercase().as_str() {
        "error" => Ok(tracing::Level::ERROR),
        "warn" | "warning" => Ok(tracing::Level::WARN),
        "info" => Ok(tracing::Level::INFO),
        "debug" => Ok(tracing::Level::DEBUG),
        "trace" => Ok(tracing::Level::TRACE),
        other => Err(ErrorData::invalid_params(
            format!("unknown level '{other}'"),
            None,
        )),
    }
}

fn text_result(value: serde_json::Value) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(value.to_string())])
}

impl FeTools {
    pub fn new(handle: AutomationHandle, tier: Tier) -> FeTools {
        FeTools {
            handle,
            tier,
            tool_router: Self::tool_router(),
        }
    }

    /// Runs a command on the main loop and converts the outcome into a tool result.
    async fn run(&self, command: Command, timeout: Duration) -> Result<CallToolResult, ErrorData> {
        if command.required_tier() > self.tier {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "this session's tier is '{}'; the tool needs '{}' (start the game with \
                 --agent-tier interact)",
                self.tier.as_str(),
                command.required_tier().as_str()
            ))]));
        }
        let handle = self.handle.clone();
        let response = tokio::task::spawn_blocking(move || handle.call(command, timeout))
            .await
            .map_err(|e| ErrorData::internal_error(format!("automation task failed: {e}"), None))?;
        Ok(match response {
            Err(message) => CallToolResult::error(vec![ContentBlock::text(message)]),
            Ok(
                Reply::Info(value)
                | Reply::Stats(value)
                | Reply::GameState(value)
                | Reply::GpuCapture(value),
            ) => text_result(value),
            Ok(Reply::Logs(lines)) => {
                CallToolResult::success(vec![ContentBlock::text(lines.join("\n"))])
            }
            Ok(Reply::Done { tick }) => text_result(json!({ "ok": true, "tick": tick })),
            Ok(Reply::Screenshot(image)) => {
                let png = base64::engine::general_purpose::STANDARD.encode(image.encode_png());
                CallToolResult::success(vec![
                    ContentBlock::image(png, "image/png"),
                    ContentBlock::text(
                        json!({ "width": image.width, "height": image.height }).to_string(),
                    ),
                ])
            }
        })
    }
}

#[tool_router]
impl FeTools {
    #[tool(
        description = "Engine and run information: project, run mode, build, tick, tick rate, \
                          surface size, loaded map, step-mode state."
    )]
    async fn engine_info(&self) -> Result<CallToolResult, ErrorData> {
        self.run(Command::Info, CALL_TIMEOUT).await
    }

    #[tool(
        description = "Frame timing (fps, frame interval and CPU time: last/avg/min/max/p95 \n                          over the last 240 frames) and engine counters of the last frame."
    )]
    async fn engine_stats(&self) -> Result<CallToolResult, ErrorData> {
        self.run(Command::Stats, CALL_TIMEOUT).await
    }

    #[tool(description = "Recent engine log lines, oldest first.")]
    async fn engine_logs(
        &self,
        Parameters(args): Parameters<LogsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let command = Command::Logs {
            max: args.max_lines.unwrap_or(100) as usize,
            min_level: level(args.min_level.as_deref())?,
        };
        self.run(command, CALL_TIMEOUT).await
    }

    #[tool(
        description = "PNG screenshot of the last presented frame (works for windowed, \
                          hidden and headless runs)."
    )]
    async fn capture_screenshot(&self) -> Result<CallToolResult, ErrorData> {
        self.run(Command::Screenshot, CALL_TIMEOUT).await
    }

    #[tool(
        description = "Native GPU frame capture of the last presented frame: re-records it                           through the render graph and reads back every resource after its last                           use. Writes manifest.json (passes, uses, barriers, resources, transient                           memory) plus a PNG or .bin per resource into a new directory under the                           engine's capture root, and returns its path and the manifest summary.                           Needs the GPU presenter."
    )]
    async fn gpu_capture(
        &self,
        Parameters(args): Parameters<GpuCaptureArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run(Command::GpuCapture { label: args.label }, CALL_TIMEOUT)
            .await
    }

    #[tool(
        description = "The game's debug state as JSON (game-defined; null if the game \
                          exposes none)."
    )]
    async fn game_state(&self) -> Result<CallToolResult, ErrorData> {
        self.run(Command::GameState, CALL_TIMEOUT).await
    }

    #[tool(
        description = "Press, hold or release a physical key, through the same path as a \
                          real keyboard."
    )]
    async fn input_key(
        &self,
        Parameters(args): Parameters<KeyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let key = Key::from_name(&args.key).ok_or_else(|| {
            ErrorData::invalid_params(format!("unknown key '{}'", args.key), None)
        })?;
        let actuation = actuation(args.action.as_deref(), args.hold_frames)?;
        self.run(Command::Key { key, actuation }, CALL_TIMEOUT)
            .await
    }

    #[tool(description = "Type text (text input events, independent of physical keys).")]
    async fn input_text(
        &self,
        Parameters(args): Parameters<TextArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run(Command::Text(args.text), CALL_TIMEOUT).await
    }

    #[tool(description = "Move the cursor to a client-area pixel position.")]
    async fn input_mouse_move(
        &self,
        Parameters(args): Parameters<MoveArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run(
            Command::MouseMove {
                x: args.x,
                y: args.y,
            },
            CALL_TIMEOUT,
        )
        .await
    }

    #[tool(description = "Click, hold or release a mouse button.")]
    async fn input_mouse_button(
        &self,
        Parameters(args): Parameters<ButtonArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let button = MouseButton::from_name(&args.button).ok_or_else(|| {
            ErrorData::invalid_params(format!("unknown button '{}'", args.button), None)
        })?;
        let actuation = actuation(args.action.as_deref(), args.hold_frames)?;
        self.run(Command::MouseButton { button, actuation }, CALL_TIMEOUT)
            .await
    }

    #[tool(description = "Scroll the mouse wheel.")]
    async fn input_mouse_wheel(
        &self,
        Parameters(args): Parameters<WheelArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run(Command::MouseWheel(args.delta), CALL_TIMEOUT)
            .await
    }

    #[tool(
        description = "Gamepad input as from a real controller: press/hold/release a button \
                          and/or set an axis (sticks, triggers). Give `button`, `axis` + `value`, \
                          or both."
    )]
    async fn input_gamepad(
        &self,
        Parameters(args): Parameters<GamepadArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let pad = args.pad.unwrap_or(0);
        if pad > 3 {
            return Err(ErrorData::invalid_params("pad must be 0-3", None));
        }
        if args.button.is_none() && args.axis.is_none() {
            return Err(ErrorData::invalid_params(
                "give `button` and/or `axis`",
                None,
            ));
        }
        let mut result = None;
        if let Some(axis) = &args.axis {
            let axis = GamepadAxis::from_name(axis)
                .ok_or_else(|| ErrorData::invalid_params(format!("unknown axis '{axis}'"), None))?;
            let value = args
                .value
                .ok_or_else(|| ErrorData::invalid_params("`axis` needs `value`", None))?;
            result = Some(
                self.run(Command::GamepadAxis { pad, axis, value }, CALL_TIMEOUT)
                    .await?,
            );
        }
        if let Some(button) = &args.button {
            let button = GamepadButton::from_name(button).ok_or_else(|| {
                ErrorData::invalid_params(format!("unknown button '{button}'"), None)
            })?;
            let actuation = actuation(args.action.as_deref(), args.hold_frames)?;
            result = Some(
                self.run(
                    Command::GamepadButton {
                        pad,
                        button,
                        actuation,
                    },
                    CALL_TIMEOUT,
                )
                .await?,
            );
        }
        Ok(result.expect("button or axis handled"))
    }

    #[tool(
        description = "Wait until the given number of simulation ticks has passed (not \
                          available while paused in step mode)."
    )]
    async fn sync_wait_frames(
        &self,
        Parameters(args): Parameters<FramesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run(Command::WaitFrames(u64::from(args.frames)), WAIT_TIMEOUT)
            .await
    }

    #[tool(
        description = "Enable or disable step mode. In step mode the simulation is paused \
                          and only advances through sync_step, making observe/act loops \
                          deterministic."
    )]
    async fn sync_step_mode(
        &self,
        Parameters(args): Parameters<StepModeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run(Command::StepMode(args.enabled), CALL_TIMEOUT)
            .await
    }

    #[tool(description = "In step mode: simulate exactly this many ticks and return when done.")]
    async fn sync_step(
        &self,
        Parameters(args): Parameters<StepArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run(Command::Step(u64::from(args.ticks)), WAIT_TIMEOUT)
            .await
    }

    #[tool(description = "Ask the game to shut down cleanly.")]
    async fn app_quit(&self) -> Result<CallToolResult, ErrorData> {
        self.run(Command::Quit, CALL_TIMEOUT).await
    }
}

#[tool_handler]
impl ServerHandler for FeTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions(INSTRUCTIONS)
    }
}
