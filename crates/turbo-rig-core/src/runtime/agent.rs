//! Rig agent construction. Every model-visible tool is a guarded closure: it can only
//! build an exact proposal and submit it to the single `GuardedExecutor`. Raw built-in
//! backends stay private to `BuiltinTools`; no other dispatch path is registered.

use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use rig_agent::{Agent, AgentBuilder};
use rig_core::{
    driver::DynModel,
    message::ToolName,
    operation::Completion,
    tool::{DynamicTool, ToolExecutionError, ToolOutput},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    Hub,
    history::{Finished, FinishedMap},
};
use crate::{
    AppError, CallId, Limits, RuntimeEvent, ToolStatus, TurnId,
    approval::{ApprovalBroker, GuardedExecutor, ToolOutcome, ToolProposal},
    config::{ConfigPaths, ConfigSnapshot, ConfigStore, ToolSet},
    mcp::{GuardedToolRegistration, McpManager},
    tools::{BuiltinTools, OutputChunk},
};

/// Introduction used when no custom system prompt is configured.
const CODING_INTRO: &str = "You are a coding agent working in the user's project. Paths are \
relative to the project root.";

/// Appended whenever tools are offered, so a custom prompt cannot drop it.
const TOOL_GUIDANCE: &str = "Every tool call needs the user's approval and may be refused; \
if a call is denied, do not retry it unless asked. If a result says the outcome is uncertain, \
verify the state with a read-only tool before acting again; never repeat it blindly.";

/// The system prompt for a turn: the custom prompt verbatim, else the coding intro; tool
/// guidance follows whenever tools are offered. With no tools a custom prompt is sent alone.
pub(super) fn compose_preamble(custom: Option<&str>, tools: ToolSet) -> String {
    let intro = custom.unwrap_or(CODING_INTRO);
    match tools {
        ToolSet::All => format!("{intro} {TOOL_GUIDANCE}"),
        ToolSet::None => intro.to_owned(),
    }
}

struct Spec {
    name: &'static str,
    description: &'static str,
    schema: fn() -> Value,
}

fn object(required: &[&str], properties: Value) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

const SPECS: [Spec; 7] = [
    Spec {
        name: "list_directory",
        description: "List the entries of a directory.",
        schema: || object(&["path"], json!({"path":{"type":"string"}})),
    },
    Spec {
        name: "glob",
        description: "Find files by glob pattern, skipping hidden and ignored entries.",
        schema: || object(&["pattern"], json!({"pattern":{"type":"string"}})),
    },
    Spec {
        name: "search",
        description: "Search file contents with a regular expression.",
        schema: || object(&["pattern"], json!({"pattern":{"type":"string"}})),
    },
    Spec {
        name: "read_file",
        description: "Read a bounded UTF-8 text file.",
        schema: || object(&["path"], json!({"path":{"type":"string"}})),
    },
    Spec {
        name: "edit_file",
        description: "Replace one exact, unique occurrence of text in a file.",
        schema: || {
            object(
                &["path", "old_text", "new_text"],
                json!({"path":{"type":"string"},"old_text":{"type":"string"},"new_text":{"type":"string"}}),
            )
        },
    },
    Spec {
        name: "write_file",
        description: "Write a text file; overwriting needs overwrite=true.",
        schema: || {
            object(
                &["path", "content", "overwrite"],
                json!({"path":{"type":"string"},"content":{"type":"string"},"overwrite":{"type":"boolean"}}),
            )
        },
    },
    Spec {
        name: "shell",
        description: "Run a shell command in a working directory; unrestricted host access.",
        schema: || {
            object(
                &["command", "cwd"],
                json!({"command":{"type":"string"},"cwd":{"type":"string"},"timeout_ms":{"type":"integer"}}),
            )
        },
    },
];

/// Approval, executor, and built-in tools bound to one configuration generation and session.
pub(super) struct Host {
    pub broker: ApprovalBroker,
    pub executor: GuardedExecutor,
    pub builtin: BuiltinTools,
    /// MCP connections; their tools exist only as registrations in `executor`.
    pub mcp: McpManager,
    /// Sign-in service shared by every generation, when the program provides one.
    pub oauth: Option<crate::auth::OAuthService>,
    pub project_root: PathBuf,
    pub limits: Limits,
    /// Custom system prompt from this generation's settings, if any.
    pub system_prompt: Option<String>,
    /// Tool set offered to the model.
    pub tools: ToolSet,
    /// Calls whose incremental output may still be forwarded.
    outputs: Arc<OpenOutputs>,
}

