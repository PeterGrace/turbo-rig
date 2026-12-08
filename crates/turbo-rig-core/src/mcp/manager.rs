//! Connection lifecycle and guarded tool registration.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use rig_rmcp::McpConnection;
use rmcp::{
    model::{
        CallToolRequest, CallToolRequestParams, ClientRequest, PaginatedRequestParams, ServerResult,
    },
    service::{PeerRequestOptions, RequestHandle, RoleClient, ServerSink, ServiceError},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::{sync::Notify, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use super::{
    CredentialSource, EnvCredentials, GuardedToolRegistration, McpError, McpErrorKind, McpState,
    ServerStatus,
    config::{AuthMode, ServerSpec},
    model_name, results,
    transport::{self, Diagnostics, OwnedChild},
};
use crate::{
    AppError, AppFuture, Events, Fingerprint, Limits, RuntimeEvent, ServerId,
    approval::{GuardedExecutor, SourceKind, ToolIdentity, ToolOutcome, ToolProposal},
    config::ConfigSnapshot,
};

/// Most servers one manager accepts.
const MAX_SERVERS: usize = 64;
/// Bounds on one listing: pages, tools, and one tool's schema.
const MAX_PAGES: usize = 64;
const MAX_TOOLS: usize = 512;
const MAX_SCHEMA_BYTES: usize = 128 * 1024;
const MAX_DESCRIPTION_BYTES: usize = 2048;

/// A configured server and its current status, for listings and dialogs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerEntry {
    /// Configured name.
    pub id: ServerId,
    /// `"stdio"` or `"http"` (`"invalid"` when the entry could not be parsed).
    pub transport: &'static str,
    /// Current status.
    pub status: ServerStatus,
}

struct Connection {
    generation: u64,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

struct Live {
    status: ServerStatus,
    /// Cancels a connect still in progress.
    connecting: Option<CancellationToken>,
    connection: Option<Connection>,
    tools: Vec<GuardedToolRegistration>,
    diagnostics: Option<Arc<Diagnostics>>,
}

struct Inner {
    events: Events,
    limits: Limits,
    credentials: Arc<dyn CredentialSource>,
    specs: BTreeMap<ServerId, Result<ServerSpec, McpError>>,
    /// Serializes connect/disconnect of one server.
    locks: BTreeMap<ServerId, Arc<tokio::sync::Mutex<()>>>,
    /// Serializes status announcements of one server, so each reads the state it sends.
    announcers: BTreeMap<ServerId, Arc<tokio::sync::Mutex<()>>>,
    executor: Mutex<Option<GuardedExecutor>>,
    live: Mutex<BTreeMap<ServerId, Live>>,
    shutdown: CancellationToken,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Connection tasks hold only a weak reference; stop them and their children.
        self.shutdown.cancel();
    }
}

/// Owns the configured MCP connections. Cloning shares the same connections.
#[derive(Clone)]
pub struct McpManager {
    inner: Arc<Inner>,
}

fn status(state: McpState, generation: u64) -> ServerStatus {
    ServerStatus {
        state,
        generation,
        error: None,
        tools: 0,
        rejected_tools: 0,
    }
}

impl McpManager {
    /// Build a manager for the servers in `config`. Nothing is started: invalid entries
    /// are reported as failed servers rather than stopping the others.
    ///
    /// # Errors
    /// Fails when the limits are invalid or more than 64 servers are configured.
    pub fn new(config: &ConfigSnapshot, events: Events) -> Result<Self, AppError> {
        Self::with_credentials(config, events, Arc::new(EnvCredentials))
    }

    /// As [`Self::new`], with an explicit credential source (the OAuth seam).
    ///
    /// # Errors
    /// Same as [`Self::new`].
    pub fn with_credentials(
        config: &ConfigSnapshot,
        events: Events,
        credentials: Arc<dyn CredentialSource>,
    ) -> Result<Self, AppError> {
        let limits = config.settings.limits.clone().validated()?;
        if config.settings.servers.len() > MAX_SERVERS {
            return Err(AppError::InvalidConfig("too many mcp servers"));
        }
        let mut specs = BTreeMap::new();
        let mut live = BTreeMap::new();
        let mut locks = BTreeMap::new();
        let mut announcers = BTreeMap::new();
        for (id, server) in &config.settings.servers {
            let spec = ServerSpec::parse(id, server);
            let mut state = status(McpState::Disconnected, 0);
            match &spec {
                Ok(spec) if !spec.enabled => state.state = McpState::Disabled,
                Ok(_) => {}
                Err(error) => {
                    state.state = McpState::Failed;
                    state.error = Some(*error);
                }
            }
            live.insert(
                id.clone(),
                Live {
                    status: state,
                    connecting: None,
                    connection: None,
                    tools: Vec::new(),
                    diagnostics: None,
                },
            );
            locks.insert(id.clone(), Arc::new(tokio::sync::Mutex::new(())));
            announcers.insert(id.clone(), Arc::new(tokio::sync::Mutex::new(())));
            specs.insert(id.clone(), spec);
        }
        let manager = Self {
            inner: Arc::new(Inner {
                events,
                limits,
                credentials,
                specs,
                locks,
                announcers,
                executor: Mutex::new(None),
                live: Mutex::new(live),
                shutdown: CancellationToken::new(),
            }),
        };
        // Invalid entries are visible at once (best effort; status() is authoritative).
        for entry in manager.servers() {
            if entry.status.state == McpState::Failed {
                let _ = manager.inner.events.try_send(RuntimeEvent::McpStatus {
                    server: entry.id,
                    status: entry.status,
                });
            }
        }
        Ok(manager)
    }

    /// Attach the executor that owns every tool this manager can reach. Must be the same
    /// executor the runtime dispatches through; tools register only here.
    ///
    /// # Errors
    /// Fails when the manager state is unavailable.
    pub fn bind(&self, executor: GuardedExecutor) -> Result<(), AppError> {
        *self
            .inner
            .executor
            .lock()
            .map_err(|_| AppError::ApprovalUnavailable)? = Some(executor);
        Ok(())
    }

    /// Configured servers and their status.
    pub fn servers(&self) -> Vec<ServerEntry> {
        let live = self.inner.live.lock();
        let Ok(live) = live else { return Vec::new() };
        self.inner
            .specs
            .iter()
            .filter_map(|(id, spec)| {
                Some(ServerEntry {
                    id: id.clone(),
                    transport: match spec {
                        Ok(spec) => match spec.endpoint {
                            super::config::Endpoint::Stdio { .. } => "stdio",
                            super::config::Endpoint::Http { .. } => "http",
                        },
                        Err(_) => "invalid",
                    },
                    status: live.get(id)?.status,
                })
            })
            .collect()
    }

    /// Status of one server.
    pub fn status(&self, server: &ServerId) -> Option<ServerStatus> {
        self.inner.live.lock().ok()?.get(server).map(|l| l.status)
    }

    /// Currently registered tools, ordered by model name. These descriptors name tools that
    /// exist only as guarded registrations.
    pub fn tools(&self) -> Vec<GuardedToolRegistration> {
        let Ok(live) = self.inner.live.lock() else {
            return Vec::new();
        };
        let mut tools: Vec<_> = live.values().flat_map(|l| l.tools.clone()).collect();
        tools.sort_by(|a, b| a.model_name.cmp(&b.model_name));
        tools
    }

    /// Resolve a model-facing name to its registration.
    pub fn resolve(&self, model_name: &str) -> Option<GuardedToolRegistration> {
        self.tools()
            .into_iter()
            .find(|t| t.model_name == model_name)
    }

    /// Bounded, sanitized stderr lines of the server's current or last process.
    pub fn diagnostics(&self, server: &ServerId) -> Vec<String> {
        self.inner
            .live
            .lock()
            .ok()
            .and_then(|l| l.get(server)?.diagnostics.clone())
            .map(|d| d.lines())
            .unwrap_or_default()
    }

    /// Connect one enabled server and register its tools. Idempotent while connected.
    /// `cancel` aborts the attempt; so does [`Self::disconnect`].
    pub fn connect(&self, server: &ServerId, cancel: CancellationToken) -> AppFuture<'_, ()> {
        let server = server.clone();
        Box::pin(async move { connect(&self.inner, &server, cancel).await })
    }

    /// Disconnect one server: its tools are unregistered first (waking pending calls, which
    /// become uncertain if already dispatched), then the connection and any owned child stop.
    pub fn disconnect(&self, server: &ServerId) -> AppFuture<'_, ()> {
        let server = server.clone();
        Box::pin(async move { disconnect(&self.inner, &server).await })
    }

    /// Configured servers that are valid and enabled.
    pub fn enabled(&self) -> Vec<ServerId> {
        self.inner
            .specs
            .iter()
            .filter(|(_, spec)| spec.as_ref().is_ok_and(|s| s.enabled))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Connect every enabled server concurrently; returns how many failed.
    pub async fn connect_enabled(&self, cancel: &CancellationToken) -> usize {
        let enabled = self.enabled();
        let futures = enabled
            .iter()
            .map(|id| self.connect(id, cancel.child_token()));
        futures::future::join_all(futures)
            .await
            .into_iter()
            .filter(Result::is_err)
            .count()
    }

    /// Disconnect every server, then reconnect the enabled ones.
    pub async fn reload(&self, cancel: &CancellationToken) -> usize {
        self.disconnect_all().await;
        self.connect_enabled(cancel).await
    }

    /// Disconnect every server and wait (bounded) for owned children to exit.
    pub async fn disconnect_all(&self) {
        let futures = self.inner.specs.keys().map(|id| self.disconnect(id));
        let _ = futures::future::join_all(futures).await;
    }

    /// Disconnect everything and refuse later connects. Idempotent.
    pub async fn shutdown(&self) {
        self.inner.shutdown.cancel();
        self.disconnect_all().await;
    }
}

