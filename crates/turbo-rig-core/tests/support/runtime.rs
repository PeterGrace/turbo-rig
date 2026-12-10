//! Fake streaming completion service and headless runtime harness. No network, no
//! credentials: scripted Rig frames are served through Rig's real driver and agent loop.
#![allow(dead_code)]

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use rig_core::{
    completion::{CompletionRequest, CompletionResponse, Usage},
    driver::{DynModel, Exchange, Model, Opened, Opening, Transport},
    message::{AssistantContent, Image},
    operation::Completion,
    test_utils::{MockFrame, MockScript, MockStreamEvent, mock_final},
};
use tokio::sync::mpsc;
use turbo_rig_core::{
    AppError, CallId, ModelSelection, ProviderName, RuntimeCommand, RuntimeEvent,
    approval::{ApprovalAction, ApprovalMode},
    config::{CliOverrides, ConfigLoader, ConfigPaths, EnvOverrides, LimitsPatch, SettingsPatch},
    runtime::{
        BackpressureProbe, ModelFactory, ModelSource, Runtime, RuntimeConfig, RuntimeHandle,
        RuntimeOptions,
    },
};

/// One scripted reply: its frames, and whether the stream then stays open forever.
#[derive(Clone)]
pub struct Step {
    frames: Vec<MockFrame>,
    hold: bool,
}

fn event(e: MockStreamEvent) -> MockFrame {
    MockFrame::Event(e)
}

impl Step {
    pub fn text(text: &str) -> Self {
        Self::chunks(&[text])
    }
    pub fn chunks(parts: &[&str]) -> Self {
        let mut frames: Vec<_> = parts
            .iter()
            .map(|p| event(MockStreamEvent::Text((*p).into())))
            .collect();
        frames.push(event(MockStreamEvent::FinalResponse(mock_final(
            Usage::default(),
        ))));
        Self {
            frames,
            hold: false,
        }
    }
    pub fn tool(id: &str, name: &str, arguments: serde_json::Value) -> Self {
        Self::tools(&[(id, name, arguments)])
    }
    pub fn tools(calls: &[(&str, &str, serde_json::Value)]) -> Self {
        let mut frames: Vec<_> = calls
            .iter()
            .map(|(id, name, arguments)| {
                event(MockStreamEvent::ToolCall {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: arguments.clone(),
                    call_id: None,
                })
            })
            .collect();
        frames.push(event(MockStreamEvent::FinalResponse(mock_final(
            Usage::default(),
        ))));
        Self {
            frames,
            hold: false,
        }
    }
    /// Streamed text followed by a tool request in the same reply.
    pub fn text_then_tool(text: &str, id: &str, name: &str, arguments: serde_json::Value) -> Self {
        let mut step = Self::tool(id, name, arguments);
        step.frames
            .insert(0, event(MockStreamEvent::Text(text.into())));
        step
    }
    /// An assistant image block, which normalized history cannot represent.
    pub fn image() -> Self {
        let response = CompletionResponse::new(
            vec![AssistantContent::Image(Image::default())],
            Usage::default(),
            rig_core::message::Origin::new(rig_core::message::Api::from("mock"), "mock", "mock"),
            serde_json::json!({}),
        );
        Self {
            frames: vec![MockFrame::Response(Box::new(response))],
            hold: false,
        }
    }
    /// A reply that sends `text`, then never finishes or closes.
    pub fn partial_then_hang(text: &str) -> Self {
        Self {
            frames: vec![event(MockStreamEvent::Text(text.into()))],
            hold: true,
        }
    }
    pub fn provider_error() -> Self {
        Self {
            frames: vec![event(MockStreamEvent::error("scripted failure"))],
            hold: false,
        }
    }
}

#[derive(Default)]
struct State {
    steps: VecDeque<Step>,
    requests: Vec<CompletionRequest>,
}

/// Scripted streaming transport that records every request it receives.
#[derive(Clone, Default)]
pub struct FakeService {
    state: Arc<Mutex<State>>,
}

