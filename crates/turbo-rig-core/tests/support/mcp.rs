//! Fake MCP servers (SDK based) and a rig wiring a manager to a real guarded executor.
//! No network beyond loopback, no credentials.
#![allow(dead_code)]

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use rmcp::{
    ServiceExt,
    handler::server::ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::{Peer, RequestContext, RoleServer},
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{approval::*, config::*, mcp::*, *};

/// libtest treats unknown positionals as extra name filters, so this selects nothing.
pub const MARKER: &str = "mcp_fake_server_marker";
pub const WAIT: Duration = Duration::from_secs(10);

/// Behaviour shared by every session of one fake server.
pub struct Fake {
    pub pages: Mutex<Vec<Vec<String>>>,
    /// Every page returns the same non-empty cursor.
    pub repeat_cursor: Mutex<bool>,
    pub reads: AtomicUsize,
    pub writes: AtomicUsize,
    /// `hold` blocks inside the call until released; `entered` signals arrival.
    pub entered: Notify,
    pub release: Notify,
    pub peers: Mutex<VecDeque<Peer<RoleServer>>>,
    pub list_calls: AtomicUsize,
    /// `Authorization` header of every HTTP request, as received.
    pub auth: Mutex<Vec<String>>,
    /// Stdio fixture: exit the process shortly after answering `tools/list`.
    pub exit_after_list: std::sync::atomic::AtomicBool,
}

impl Fake {
    pub fn new(pages: &[&[&str]]) -> Arc<Self> {
        Arc::new(Self {
            pages: Mutex::new(
                pages
                    .iter()
                    .map(|p| p.iter().map(|s| (*s).to_owned()).collect())
                    .collect(),
            ),
            repeat_cursor: Mutex::new(false),
            reads: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            entered: Notify::new(),
            release: Notify::new(),
            peers: Mutex::new(VecDeque::new()),
            list_calls: AtomicUsize::new(0),
            auth: Mutex::new(Vec::new()),
            exit_after_list: std::sync::atomic::AtomicBool::new(false),
        })
    }
    pub fn set_pages(&self, pages: &[&[&str]]) {
        *self.pages.lock().unwrap() = pages
            .iter()
            .map(|p| p.iter().map(|s| (*s).to_owned()).collect())
            .collect();
    }
    pub fn writes(&self) -> usize {
        self.writes.load(Ordering::SeqCst)
    }
    pub async fn notify_changed(&self) {
        let peers: Vec<_> = self.peers.lock().unwrap().iter().cloned().collect();
        for peer in peers {
            let _ = peer.notify_tool_list_changed().await;
        }
    }
}

fn tool(name: &str) -> Tool {
    let schema = json!({"type":"object","properties":{"value":{"type":"string"}}});
    let mut tool = Tool::new(
        name.to_owned(),
        format!("fake tool {name}"),
        schema.as_object().unwrap().clone(),
    );
    tool.output_schema = None;
    tool
}

#[derive(Clone)]
pub struct Handler(pub Arc<Fake>);

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
    }

    async fn initialize(
        &self,
        request: rmcp::model::InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::InitializeResult, ErrorData> {
        context.peer.set_peer_info(request.clone());
        self.0.peers.lock().unwrap().push_back(context.peer.clone());
        Ok(self.get_info())
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.0.list_calls.fetch_add(1, Ordering::SeqCst);
        let index: usize = request
            .and_then(|r| r.cursor)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let pages = self.0.pages.lock().unwrap().clone();
        let repeat = *self.0.repeat_cursor.lock().unwrap();
        let names = if repeat {
            // A fresh name per call, so only the cursor (not a duplicate) can stop the loop.
            vec![format!("t{}", self.0.list_calls.load(Ordering::SeqCst))]
        } else {
            pages.get(index).cloned().unwrap_or_default()
        };
        let mut result = ListToolsResult::with_all_items(names.iter().map(|n| tool(n)).collect());
        if repeat {
            result.next_cursor = Some("same".into());
        } else if index + 1 < pages.len() {
            result.next_cursor = Some((index + 1).to_string());
        }
        if self.0.exit_after_list.load(Ordering::SeqCst) {
            tokio::spawn(async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                std::process::exit(0);
            });
        }
        Ok(result)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let value = request
            .arguments
            .as_ref()
            .and_then(|a| a.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let result = match request.name.as_ref() {
            "read" => {
                self.0.reads.fetch_add(1, Ordering::SeqCst);
                CallToolResult::success(vec![ContentBlock::text(format!("read:{value}"))])
            }
            "structured" => CallToolResult::structured(json!({"answer": 42, "echo": value})),
            "image" => CallToolResult::success(vec![ContentBlock::image("aGk=", "image/png")]),
            "fail" => CallToolResult::error(vec![ContentBlock::text("tool failed")]),
            "rpc_error" => return Err(ErrorData::invalid_params("bad arguments", None)),
            "write" | "hold_write" => {
                self.0.writes.fetch_add(1, Ordering::SeqCst);
                if request.name == "hold_write" {
                    self.0.entered.notify_one();
                    self.0.release.notified().await;
                }
                CallToolResult::success(vec![ContentBlock::text("written")])
            }
            "pid" => {
                CallToolResult::success(vec![ContentBlock::text(std::process::id().to_string())])
            }
            _ => return Err(ErrorData::invalid_params("unknown tool", None)),
        };
        Ok(result.into())
    }
}

