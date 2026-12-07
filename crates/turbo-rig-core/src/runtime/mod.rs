//! Headless streamed coding loop: command actor, normalized history, and cancellation.
//!
//! One actor task owns history, the selected model and the approval gate. A turn runs as a
//! separate task so commands (cancel, approvals, queued submissions) are never blocked by a
//! model stream or a running tool. All events leave through one ordered pipeline.

mod agent;
mod history;
mod mcp_lanes;
mod persist;
mod turn;

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use rig_core::{driver::DynModel, operation::Completion};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

pub use history::{History, Record};

use self::{
    agent::{Host, ToolCtx},
    history::FinishedMap,
    mcp_lanes::McpLanes,
    turn::TurnReport,
};
use crate::sessions::{ResumeFailure, SessionStore};
use crate::{
    AppError, AppFuture, CallId, ModelSelection, ProviderName, RuntimeCommand, RuntimeEvent,
    SettingsAction, SettingsError, TurnId, TurnOutcome,
    approval::{Decision, ToolProposal},
    config::{CliOverrides, ConfigLoader, ConfigPaths, ConfigSnapshot, ConfigStore, EnvOverrides},
    providers::{InventoryOrigin, InventoryStatus, ModelInventory, ProviderRegistry},
};
use crate::{ServerId, SessionId};

/// Bounded sender for runtime events. Control events are lossless; text and tool output
/// updates are best-effort and always have an authoritative terminal event.
pub type Events = mpsc::Sender<RuntimeEvent>;

/// Resolves a model selection to a Rig completion model.
pub trait ModelSource: Send + Sync + 'static {
    /// Route the selection or fail without disclosing provider detail.
    ///
    /// # Errors
    /// Returns an error when the provider or model is unavailable.
    fn model(&self, selection: &ModelSelection) -> Result<DynModel<Completion>, AppError>;

    /// Query one configured provider's models. A source without listing support reports the
    /// provider as unavailable; the picker then shows only the manually configured models.
    fn list<'a>(
        &'a self,
        _provider: &'a ProviderName,
        _cancel: CancellationToken,
    ) -> AppFuture<'a, ModelInventory> {
        Box::pin(async { Err(AppError::ProviderUnavailable) })
    }
}
impl ModelSource for ProviderRegistry {
    fn model(&self, selection: &ModelSelection) -> Result<DynModel<Completion>, AppError> {
        ProviderRegistry::model(self, selection)
    }
    fn list<'a>(
        &'a self,
        provider: &'a ProviderName,
        cancel: CancellationToken,
    ) -> AppFuture<'a, ModelInventory> {
        ProviderRegistry::list(self, provider, cancel)
    }
}

/// Builds the model source for a loaded configuration (start and every reload).
pub type ModelFactory =
    Arc<dyn Fn(&ConfigSnapshot) -> Result<Arc<dyn ModelSource>, AppError> + Send + Sync>;

/// Everything needed to (re)load settings and bind the approval gate to them.
///
/// The plan's `Runtime::start(config: ConfigSnapshot, ..)` could not construct an
/// `ApprovalBroker`, which needs the original paths and overrides.
#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// Project and global settings locations.
    pub paths: ConfigPaths,
    /// Environment overrides used for every load.
    pub env: EnvOverrides,
    /// Command-line overrides used for every load.
    pub cli: CliOverrides,
    /// The already loaded and inspected snapshot to start from.
    pub snapshot: ConfigSnapshot,
}

/// Observer called once when a lossless event has to wait for queue space: a turn's send
/// (called after it is queued for space) or an actor event at the head of its outbox. A
/// test seam: it lets tests act at the exact moment of backpressure instead of sleeping.
#[derive(Clone)]
pub struct BackpressureProbe(pub Arc<dyn Fn(&RuntimeEvent) + Send + Sync>);
impl std::fmt::Debug for BackpressureProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BackpressureProbe")
    }
}

/// Tunables that are not user settings.
#[derive(Clone, Debug)]
pub struct RuntimeOptions {
    /// Bounds a human approval wait and approval event backpressure.
    pub approval_deadline: Duration,
    /// Optional backpressure observer (tests).
    pub on_backpressure: Option<BackpressureProbe>,
    /// Connect every enabled MCP server at start and after each reload or new session.
    /// Servers in untrusted project files are not in the effective settings, so never start.
    pub auto_connect_mcp: bool,
    /// OAuth sign-in for MCP servers configured with `auth = "oauth"`. Without it such
    /// servers stay unauthenticated.
    pub oauth: Option<crate::auth::OAuthService>,
    /// Where sessions are saved after each turn. Without it nothing is saved or resumable.
    pub sessions: Option<SessionStore>,
}
impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            approval_deadline: Duration::from_secs(600),
            on_backpressure: None,
            auto_connect_mcp: true,
            oauth: None,
            sessions: None,
        }
    }
}

/// Ordered event pipeline shared by the actor, turns and the approval gate.
#[derive(Clone)]
pub(crate) struct Hub {
    tx: mpsc::Sender<RuntimeEvent>,
    stop: CancellationToken,
    probe: Option<BackpressureProbe>,
}
impl Hub {
    /// Lossless within a running runtime; abandoned only when the runtime is shut down.
    pub(crate) async fn control(&self, event: RuntimeEvent) {
        let event = match self.tx.try_send(event) {
            Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => return,
            Err(mpsc::error::TrySendError::Full(event)) => event,
        };
        let seen = self.probe.as_ref().map(|_| event.clone());
        let send = self.tx.send(event);
        tokio::pin!(send);
        if let (Some(probe), Some(seen)) = (&self.probe, seen) {
            // Poll once so the probe reports a sender already waiting in line.
            if futures::poll!(&mut send).is_ready() {
                return;
            }
            (probe.0)(&seen);
        }
        tokio::select! { biased;
            () = self.stop.cancelled() => {}
            _ = &mut send => {}
        }
    }
    /// Best-effort send; returns false when the queue is full.
    pub(crate) fn lossy(&self, event: RuntimeEvent) -> bool {
        self.tx.try_send(event).is_ok()
    }
    /// Best-effort send that returns an unsent event to the caller for coalescing.
    pub(crate) fn try_lossy(&self, event: RuntimeEvent) -> Result<(), RuntimeEvent> {
        self.tx.try_send(event).map_err(|e| match e {
            mpsc::error::TrySendError::Full(ev) | mpsc::error::TrySendError::Closed(ev) => ev,
        })
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "wraps RuntimeCommand; one short-lived value per command"
)]
enum Message {
    /// A command and its handle-wide sequence number (orders `Cancel` against `Submit`).
    Command(RuntimeCommand, u64),
    History(tokio::sync::oneshot::Sender<History>),
    Proposal(CallId, tokio::sync::oneshot::Sender<Option<ToolProposal>>),
    Settings(tokio::sync::oneshot::Sender<ConfigSnapshot>),
}

/// Entry point for the headless runtime.
pub struct Runtime;

impl Runtime {
    /// Start the runtime with real providers from `config`. Call inside a Tokio runtime.
    ///
    /// # Errors
    /// Returns an error when limits are invalid or the approval gate cannot be bound.
    pub fn start(config: RuntimeConfig, events: Events) -> Result<RuntimeHandle, AppError> {
        Self::start_with_options(config, events, RuntimeOptions::default())
    }