/// Calls dispatched and not yet finished. Output is forwarded only while its call is open,
/// and the call is closed before its `ToolFinished` is sent, so no `ToolOutput` follows
/// the terminal event (nor, therefore, its `TurnFinished`).
#[derive(Default)]
pub(super) struct OpenOutputs(Mutex<BTreeSet<CallId>>);

impl OpenOutputs {
    pub(super) fn open(&self, call: &CallId) {
        if let Ok(mut open) = self.0.lock() {
            open.insert(call.clone());
        }
    }
    pub(super) fn close(&self, call: &CallId) {
        if let Ok(mut open) = self.0.lock() {
            open.remove(call);
        }
    }
    /// Forward one chunk best-effort; the lock makes the check and the send one step.
    pub(super) fn forward(&self, hub: &Hub, chunk: OutputChunk) {
        if let Ok(open) = self.0.lock()
            && open.contains(&chunk.id)
        {
            hub.lossy(RuntimeEvent::ToolOutput {
                call: chunk.id,
                stderr: chunk.stderr,
                text: chunk.text,
            });
        }
    }
}

impl Host {
    /// Build the gate and register built-ins. Broker events and shell output flow to `hub`.
    pub(super) fn new(
        paths: &ConfigPaths,
        store: ConfigStore,
        snapshot: ConfigSnapshot,
        hub: &Hub,
        approval_deadline: std::time::Duration,
        oauth: Option<crate::auth::OAuthService>,
    ) -> Result<Self, AppError> {
        let broker = ApprovalBroker::new(
            paths.clone(),
            store,
            snapshot.clone(),
            hub.tx.clone(),
            approval_deadline,
        )?;
        let executor = GuardedExecutor::new(broker.clone());
        let limits = snapshot.settings.limits.clone();
        let builtin = BuiltinTools::register(&executor, &paths.project_root, &limits)?;
        let mcp = match &oauth {
            Some(service) => {
                service.configure(&snapshot);
                McpManager::with_credentials(&snapshot, hub.tx.clone(), Arc::new(service.clone()))?
            }
            None => McpManager::new(&snapshot, hub.tx.clone())?,
        };
        mcp.bind(executor.clone())?;
        let (tx, mut rx) = mpsc::channel::<OutputChunk>(limits.control_events);
        builtin.set_output_channel(tx);
        let pump = hub.clone();
        let outputs = Arc::new(OpenOutputs::default());
        let open = outputs.clone();
        tokio::spawn(async move {
            while let Some(chunk) = rx.recv().await {
                // Incremental output may be dropped; the terminal result is authoritative.
                open.forward(&pump, chunk);
            }
        });
        Ok(Self {
            broker,
            executor,
            builtin,
            mcp,
            oauth,
            project_root: paths.project_root.clone(),
            limits,
            system_prompt: snapshot.settings.system_prompt.clone(),
            tools: snapshot.settings.tools,
            outputs,
        })
    }

    /// Stop forwarding output for `call`; call before emitting its `ToolFinished`.
    pub(super) fn close_output(&self, call: &CallId) {
        self.outputs.close(call);
    }
}

/// What a model-visible tool body proposes.
enum Target {
    Builtin(&'static str),
    Mcp(GuardedToolRegistration),
}

/// Per-turn context shared by the guarded tool closures and the turn driver.
#[derive(Clone)]
pub(super) struct ToolCtx {
    pub host: Arc<Host>,
    pub hub: Hub,
    pub turn: TurnId,
    pub cancel: CancellationToken,
    /// Runtime identity of the call the driver just announced; consumed by exactly one body.
    pub slot: Arc<Mutex<Option<CallId>>>,
    pub finished: Arc<FinishedMap>,
    /// Calls handed to the executor. A started call that never got here did not run.
    pub dispatched: Arc<Mutex<BTreeSet<CallId>>>,
}

fn kind(status: ToolStatus, content: String) -> ToolExecutionError {
    match status {
        ToolStatus::Denied => ToolExecutionError::refused(content),
        ToolStatus::Cancelled => ToolExecutionError::cancelled(content),
        ToolStatus::TimedOut => ToolExecutionError::timeout(content),
        _ => ToolExecutionError::other(content),
    }
}

impl ToolCtx {
    async fn finish(&self, call: &CallId, status: ToolStatus, content: String) {
        self.host.close_output(call);
        if let Ok(mut map) = self.finished.lock() {
            map.insert(
                call.clone(),
                Finished {
                    status,
                    content: content.clone(),
                    emitted: false,
                },
            );
        }
        self.hub
            .control(RuntimeEvent::ToolFinished {
                turn: self.turn,
                call: call.clone(),
                status,
                content,
            })
            .await;
        // Only after the send completed: a cancelled send leaves it for settlement to emit.
        if let Ok(mut map) = self.finished.lock()
            && let Some(f) = map.get_mut(call)
        {
            f.emitted = true;
        }
    }