impl Inner {
    /// Deliver a status event, waiting at most one shutdown grace for queue space.
    async fn emit(&self, event: RuntimeEvent) {
        let _ = tokio::time::timeout(self.limits.shutdown_grace, self.events.send(event)).await;
    }

    fn update(&self, server: &ServerId, f: impl FnOnce(&mut Live)) -> Option<ServerStatus> {
        let mut live = self.live.lock().ok()?;
        let entry = live.get_mut(server)?;
        f(entry);
        Some(entry.status)
    }

    async fn publish(&self, server: &ServerId, f: impl FnOnce(&mut Live)) {
        if self.update(server, f).is_some() {
            self.announce(server).await;
        }
    }

    /// Send the server's current status. One announcer at a time per server, reading the
    /// state only once it may send, so a status event never follows a newer one: the last
    /// delivered event matches `status()` unless delivery was abandoned.
    async fn announce(&self, server: &ServerId) {
        let Some(lock) = self.announcers.get(server).cloned() else {
            return;
        };
        let _turn = lock.lock().await;
        let current = self
            .live
            .lock()
            .ok()
            .and_then(|live| Some(live.get(server)?.status));
        if let Some(status) = current {
            self.emit(RuntimeEvent::McpStatus {
                server: server.clone(),
                status,
            })
            .await;
        }
    }