    /// Start with real providers and explicit options (for example an OAuth service).
    ///
    /// # Errors
    /// Returns an error when limits are invalid or the approval gate cannot be bound.
    pub fn start_with_options(
        config: RuntimeConfig,
        events: Events,
        options: RuntimeOptions,
    ) -> Result<RuntimeHandle, AppError> {
        Self::start_with(
            config,
            events,
            Arc::new(|snapshot| {
                Ok(Arc::new(ProviderRegistry::from_config(snapshot)?) as Arc<dyn ModelSource>)
            }),
            options,
        )
    }

    /// Start with an injected model source, used by tests with fake local providers.
    ///
    /// # Errors
    /// Returns an error when limits are invalid or the approval gate cannot be bound.
    pub fn start_with(
        config: RuntimeConfig,
        events: Events,
        models: ModelFactory,
        options: RuntimeOptions,
    ) -> Result<RuntimeHandle, AppError> {
        let limits = config.snapshot.settings.limits.clone().validated()?;
        let stop = CancellationToken::new();
        let (itx, irx) = mpsc::channel(limits.control_events);
        let hub = Hub {
            tx: itx,
            stop: stop.clone(),
            probe: options.on_backpressure.clone(),
        };
        let forwarder = tokio::spawn(forward(irx, events));
        let (auth_tx, auth_rx) = mpsc::channel(limits.control_events);
        if let Some(oauth) = options.oauth.clone() {
            // The visible session-only notice, whenever the store first fails (including in a
            // background refresh), not only during a sign-in command.
            let (tx, stop) = (auth_tx.clone(), stop.clone());
            tokio::spawn(async move {
                tokio::select! {
                    () = oauth.store_fallback() => {
                        if oauth.take_store_notice() {
                            send_auth(&tx, crate::auth::AuthEvent::SessionOnly).await;
                        }
                    }
                    () = stop.cancelled() => {}
                }
            });
        }
        let (host, source) = match build_host(&config, &config.snapshot, &hub, &models, &options) {
            Ok(built) => built,
            Err(e) => {
                forwarder.abort();
                return Err(e);
            }
        };
        if let Some(oauth) = options.oauth.clone() {
            // The service is configured by now: say which servers can sign in or out.
            tokio::spawn(announce(oauth, auth_tx.clone()));
        }
        // Two command lanes: `urgent` is always read; `ordered` (commands that emit lossless
        // events) is admitted only once the actor's earlier events were accepted.
        let (urgent, urgent_rx) = mpsc::channel(limits.control_events);
        let (ordered, ordered_rx) = mpsc::channel(limits.control_events);
        let selected = config.snapshot.settings.selected_model.clone();
        let persist = options
            .sessions
            .clone()
            .map(|store| persist::Persist::new(store, config.paths.project_id.clone()));
        let actor = Actor {
            config,
            models,
            options,
            hub,
            stop: stop.clone(),
            host: Arc::new(host),
            source,
            history: History::default(),
            selected,
            pending_selection: None,
            reload_pending: None,
            queue: VecDeque::new(),
            outbox: VecDeque::new(),
            probed: false,
            release: None,
            boundary: false,
            cancel_floor: 0,
            active: None,
            needs_new_session: false,
            written: None,
            next_turn: 1,
            next_call: Arc::new(AtomicU64::new(1)),
            grace: limits.shutdown_grace,
            mcp_reload_pending: None,
            mcp: McpLanes::new(stop.clone()),
            auth: auth_tx,
            persist,
        };
        let mut actor = actor;
        actor.auto_connect(0);
        let task = tokio::spawn(actor.run(urgent_rx, ordered_rx, forwarder));
        Ok(RuntimeHandle {
            urgent,
            ordered,
            seq: Arc::new(AtomicU64::new(1)),
            task: Arc::new(tokio::sync::Mutex::new(Some(task))),
            stop,
            send_timeout: limits.shutdown_grace,
            grace: limits.shutdown_grace,
            auth_events: Arc::new(Mutex::new(Some(auth_rx))),
        })
    }
}

fn build_host(
    config: &RuntimeConfig,
    snapshot: &ConfigSnapshot,
    hub: &Hub,
    models: &ModelFactory,
    options: &RuntimeOptions,
) -> Result<(Host, Arc<dyn ModelSource>), AppError> {
    let source = models(snapshot)?;
    let store = ConfigStore::new(
        config.paths.clone(),
        config.env.clone(),
        config.cli.clone(),
        snapshot.clone(),
    );
    let host = Host::new(
        &config.paths,
        store,
        snapshot.clone(),
        hub,
        options.approval_deadline,
        options.oauth.clone(),
    )?;
    // A missing or unusable evaluator model leaves Auto asking the human, never allowing.
    if let Some(evaluator) =
        crate::approval::AutoEvaluator::from_settings(&snapshot.settings, |s| source.model(s))
    {
        host.broker.install_evaluator(Arc::new(evaluator))?;
    }
    Ok((host, source))
}

/// Fixed text for a refused approval; never the error's own text, a path or an argument.
/// The call stays pending after every one of these except a stale or resolved call.
fn approval_error_text(error: &AppError) -> &'static str {
    match error {
        AppError::ProjectUntrusted => {
            "Project scope needs approved project settings, and this project has none; the call is still waiting. Choose Global (g) or Allow once"
        }
        AppError::ConfirmationRequired => {
            "Allow everything needs its separate confirmation; the call is still waiting"
        }
        AppError::ConfigConflict => {
            "settings changed on disk, so the grant was not saved; reload settings, then try again or Allow once"
        }
        AppError::ConfigSaveUncertain => {
            "the grant may have been saved but could not be confirmed; reload and inspect permissions"
        }
        AppError::ConfigIo(_)
        | AppError::InvalidConfig(_)
        | AppError::ConfigInputType
        | AppError::ConfigInputTooLarge => {
            "the grant could not be saved (settings file problem); the call is still waiting, Allow once still works"
        }
        AppError::ApprovalUnavailable => "approval service busy or unavailable; try again",
        _ => "approval could not be applied; it may be stale or resolved",
    }
}

/// The fixed category of a failed configuration change; never the error's own text.
fn settings_error(error: &AppError) -> SettingsError {
    match error {
        AppError::ConfigConflict => SettingsError::Conflict,
        AppError::ProjectUntrusted => SettingsError::ProjectUntrusted,
        AppError::InvalidConfig(_)
        | AppError::InvalidLimit(_)
        | AppError::ConfigInputType
        | AppError::ConfigInputTooLarge => SettingsError::Invalid,
        AppError::NotFound => SettingsError::NotFound,
        AppError::ConfigSaveUncertain => SettingsError::Uncertain,
        AppError::ApprovalUnavailable => SettingsError::Busy,
        _ => SettingsError::Failed,
    }
}

fn auth_error(error: &AppError) -> crate::auth::OAuthError {
    match error {
        AppError::OAuth(e) => *e,
        _ => crate::auth::OAuthError::new(
            crate::auth::OAuthErrorKind::Exchange,
            "the sign-in step failed",
        ),
    }
}

