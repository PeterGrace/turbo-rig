//! Built-in operations registered exclusively through the approval gate.

mod files;
pub mod sanitize;
mod search;
mod shell;
pub use shell::OutputChunk;

use crate::{
    AppError, CallId, Fingerprint, Limits,
    approval::{GuardedExecutor, SourceKind, ToolIdentity, ToolOutcome, ToolProposal},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

const NAMES: [&str; 7] = [
    "list_directory",
    "glob",
    "search",
    "read_file",
    "edit_file",
    "write_file",
    "shell",
];
/// Controller-owned registrations and shell cleanup/result tracking.
pub struct BuiltinTools {
    project: Arc<PathBuf>,
    limits: Limits,
    workers: Arc<shell::Workers>,
    proposals: Arc<Mutex<BTreeMap<CallId, ToolProposal>>>,
}
impl BuiltinTools {
    /// Register the built-ins with the guarded executor.
    /// # Errors
    /// Rejects invalid project, limits or registration state.
    pub fn register(
        executor: &GuardedExecutor,
        project: &Path,
        limits: &Limits,
    ) -> Result<Self, AppError> {
        let project = Arc::new(
            project
                .canonicalize()
                .map_err(|_| AppError::InvalidProposal)?,
        );
        let limits = limits.clone().validated()?;
        let workers = Arc::new(shell::Workers::default());
        let proposals = Arc::new(Mutex::new(BTreeMap::new()));
        for name in NAMES {
            let validation_proposals = proposals.clone();
            let backend_root = project.clone();
            let backend_limits = limits.clone();
            let backend_workers = workers.clone();
            let backend_proposals = proposals.clone();
            executor.register(
                identity(name),
                move |p| validate(&validation_proposals, p),
                move |p, cancel| {
                    let root = backend_root.clone();
                    let limits = backend_limits.clone();
                    let workers = backend_workers.clone();
                    let proposals = backend_proposals.clone();
                    Box::pin(
                        async move { execute(&root, &limits, workers, proposals, p, cancel).await },
                    )
                },
            )?;
        }
        Ok(Self {
            project,
            limits,
            workers,
            proposals,
        })
    }
    /// Construct a controller-owned exact proposal with canonical path preview.
    /// # Errors
    /// Rejects malformed input, inaccessible paths, duplicate IDs or exhausted proposal capacity.
    /// Release denied, cancelled or dropped proposals with `release_proposal`.
    pub fn proposal(
        &self,
        name: &str,
        id: &str,
        arguments: Value,
        cwd: PathBuf,
        config_generation: u64,
    ) -> Result<ToolProposal, AppError> {
        if !NAMES.contains(&name)
            || id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
            || cwd.as_os_str().as_bytes().len() > self.limits.evaluator_input_bytes
            || !serde_json::to_vec(&arguments)
                .is_ok_and(|bytes| bytes.len() <= self.limits.evaluator_input_bytes)
        {
            return Err(AppError::InvalidProposal);
        }
        let mut proposal = ToolProposal {
            id: CallId(id.into()),
            identity: identity(name),
            arguments,
            cwd,
            config_generation,
            preview: None,
        };
        proposal.preview = Some(preview(&self.project, &self.limits, &proposal)?);
        if proposal
            .preview
            .as_ref()
            .is_some_and(|s| s.len() > self.limits.evaluator_input_bytes)
        {
            return Err(AppError::InvalidProposal);
        }
        let mut proposals = self
            .proposals
            .lock()
            .map_err(|_| AppError::ApprovalUnavailable)?;
        if proposals.len() >= self.limits.tool_calls_per_turn
            || proposals.contains_key(&proposal.id)
        {
            return Err(AppError::ApprovalUnavailable);
        }
        proposals.insert(proposal.id.clone(), proposal.clone());
        Ok(proposal)
    }
    /// Release a proposal after its gate request ends without dispatch.
    pub fn release_proposal(&self, id: &CallId) -> bool {
        self.proposals
            .lock()
            .is_ok_and(|mut proposals| proposals.remove(id).is_some())
    }
    /// Set the bounded coalescible output channel; terminal results are not sent here.
    pub fn set_output_channel(&self, events: tokio::sync::mpsc::Sender<OutputChunk>) {
        self.workers.set_events(events);
    }
    /// Take a completed abandoned built-in result exactly once after the gate returned.
    pub fn take_result(&self, id: &CallId) -> Option<Value> {
        self.workers.take(id)
    }
    /// Take a completed shell result exactly once after the gate returned.
    pub fn take_shell_result(&self, id: &CallId) -> Option<Value> {
        self.workers.take(id)
    }
    /// Wait at most `timeout` for all dispatched built-in workers to finish cleanup.
    pub async fn drain(&self, timeout: Duration) -> bool {
        self.workers.drain(timeout).await
    }
}
fn identity(name: &str) -> ToolIdentity {
    let schema = match name {
        "list_directory" => "path:string;list entries",
        "glob" => "pattern:glob;match paths",
        "search" => "pattern:regex;search files",
        "read_file" => "path:string;read bounded text",
        "edit_file" => "path:string,old_text:string,new_text:string;replace unique text",
        "write_file" => "path:string,content:string,overwrite:bool;write text",
        "shell" => "command:string,cwd:string,timeout_ms?:integer;execute arbitrary shell command",
        _ => "invalid",
    };
    ToolIdentity {
        source_kind: SourceKind::Builtin,
        source_id: "builtin".into(),
        name: name.into(),
        source_fingerprint: Fingerprint(format!(
            "{:x}",
            Sha256::digest(b"turbo-rig builtins v1; shell=/bin/sh; no credentials")
        )),
        schema_fingerprint: Fingerprint(format!("{:x}", Sha256::digest(schema.as_bytes()))),
    }
}
fn args_match(args: &Value, required: &[&str], optional: &[&str]) -> bool {
    args.as_object().is_some_and(|m| {
        required.iter().all(|k| m.contains_key(*k))
            && m.keys()
                .all(|k| required.contains(&k.as_str()) || optional.contains(&k.as_str()))
    })
}
fn preview(root: &Path, limits: &Limits, p: &ToolProposal) -> Result<String, AppError> {
    let name = p.identity.name.as_str();
    let a = &p.arguments;
    let valid = match name {
        "read_file" | "list_directory" => {
            args_match(a, &["path"], &[]) && a["path"].as_str().is_some_and(|s| !s.is_empty())
        }
        "edit_file" => {
            args_match(a, &["path", "old_text", "new_text"], &[])
                && a["path"].is_string()
                && a["old_text"].as_str().is_some_and(|s| !s.is_empty())
                && a["new_text"].is_string()
        }
        "write_file" => {
            args_match(a, &["path", "content", "overwrite"], &[])
                && a["path"].is_string()
                && a["content"].is_string()
                && a["overwrite"].is_boolean()
        }
        "glob" => {
            args_match(a, &["pattern"], &[])
                && a["pattern"]
                    .as_str()
                    .is_some_and(|s| globset::Glob::new(s).is_ok())
        }
        "search" => {
            args_match(a, &["pattern"], &[])
                && a["pattern"]
                    .as_str()
                    .is_some_and(|s| regex::Regex::new(s).is_ok())
        }
        "shell" => {
            args_match(a, &["command", "cwd"], &["timeout_ms"])
                && a["command"].as_str().is_some_and(|s| !s.is_empty())
                && a["cwd"].as_str().is_some_and(|s| !s.is_empty())
                && a.get("timeout_ms").is_none_or(|v| {
                    v.as_u64()
                        .is_some_and(|n| n > 0 && Duration::from_millis(n) <= limits.shell)
                })
        }
        _ => false,
    };
    if !valid || p.cwd.canonicalize().ok().as_ref() != Some(&p.cwd) || !p.cwd.is_dir() {
        return Err(AppError::InvalidProposal);
    }
    if name == "shell" {
        let cwd = files::target(
            root,
            a["cwd"].as_str().ok_or(AppError::InvalidProposal)?,
            false,
        )?;
        if cwd != p.cwd {
            return Err(AppError::InvalidProposal);
        }
        return Ok(format!(
            "canonical cwd: {}\noutside project: {}",
            cwd.display(),
            !cwd.starts_with(root)
        ));
    }
    if name == "glob" || name == "search" {
        return Ok(format!(
            "canonical root: {}\noutside project: false",
            root.display()
        ));
    }
    files::preview(root, name, a, limits)
}
struct BoundDirectory {
    file: std::fs::File,
}

impl BoundDirectory {
    fn open(path: &Path) -> Result<Self, AppError> {
        use rustix::fs::{CWD, Mode, OFlags, openat};

        let fd = openat(
            CWD,
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| AppError::InvalidProposal)?;
        let file = std::fs::File::from(fd);
        let bound = Self { file };
        let metadata = bound
            .file
            .metadata()
            .map_err(|_| AppError::InvalidProposal)?;
        let proc_path = bound.path();
        let resolved = proc_path
            .canonicalize()
            .map_err(|_| AppError::InvalidProposal)?;
        let resolved_metadata =
            std::fs::metadata(&resolved).map_err(|_| AppError::InvalidProposal)?;
        // Refuse a substituted /proc fd path, not just a matching link target.
        let proc_metadata = std::fs::metadata(&proc_path).map_err(|_| AppError::InvalidProposal)?;
        if resolved != path
            || metadata.dev() != proc_metadata.dev()
            || metadata.ino() != proc_metadata.ino()
            || !metadata.is_dir()
            || metadata.dev() != resolved_metadata.dev()
            || metadata.ino() != resolved_metadata.ino()
        {
            return Err(AppError::InvalidProposal);
        }
        Ok(bound)
    }

    fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }
}