    fn executor(&self) -> Result<GuardedExecutor, AppError> {
        self.executor
            .lock()
            .map_err(|_| AppError::ApprovalUnavailable)?
            .clone()
            .ok_or(AppError::ApprovalUnavailable)
    }

    fn unregister(&self, tools: &[GuardedToolRegistration]) {
        if let Ok(executor) = self.executor() {
            for tool in tools {
                let _ = executor.unregister(&tool.identity);
            }
        }
    }
}

fn unavailable(error: McpError) -> AppError {
    AppError::McpUnavailable(error.message())
}

async fn connect(
    inner: &Arc<Inner>,
    server: &ServerId,
    cancel: CancellationToken,
) -> Result<(), AppError> {
    let spec = match inner.specs.get(server) {
        None => return Err(AppError::InvalidConfig("unknown mcp server")),
        Some(Err(error)) => return Err(unavailable(*error)),
        Some(Ok(spec)) if !spec.enabled => {
            return Err(AppError::McpUnavailable("server is disabled"));
        }
        Some(Ok(spec)) => spec.clone(),
    };
    let executor = inner.executor()?;
    // A connect in flight is cancelled by a disconnect, which takes the lock afterwards.
    let attempt = inner.shutdown.child_token();
    let lock = inner
        .locks
        .get(server)
        .cloned()
        .ok_or(AppError::InvalidProposal)?;
    let _guard = tokio::select! { biased;
        () = cancel.cancelled() => return Err(AppError::McpUnavailable("connection was cancelled")),
        guard = lock.lock_owned() => guard,
    };
    if inner.shutdown.is_cancelled() {
        return Err(AppError::McpUnavailable("manager is shut down"));
    }
    let generation = {
        let mut live = inner
            .live
            .lock()
            .map_err(|_| AppError::ApprovalUnavailable)?;
        let entry = live.get_mut(server).ok_or(AppError::InvalidProposal)?;
        if entry.status.state == McpState::Connected {
            return Ok(());
        }
        entry.connecting = Some(attempt.clone());
        entry.status.generation + 1
    };
    inner
        .publish(server, |l| {
            l.status = status(McpState::Connecting, generation)
        })
        .await;
    // `establish` awaits only before it publishes, so dropping it on cancellation leaves
    // nothing installed; cancelling the attempt as well stops anything it was waiting on.
    let result = tokio::select! { biased;
        () = cancel.cancelled() => {
            attempt.cancel();
            Err(McpError::new(McpErrorKind::Cancelled, "connection was cancelled"))
        }
        r = establish(inner, &spec, &executor, generation, &attempt) => r,
    };
    match result {
        Ok(rejected) => {
            // Establishment finished without an await after publication, so the connection
            // is owned and running; the caller's token no longer applies. Only the
            // announcements wait for queue space, and abandoning them loses nothing. The
            // connection may already have ended, so the status sent is read when sent.
            if rejected > 0 {
                inner
                    .emit(RuntimeEvent::Error(format!(
                        "mcp {}: {} tool(s) refused (unsupported, oversized or colliding name or schema)",
                        spec.id.0, rejected
                    )))
                    .await;
            }
            inner.announce(server).await;
            Ok(())
        }
        Err(error) => {
            let state = if error.kind() == McpErrorKind::Authentication {
                McpState::AuthenticationRequired
            } else {
                McpState::Failed
            };
            inner
                .publish(server, |l| {
                    l.connecting = None;
                    l.status = ServerStatus {
                        error: Some(error),
                        ..status(state, generation)
                    };
                })
                .await;
            Err(unavailable(error))
        }
    }
}