/// Deliver an auth event, bounded so a consumer that stopped reading cannot stall a lane.
async fn announce(oauth: crate::auth::OAuthService, auth: mpsc::Sender<crate::auth::AuthEvent>) {
    for server in oauth.oauth_servers() {
        let signed_in = oauth.is_signed_in(&server).await.unwrap_or(false);
        send_auth(
            &auth,
            crate::auth::AuthEvent::Capability { server, signed_in },
        )
        .await;
    }
}

async fn send_auth(tx: &mpsc::Sender<crate::auth::AuthEvent>, event: crate::auth::AuthEvent) {
    let _ = tokio::time::timeout(Duration::from_secs(5), tx.send(event)).await;
}

/// Single ordered path to the consumer. Observing a final Allow decision here lets the
/// start marker follow it in order; the consumer being gone just drains the queue.
async fn forward(mut rx: mpsc::Receiver<RuntimeEvent>, ui: Events) {
    while let Some(event) = rx.recv().await {
        let started = match &event {
            RuntimeEvent::ApprovalDecision { id, record } if record.decision == Decision::Allow => {
                Some(id.clone())
            }
            _ => None,
        };
        if ui.send(event).await.is_err() {
            continue;
        }
        if let Some(id) = started {
            let _ = ui.send(RuntimeEvent::ToolStarted(id)).await;
        }
    }
}

/// Cloneable control surface for a running runtime.
#[derive(Clone)]
pub struct RuntimeHandle {
    urgent: mpsc::Sender<Message>,
    ordered: mpsc::Sender<Message>,
    seq: Arc<AtomicU64>,
    task: Arc<tokio::sync::Mutex<Option<JoinHandle<()>>>>,
    stop: CancellationToken,
    send_timeout: Duration,
    grace: Duration,
    auth_events: Arc<Mutex<Option<mpsc::Receiver<crate::auth::AuthEvent>>>>,
}

impl RuntimeHandle {
    /// The auth-only channel (consent URLs, sign-in results), once. It is separate from the
    /// runtime event stream so a sign-in URL never reaches history or logs.
    #[must_use]
    pub fn take_auth_events(&self) -> Option<mpsc::Receiver<crate::auth::AuthEvent>> {
        self.auth_events.lock().ok()?.take()
    }

    async fn post(&self, message: Message) -> Result<(), AppError> {
        let lane = match &message {
            Message::Command(
                RuntimeCommand::Submit(_)
                | RuntimeCommand::SelectModel(_)
                | RuntimeCommand::ReloadConfig
                | RuntimeCommand::ConnectMcp(_)
                | RuntimeCommand::ReloadMcp
                | RuntimeCommand::NewSession
                | RuntimeCommand::ResumeSession(_)
                | RuntimeCommand::DeleteSession(_)
                | RuntimeCommand::SaveSettings { .. }
                | RuntimeCommand::RevokeGrant { .. }
                | RuntimeCommand::SetMode { .. }
                | RuntimeCommand::ApproveProject { .. },
                _,
            ) => &self.ordered,
            _ => &self.urgent,
        };
        match tokio::time::timeout(self.send_timeout, lane.send(message)).await {
            Ok(Ok(())) => Ok(()),
            _ => Err(AppError::RuntimeUnavailable),
        }
    }

    /// Queue a command. Bounded: a full or stopped runtime is an error, not a hang.
    ///
    /// `Cancel`, `ResolveApproval` and `Shutdown` are always taken promptly. Commands that
    /// emit events (`Submit`, `SelectModel`, `ReloadConfig`, `NewSession`) are taken only
    /// once the runtime's earlier events were accepted, so a consumer that stops reading
    /// makes them fail with `RuntimeUnavailable` after one shutdown grace.
    pub fn send(&self, command: RuntimeCommand) -> AppFuture<'_, ()> {
        Box::pin(async move {
            let seq = self.seq.fetch_add(1, Ordering::SeqCst);
            self.post(Message::Command(command, seq)).await
        })
    }

    /// Snapshot of normalized history, for persistence and inspection.
    pub fn history(&self) -> AppFuture<'_, History> {
        Box::pin(async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.post(Message::History(tx)).await?;
            tokio::time::timeout(self.send_timeout, rx)
                .await
                .map_err(|_| AppError::RuntimeUnavailable)?
                .map_err(|_| AppError::RuntimeUnavailable)
        })
    }

    /// The exact pending proposal (arguments, cwd, preview) for an approval being shown.
    /// Transient: `None` once the call is resolved, cancelled, or unknown.
    pub fn proposal(&self, call: &CallId) -> AppFuture<'_, Option<ToolProposal>> {
        let call = call.clone();
        Box::pin(async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.post(Message::Proposal(call, tx)).await?;
            tokio::time::timeout(self.send_timeout, rx)
                .await
                .map_err(|_| AppError::RuntimeUnavailable)?
                .map_err(|_| AppError::RuntimeUnavailable)
        })
    }

    /// The effective settings, their origins and the project trust state, as the runtime
    /// holds them now. Transient: nothing here is persisted or put in an event.
    pub fn settings(&self) -> AppFuture<'_, ConfigSnapshot> {
        Box::pin(async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.post(Message::Settings(tx)).await?;
            tokio::time::timeout(self.send_timeout, rx)
                .await
                .map_err(|_| AppError::RuntimeUnavailable)?
                .map_err(|_| AppError::RuntimeUnavailable)
        })
    }

    /// Cancel the work in flight, clean up owned processes, and stop. Idempotent.
    pub fn shutdown(&self) -> AppFuture<'_, ()> {
        Box::pin(async move {
            let seq = self.seq.fetch_add(1, Ordering::SeqCst);
            let _ = self
                .post(Message::Command(RuntimeCommand::Shutdown, seq))
                .await;
            let mut slot = self.task.lock().await;
            if let Some(mut task) = slot.take() {
                // A consumer that stopped reading can leave the actor blocked on a lossless
                // send; after one grace, abandon event delivery so the actor can finish.
                if tokio::time::timeout(self.grace, &mut task).await.is_err() {
                    self.stop.cancel();
                    if tokio::time::timeout(self.grace.saturating_mul(3), &mut task)
                        .await
                        .is_err()
                    {
                        task.abort();
                        return Err(AppError::RuntimeUnavailable);
                    }
                }
            }
            Ok(())
        })
    }
}

struct ActiveTurn {
    id: TurnId,
    text: String,
    cancel: CancellationToken,
    join: JoinHandle<TurnReport>,
}