impl FakeService {
    pub fn scripted(steps: impl IntoIterator<Item = Step>) -> Self {
        let service = Self::default();
        service.state.lock().unwrap().steps.extend(steps);
        service
    }
    pub fn requests(&self) -> Vec<CompletionRequest> {
        self.state.lock().unwrap().requests.clone()
    }
    pub fn request_count(&self) -> usize {
        self.state.lock().unwrap().requests.len()
    }
    pub fn remaining(&self) -> usize {
        self.state.lock().unwrap().steps.len()
    }
    pub fn model(&self) -> DynModel<Completion> {
        Model::new(MockScript::default(), self.clone()).into()
    }
}

impl Transport<MockScript> for FakeService {
    fn send(&self, request: CompletionRequest, _exchange: Exchange) -> Opening<MockFrame> {
        let mut state = self.state.lock().unwrap();
        state.requests.push(request);
        let Some(step) = state.steps.pop_front() else {
            return Opening::failed(rig_core::error::ProviderError::Provider(
                "fake service has no scripted reply".into(),
            ));
        };
        let frames = futures::stream::iter(step.frames.into_iter().map(Ok));
        if step.hold {
            Opening::ready(Opened::new(frames.chain(futures::stream::pending())))
        } else {
            Opening::ready(Opened::new(frames))
        }
    }
}
use futures::StreamExt;

pub fn selection(provider: &str, model: &str) -> ModelSelection {
    ModelSelection {
        provider: ProviderName(provider.into()),
        model: model.into(),
    }
}

struct Fake(
    Vec<(ModelSelection, FakeService)>,
    Vec<turbo_rig_core::providers::ModelInventory>,
);
impl ModelSource for Fake {
    fn list<'a>(
        &'a self,
        provider: &'a ProviderName,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> turbo_rig_core::AppFuture<'a, turbo_rig_core::providers::ModelInventory> {
        let found = self.1.iter().find(|i| &i.provider == provider).cloned();
        Box::pin(async move { found.ok_or(AppError::ProviderUnavailable) })
    }
    fn model(&self, s: &ModelSelection) -> Result<DynModel<Completion>, AppError> {
        self.0
            .iter()
            .find(|(k, _)| k == s)
            .map(|(_, v)| v.model())
            .ok_or(AppError::ProviderUnavailable)
    }
}

pub struct Setup {
    pub models: Vec<(ModelSelection, FakeService)>,
    pub selected: Option<ModelSelection>,
    pub limits: LimitsPatch,
    pub mode: ApprovalMode,
    pub auto_model: Option<ModelSelection>,
    pub events: usize,
    pub files: Vec<(&'static str, &'static str)>,
    pub probe: Option<BackpressureProbe>,
    /// Contents of the global `mcp.json`, if any.
    pub mcp: Option<String>,
    /// OAuth sign-in service for MCP servers, if the test uses one.
    pub oauth: Option<turbo_rig_core::auth::OAuthService>,
    /// Pass `mode` as an environment override (the default). Without it the approval mode
    /// comes from the files, so a saved mode can take effect.
    pub env_mode: bool,
    /// Listings the fake provider source returns, by provider.
    pub inventories: Vec<turbo_rig_core::providers::ModelInventory>,
    /// Where sessions are saved, if the test persists them.
    pub sessions: Option<turbo_rig_core::sessions::SessionStore>,
    /// Reuse these project and global directories (a restart) instead of fresh ones.
    pub reuse: Option<(PathBuf, PathBuf)>,
    /// Command-line overrides.
    pub cli: CliOverrides,
}

impl Setup {
    pub fn new(service: &FakeService) -> Self {
        let s = selection("fake", "m1");
        Self {
            models: vec![(s.clone(), service.clone())],
            selected: Some(s),
            limits: LimitsPatch {
                shutdown_grace_seconds: Some(2),
                ..Default::default()
            },
            mode: ApprovalMode::Ask,
            auto_model: None,
            events: 256,
            files: vec![("target.txt", "broken\n")],
            probe: None,
            mcp: None,
            oauth: None,
            env_mode: true,
            inventories: Vec::new(),
            sessions: None,
            reuse: None,
            cli: CliOverrides::default(),
        }
    }
}