/// Handshake, list, register and start the connection task. Every await is before the
/// connection is published; publication and release of the task are synchronous. Returns
/// how many tools were refused.
async fn establish(
    inner: &Arc<Inner>,
    spec: &ServerSpec,
    executor: &GuardedExecutor,
    generation: u64,
    attempt: &CancellationToken,
) -> Result<usize, McpError> {
    let deadline = inner.limits.mcp_request;
    let (token, oauth) = match spec.auth {
        AuthMode::None => (None, None),
        AuthMode::Bearer => {
            let token = inner
                .credentials
                .bearer(&spec.id, spec.credential.as_deref());
            if token.is_none() {
                return Err(McpError::new(
                    McpErrorKind::Authentication,
                    "credentials are not available",
                ));
            }
            (token, None)
        }
        AuthMode::OAuth => {
            let signed_out = || McpError::new(McpErrorKind::Authentication, "sign-in is required");
            let tokens = inner.credentials.oauth(&spec.id).ok_or_else(signed_out)?;
            // Refreshing may reach the issuer, so it is bounded and cancellable like a connect.
            let current = tokio::select! { biased;
                () = attempt.cancelled() => {
                    return Err(McpError::new(McpErrorKind::Cancelled, "connection was cancelled"));
                }
                r = tokio::time::timeout(deadline, tokens.access_token()) => r,
            };
            match current {
                Err(_) => {
                    return Err(McpError::new(
                        McpErrorKind::Timeout,
                        "the saved sign-in could not be checked in time",
                    ));
                }
                Ok(Err(error)) => return Err(error),
                Ok(Ok(None)) => return Err(signed_out()),
                Ok(Ok(Some(_))) => {}
            }
            (None, Some(tokens))
        }
    };
    // Installed before launching so a failed start still shows what the child said.
    let diagnostics = Arc::new(Diagnostics::default());
    inner.update(&spec.id, |l| l.diagnostics = Some(diagnostics.clone()));
    let mut launched = transport::launch(
        spec,
        token,
        oauth,
        deadline,
        attempt,
        diagnostics,
        inner.limits.shutdown_grace,
    )
    .await?;
    let connection = McpConnection::new(launched.service);
    let peer = connection.peer().clone();
    let listed = tokio::select! { biased;
        () = attempt.cancelled() => Err(McpError::new(McpErrorKind::Cancelled, "connection was cancelled")),
        r = list_all(&peer, tokio::time::Instant::now() + deadline) => r,
    };
    let tools = match listed {
        Ok(tools) => tools,
        Err(error) => {
            connection.close().await;
            if let Some(child) = launched.child.as_mut() {
                child.stop(inner.limits.shutdown_grace).await;
            }
            return Err(error);
        }
    };
    let (registered, rejected) =
        register_all(inner, executor, spec, generation, &peer, &tools, &[]);
    if attempt.is_cancelled() {
        inner.unregister(&registered);
        connection.close().await;
        if let Some(child) = launched.child.as_mut() {
            child.stop(inner.limits.shutdown_grace).await;
        }
        return Err(McpError::new(
            McpErrorKind::Cancelled,
            "connection was cancelled",
        ));
    }
    let cancel = CancellationToken::new();
    // The task waits for `go` so it cannot finish the connection before its ownership is
    // recorded; recording it has no await point after the spawn, so cancelling the attempt
    // cannot strand a spawned task or its registrations.
    let (go, started) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(run_connection(
        Arc::downgrade(inner),
        spec.clone(),
        generation,
        connection,
        launched.changed,
        launched.child,
        cancel.clone(),
        attempt.clone(),
        started,
    ));
    let count = registered.len();
    inner.update(&spec.id, |l| {
        l.connecting = None;
        l.tools = registered;
        l.connection = Some(Connection {
            generation,
            cancel,
            task,
        });
        l.status = ServerStatus {
            tools: count,
            rejected_tools: rejected,
            ..status(McpState::Connected, generation)
        };
    });
    // Released with no await since the ownership was recorded.
    let _ = go.send(());
    Ok(rejected)
}