fn validate(
    proposals: &Mutex<BTreeMap<CallId, ToolProposal>>,
    p: &ToolProposal,
) -> Result<(), AppError> {
    let proposals = proposals
        .lock()
        .map_err(|_| AppError::ApprovalUnavailable)?;
    if proposals.get(&p.id) != Some(p) {
        return Err(AppError::InvalidProposal);
    }
    Ok(())
}
async fn execute(
    root: &Path,
    limits: &Limits,
    workers: Arc<shell::Workers>,
    proposals: Arc<Mutex<BTreeMap<CallId, ToolProposal>>>,
    p: ToolProposal,
    cancel: CancellationToken,
) -> Result<ToolOutcome, AppError> {
    tokio::task::yield_now().await;
    {
        let mut proposals = proposals
            .lock()
            .map_err(|_| AppError::ApprovalUnavailable)?;
        if proposals.get(&p.id) != Some(&p) {
            return Ok(ToolOutcome::Error);
        }
        proposals.remove(&p.id);
    }
    if cancel.is_cancelled() {
        return Ok(ToolOutcome::Cancelled);
    }
    let name = p.identity.name.as_str();
    if name == "shell" {
        let timeout = p
            .arguments
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .map(Duration::from_millis)
            .unwrap_or(limits.shell);
        return Ok(shell::execute(
            workers,
            p.id.clone(),
            p.arguments["command"].as_str().unwrap_or("").to_owned(),
            &p.cwd,
            timeout,
            limits.clone(),
            cancel,
        )
        .await);
    }
    let root = root.to_path_buf();
    let limits = limits.clone();
    let id = p.id.clone();
    if !workers.reserve(id.clone(), limits.tool_calls_per_turn) {
        return Ok(ToolOutcome::Error);
    }
    let worker_id = id.clone();
    let worker_store = workers.clone();
    let worker_cancel = cancel.child_token();
    struct CancelOnDrop(CancellationToken);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let guard = CancelOnDrop(worker_cancel.clone());
    let (tx, rx) = tokio::sync::oneshot::channel();
    workers.expect_thread(&id);
    let job = tokio::task::spawn_blocking(move || {
        let name = p.identity.name.as_str();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if p.preview.as_deref() != preview(&root, &limits, &p).ok().as_deref() {
                serde_json::json!({"error":"path_or_content_changed"})
            } else {
                match name {
                    "read_file" | "edit_file" | "write_file" => files::execute(
                        &root,
                        name,
                        &p.arguments,
                        &limits,
                        p.preview.as_deref().unwrap_or(""),
                        &worker_cancel,
                    ),
                    _ => search::execute(
                        &root,
                        name,
                        &p.arguments,
                        &limits,
                        &worker_cancel,
                        p.preview.as_deref().unwrap_or(""),
                    ),
                }
            }
        }))
        .unwrap_or_else(|_| serde_json::json!({"error":"worker_panicked"}));
        worker_store.finish(&worker_id, result.clone());
        let _ = tx.send(result);
    });
    workers.track_task(&id, job);
    let result = rx.await;
    drop(guard);
    Ok(match result {
        Ok(value) => match value.get("error").and_then(Value::as_str) {
            Some("cancelled") => ToolOutcome::Cancelled,
            Some(_) => ToolOutcome::Error,
            None => {
                let _ = workers.take(&id);
                ToolOutcome::Success(value)
            }
        },
        Err(_) => ToolOutcome::Error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        RuntimeEvent,
        approval::{ApprovalAction, ApprovalBroker, ApprovalMode},
        config::{
            CliOverrides, ConfigLoader, ConfigPaths, ConfigStore, EnvOverrides, SettingsPatch,
        },
    };
    use serde_json::json;

    fn fixture(
        mode: ApprovalMode,
        limits: Limits,
    ) -> (
        tempfile::TempDir,
        ApprovalBroker,
        GuardedExecutor,
        BuiltinTools,
        tokio::sync::mpsc::Receiver<RuntimeEvent>,
    ) {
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
        let (tx, rx) = tokio::sync::mpsc::channel(128);
        let broker =
            ApprovalBroker::new(paths.clone(), store, snapshot, tx, Duration::from_secs(3))
                .unwrap();
        let executor = GuardedExecutor::new(broker.clone());
        let tools = BuiltinTools::register(&executor, &paths.project_root, &limits).unwrap();
        (dir, broker, executor, tools, rx)
    }

    #[tokio::test]
    async fn stale_file_can_be_approved_but_cannot_be_mutated() {
        let (_dir, broker, executor, tools, mut events) =
            fixture(ApprovalMode::Ask, Limits::default());
        let root = tools.project.as_ref().clone();
        std::fs::write(root.join("file"), "original").unwrap();
        let proposal = tools
            .proposal(
                "write_file",
                "stale",
                json!({"path":"file","content":"replacement","overwrite":true}),
                root.clone(),
                broker.generation().unwrap(),
            )
            .unwrap();
        let id = proposal.id.clone();
        std::fs::write(root.join("file"), "changed").unwrap();
        let task = tokio::spawn(async move {
            executor
                .execute(proposal, CancellationToken::new())
                .await
                .unwrap()
        });
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match events.recv().await.unwrap() {
                    RuntimeEvent::ApprovalRequested(requested) => {
                        assert_eq!(requested, id);
                        break;
                    }
                    RuntimeEvent::ApprovalAttemptRejected { .. } => {
                        panic!("cached proposal was rejected before approval")
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        broker
            .resolve(&id, ApprovalAction::AllowOnce, false)
            .unwrap();
        assert!(!matches!(
            tokio::time::timeout(Duration::from_secs(3), task)
                .await
                .unwrap()
                .unwrap(),
            ToolOutcome::Success(_)
        ));
        assert_eq!(std::fs::read(root.join("file")).unwrap(), b"changed");
    }

    #[tokio::test]
    async fn forged_preview_is_rejected_even_when_it_matches_changed_disk() {
        let (_dir, broker, executor, tools, _events) =
            fixture(ApprovalMode::Dangerous, Limits::default());
        let root = tools.project.as_ref().clone();
        std::fs::write(root.join("file"), "original").unwrap();
        let mut proposal = tools
            .proposal(
                "write_file",
                "forged",
                json!({"path":"file","content":"replacement","overwrite":true}),
                root.clone(),
                broker.generation().unwrap(),
            )
            .unwrap();
        std::fs::write(root.join("file"), "changed").unwrap();
        proposal.preview = Some(preview(&root, &tools.limits, &proposal).unwrap());
        assert_eq!(
            executor
                .execute(proposal, CancellationToken::new())
                .await
                .unwrap(),
            ToolOutcome::Denied
        );
        assert_eq!(std::fs::read(root.join("file")).unwrap(), b"changed");
    }

    #[test]
    fn cached_proposal_requires_every_field_to_match() {
        let (_dir, broker, _executor, tools, _events) =
            fixture(ApprovalMode::Ask, Limits::default());
        let root = tools.project.as_ref().clone();
        let proposal = tools
            .proposal(
                "write_file",
                "exact",
                json!({"path":"file","content":"one","overwrite":false}),
                root,
                broker.generation().unwrap(),
            )
            .unwrap();
        assert!(validate(&tools.proposals, &proposal).is_ok());
        assert!(validate(&tools.proposals, &proposal).is_ok());
        let mut variants = Vec::new();
        let mut changed = proposal.clone();
        changed.id = CallId("other".into());
        variants.push(changed);
        let mut changed = proposal.clone();
        changed.identity.schema_fingerprint = Fingerprint("other".into());
        variants.push(changed);
        let mut changed = proposal.clone();
        changed.arguments["content"] = json!("two");
        variants.push(changed);
        let mut changed = proposal.clone();
        changed.cwd.push("other");
        variants.push(changed);
        let mut changed = proposal.clone();
        changed.config_generation += 1;
        variants.push(changed);
        let mut changed = proposal.clone();
        changed.preview = Some("forged".into());
        variants.push(changed);
        for changed in variants {
            assert!(validate(&tools.proposals, &changed).is_err());
        }
    }

    #[tokio::test]
    async fn completed_dispatch_releases_proposal_capacity() {
        let limits = Limits {
            tool_calls_per_turn: 1,
            ..Limits::default()
        };
        let (_dir, broker, executor, tools, _events) = fixture(ApprovalMode::Dangerous, limits);
        let root = tools.project.as_ref().clone();
        let proposal = tools
            .proposal(
                "write_file",
                "first",
                json!({"path":"file","content":"one","overwrite":false}),
                root.clone(),
                broker.generation().unwrap(),
            )
            .unwrap();
        assert!(matches!(
            executor
                .execute(proposal, CancellationToken::new())
                .await
                .unwrap(),
            ToolOutcome::Success(_)
        ));
        assert!(
            tools
                .proposal(
                    "write_file",
                    "second",
                    json!({"path":"other","content":"two","overwrite":false}),
                    root,
                    broker.generation().unwrap()
                )
                .is_ok()
        );
    }

    #[test]
    fn pending_proposals_are_bounded_and_cannot_be_replaced() {
        let limits = Limits {
            tool_calls_per_turn: 1,
            ..Limits::default()
        };
        let (_dir, broker, _executor, tools, _events) = fixture(ApprovalMode::Ask, limits);
        let root = tools.project.as_ref().clone();
        let args = json!({"path":"file","content":"one","overwrite":false});
        tools
            .proposal(
                "write_file",
                "first",
                args,
                root.clone(),
                broker.generation().unwrap(),
            )
            .unwrap();
        assert!(
            tools
                .proposal(
                    "write_file",
                    "first",
                    json!({"path":"file","content":"two","overwrite":false}),
                    root.clone(),
                    broker.generation().unwrap()
                )
                .is_err()
        );
        assert!(
            tools
                .proposal(
                    "write_file",
                    "second",
                    json!({"path":"other","content":"two","overwrite":false}),
                    root,
                    broker.generation().unwrap()
                )
                .is_err()
        );
    }
}