pub struct Harness {
    pub dir: tempfile::TempDir,
    pub project: PathBuf,
    pub paths: ConfigPaths,
    pub handle: RuntimeHandle,
    pub events: mpsc::Receiver<RuntimeEvent>,
    pub trace: Vec<RuntimeEvent>,
}

pub const WAIT: Duration = Duration::from_secs(10);

impl Harness {
    pub fn start(setup: Setup) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (project, global) = setup
            .reuse
            .clone()
            .unwrap_or_else(|| (dir.path().join("project"), dir.path().join("global")));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&global).unwrap();
        if setup.reuse.is_none() {
            for (name, content) in &setup.files {
                std::fs::write(project.join(name), content).unwrap();
            }
        }
        if let Some(mcp) = &setup.mcp {
            std::fs::write(global.join("mcp.json"), mcp).unwrap();
        }
        let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
        let env = EnvOverrides {
            patch: SettingsPatch {
                approval_mode: setup.env_mode.then_some(setup.mode),
                selected_model: setup.selected.clone(),
                auto_model: setup.auto_model.clone(),
                limits: Some(setup.limits.clone()),
                ..Default::default()
            },
        };
        let cli = setup.cli.clone();
        let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
        let (tx, events) = mpsc::channel(setup.events);
        let table = setup.models;
        let inventories = setup.inventories;
        let factory: ModelFactory =
            Arc::new(move |_| Ok(Arc::new(Fake(table.clone(), inventories.clone())) as _));
        let handle = Runtime::start_with(
            RuntimeConfig {
                paths: paths.clone(),
                env,
                cli,
                snapshot,
            },
            tx,
            factory,
            RuntimeOptions {
                approval_deadline: Duration::from_secs(30),
                on_backpressure: setup.probe,
                oauth: setup.oauth,
                sessions: setup.sessions,
                ..RuntimeOptions::default()
            },
        )
        .unwrap();
        Self {
            dir,
            project,
            paths,
            handle,
            events,
            trace: Vec::new(),
        }
    }

    pub async fn send(&self, command: RuntimeCommand) {
        self.handle.send(command).await.unwrap();
    }
    pub async fn submit(&self, text: &str) {
        self.send(RuntimeCommand::Submit(text.into())).await;
    }

    /// Receive until `pred` matches, recording every event in `trace`.
    pub async fn until(&mut self, mut pred: impl FnMut(&RuntimeEvent) -> bool) -> RuntimeEvent {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let event = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out; trace so far: {:#?}", self.trace))
                .expect("event stream closed");
            self.trace.push(event.clone());
            if pred(&event) {
                return event;
            }
        }
    }

    pub async fn approval_request(&mut self) -> CallId {
        match self
            .until(|e| matches!(e, RuntimeEvent::ApprovalRequested(_)))
            .await
        {
            RuntimeEvent::ApprovalRequested(id) => id,
            _ => unreachable!(),
        }
    }

    pub async fn resolve(&self, call: &CallId, action: ApprovalAction) {
        self.send(RuntimeCommand::ResolveApproval {
            call: call.clone(),
            action,
            confirmation: false,
        })
        .await;
    }

    /// Approve each requested call once until the turn finishes; returns the outcome.
    pub async fn auto_approve_until_finished(&mut self) -> turbo_rig_core::TurnOutcome {
        loop {
            match self
                .until(|e| {
                    matches!(
                        e,
                        RuntimeEvent::ApprovalRequested(_) | RuntimeEvent::TurnFinished { .. }
                    )
                })
                .await
            {
                RuntimeEvent::ApprovalRequested(id) => {
                    self.resolve(&id, ApprovalAction::AllowOnce).await;
                }
                RuntimeEvent::TurnFinished { outcome, .. } => return outcome,
                _ => unreachable!(),
            }
        }
    }

    /// Events already received and recorded in `trace` plus anything queued right now.
    pub fn drain(&mut self) {
        while let Ok(e) = self.events.try_recv() {
            self.trace.push(e);
        }
    }

    /// The directories to hand to `Setup::reuse` for a restart of this harness.
    pub fn dirs(&self) -> (PathBuf, PathBuf) {
        (self.paths.project_root.clone(), self.paths.global.clone())
    }

    pub fn file(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.project.join(name)).unwrap()
    }

    pub fn finished(&self) -> Vec<(CallId, turbo_rig_core::ToolStatus, String)> {
        self.trace
            .iter()
            .filter_map(|e| match e {
                RuntimeEvent::ToolFinished {
                    call,
                    status,
                    content,
                    ..
                } => Some((call.clone(), *status, content.clone())),
                _ => None,
            })
            .collect()
    }

    pub fn proposed(&self) -> Vec<String> {
        self.trace
            .iter()
            .filter_map(|e| match e {
                RuntimeEvent::ToolProposed { tool, .. } => Some(tool.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Counts lossless sends that had to wait, per matching event kind.
pub struct Blocked {
    pub rx: mpsc::UnboundedReceiver<()>,
    pub probe: BackpressureProbe,
}

pub fn blocked_on(kind: fn(&RuntimeEvent) -> bool) -> Blocked {
    let (tx, rx) = mpsc::unbounded_channel();
    let probe = BackpressureProbe(Arc::new(move |e: &RuntimeEvent| {
        if kind(e) {
            let _ = tx.send(());
        }
    }));
    Blocked { rx, probe }
}

impl Blocked {
    /// Wait (bounded) until one more matching send has had to wait for queue space.
    pub async fn next(&mut self) {
        tokio::time::timeout(WAIT, self.rx.recv())
            .await
            .expect("expected a backpressured send")
            .expect("probe closed");
    }
}

/// Every event that had to wait for queue space, in the order it started waiting.
pub struct Waits {
    rx: mpsc::UnboundedReceiver<RuntimeEvent>,
    pub probe: BackpressureProbe,
}

pub fn waits() -> Waits {
    let (tx, rx) = mpsc::unbounded_channel();
    let probe = BackpressureProbe(Arc::new(move |e: &RuntimeEvent| {
        let _ = tx.send(e.clone());
    }));
    Waits { rx, probe }
}

impl Waits {
    /// Wait (bounded) until an event matching `pred` is waiting for space.
    pub async fn until(&mut self, pred: impl Fn(&RuntimeEvent) -> bool) -> RuntimeEvent {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let e = tokio::time::timeout_at(deadline, self.rx.recv())
                .await
                .expect("expected a backpressured event")
                .expect("probe closed");
            if pred(&e) {
                return e;
            }
        }
    }
}

fn call_turn(call: &CallId) -> u64 {
    call.0
        .strip_prefix('t')
        .and_then(|rest| rest.split('-').next())
        .and_then(|n| n.parse().ok())
        .expect("runtime call id")
}

/// Assert `TurnStarted(n) < every event of turn n < TurnFinished(n) < TurnStarted(n+1)`.
pub fn assert_turn_order(trace: &[RuntimeEvent]) {
    use turbo_rig_core::TurnId;
    let mut current: Option<u64> = None;
    for (i, e) in trace.iter().enumerate() {
        let owner = match e {
            RuntimeEvent::TurnStarted(TurnId(n)) => {
                assert_eq!(current, None, "#{i} {e:?} inside a turn: {trace:#?}");
                current = Some(*n);
                continue;
            }
            RuntimeEvent::TurnFinished {
                turn: TurnId(n), ..
            } => {
                assert_eq!(current, Some(*n), "#{i} {e:?} out of place: {trace:#?}");
                current = None;
                continue;
            }
            RuntimeEvent::TextDelta { turn, .. }
            | RuntimeEvent::AssistantMessage { turn, .. }
            | RuntimeEvent::ToolProposed { turn, .. }
            | RuntimeEvent::ToolFinished { turn, .. } => turn.0,
            RuntimeEvent::ToolStarted(call)
            | RuntimeEvent::ToolOutput { call, .. }
            | RuntimeEvent::ApprovalRequested(call)
            | RuntimeEvent::ApprovalDecision { id: call, .. } => call_turn(call),
            _ => continue,
        };
        assert_eq!(
            current,
            Some(owner),
            "#{i} {e:?} outside its turn: {trace:#?}"
        );
    }
}

/// With a paused clock (`start_paused`), resolves only once every runtime task is idle.
pub async fn quiescent() {
    tokio::time::sleep(Duration::from_secs(1)).await;
}
