use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{approval::*, config::*, *};

pub struct Fixture {
    pub _dir: tempfile::TempDir,
    pub paths: ConfigPaths,
    pub broker: ApprovalBroker,
    pub executor: Arc<GuardedExecutor>,
    pub events: mpsc::Receiver<RuntimeEvent>,
    pub calls: Arc<AtomicUsize>,
}
impl Fixture {
    pub fn new(mode: ApprovalMode, capacity: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let global = dir.path().join("global");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&global).unwrap();
        let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
        let env = EnvOverrides {
            patch: SettingsPatch {
                approval_mode: Some(mode),
                ..Default::default()
            },
        };
        let cli = CliOverrides::default();
        let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
        let store = ConfigStore::new(paths.clone(), env, cli, snapshot.clone());
        let (events_tx, events) = mpsc::channel(capacity);
        let broker = ApprovalBroker::new(
            paths.clone(),
            store,
            snapshot,
            events_tx,
            Duration::from_secs(2),
        )
        .unwrap();
        let executor = Arc::new(GuardedExecutor::new(broker.clone()));
        let calls = Arc::new(AtomicUsize::new(0));
        let f = Self {
            _dir: dir,
            paths,
            broker,
            executor,
            events,
            calls,
        };
        f.register(identity("server-a", "read"));
        f
    }
    pub fn register(&self, identity: ToolIdentity) {
        let calls = self.calls.clone();
        self.executor
            .register(
                identity,
                |p| {
                    if p.arguments
                        .get("path")
                        .and_then(serde_json::Value::as_str)
                        .is_none()
                    {
                        return Err(AppError::InvalidProposal);
                    }
                    Ok(())
                },
                move |_, _| {
                    let calls = calls.clone();
                    Box::pin(async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(ToolOutcome::Success(serde_json::json!({"ok":true})))
                    })
                },
            )
            .unwrap();
    }
    pub fn proposal(&self, id: &str) -> ToolProposal {
        ToolProposal {
            id: CallId(id.into()),
            identity: identity("server-a", "read"),
            arguments: serde_json::json!({"path":"file"}),
            cwd: self.paths.project_root.clone(),
            config_generation: self.broker.generation().unwrap(),
            preview: None,
        }
    }
    pub fn start(
        &self,
        p: ToolProposal,
        cancel: CancellationToken,
    ) -> tokio::task::JoinHandle<Result<ToolOutcome, AppError>> {
        let executor = self.executor.clone();
        tokio::spawn(async move { executor.execute(p, cancel).await })
    }
    pub async fn requested(&mut self) -> CallId {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let RuntimeEvent::ApprovalRequested(id) =
                tokio::time::timeout_at(deadline, self.events.recv())
                    .await
                    .unwrap()
                    .unwrap()
            {
                return id;
            }
        }
    }
    pub fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}
pub fn identity(source: &str, name: &str) -> ToolIdentity {
    ToolIdentity {
        source_kind: SourceKind::Mcp,
        source_id: source.into(),
        name: name.into(),
        source_fingerprint: Fingerprint("endpoint-v1".into()),
        schema_fingerprint: Fingerprint("schema-description-v1".into()),
    }
}
pub async fn outcome(job: tokio::task::JoinHandle<Result<ToolOutcome, AppError>>) -> ToolOutcome {
    tokio::time::timeout(Duration::from_secs(3), job)
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}