struct Actor {
    config: RuntimeConfig,
    models: ModelFactory,
    options: RuntimeOptions,
    hub: Hub,
    stop: CancellationToken,
    host: Arc<Host>,
    source: Arc<dyn ModelSource>,
    history: History,
    selected: Option<ModelSelection>,
    pending_selection: Option<ModelSelection>,
    /// Sequence number of a `ReloadConfig` deferred to the turn boundary.
    reload_pending: Option<u64>,
    queue: VecDeque<String>,
    /// Actor events not yet accepted by the pipeline. The actor never awaits a full queue,
    /// so cancellation stays live behind a stalled consumer. Bounded: ordered commands and
    /// boundary steps run only when it is empty, diagnostics are capped and `QueueDropped`
    /// merges, so it holds at most `DIAGNOSTIC_BACKLOG` plus a few lifecycle events.
    outbox: VecDeque<RuntimeEvent>,
    /// The outbox head was reported to the backpressure probe.
    probed: bool,
    /// Lets the started turn run once `TurnStarted` (and everything before it) is accepted,
    /// so no turn event can overtake its start marker.
    release: Option<oneshot::Sender<()>>,
    /// The previous turn ended; deferred selection, reload and queued submissions still
    /// run, one step at a time, each after the earlier events were accepted.
    boundary: bool,
    /// Sequence number of the latest `Cancel`; earlier submissions are dropped.
    cancel_floor: u64,
    active: Option<ActiveTurn>,
    needs_new_session: bool,
    /// The generation a settings save already advanced the gate's store to; the reload that
    /// follows installs exactly that (or the next one up), not one more.
    written: Option<u64>,
    next_turn: u64,
    next_call: Arc<AtomicU64>,
    grace: Duration,
    /// Sequence number of a `ReloadMcp` waiting for a turn boundary.
    mcp_reload_pending: Option<u64>,
    auth: mpsc::Sender<crate::auth::AuthEvent>,
    /// MCP lifecycle work running beside the actor in per-server command order; aborted
    /// at shutdown.
    mcp: McpLanes,
    /// Session persistence, when configured.
    persist: Option<persist::Persist>,
}

/// Transcript items sent with `SessionResumed`.
const RESUME_EVENTS: usize = 500;

/// Diagnostics (`Error`) are dropped once this many actor events await delivery.
const DIAGNOSTIC_BACKLOG: usize = 16;

impl Actor {
    /// Queue an event for ordered delivery.
    fn emit(&mut self, event: RuntimeEvent) {
        let full = self.outbox.len() >= DIAGNOSTIC_BACKLOG;
        match (event, self.outbox.back_mut()) {
            (RuntimeEvent::Error(_), _) if full => {}
            (RuntimeEvent::QueueDropped(n), Some(RuntimeEvent::QueueDropped(total))) => {
                *total += n;
            }
            (event, _) => self.outbox.push_back(event),
        }
    }

    fn error(&mut self, text: &str) {
        self.emit(RuntimeEvent::Error(text.into()));
    }

    /// Move outbox events into the pipeline while it has room. Returns true when empty.
    fn flush(&mut self) -> bool {
        while let Some(event) = self.outbox.pop_front() {
            match self.hub.tx.try_send(event) {
                Ok(()) => self.probed = false,
                Err(mpsc::error::TrySendError::Closed(_)) => self.outbox.clear(),
                Err(mpsc::error::TrySendError::Full(event)) => {
                    if !self.probed
                        && let Some(probe) = &self.options.on_backpressure
                    {
                        (probe.0)(&event);
                    }
                    self.probed = true;
                    self.outbox.push_front(event);
                    return false;
                }
            }
        }
        true
    }

    async fn run(
        mut self,
        mut urgent: mpsc::Receiver<Message>,
        mut ordered: mpsc::Receiver<Message>,
        forwarder: JoinHandle<()>,
    ) {
        self.announce_session().await;
        loop {
            if self.flush() {
                if let Some(release) = self.release.take() {
                    let _ = release.send(());
                }
                if self.boundary {
                    self.boundary_step().await;
                    continue;
                }
            }
            let turn_done = async {
                match self.active.as_mut() {
                    Some(active) => (&mut active.join).await,
                    None => std::future::pending().await,
                }
            };
            let tx = self.hub.tx.clone();
            let pending_out = !self.outbox.is_empty();
            tokio::select! { biased;
                message = urgent.recv() => match message {
                    None | Some(Message::Command(RuntimeCommand::Shutdown, _)) => break,
                    Some(message) => self.message(message).await,
                },
                permit = tx.reserve(), if pending_out => {
                    if let Ok(permit) = permit
                        && let Some(event) = self.outbox.pop_front()
                    {
                        permit.send(event);
                        self.probed = false;
                    }
                }
                () = self.stop.cancelled(), if pending_out => self.outbox.clear(),
                result = turn_done => self.finish_turn(result).await,
                message = ordered.recv(), if !pending_out => match message {
                    None => break,
                    Some(message) => self.message(message).await,
                },
            }
        }
        self.shutdown(forwarder).await;
    }

    async fn message(&mut self, message: Message) {
        match message {
            Message::Command(command, seq) => self.command(command, seq).await,
            Message::History(reply) => {
                let _ = reply.send(self.history.clone());
            }
            Message::Proposal(call, reply) => {
                let _ = reply.send(self.host.broker.proposal(&call).ok().flatten());
            }
            Message::Settings(reply) => {
                // An always-allow decision saves a permission file through the gate, so the
                // gate can be a generation ahead of the last reload; a frontend must see (and
                // expect) that one.
                let snapshot = match self.host.broker.snapshot() {
                    Ok(gate) if gate.generation > self.config.snapshot.generation => gate,
                    _ => self.config.snapshot.clone(),
                };
                debug_assert_eq!(snapshot.generation, self.generation());
                let _ = reply.send(snapshot);
            }
        }
    }

    async fn shutdown(mut self, mut forwarder: JoinHandle<()>) {
        if let Some(active) = self.active.take() {
            active.cancel.cancel();
            let mut join = active.join;
            if tokio::time::timeout(self.grace, &mut join).await.is_err() {
                // An aborted turn cannot settle its calls; owned cleanup is drained below
                // and nothing is replayed.
                join.abort();
                let _ = join.await;
            }
        }
        self.host.builtin.drain(self.grace).await;
        self.mcp.abort_all();
        self.host.mcp.shutdown().await;
        // Queued actor events get one grace to reach a consumer that is still reading.
        let hub = self.hub.clone();
        let mut outbox = std::mem::take(&mut self.outbox);
        let _ = tokio::time::timeout(self.grace, async {
            while let Some(event) = outbox.pop_front() {
                if hub.tx.send(event).await.is_err() {
                    break;
                }
            }
        })
        .await;
        drop(hub);
        let (grace, stop) = (self.grace, self.stop.clone());
        // Dropping the actor drops every event sender, which lets the forwarder finish
        // once the consumer has taken queued events; a stalled consumer is abandoned.
        drop(self);
        if tokio::time::timeout(grace, &mut forwarder).await.is_err() {
            stop.cancel();
            forwarder.abort();
        }
    }