async fn disconnect(inner: &Arc<Inner>, server: &ServerId) -> Result<(), AppError> {
    if !inner.specs.contains_key(server) {
        return Err(AppError::InvalidConfig("unknown mcp server"));
    }
    // Abort a connect in flight, then wait for it to release the lock.
    let _ = inner.update(server, |l| {
        if let Some(token) = &l.connecting {
            token.cancel();
        }
    });
    let lock = inner
        .locks
        .get(server)
        .cloned()
        .ok_or(AppError::InvalidProposal)?;
    let _guard = lock.lock().await;
    let connection = inner
        .live
        .lock()
        .map_err(|_| AppError::ApprovalUnavailable)?
        .get_mut(server)
        .and_then(|l| l.connection.take());
    let Some(connection) = connection else {
        // Nothing connected: leave a failure visible, but clear a half-open state.
        inner
            .publish(server, |l| {
                if matches!(l.status.state, McpState::Connecting | McpState::Connected) {
                    l.status = status(McpState::Disconnected, l.status.generation);
                }
            })
            .await;
        return Ok(());
    };
    connection.cancel.cancel();
    let grace = inner.limits.shutdown_grace;
    let mut task = connection.task;
    if tokio::time::timeout(grace.saturating_mul(4), &mut task)
        .await
        .is_err()
    {
        // Dropping the task drops its owned child, which kills it.
        task.abort();
        let _ = task.await;
        finish(inner, server, connection.generation, None).await;
    }
    Ok(())
}

