//! Launching stdio children and opening Streamable HTTP sessions.
//!
//! Legacy standalone SSE is not offered: `mcp.json` accepts only `stdio` and `http`.

use std::{
    collections::VecDeque,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use rmcp::{
    ServiceExt,
    handler::client::ClientHandler,
    model::ClientConfig,
    service::{NotificationContext, RoleClient, RunningService},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use rustix::process::{Pid, Signal, kill_process_group};
use secrecy::{ExposeSecret, SecretString};
use tokio::{io::AsyncBufReadExt, process::Child, sync::Notify, task::JoinHandle};

use super::{
    McpError, McpErrorKind,
    config::{Endpoint, ServerSpec},
};
use crate::tools::sanitize::OutputSanitizer;

const MAX_DIAGNOSTIC_LINES: usize = 32;
const MAX_DIAGNOSTIC_BYTES: usize = 512;

/// Bounded, sanitized stderr lines. Never forwarded as events; read through the manager.
#[derive(Default)]
pub(super) struct Diagnostics(Mutex<VecDeque<String>>);
impl Diagnostics {
    fn push(&self, raw: &[u8]) {
        let cut = &raw[..raw.len().min(MAX_DIAGNOSTIC_BYTES)];
        let mut sanitizer = OutputSanitizer::default();
        let mut line = sanitizer.push(cut);
        line.push_str(&sanitizer.finish());
        if let Ok(mut lines) = self.0.lock() {
            if lines.len() >= MAX_DIAGNOSTIC_LINES {
                lines.pop_front();
            }
            lines.push_back(line);
        }
    }
    pub(super) fn lines(&self) -> Vec<String> {
        self.0
            .lock()
            .map(|lines| lines.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// Client side of the protocol: negotiates with the SDK and records list-change signals.
pub(super) struct Handler {
    config: ClientConfig,
    pub changed: Arc<Notify>,
}
impl ClientHandler for Handler {
    fn get_info(&self) -> ClientConfig {
        self.config.clone()
    }
    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        // Coalesced: one stored permit however many notifications arrive.
        self.changed.notify_one();
    }
}

/// A child process this harness started, in its own process group.
pub(super) struct OwnedChild {
    child: Child,
    pid: Option<Pid>,
    stderr_task: Option<JoinHandle<()>>,
}
impl OwnedChild {
    /// Wait up to `grace` for a voluntary exit, then TERM and finally KILL the group.
    /// Returns whether the child was confirmed reaped.
    pub(super) async fn stop(&mut self, grace: Duration) -> bool {
        let mut reaped = tokio::time::timeout(grace, self.child.wait()).await.is_ok();
        if !reaped {
            self.signal(Signal::TERM);
            reaped = tokio::time::timeout(grace, self.child.wait()).await.is_ok();
        }
        if !reaped {
            self.signal(Signal::KILL);
            reaped = tokio::time::timeout(grace, self.child.wait()).await.is_ok();
        }
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
        reaped
    }
    /// Signal the group only while the leader is unreaped: its zombie still holds the group
    /// ID, so a recycled PID can never be hit.
    fn signal(&self, signal: Signal) {
        if self.child.id().is_none() {
            return;
        }
        if let Some(pid) = self.pid {
            let _ = kill_process_group(pid, signal);
        }
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        // `kill_on_drop` kills the leader; the group covers its descendants.
        self.signal(Signal::KILL);
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

pub(super) struct Launched {
    pub service: RunningService<RoleClient, Handler>,
    pub changed: Arc<Notify>,
    pub child: Option<OwnedChild>,
}

fn client_config() -> ClientConfig {
    rig_rmcp::client_config("turbo-rig", env!("CARGO_PKG_VERSION"))
}

fn classify(error: &rmcp::service::ClientInitializeError, http: bool) -> McpError {
    if error.is_authorization_required() {
        McpError::new(
            McpErrorKind::Authentication,
            "server requires authentication",
        )
    } else if matches!(error, rmcp::service::ClientInitializeError::Cancelled) {
        McpError::new(McpErrorKind::Cancelled, "connection was cancelled")
    } else if matches!(
        error,
        rmcp::service::ClientInitializeError::TransportError { .. }
            | rmcp::service::ClientInitializeError::ConnectionClosed(_)
    ) {
        McpError::new(
            McpErrorKind::Transport,
            if http {
                "could not reach the server"
            } else {
                "the server process closed the connection"
            },
        )
    } else {
        McpError::new(McpErrorKind::Handshake, "protocol handshake failed")
    }
}

/// Start the transport and run the protocol handshake. `deadline` bounds the whole attempt.
pub(super) async fn launch(
    spec: &ServerSpec,
    token: Option<SecretString>,
    deadline: Duration,
    cancel: &tokio_util::sync::CancellationToken,
    diagnostics: Arc<Diagnostics>,
) -> Result<Launched, McpError> {
    let changed = Arc::new(Notify::new());
    let handler = Handler {
        config: client_config(),
        changed: changed.clone(),
    };
    match &spec.endpoint {
        Endpoint::Stdio { command, args } => {
            let mut cmd = tokio::process::Command::new(command);
            cmd.args(args)
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .process_group(0);
            // The child gets a minimal environment, not the harness's secrets.
            for key in ["PATH", "HOME", "LANG", "TMPDIR", "SYSTEMROOT"] {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
            if let (Some(name), Some(token)) = (&spec.credential, &token) {
                cmd.env(name, token.expose_secret());
            }
            let mut child = cmd.spawn().map_err(|_| {
                McpError::new(
                    McpErrorKind::Launch,
                    "the server process could not be started",
                )
            })?;
            let (Some(stdin), Some(stdout), Some(stderr)) =
                (child.stdin.take(), child.stdout.take(), child.stderr.take())
            else {
                return Err(McpError::new(McpErrorKind::Launch, "no process pipes"));
            };
            let pid = child.id().and_then(|id| Pid::from_raw(id.try_into().ok()?));
            let sink = diagnostics.clone();
            let stderr_task = tokio::spawn(async move {
                // Keep at most one line's worth of bytes; the rest of a long line is dropped
                // as it is read, so memory stays bounded whatever the child writes.
                let mut reader = tokio::io::BufReader::new(stderr);
                let mut line: Vec<u8> = Vec::new();
                while let Ok(chunk) = reader.fill_buf().await {
                    if chunk.is_empty() {
                        break;
                    }
                    let (used, ended) = match chunk.iter().position(|b| *b == b'\n') {
                        Some(at) => (at + 1, true),
                        None => (chunk.len(), false),
                    };
                    let room = MAX_DIAGNOSTIC_BYTES.saturating_sub(line.len());
                    line.extend_from_slice(&chunk[..room.min(used - usize::from(ended))]);
                    reader.consume(used);
                    if ended {
                        sink.push(&line);
                        line.clear();
                    }
                }
                if !line.is_empty() {
                    sink.push(&line);
                }
            });
            let mut owned = OwnedChild {
                child,
                pid,
                stderr_task: Some(stderr_task),
            };
            match serve(handler, (stdout, stdin), deadline, cancel, false).await {
                Ok(service) => Ok(Launched {
                    service,
                    changed,
                    child: Some(owned),
                }),
                Err(error) => {
                    owned.stop(Duration::from_millis(200)).await;
                    Err(error)
                }
            }
        }
        Endpoint::Http { url } => {
            let mut config = StreamableHttpClientTransportConfig::with_uri(url.as_str());
            config.auth_header = token.map(|t| t.expose_secret().to_owned());
            // A recovered session would resend POSTs; a possibly executed call is never replayed.
            config.reinit_on_expired_session = false;
            let transport = StreamableHttpClientTransport::from_config(config);
            let service = serve(handler, transport, deadline, cancel, true).await?;
            Ok(Launched {
                service,
                changed,
                child: None,
            })
        }
    }
}

async fn serve<T, E, A>(
    handler: Handler,
    transport: T,
    deadline: Duration,
    cancel: &tokio_util::sync::CancellationToken,
    http: bool,
) -> Result<RunningService<RoleClient, Handler>, McpError>
where
    T: rmcp::transport::IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    tokio::select! { biased;
        () = cancel.cancelled() => {
            Err(McpError::new(McpErrorKind::Cancelled, "connection was cancelled"))
        }
        result = tokio::time::timeout(deadline, handler.serve(transport)) => match result {
            Err(_) => Err(McpError::new(McpErrorKind::Timeout, "the server did not answer in time")),
            Ok(Err(error)) => Err(classify(&error, http)),
            Ok(Ok(service)) => Ok(service),
        },
    }
}