    async fn command(&mut self, command: RuntimeCommand, seq: u64) {
        match command {
            RuntimeCommand::Submit(_) if seq < self.cancel_floor => {
                // Sent before a `Cancel` that overtook it on the urgent lane.
                self.emit(RuntimeEvent::QueueDropped(1));
            }
            RuntimeCommand::Submit(text) => self.submit(text).await,
            RuntimeCommand::Cancel => {
                self.cancel_floor = self.cancel_floor.max(seq);
                if let Some(active) = &self.active {
                    active.cancel.cancel();
                }
                self.drop_queue();
            }
            RuntimeCommand::SelectModel(selection) => {
                if self.source.model(&selection).is_err() {
                    self.error("model selection unavailable; inspect provider status");
                } else if self.active.is_some() {
                    self.pending_selection = Some(selection);
                } else {
                    self.apply_selection(selection);
                }
            }
            RuntimeCommand::ResolveApproval {
                call,
                action,
                confirmation,
            } => {
                if let Err(e) = self.host.broker.resolve(&call, action, confirmation) {
                    self.error(approval_error_text(&e));
                }
            }
            RuntimeCommand::ReloadConfig => {
                if self.active.is_some() {
                    self.reload_pending = Some(seq);
                } else {
                    self.reload(seq).await;
                }
            }
            RuntimeCommand::NewSession => {
                if self.active.is_some() {
                    self.error("a turn is running; cancel it before starting a new session");
                } else {
                    self.new_session(seq).await;
                }
            }
            RuntimeCommand::ResumeSession(session) => self.resume_session(session, seq).await,
            RuntimeCommand::DeleteSession(session) => self.delete_session(session).await,
            RuntimeCommand::ConnectMcp(server) => {
                if self.host.mcp.status(&server).is_none() {
                    self.error("unknown mcp server");
                } else if let Some(cancel) = self.mcp.connect_token(&server, seq) {
                    let mcp = self.host.mcp.clone();
                    let id = server.clone();
                    self.mcp.enqueue(&server, async move {
                        let _ = mcp.connect(&id, cancel).await;
                    });
                } else {
                    // Sent before a disconnect that overtook it on the urgent lane.
                    self.error("mcp connect superseded by a later disconnect");
                }
            }
            RuntimeCommand::DisconnectMcp(server) => {
                if self.host.mcp.status(&server).is_none() {
                    self.error("unknown mcp server");
                } else {
                    self.mcp.disconnect(&server, seq);
                    let mcp = self.host.mcp.clone();
                    let id = server.clone();
                    self.mcp.enqueue(&server, async move {
                        let _ = mcp.disconnect(&id).await;
                    });
                }
            }
            RuntimeCommand::ReloadMcp => {
                if self.active.is_some() {
                    self.mcp_reload_pending = Some(seq);
                } else {
                    self.reload_mcp(seq);
                }
            }
            RuntimeCommand::BeginSignIn(server) => self.begin_sign_in(server),
            RuntimeCommand::CompleteSignIn {
                server,
                flow,
                callback,
            } => self.complete_sign_in(server, flow, callback, seq),
            RuntimeCommand::CancelSignIn(flow) => {
                if let Some(oauth) = &self.host.oauth {
                    oauth.cancel_flow(&flow);
                }
            }
            RuntimeCommand::SignOut(server) => self.sign_out(server, seq),
            RuntimeCommand::RefreshModels(provider) => self.refresh_models(provider),
            RuntimeCommand::SaveSettings {
                scope,
                patch,
                expected_generation,
            } => {
                self.change(SettingsAction::Save(scope), seq, |broker| {
                    broker.save_settings(scope, patch, expected_generation)
                })
                .await;
            }
            RuntimeCommand::RevokeGrant {
                target,
                scope,
                expected_generation,
            } => {
                self.change(SettingsAction::RevokeGrant(scope), seq, |broker| {
                    broker.revoke(scope, &target, expected_generation)
                })
                .await;
            }
            RuntimeCommand::SetMode {
                mode,
                scope,
                expected_generation,
            } => {
                let patch = crate::config::SettingsPatch {
                    approval_mode: Some(mode),
                    ..Default::default()
                };
                self.change(SettingsAction::SetMode(scope), seq, |broker| {
                    broker.save_settings(scope, patch, expected_generation)
                })
                .await;
            }
            RuntimeCommand::ApproveProject { digest } => self.approve_project(&digest, seq).await,
            RuntimeCommand::Shutdown => {}
        }
    }

    fn settings_result(&mut self, action: SettingsAction, outcome: Result<u64, SettingsError>) {
        self.emit(RuntimeEvent::SettingsResult { action, outcome });
    }

    /// Run a configuration write through the gate's store, then rebuild the gate from disk.
    /// Never while a turn runs: a write would invalidate its pending approvals.
    async fn change(
        &mut self,
        action: SettingsAction,
        seq: u64,
        write: impl FnOnce(&crate::approval::ApprovalBroker) -> Result<ConfigSnapshot, AppError>,
    ) {
        if self.active.is_some() {
            return self.settings_result(action, Err(SettingsError::Busy));
        }
        let before = self.generation();
        let outcome = write(&self.host.broker);
        let after = self.generation();
        if after > before {
            self.written = Some(after);
        }
        match outcome {
            Ok(_) => self.after_write(action, seq, None).await,
            Err(error) => {
                let reason = settings_error(&error);
                self.after_write(action, seq, Some(reason)).await;
            }
        }
    }

    /// Reload after a write (or an uncertain one) and report the outcome. A refused write
    /// leaves the files alone, so it needs no reload.
    async fn after_write(
        &mut self,
        action: SettingsAction,
        seq: u64,
        failure: Option<SettingsError>,
    ) {
        match failure {
            Some(reason @ (SettingsError::Uncertain | SettingsError::NotApplied)) => {
                let _ = self.try_reload(seq).await;
                self.settings_result(action, Err(reason));
            }
            Some(reason) => self.settings_result(action, Err(reason)),
            None => match self.try_reload(seq).await {
                Ok(generation) => self.settings_result(action, Ok(generation)),
                Err(()) => {
                    self.error("configuration could not be reloaded; keeping current settings");
                    self.settings_result(action, Err(SettingsError::NotApplied));
                }
            },
        }
    }

    async fn approve_project(&mut self, digest: &crate::Fingerprint, seq: u64) {
        let action = SettingsAction::ApproveProject;
        if self.active.is_some() {
            return self.settings_result(action, Err(SettingsError::Busy));
        }
        let trust = crate::config::TrustStore::new(&self.config.paths);
        let project = self.config.snapshot.project_id.clone();
        match trust.approve(&project, digest) {
            Ok(()) => self.after_write(action, seq, None).await,
            Err(error) => {
                let reason = settings_error(&error);
                self.after_write(action, seq, Some(reason)).await;
            }
        }
    }

    /// List one provider's models beside the actor. The result is an event; a provider that
    /// cannot be queried at all is reported as a failed request, never as an empty success.
    fn refresh_models(&mut self, provider: ProviderName) {
        let (source, hub, cancel) = (
            self.source.clone(),
            self.hub.clone(),
            self.stop.child_token(),
        );
        tokio::spawn(async move {
            let inventory =
                source
                    .list(&provider, cancel)
                    .await
                    .unwrap_or_else(|_| ModelInventory {
                        provider: provider.clone(),
                        entries: Vec::new(),
                        origin: InventoryOrigin::Live,
                        status: InventoryStatus::RequestFailed,
                        refreshed_at: None,
                    });
            hub.control(RuntimeEvent::ModelInventory(inventory)).await;
        });
    }