/// Record the end of a connection (unless a newer one replaced it) and unregister its tools.
async fn finish(inner: &Inner, server: &ServerId, generation: u64, lost: Option<McpError>) {
    let tools = inner
        .live
        .lock()
        .ok()
        .and_then(|mut live| {
            let entry = live.get_mut(server)?;
            (entry.status.generation == generation).then(|| std::mem::take(&mut entry.tools))
        })
        .unwrap_or_default();
    inner.unregister(&tools);
    inner
        .publish(server, |l| {
            if l.status.generation != generation {
                return;
            }
            l.connection = None;
            l.tools.clear();
            l.status = match lost {
                None => status(McpState::Disconnected, generation),
                Some(error) => ServerStatus {
                    error: Some(error),
                    ..status(McpState::Failed, generation)
                },
            };
        })
        .await;
}

#[allow(clippy::too_many_arguments)]
async fn run_connection(
    weak: Weak<Inner>,
    spec: ServerSpec,
    generation: u64,
    connection: McpConnection,
    changed: Arc<Notify>,
    mut child: Option<OwnedChild>,
    cancel: CancellationToken,
    stop: CancellationToken,
    started: tokio::sync::oneshot::Receiver<()>,
) {
    let _ = started.await;
    let mut lost = None;
    loop {
        tokio::select! { biased;
            () = cancel.cancelled() => break,
            () = stop.cancelled() => break,
            () = connection.closed() => {
                lost = Some(McpError::new(McpErrorKind::ConnectionLost, "the server ended the connection"));
                break;
            }
            () = changed.notified() => {
                let Some(inner) = weak.upgrade() else { break };
                let step = tokio::select! { biased;
                    () = cancel.cancelled() => break,
                    () = stop.cancelled() => break,
                    () = connection.closed() => {
                        lost = Some(McpError::new(McpErrorKind::ConnectionLost, "the server ended the connection"));
                        break;
                    }
                    r = reconcile(&inner, &spec, generation, connection.peer()) => r,
                };
                if let Err(error) = step {
                    lost = Some(error);
                    break;
                }
            }
        }
    }
    let Some(inner) = weak.upgrade() else {
        // The manager is gone: closing the connection and the child's drop clean up.
        connection.close().await;
        return;
    };
    // Unregister first so pending calls wake before the transport closes.
    let tools = inner
        .live
        .lock()
        .ok()
        .and_then(|mut live| {
            let entry = live.get_mut(&spec.id)?;
            (entry.status.generation == generation).then(|| std::mem::take(&mut entry.tools))
        })
        .unwrap_or_default();
    inner.unregister(&tools);
    connection.close().await;
    if let Some(child) = child.as_mut() {
        child.stop(inner.limits.shutdown_grace).await;
    }
    finish(&inner, &spec.id, generation, lost).await;
}

/// Re-list after a list-changed notification and reconcile registrations: new or changed
/// tools register again (which invalidates their pending calls); removed ones unregister;
/// unchanged ones are left alone. A malformed listing fails closed.
async fn reconcile(
    inner: &Arc<Inner>,
    spec: &ServerSpec,
    generation: u64,
    peer: &ServerSink,
) -> Result<(), McpError> {
    let deadline = tokio::time::Instant::now() + inner.limits.mcp_request;
    let tools = match list_all(peer, deadline).await {
        Ok(tools) => tools,
        Err(error) => {
            let old = inner
                .live
                .lock()
                .ok()
                .and_then(|mut live| Some(std::mem::take(&mut live.get_mut(&spec.id)?.tools)))
                .unwrap_or_default();
            inner.unregister(&old);
            return Err(error);
        }
    };
    let executor = inner
        .executor()
        .map_err(|_| McpError::new(McpErrorKind::ConnectionLost, "tool registry unavailable"))?;
    let previous = inner
        .live
        .lock()
        .ok()
        .and_then(|live| Some(live.get(&spec.id)?.tools.clone()))
        .unwrap_or_default();
    let (registered, rejected) =
        register_all(inner, &executor, spec, generation, peer, &tools, &previous);
    let now: BTreeSet<&str> = registered
        .iter()
        .map(|t| t.identity.name.as_str())
        .collect();
    let removed: Vec<_> = previous
        .iter()
        .filter(|t| !now.contains(t.identity.name.as_str()))
        .cloned()
        .collect();
    inner.unregister(&removed);
    let count = registered.len();
    inner
        .publish(&spec.id, |l| {
            if l.status.generation != generation || l.status.state != McpState::Connected {
                return;
            }
            l.tools = registered;
            l.status.tools = count;
            l.status.rejected_tools = rejected;
        })
        .await;
    Ok(())
}

