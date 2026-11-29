//! In-process MCP server (D-020, docs/features/agent-control-mcp.md).
//!
//! - Streamable HTTP (`rmcp`) on **127.0.0.1 only**, behind a random per-run bearer token.
//! - Runs on its own thread with a small Tokio runtime; every tool call becomes an
//!   [`fe_automation::Command`] executed by the main loop at its automation point.
//! - Writes a **discovery file** (URL, token, PID, project, mode) so launchers and the
//!   `fe-mcp` broker can attach; removes it on shutdown.

mod tools;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;

use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use fe_automation::{AutomationHandle, Tier};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio_util::sync::CancellationToken;

pub use tools::FeTools;

/// Discovery file format identifier.
pub const DISCOVERY_FORMAT: &str = "fe.agent";
pub const DISCOVERY_VERSION: u32 = 1;

/// How long shutdown waits for in-flight requests (and long-lived streams) before closing them.
const SHUTDOWN_DRAIN: std::time::Duration = std::time::Duration::from_secs(2);

/// Most body bytes read from a rejected (unauthorized) request.
const REJECTED_BODY_LIMIT: usize = 64 * 1024;

/// Server settings.
#[derive(Debug, Clone)]
pub struct McpConfig {
    /// TCP port on 127.0.0.1; 0 picks a free port.
    pub port: u16,
    pub tier: Tier,
    /// Where to write the discovery file; default under the user's temp directory.
    pub discovery_file: Option<PathBuf>,
    pub project: String,
    pub mode: String,
}

/// A running server. Dropping it stops the server and removes the discovery file.
#[derive(Debug)]
pub struct McpServer {
    pub url: String,
    pub discovery_file: PathBuf,
    cancel: CancellationToken,
    thread: Option<JoinHandle<()>>,
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.discovery_file);
    }
}

/// Default discovery file location for a process.
pub fn default_discovery_file(project: &str) -> PathBuf {
    std::env::temp_dir()
        .join("FatEngine")
        .join("agents")
        .join(format!("{project}-{}.json", std::process::id()))
}

fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("no system randomness: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn write_discovery(path: &Path, content: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    // Write-then-rename so readers never see a partial file.
    let tmp = path.with_extension("tmp");
    let text = serde_json::to_string_pretty(content).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

async fn require_token(State(token): State<Arc<str>>, request: Request, next: Next) -> Response {
    let expected = format!("Bearer {token}");
    let authorized = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == expected);
    if authorized {
        next.run(request).await
    } else {
        // Read (a bounded amount of) the body before answering. Rejecting with the body still
        // unread makes the connection close with unread data, which Windows turns into a TCP
        // reset that can reach the client before the 401 does (WSAECONNABORTED instead of an
        // HTTP status).
        let _ = axum::body::to_bytes(request.into_body(), REJECTED_BODY_LIMIT).await;
        (StatusCode::UNAUTHORIZED, "missing or invalid bearer token").into_response()
    }
}

/// Starts the server and returns once it is listening and the discovery file is written.
pub fn start(handle: AutomationHandle, config: McpConfig) -> Result<McpServer, String> {
    let token = new_token()?;
    let cancel = CancellationToken::new();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<u16, String>>();

    let thread = {
        let cancel = cancel.clone();
        let token: Arc<str> = Arc::from(token.as_str());
        let tier = config.tier;
        let port = config.port;
        std::thread::Builder::new()
            .name("fe-mcp".to_owned())
            .spawn(move || {
                fe_core::profile::set_thread_name("fe-mcp");
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("tokio runtime: {e}")));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                        Ok(listener) => listener,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("bind 127.0.0.1:{port}: {e}")));
                            return;
                        }
                    };
                    let bound = listener.local_addr().map(|a| a.port()).unwrap_or(port);
                    // Sessions get their own token: on shutdown, in-flight responses (e.g. the
                    // reply to app_quit) are drained first and sessions are cancelled last.
                    let sessions = CancellationToken::new();
                    let mut http_config = StreamableHttpServerConfig::default();
                    http_config.cancellation_token = sessions.clone();
                    let service = StreamableHttpService::new(
                        move || Ok(FeTools::new(handle.clone(), tier)),
                        Arc::new(LocalSessionManager::default()),
                        http_config,
                    );
                    let app = axum::Router::new()
                        .nest_service("/mcp", service)
                        .layer(middleware::from_fn_with_state(token, require_token));
                    let _ = ready_tx.send(Ok(bound));
                    let serve = axum::serve(listener, app)
                        .with_graceful_shutdown(cancel.clone().cancelled_owned());
                    let drain_deadline = async {
                        cancel.cancelled().await;
                        tokio::time::sleep(SHUTDOWN_DRAIN).await;
                    };
                    tokio::select! {
                        result = serve => {
                            if let Err(e) = result {
                                tracing::error!("MCP server stopped: {e}");
                            }
                        }
                        () = drain_deadline => {
                            tracing::debug!("MCP drain deadline reached; closing open streams");
                        }
                    }
                    sessions.cancel();
                });
            })
            .map_err(|e| format!("spawn MCP thread: {e}"))?
    };

    let port = ready_rx
        .recv()
        .map_err(|_| "MCP server thread exited during startup".to_owned())??;
    let url = format!("http://127.0.0.1:{port}/mcp");
    let discovery_file = config
        .discovery_file
        .clone()
        .unwrap_or_else(|| default_discovery_file(&config.project));
    let server = McpServer {
        url: url.clone(),
        discovery_file: discovery_file.clone(),
        cancel,
        thread: Some(thread),
    };
    write_discovery(
        &discovery_file,
        &serde_json::json!({
            "format": DISCOVERY_FORMAT,
            "version": DISCOVERY_VERSION,
            "pid": std::process::id(),
            "project": config.project,
            "mode": config.mode,
            "url": url,
            "token": token,
            "tier": config.tier.as_str(),
            "transport": "streamable-http",
        }),
    )?;
    Ok(server)
}