    fn oauth_for(&mut self, server: &ServerId) -> Option<crate::auth::OAuthService> {
        let found = self
            .host
            .oauth
            .clone()
            .filter(|_| self.host.mcp.status(server).is_some());
        if found.is_none() {
            self.error("sign-in is not available for that server");
        }
        found
    }

    fn begin_sign_in(&mut self, server: ServerId) {
        use crate::auth::AuthEvent;
        let Some(oauth) = self.oauth_for(&server) else {
            return;
        };
        let (auth, cancel) = (self.auth.clone(), self.stop.child_token());
        self.mcp.enqueue(&server.clone(), async move {
            let event = match oauth.begin(&server, cancel).await {
                Ok(pending) => AuthEvent::SignInReady { server, pending },
                Err(error) => AuthEvent::Failed {
                    server,
                    error: auth_error(&error),
                },
            };
            send_auth(&auth, event).await;
            if oauth.take_store_notice() {
                send_auth(&auth, AuthEvent::SessionOnly).await;
            }
        });
    }

    fn complete_sign_in(
        &mut self,
        server: ServerId,
        flow: crate::FlowId,
        callback: crate::auth::SensitiveUrl,
        seq: u64,
    ) {
        use crate::auth::AuthEvent;
        let Some(oauth) = self.oauth_for(&server) else {
            return;
        };
        let (auth, mcp) = (self.auth.clone(), self.host.mcp.clone());
        let cancel = self.mcp.connect_token(&server, seq);
        self.mcp.enqueue(&server.clone(), async move {
            match oauth.complete(&flow, callback).await {
                Ok(()) => {
                    send_auth(&auth, AuthEvent::SignedIn(server.clone())).await;
                    if oauth.take_store_notice() {
                        send_auth(&auth, AuthEvent::SessionOnly).await;
                    }
                    if let Some(cancel) = cancel {
                        let _ = mcp.connect(&server, cancel).await;
                    }
                }
                Err(error) => {
                    let error = auth_error(&error);
                    send_auth(&auth, AuthEvent::Failed { server, error }).await;
                }
            }
        });
    }

    /// Tell the sign-in dialog when a configuration change cancelled its pending sign-in.
    fn announce_cancelled_sign_ins(&self) {
        let Some(oauth) = self.host.oauth.clone() else {
            return;
        };
        let cancelled = oauth.take_cancelled_sign_ins();
        if cancelled.is_empty() {
            return;
        }
        let auth = self.auth.clone();
        tokio::spawn(async move {
            for server in cancelled {
                let error = crate::auth::OAuthError::new(
                    crate::auth::OAuthErrorKind::Cancelled,
                    "the server's sign-in settings changed; start sign-in again",
                );
                send_auth(&auth, crate::auth::AuthEvent::Failed { server, error }).await;
            }
        });
    }

    /// Tell the auth channel which servers can sign in or out and their stored state.
    fn announce_oauth(&self) {
        let Some(oauth) = self.host.oauth.clone() else {
            return;
        };
        let auth = self.auth.clone();
        tokio::spawn(announce(oauth, auth));
    }

    fn sign_out(&mut self, server: ServerId, seq: u64) {
        use crate::auth::AuthEvent;
        let Some(oauth) = self.oauth_for(&server) else {
            return;
        };
        // The connection goes first, and cancels connects queued before it.
        self.mcp.disconnect(&server, seq);
        let (auth, mcp) = (self.auth.clone(), self.host.mcp.clone());
        self.mcp.enqueue(&server.clone(), async move {
            let _ = mcp.disconnect(&server).await;
            let event = match oauth.logout(&server).await {
                Ok(()) => AuthEvent::SignedOut(server),
                Err(error) => AuthEvent::Failed {
                    server,
                    error: auth_error(&error),
                },
            };
            send_auth(&auth, event).await;
        });
    }

    /// Disconnect every server, then reconnect the enabled ones a disconnect sent after
    /// `seq` has not overtaken; each server's part runs in its lane.
    fn reload_mcp(&mut self, seq: u64) {
        self.announce_oauth();
        let enabled = self.host.mcp.enabled();
        for entry in self.host.mcp.servers() {
            let server = entry.id;
            let cancel = if enabled.contains(&server) {
                self.mcp.connect_token(&server, seq)
            } else {
                None
            };
            let mcp = self.host.mcp.clone();
            let id = server.clone();
            self.mcp.enqueue(&server, async move {
                let _ = mcp.disconnect(&id).await;
                if let Some(cancel) = cancel {
                    let _ = mcp.connect(&id, cancel).await;
                }
            });
        }
    }

    /// Connect the enabled servers of the current manager, for a start or an install
    /// caused by the command sent at `seq`.
    fn auto_connect(&mut self, seq: u64) {
        if !self.options.auto_connect_mcp {
            return;
        }
        for server in self.host.mcp.enabled() {
            if let Some(cancel) = self.mcp.connect_token(&server, seq) {
                let mcp = self.host.mcp.clone();
                let id = server.clone();
                self.mcp.enqueue(&server, async move {
                    let _ = mcp.connect(&id, cancel).await;
                });
            }
        }
    }

    fn apply_selection(&mut self, selection: ModelSelection) {
        self.selected = Some(selection.clone());
        self.emit(RuntimeEvent::ModelSelected(selection));
    }

    async fn submit(&mut self, text: String) {
        if text.trim().is_empty() || text.len() > self.host.limits.session_window_bytes {
            self.error("submission is empty or too large");
        } else if self.needs_new_session {
            self.emit(RuntimeEvent::NewSessionRequired);
        } else if self.active.is_some() {
            if self.queue.len() >= self.host.limits.control_events {
                self.error("too many queued submissions");
            } else {
                self.queue.push_back(text);
            }
        } else {
            self.start_turn(text).await;
        }
    }

    /// Start a turn. Returns false when nothing was started (no model, or the prompt
    /// cannot fit the window), so the caller can move on to the next queued submission.
    /// The turn task waits for `release`, sent once `TurnStarted` is accepted.
    async fn start_turn(&mut self, text: String) -> bool {
        let Some(selection) = self.selected.clone() else {
            self.error("no model selected");
            self.drop_queue();
            return false;
        };
        let Ok(model) = self.source.model(&selection) else {
            self.error("selected model is unavailable; inspect provider status");
            self.drop_queue();
            return false;
        };
        let id = TurnId(self.next_turn);
        self.next_turn += 1;
        self.emit(RuntimeEvent::TurnStarted(id));
        if self.history.bytes() + text.len() > self.host.limits.session_window_bytes {
            // Preflight rejection: history is untouched and no model call is made.
            self.emit(RuntimeEvent::TurnFinished {
                turn: id,
                outcome: TurnOutcome::ContextExhausted,
            });
            return false;
        }
        // Saved before the model is called, so a crash leaves this turn marked interrupted.
        self.save_session(Some((id, &text))).await;
        let cancel = self.stop.child_token();
        // Context for the Auto evaluator only; it never sees history or other turns.
        let _ = self.host.broker.set_task(&text);
        let ctx = ToolCtx {
            host: self.host.clone(),
            hub: self.hub.clone(),
            turn: id,
            cancel: cancel.clone(),
            slot: Arc::new(Mutex::new(None)),
            finished: Arc::new(FinishedMap::default()),
            dispatched: Arc::default(),
        };
        let (release, released) = oneshot::channel();
        self.release = Some(release);
        let join = tokio::spawn(turn::run_turn(
            ctx,
            model,
            self.history.to_messages(),
            self.history.bytes(),
            text.clone(),
            self.next_call.clone(),
            released,
        ));
        self.active = Some(ActiveTurn {
            id,
            text,
            cancel,
            join,
        });
        true
    }