fn clean_bounded(text: &str, max: usize) -> String {
    let mut out = results::clean(text);
    results::cut(&mut out, max);
    out
}

fn digest(parts: &[&str]) -> Fingerprint {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    Fingerprint(format!("{:x}", hash.finalize()))
}

/// Register every acceptable tool; unchanged ones (same schema fingerprint as `previous`)
/// are kept without re-registering. Returns the registrations and how many were refused.
fn register_all(
    inner: &Inner,
    executor: &GuardedExecutor,
    spec: &ServerSpec,
    generation: u64,
    peer: &ServerSink,
    tools: &[rmcp::model::Tool],
    previous: &[GuardedToolRegistration],
) -> (Vec<GuardedToolRegistration>, usize) {
    let taken: BTreeSet<String> = inner
        .live
        .lock()
        .map(|live| {
            live.iter()
                .filter(|(id, _)| **id != spec.id)
                .flat_map(|(_, l)| l.tools.iter().map(|t| t.model_name.clone()))
                .collect()
        })
        .unwrap_or_default();
    let mut registered = Vec::new();
    let mut rejected = 0;
    for tool in tools {
        let name = tool.name.to_string();
        let schema = Value::Object((*tool.input_schema).clone());
        let schema_text = serde_json::to_string(&schema).unwrap_or_default();
        let model = model_name(&spec.id, &name);
        let ok = model.as_ref().is_some_and(|m| !taken.contains(m))
            && schema_text.len() <= MAX_SCHEMA_BYTES;
        let (Some(model), true) = (model, ok) else {
            rejected += 1;
            continue;
        };
        let description = clean_bounded(
            tool.description.as_deref().unwrap_or(""),
            MAX_DESCRIPTION_BYTES,
        );
        let output = tool
            .output_schema
            .as_ref()
            .and_then(|s| serde_json::to_string(s).ok())
            .unwrap_or_default();
        let identity = ToolIdentity {
            source_kind: SourceKind::Mcp,
            source_id: spec.id.0.clone(),
            name: name.clone(),
            source_fingerprint: spec.fingerprint.clone(),
            schema_fingerprint: digest(&[
                "turbo-rig mcp tool v1",
                &name,
                tool.description.as_deref().unwrap_or(""),
                &schema_text,
                &output,
            ]),
        };
        let registration = GuardedToolRegistration {
            server: spec.id.clone(),
            generation,
            model_name: model,
            description,
            input_schema: schema,
            identity,
        };
        let unchanged = previous
            .iter()
            .find(|p| p.identity == registration.identity)
            .is_some_and(|p| p.generation == generation);
        if !unchanged {
            let backend = Backend {
                peer: peer.clone(),
                tool: name,
                max_output: inner.limits.tool_output_bytes,
                grace: inner.limits.shutdown_grace,
            };
            let registered_ok = executor
                .register(
                    registration.identity.clone(),
                    |p: &ToolProposal| {
                        if p.arguments.is_object() || p.arguments.is_null() {
                            Ok(())
                        } else {
                            Err(AppError::InvalidProposal)
                        }
                    },
                    move |proposal, cancel| backend.call(proposal, cancel),
                )
                .is_ok();
            if !registered_ok {
                rejected += 1;
                continue;
            }
        }
        registered.push(registration);
    }
    (registered, rejected)
}

/// Owned state of one tool's backend closure.
#[derive(Clone)]
struct Backend {
    peer: ServerSink,
    tool: String,
    max_output: usize,
    grace: Duration,
}