    fn cwd(&self, name: &str, args: &Value) -> Option<PathBuf> {
        if name != "shell" {
            return Some(self.host.project_root.clone());
        }
        let requested = PathBuf::from(args.get("cwd")?.as_str()?);
        let path = if requested.is_absolute() {
            requested
        } else {
            self.host.project_root.join(requested)
        };
        path.canonicalize().ok()
    }

    /// Build the exact proposal for an MCP tool: its registered identity, the arguments the
    /// model gave, the project directory, and a preview naming the server (the actual
    /// arguments are shown by the approval inspector from the proposal itself).
    fn mcp_proposal(
        &self,
        call: &CallId,
        registration: &GuardedToolRegistration,
        args: Value,
    ) -> Option<ToolProposal> {
        let limits = &self.host.limits;
        if serde_json::to_vec(&args).ok()?.len() > limits.evaluator_input_bytes {
            return None;
        }
        Some(ToolProposal {
            id: call.clone(),
            identity: registration.identity.clone(),
            arguments: args,
            cwd: self.host.project_root.clone(),
            config_generation: self.host.broker.generation().ok()?,
            preview: Some(format!(
                "MCP server {}, tool {} (side effects are decided by the server)",
                registration.server.0, registration.identity.name
            )),
        })
    }

    async fn run(&self, target: Target, args: Value) -> Result<ToolOutput, ToolExecutionError> {
        let host = &self.host;
        let name = match &target {
            Target::Builtin(name) => (*name).to_owned(),
            Target::Mcp(registration) => registration.model_name.clone(),
        };
        let Some(call) = self.slot.lock().ok().and_then(|mut s| s.take()) else {
            // The body ran without the driver announcing a call: never reach the gate.
            return Err(ToolExecutionError::refused(
                "tool call was not announced by the runtime",
            ));
        };
        let proposal = match &target {
            Target::Builtin(name) => self.cwd(name, &args).and_then(|cwd| {
                let generation = host.broker.generation().ok()?;
                host.builtin
                    .proposal(name, &call.0, args, cwd, generation)
                    .ok()
            }),
            Target::Mcp(registration) => self.mcp_proposal(&call, registration, args),
        };
        let Some(proposal) = proposal else {
            let content = "invalid tool arguments or proposal capacity exhausted".to_owned();
            self.finish(&call, ToolStatus::Error, content.clone()).await;
            return Err(ToolExecutionError::invalid_args(content));
        };
        self.hub
            .control(RuntimeEvent::ToolProposed {
                turn: self.turn,
                call: call.clone(),
                tool: name,
            })
            .await;
        if let Ok(mut dispatched) = self.dispatched.lock() {
            dispatched.insert(call.clone());
        }
        host.outputs.open(&call);
        let outcome = host.executor.execute(proposal, self.cancel.clone()).await;
        host.builtin.release_proposal(&call);
        let outcome = outcome.unwrap_or(ToolOutcome::Error);
        let (status, content) = match outcome {
            ToolOutcome::Success(value) => (ToolStatus::Success, value.to_string()),
            other => {
                // Non-success after dispatch: wait for owned cleanup, then take its detail once.
                host.builtin.drain(host.limits.shutdown_grace).await;
                let detail = host
                    .builtin
                    .take_result(&call)
                    .map(|v| format!(" detail: {v}"))
                    .unwrap_or_default();
                let (status, text) = describe(&other);
                (status, format!("{text}{detail}"))
            }
        };
        self.finish(&call, status, content.clone()).await;
        if status == ToolStatus::Success {
            Ok(ToolOutput::text(content))
        } else {
            Err(kind(status, content))
        }
    }
}

/// Fixed model-visible wording for a non-success outcome; never backend error text.
pub(super) fn describe(outcome: &ToolOutcome) -> (ToolStatus, &'static str) {
    match outcome {
        ToolOutcome::Denied => (
            ToolStatus::Denied,
            "denied by policy or the user; do not retry unless asked",
        ),
        ToolOutcome::Cancelled => (ToolStatus::Cancelled, "cancelled before it ran"),
        ToolOutcome::TimedOut => (ToolStatus::TimedOut, "timed out; owned cleanup confirmed"),
        ToolOutcome::Uncertain => (
            ToolStatus::Uncertain,
            "outcome uncertain: it may have run; verify state and do not repeat it blindly",
        ),
        _ => (ToolStatus::Error, "the tool failed"),
    }
}

/// Build an agent whose only tools are the guarded closures for `ctx`.
pub(super) fn build_agent(model: DynModel<Completion>, ctx: &ToolCtx) -> Agent {
    let host = &ctx.host;
    let preamble = compose_preamble(host.system_prompt.as_deref(), host.tools);
    if host.tools == ToolSet::None {
        return AgentBuilder::new(model).preamble(&preamble).build();
    }
    let mut tools = SPECS
        .iter()
        .filter_map(|spec| {
            let name = ToolName::new(spec.name).ok()?;
            let ctx = ctx.clone();
            let tool_name = spec.name;
            Some(DynamicTool::new(
                name,
                spec.description,
                (spec.schema)(),
                move |args| {
                    let ctx = ctx.clone();
                    Box::pin(async move { ctx.run(Target::Builtin(tool_name), args).await })
                },
            ))
        })
        .collect::<Vec<_>>();
    // MCP tools are listed for this turn; each body can only submit a proposal to the gate.
    tools.extend(ctx.host.mcp.tools().into_iter().filter_map(|registration| {
        let name = ToolName::new(registration.model_name.clone()).ok()?;
        let ctx = ctx.clone();
        let description = registration.description.clone();
        let schema = registration.input_schema.clone();
        Some(DynamicTool::new(name, description, schema, move |args| {
            let ctx = ctx.clone();
            let registration = registration.clone();
            Box::pin(async move { ctx.run(Target::Mcp(registration), args).await })
        }))
    }));
    AgentBuilder::new(model)
        .preamble(&preamble)
        .dynamic_tools(tools)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preamble_composition() {
        // The default is the long-standing wording, unchanged.
        assert_eq!(
            compose_preamble(None, ToolSet::All),
            "You are a coding agent working in the user's project. Paths are relative to the \
project root. Every tool call needs the user's approval and may be refused; if a call is \
denied, do not retry it unless asked. If a result says the outcome is uncertain, verify the \
state with a read-only tool before acting again; never repeat it blindly."
        );
        assert_eq!(
            compose_preamble(Some("Be Pip."), ToolSet::All),
            format!("Be Pip. {TOOL_GUIDANCE}")
        );
        assert_eq!(compose_preamble(Some("Be Pip."), ToolSet::None), "Be Pip.");
        assert_eq!(compose_preamble(None, ToolSet::None), CODING_INTRO);
    }

    #[tokio::test]
    async fn output_is_forwarded_only_while_its_call_is_open() {
        let (tx, mut rx) = mpsc::channel(8);
        let hub = Hub {
            tx,
            stop: CancellationToken::new(),
            probe: None,
        };
        let open = OpenOutputs::default();
        let call = CallId("t1-c1".into());
        let chunk = |text: &str| OutputChunk {
            id: call.clone(),
            stderr: false,
            text: text.into(),
        };
        open.forward(&hub, chunk("before dispatch"));
        open.open(&call);
        open.forward(&hub, chunk("live"));
        // The order `ToolCtx::finish` uses: close, then the terminal event.
        open.close(&call);
        let done = RuntimeEvent::ToolFinished {
            turn: TurnId(1),
            call: call.clone(),
            status: ToolStatus::Success,
            content: String::new(),
        };
        hub.control(done.clone()).await;
        open.forward(&hub, chunk("late"));
        drop(hub);
        let mut seen = Vec::new();
        while let Some(e) = rx.recv().await {
            seen.push(e);
        }
        let live = RuntimeEvent::ToolOutput {
            call,
            stderr: false,
            text: "live".into(),
        };
        assert_eq!(seen, vec![live, done]);
    }
}