    /// Discard queued submissions that can no longer run, and say so.
    fn drop_queue(&mut self) {
        if !self.queue.is_empty() {
            let dropped = self.queue.len();
            self.queue.clear();
            self.emit(RuntimeEvent::QueueDropped(dropped));
        }
    }

    /// Commit the turn and announce its end. Every event the turn task sent was accepted
    /// before it returned, so `TurnFinished` follows them; boundary work comes after.
    async fn finish_turn(&mut self, result: Result<TurnReport, tokio::task::JoinError>) {
        let Some(active) = self.active.take() else {
            return;
        };
        self.release = None;
        let (records, outcome) = match result {
            Ok(report) => (report.records, report.outcome),
            Err(_) => {
                // A panicked turn cannot report; any dispatched call stays unreplayed.
                self.host.builtin.drain(self.grace).await;
                (vec![Record::User(active.text)], TurnOutcome::Failed)
            }
        };
        if let Some(p) = self.persist.as_mut() {
            p.commit(&records, active.id, outcome);
        }
        self.history.extend(records);
        self.emit(RuntimeEvent::TurnFinished {
            turn: active.id,
            outcome,
        });
        self.save_session(None).await;
        self.announce_list().await;
        if outcome == TurnOutcome::UnsupportedContent {
            self.needs_new_session = true;
            self.emit(RuntimeEvent::NewSessionRequired);
        }
        self.boundary = true;
    }

    /// One piece of turn-boundary work; runs only when earlier events were accepted, so
    /// a reload's gate events and the next turn's events follow the previous `TurnFinished`.
    async fn boundary_step(&mut self) {
        if let Some(selection) = self.pending_selection.take() {
            self.apply_selection(selection);
        } else if let Some(seq) = self.reload_pending.take() {
            self.reload(seq).await;
        } else if let Some(seq) = self.mcp_reload_pending.take() {
            self.reload_mcp(seq);
        } else if self.needs_new_session {
            self.drop_queue();
            self.boundary = false;
        } else if let Some(next) = self.queue.pop_front() {
            // A submission that cannot start (it no longer fits) must not strand the rest.
            if self.start_turn(next).await {
                self.boundary = false;
            }
        } else {
            self.boundary = false;
        }
    }

    /// Load settings from disk and bind a fresh gate to them. Failure keeps the current gate.
    fn fresh_host(&mut self) -> Result<(ConfigSnapshot, Host, Arc<dyn ModelSource>), AppError> {
        let snapshot = ConfigLoader::load(&self.config.paths, &self.config.env, &self.config.cli)?;
        self.host_for(snapshot)
    }

    /// The newest generation in play: always-allow decisions save through the gate's store and
    /// advance it past the last installed snapshot, so every new generation (reload, new
    /// session, resume, project approval) must start from the larger of the two to stay
    /// strictly increasing, and `Settings` reports the same one.
    fn generation(&self) -> u64 {
        let gate = self.host.broker.generation().unwrap_or(0);
        gate.max(self.config.snapshot.generation)
    }

    /// Build a host for `snapshot`. This publishes the approval mode and reconfigures the
    /// shared OAuth service, so call it only once the result will be installed.
    fn host_for(
        &mut self,
        mut snapshot: ConfigSnapshot,
    ) -> Result<(ConfigSnapshot, Host, Arc<dyn ModelSource>), AppError> {
        // The loader starts at 0; every reload (including a resume) must install a new
        // generation, so a command prepared before it is stale.
        snapshot.generation = match self.written.take() {
            // A save advanced the gate past everything a frontend was shown: that is the new
            // generation (never below the next one after the installed snapshot).
            Some(written) => written.max(self.config.snapshot.generation.saturating_add(1)),
            None => self.generation().saturating_add(1),
        };
        let (host, source) = build_host(
            &self.config,
            &snapshot,
            &self.hub,
            &self.models,
            &self.options,
        )?;
        Ok((snapshot, host, source))
    }

    async fn install(
        &mut self,
        seq: u64,
        snapshot: ConfigSnapshot,
        host: Host,
        source: Arc<dyn ModelSource>,
    ) {
        self.host.builtin.drain(self.grace).await;
        // The old gate's registrations die with it; its connections must not outlive it.
        self.host.mcp.shutdown().await;
        if self
            .selected
            .as_ref()
            .is_none_or(|s| source.model(s).is_err())
        {
            self.selected = snapshot.settings.selected_model.clone();
        }
        let models = snapshot
            .settings
            .providers
            .iter()
            .flat_map(|(name, provider)| {
                provider.models.iter().map(|m| ModelSelection {
                    provider: name.clone(),
                    model: m.clone(),
                })
            })
            .collect();
        self.config.snapshot = snapshot;
        self.host = Arc::new(host);
        self.source = source;
        self.emit(RuntimeEvent::ModelsChanged {
            models,
            selected: self.selected.clone(),
        });
        let configured: Vec<_> = self.host.mcp.servers().into_iter().map(|e| e.id).collect();
        self.mcp.retain(&configured);
        self.auto_connect(seq);
    }

    /// Rebuild the gate from disk at a safe boundary.
    async fn reload(&mut self, seq: u64) {
        if self.try_reload(seq).await.is_err() {
            self.error("configuration could not be reloaded; keeping current settings");
        }
    }

    /// Rebuild the gate from disk; the new generation, or `Err` with the old gate kept.
    async fn try_reload(&mut self, seq: u64) -> Result<u64, ()> {
        let fresh = self.fresh_host();
        self.announce_cancelled_sign_ins();
        let (snapshot, host, source) = fresh.map_err(|_| ())?;
        let generation = snapshot.generation;
        self.install(seq, snapshot, host, source).await;
        self.emit(RuntimeEvent::ConfigReloaded { generation });
        Ok(generation)
    }

    async fn new_session(&mut self, seq: u64) {
        // A new broker resets call-ID replay protection; runtime call IDs stay unique anyway.
        let fresh = self.fresh_host();
        self.announce_cancelled_sign_ins();
        match fresh {
            Ok((snapshot, host, source)) => {
                self.install(seq, snapshot, host, source).await;
                self.history.clear();
                self.queue.clear();
                self.needs_new_session = false;
                if let Some(p) = self.persist.as_mut() {
                    p.reset();
                }
                self.emit(RuntimeEvent::SessionReset);
                self.announce_session().await;
            }
            Err(_) => {
                self.error("new session could not be started; keeping current session");
            }
        }
    }

    /// Report the active session and the saved ones.
    async fn announce_session(&mut self) {
        if let Some(p) = &self.persist {
            let id = p.id.clone();
            self.emit(RuntimeEvent::SessionActive(id));
        }
        self.announce_list().await;
    }