/// Cancels the remote request if the call future is dropped before a response arrived.
struct InFlight {
    handle: Option<RequestHandle<RoleClient>>,
    grace: Duration,
}
impl Drop for InFlight {
    fn drop(&mut self) {
        if let (Some(handle), Ok(runtime)) =
            (self.handle.take(), tokio::runtime::Handle::try_current())
        {
            let grace = self.grace;
            runtime.spawn(async move {
                let _ = tokio::time::timeout(grace, handle.cancel(Some("client cancelled".into())))
                    .await;
            });
        }
    }
}

impl Backend {
    /// One dispatch. Never retried: a request that was sent and not answered is `Uncertain`.
    fn call(
        &self,
        proposal: ToolProposal,
        cancel: CancellationToken,
    ) -> AppFuture<'static, ToolOutcome> {
        let me = self.clone();
        Box::pin(async move {
            let mut params = CallToolRequestParams::new(me.tool.clone());
            params.arguments = match proposal.arguments {
                Value::Object(map) => Some(map),
                _ => None,
            };
            let request = ClientRequest::CallToolRequest(CallToolRequest::new(params));
            if cancel.is_cancelled() {
                return Ok(ToolOutcome::Cancelled);
            }
            let Ok(handle) = me
                .peer
                .send_cancellable_request(request, PeerRequestOptions::no_options())
                .await
            else {
                // The request was not accepted by the transport.
                return Ok(ToolOutcome::Error);
            };
            let mut flight = InFlight {
                handle: Some(handle),
                grace: me.grace,
            };
            let Some(handle) = flight.handle.as_mut() else {
                return Ok(ToolOutcome::Uncertain);
            };
            let response = tokio::select! { biased;
                () = cancel.cancelled() => return Ok(ToolOutcome::Uncertain),
                response = &mut handle.rx => response,
            };
            flight.handle = None;
            Ok(match response {
                Ok(Ok(ServerResult::CallToolResult(result))) => {
                    results::outcome(&result, me.max_output)
                }
                // A JSON-RPC error answer is definitive: the server declined the call.
                Ok(Err(ServiceError::McpError(_))) => ToolOutcome::Error,
                // A transport failure, timeout, or an unsupported answer (task, input
                // request) after the request was sent: it may have run.
                Ok(Ok(_) | Err(_)) | Err(_) => ToolOutcome::Uncertain,
            })
        })
    }
}

/// Every tool, page by page, with bounds on pages, tools and time. A repeated cursor,
/// duplicate names, or an oversized listing is an error, never a hang or an ambiguous list.
async fn list_all(
    peer: &ServerSink,
    deadline: tokio::time::Instant,
) -> Result<Vec<rmcp::model::Tool>, McpError> {
    let listing = |why: &'static str| McpError::new(McpErrorKind::Listing, why);
    if !peer
        .peer_info()
        .is_some_and(|info| info.capabilities.tools.is_some())
    {
        return Ok(Vec::new());
    }
    let mut tools: Vec<rmcp::model::Tool> = Vec::new();
    let mut names = BTreeSet::new();
    let mut cursors = BTreeSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut params = PaginatedRequestParams::default();
        params.cursor = cursor.clone();
        let page = match tokio::time::timeout_at(deadline, peer.list_tools(Some(params))).await {
            Err(_) => {
                return Err(McpError::new(
                    McpErrorKind::Timeout,
                    "tool listing timed out",
                ));
            }
            Ok(Err(_)) => return Err(listing("tool listing failed")),
            Ok(Ok(page)) => page,
        };
        for tool in page.tools {
            if !names.insert(tool.name.to_string()) {
                return Err(listing("server listed conflicting tool names"));
            }
            tools.push(tool);
        }
        if tools.len() > MAX_TOOLS {
            return Err(listing("server listed too many tools"));
        }
        match page.next_cursor {
            None => return Ok(tools),
            Some(next) => {
                if !cursors.insert(next.clone()) {
                    return Err(listing("server repeated a pagination cursor"));
                }
                cursor = Some(next);
            }
        }
    }
    Err(listing("server listed too many pages"))
}