/// An in-process Streamable HTTP server on a loopback port.
pub struct HttpServer {
    pub fake: Arc<Fake>,
    pub url: String,
    stop: CancellationToken,
}

impl HttpServer {
    pub async fn start(fake: Arc<Fake>) -> Self {
        let stop = CancellationToken::new();
        let state = fake.clone();
        let service = StreamableHttpService::new(
            move || Ok(Handler(state.clone())),
            Arc::new(LocalSessionManager::default()),
            StreamableHttpServerConfig::default().with_cancellation_token(stop.child_token()),
        );
        let seen = fake.clone();
        let router =
            axum::Router::new()
                .nest_service("/mcp", service)
                .layer(axum::middleware::from_fn(
                    move |request: axum::extract::Request, next: axum::middleware::Next| {
                        let seen = seen.clone();
                        async move {
                            if let Some(value) = request.headers().get("authorization") {
                                seen.auth
                                    .lock()
                                    .unwrap()
                                    .push(value.to_str().unwrap_or("").to_owned());
                            }
                            next.run(request).await
                        }
                    },
                ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let token = stop.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { token.cancelled().await })
                .await;
        });
        Self { fake, url, stop }
    }
}
impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// Run as the stdio server when the marker argument is present; returns otherwise.
/// Each fake-server test is a normal test that re-executes the test binary.
pub async fn stdio_server_main(pages: &[&[&str]]) -> bool {
    if !std::env::args().any(|a| a == MARKER) {
        return false;
    }
    eprintln!("fake server booting token=sk-test-secret-123456");
    let args: Vec<String> = std::env::args().collect();
    if let Some(file) = args.iter().find_map(|a| a.strip_prefix("descendant=")) {
        // A long-lived descendant that ignores TERM and outlives this server.
        // Deliberately never waited on: it must outlive this server.
        #[allow(clippy::zombie_processes)]
        let _descendant = std::process::Command::new("sh")
            .args([
                "-c",
                "trap '' TERM; echo $$ > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; exec sleep 300",
                "sh",
                file,
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
    }
    let fake = Fake::new(pages);
    fake.exit_after_list
        .store(args.iter().any(|a| a == "die_after_list"), Ordering::SeqCst);
    let service = Handler(fake)
        .serve((tokio::io::stdin(), tokio::io::stdout()))
        .await
        .unwrap();
    let _ = service.waiting().await;
    true
}

/// A server entry for `mcp.json` that re-executes this test binary as the server.
pub fn stdio_entry(test_name: &str, extra: &[&str]) -> Value {
    let exe = std::env::current_exe().unwrap();
    let mut args = vec!["--exact", test_name, "--nocapture", MARKER];
    args.extend_from_slice(extra);
    json!({"transport":"stdio","command":exe.to_str().unwrap(),"args":args})
}

/// As [`stdio_entry`], for a differently named fixture test.
pub fn stdio_entry_with(test_name: &str, extra: &[&str]) -> Value {
    stdio_entry(test_name, extra)
}

pub fn http_entry(url: &str) -> Value {
    json!({"transport":"http","url":url})
}

/// A manager and a real guarded executor over a temporary configuration.
pub struct Rig {
    pub dir: tempfile::TempDir,
    pub paths: ConfigPaths,
    pub broker: ApprovalBroker,
    pub executor: GuardedExecutor,
    pub manager: McpManager,
    pub events: mpsc::Receiver<RuntimeEvent>,
    pub snapshot: ConfigSnapshot,
}

impl Rig {
    pub fn new(servers: Value, limits: LimitsPatch) -> Self {
        Self::with(servers, limits, None)
    }
    pub fn with(servers: Value, limits: LimitsPatch, project_servers: Option<Value>) -> Self {
        Self::build(servers, limits, project_servers, 1024, None)
    }
    /// A rig whose manager takes bearer tokens from `credentials`.
    pub fn with_credentials(
        servers: Value,
        limits: LimitsPatch,
        credentials: std::sync::Arc<dyn CredentialSource>,
    ) -> Self {
        Self::build(servers, limits, None, 1024, Some(credentials))
    }
    /// A rig whose event queue holds `capacity` events, to force backpressure.
    pub fn with_capacity(servers: Value, limits: LimitsPatch, capacity: usize) -> Self {
        Self::build(servers, limits, None, capacity, None)
    }
    fn build(
        servers: Value,
        limits: LimitsPatch,
        project_servers: Option<Value>,
        capacity: usize,
        credentials: Option<std::sync::Arc<dyn CredentialSource>>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let global = dir.path().join("global");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&global).unwrap();
        std::fs::write(
            global.join("mcp.json"),
            json!({ "mcpServers": servers }).to_string(),
        )
        .unwrap();
        if let Some(servers) = project_servers {
            std::fs::create_dir_all(project.join(".turbo-rig")).unwrap();
            std::fs::write(
                project.join(".turbo-rig/mcp.json"),
                json!({ "mcpServers": servers }).to_string(),
            )
            .unwrap();
        }
        let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
        let env = EnvOverrides {
            patch: SettingsPatch {
                approval_mode: Some(ApprovalMode::Ask),
                limits: Some(limits),
                ..Default::default()
            },
        };
        let cli = CliOverrides::default();
        let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
        let store = ConfigStore::new(paths.clone(), env, cli, snapshot.clone());
        let (tx, events) = mpsc::channel(capacity);
        let broker = ApprovalBroker::new(
            paths.clone(),
            store,
            snapshot.clone(),
            tx.clone(),
            Duration::from_secs(5),
        )
        .unwrap();
        let executor = GuardedExecutor::new(broker.clone());
        let manager = match credentials {
            Some(credentials) => McpManager::with_credentials(&snapshot, tx, credentials).unwrap(),
            None => McpManager::new(&snapshot, tx).unwrap(),
        };
        manager.bind(executor.clone()).unwrap();
        Self {
            dir,
            paths,
            broker,
            executor,
            manager,
            events,
            snapshot,
        }
    }

    pub fn id(name: &str) -> ServerId {
        ServerId(name.into())
    }

    pub async fn connect(&self, name: &str) -> Result<(), AppError> {
        self.manager
            .connect(&Self::id(name), CancellationToken::new())
            .await
    }

    pub fn registration(&self, model_name: &str) -> GuardedToolRegistration {
        self.manager
            .resolve(model_name)
            .unwrap_or_else(|| panic!("no tool {model_name}: {:?}", self.names()))
    }

    pub fn names(&self) -> Vec<String> {
        self.manager
            .tools()
            .into_iter()
            .map(|t| t.model_name)
            .collect()
    }

    pub fn proposal(&self, id: &str, model_name: &str, arguments: Value) -> ToolProposal {
        ToolProposal {
            id: CallId(id.into()),
            identity: self.registration(model_name).identity,
            arguments,
            cwd: self.paths.project_root.clone(),
            config_generation: self.broker.generation().unwrap(),
            preview: None,
        }
    }

    pub fn start(
        &self,
        proposal: ToolProposal,
    ) -> tokio::task::JoinHandle<Result<ToolOutcome, AppError>> {
        let executor = self.executor.clone();
        tokio::spawn(async move { executor.execute(proposal, CancellationToken::new()).await })
    }

    /// Wait for the next approval request.
    pub async fn requested(&mut self) -> CallId {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let event = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .expect("timed out waiting for an approval request")
                .expect("event stream closed");
            if let RuntimeEvent::ApprovalRequested(id) = event {
                return id;
            }
        }
    }

    pub fn allow_once(&self, id: &CallId) {
        self.broker
            .resolve(id, ApprovalAction::AllowOnce, false)
            .unwrap();
    }

    /// Request, approve once, and return the outcome.
    pub async fn call(&mut self, id: &str, model_name: &str, arguments: Value) -> ToolOutcome {
        let job = self.start(self.proposal(id, model_name, arguments));
        let call = self.requested().await;
        self.allow_once(&call);
        done(job).await
    }

    /// Wait until `pred` holds for the server's status.
    pub async fn until(&self, name: &str, pred: impl Fn(&ServerStatus) -> bool) -> ServerStatus {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Some(status) = self.manager.status(&Self::id(name))
                && pred(&status)
            {
                return status;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "status never matched: {:?}",
                self.manager.status(&Self::id(name))
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

pub async fn done(job: tokio::task::JoinHandle<Result<ToolOutcome, AppError>>) -> ToolOutcome {
    tokio::time::timeout(WAIT, job)
        .await
        .expect("call did not settle")
        .unwrap()
        .unwrap()
}

pub fn fast() -> LimitsPatch {
    LimitsPatch {
        mcp_request_seconds: Some(5),
        shutdown_grace_seconds: Some(1),
        ..Default::default()
    }
}

/// Whether a process exists and is not a zombie.
pub fn alive(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|stat| {
            stat.rsplit(')')
                .next()
                .is_some_and(|rest| !rest.trim_start().starts_with('Z'))
        })
        .unwrap_or(false)
}

/// Wait (bounded) until the file holds a PID.
pub async fn read_pid(path: &std::path::Path) -> String {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text.trim().to_owned();
        }
        assert!(tokio::time::Instant::now() < deadline, "no pid file");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