    async fn announce_list(&mut self) {
        if let Some(p) = &self.persist {
            let list = p.list().await;
            self.emit(RuntimeEvent::SessionsListed(list));
        }
    }

    /// Save the active session, warning (once until a save succeeds) when that fails. A failed
    /// save leaves the previous copy in place; it is never reported as durable.
    async fn save_session(&mut self, in_flight: Option<(TurnId, &str)>) {
        use self::persist::Saved;
        let Some(p) = self.persist.as_mut() else {
            return;
        };
        let saved = p
            .save(self.history.records(), self.selected.as_ref(), in_flight)
            .await;
        let warning = match saved {
            Saved::Ok => None,
            Saved::Uncertain => Some("session was saved but could not be confirmed durable"),
            Saved::Conflict => {
                Some("session was changed by another process; this session is no longer saved")
            }
            Saved::Failed => {
                Some("session could not be saved; the previous saved copy is unchanged")
            }
        };
        if let Some(text) = warning
            && !p.warned
        {
            p.warned = true;
            self.error(text);
        }
    }

    async fn resume_session(&mut self, session: SessionId, seq: u64) {
        if self.active.is_some() {
            self.error("a turn is running; cancel it before resuming a session");
            return;
        }
        let Some(p) = &self.persist else {
            self.error("session saving is not enabled");
            return;
        };
        if p.id == session {
            self.error("that session is already active");
            return;
        }
        let (store, project) = (p.store(), p.project().clone());
        let mut loaded = match persist::load(store, project, session.clone()).await {
            Ok(loaded) => loaded,
            Err(e) => return self.resume_failed(session, e.into()),
        };
        let repaired = crate::sessions::repair(std::mem::take(&mut loaded.snapshot.history));
        let history = History::from_records(repaired.history.clone());
        // Approvals come from the policy files on disk, through a fresh gate; nothing in the
        // saved file can grant anything. The settings are loaded, and the window checked
        // against them (the limits that will be in force), before a host is built: building
        // one publishes the approval mode and reconfigures the shared sign-in service, which a
        // refused resume must not do.
        let Ok(snapshot) =
            ConfigLoader::load(&self.config.paths, &self.config.env, &self.config.cli)
        else {
            return self.resume_failed(session, ResumeFailure::Unavailable);
        };
        if history.bytes() > snapshot.settings.limits.session_window_bytes {
            // Never truncated silently: the user starts a new session instead.
            return self.resume_failed(session, ResumeFailure::ExceedsWindow);
        }
        let Ok((snapshot, host, source)) = self.host_for(snapshot) else {
            return self.resume_failed(session, ResumeFailure::Unavailable);
        };
        self.announce_cancelled_sign_ins();
        if let Some(model) = &loaded.snapshot.model
            && source.model(model).is_ok()
        {
            self.selected = Some(model.clone());
        }
        self.install(seq, snapshot, host, source).await;
        self.queue.clear();
        // Unsupported history stays unsupported: continuing still needs a new session.
        self.needs_new_session = loaded
            .snapshot
            .turns
            .iter()
            .any(|t| t.state == crate::sessions::TurnState::UnsupportedContent);
        let last_turn = loaded
            .snapshot
            .turns
            .iter()
            .map(|t| t.turn.0)
            .max()
            .unwrap_or(0);
        self.next_turn = self.next_turn.max(last_turn.saturating_add(1));
        self.next_call.fetch_max(
            crate::sessions::max_call_number(history.records()).saturating_add(1),
            Ordering::SeqCst,
        );
        self.history = history;
        if let Some(p) = self.persist.as_mut() {
            p.adopt(loaded, self.history.records());
        }
        if repaired.changed() {
            // Make the uncertain marks durable, not only this process's view of them.
            self.save_session(None).await;
        }
        let all = self
            .persist
            .as_ref()
            .map(|p| p.events().to_vec())
            .unwrap_or_default();
        let total_events = all.len();
        let events = all[total_events.saturating_sub(RESUME_EVENTS)..].to_vec();
        self.emit(RuntimeEvent::SessionResumed {
            session,
            model: self.selected.clone(),
            events,
            total_events,
            uncertain_calls: repaired.uncertain,
            interrupted_turn: repaired.interrupted,
        });
        if self.needs_new_session {
            self.emit(RuntimeEvent::NewSessionRequired);
        }
        self.announce_list().await;
    }

    fn resume_failed(&mut self, session: SessionId, reason: ResumeFailure) {
        self.emit(RuntimeEvent::SessionResumeFailed { session, reason });
    }

    async fn delete_session(&mut self, session: SessionId) {
        let Some(p) = &self.persist else {
            self.error("session saving is not enabled");
            return;
        };
        if p.id == session {
            self.error("the active session cannot be deleted; start a new session first");
            return;
        }
        let (store, project, id) = (p.store(), p.project().clone(), session.clone());
        let done = tokio::task::spawn_blocking(move || store.delete(&project, &id)).await;
        match done {
            Ok(Ok(())) => {
                self.emit(RuntimeEvent::SessionDeleted(session));
                self.announce_list().await;
            }
            Ok(Err(AppError::Session(e))) => {
                use crate::sessions::SessionError;
                self.error(match e {
                    SessionError::NotFound | SessionError::InvalidId => "no such saved session",
                    SessionError::Locked => "that session is open in another process",
                    _ => "session could not be deleted",
                });
            }
            _ => self.error("session could not be deleted"),
        }
    }
}

#[cfg(test)]
mod approval_error_tests {
    use super::*;

    /// Every refusal maps to its own fixed text: recovery advice differs per cause, and no
    /// payload (a path or setting name inside the error) reaches the user.
    #[test]
    fn each_refusal_has_its_own_fixed_text_without_its_payload() {
        let cases: [(AppError, &str); 9] = [
            (AppError::ProjectUntrusted, "approved project settings"),
            (AppError::ConfirmationRequired, "separate confirmation"),
            (AppError::ConfigConflict, "changed on disk"),
            (AppError::ConfigSaveUncertain, "could not be confirmed"),
            (AppError::ConfigIo("/secret/path"), "settings file problem"),
            (
                AppError::InvalidConfig("/secret/path"),
                "settings file problem",
            ),
            (AppError::ConfigInputType, "settings file problem"),
            (AppError::ApprovalUnavailable, "busy or unavailable"),
            (AppError::InvalidProposal, "stale or resolved"),
        ];
        for (error, needle) in &cases {
            let text = approval_error_text(error);
            assert!(text.contains(needle), "{error:?}: {text}");
            assert!(!text.contains("secret"), "{error:?}: {text}");
        }
        // Only a stale or resolved call, and errors with no better text, say "stale".
        for (error, _) in &cases[..8] {
            assert!(!approval_error_text(error).contains("stale"), "{error:?}");
        }
        // The two outcomes that advise Global or Allow once differ from the rest.
        let distinct: std::collections::HashSet<_> =
            cases.iter().map(|(e, _)| approval_error_text(e)).collect();
        assert_eq!(
            distinct.len(),
            7,
            "one text per cause (file problems share)"
        );
    }
}
