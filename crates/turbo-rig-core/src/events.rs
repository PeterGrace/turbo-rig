use crate::{
    CallId, ModelSelection, ServerId, TurnId, approval::ApprovalAction, mcp::ServerStatus,
};

/// Commands accepted by the runtime; later tasks add their own typed payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeCommand {
    /// Submit user text for a turn. A submission made during a turn is queued in order.
    Submit(String),
    /// Cancel the current turn and drop queued submissions.
    Cancel,
    /// Select a configured model; an active turn finishes on its model first.
    SelectModel(ModelSelection),
    /// Resolve a pending approval by its exact call; never an agent tool.
    ResolveApproval {
        /// Call named by `ApprovalRequested`.
        call: CallId,
        /// Human decision.
        action: ApprovalAction,
        /// Separate confirmation required by dangerous bypass.
        confirmation: bool,
    },
    /// Reload settings at the next turn boundary.
    ReloadConfig,
    /// Discard history and approval-ID state, the recovery for unsupported history.
    NewSession,
    /// Connect a configured, enabled MCP server. Progress is reported as
    /// [`RuntimeEvent::McpStatus`].
    ConnectMcp(ServerId),
    /// Disconnect an MCP server at once; pending calls to it become uncertain.
    DisconnectMcp(ServerId),
    /// Disconnect every MCP server and reconnect the enabled ones at the next turn boundary.
    ReloadMcp,
    /// Start an OAuth sign-in for a server; the consent URL arrives on the auth-only channel.
    BeginSignIn(ServerId),
    /// Finish a sign-in with the pasted redirect URL. The URL is redacted in `Debug` and never
    /// enters an event, the history or a log.
    CompleteSignIn {
        /// Server being signed in.
        server: ServerId,
        /// Sign-in named by the begin result.
        flow: crate::FlowId,
        /// The pasted redirect URL.
        callback: crate::auth::SensitiveUrl,
    },
    /// Drop a pending sign-in (the user closed the dialog).
    CancelSignIn(crate::FlowId),
    /// Disconnect a server and clear its stored credentials.
    SignOut(ServerId),
    /// Replace the current session with a saved one chosen by the user. Refused while a turn
    /// runs. Restores conversation context only: approvals, in-flight calls and sign-ins are
    /// never restored, and a call that had no result is recorded as uncertain, not re-run.
    ResumeSession(crate::SessionId),
    /// Delete a saved session other than the active one.
    DeleteSession(crate::SessionId),
    /// Stop the runtime.
    Shutdown,
}

/// Terminal state of one tool call, without arguments or backend error text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// The tool completed.
    Success,
    /// The tool failed after dispatch or rejected its arguments.
    Error,
    /// Policy or the human refused the call.
    Denied,
    /// Cancelled before dispatch, or the backend confirmed cancellation.
    Cancelled,
    /// The backend confirmed its deadline and cleanup.
    TimedOut,
    /// Dispatch began but completion cannot be confirmed; never replayed automatically.
    Uncertain,
    /// The call never reached the gate (unknown tool, malformed call, or budget).
    NotExecuted,
}

/// Why a turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The model finished its answer.
    Completed,
    /// The user cancelled.
    Cancelled,
    /// The provider or its stream failed; details are deliberately omitted.
    Failed,
    /// The per-turn tool call budget was exceeded; remaining calls were not run.
    ToolBudgetExceeded,
    /// History would exceed the session window. Retained history is kept; text or a
    /// request that did not fit is not retained, and a result may be truncated to fit.
    ContextExhausted,
    /// Model output cannot be represented in normalized history.
    UnsupportedContent,
}

/// Events emitted by the runtime. Credentials must never be included.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeEvent {
    /// Exact proposal is available transiently through the broker inspector API.
    ApprovalRequested(crate::CallId),
    /// An attempted request was rejected; this does not resolve an existing call with that ID.
    ApprovalAttemptRejected {
        /// ID on the rejected attempt, possibly already in use.
        id: crate::CallId,
        /// Safe rejection record, separate from the original call decision.
        record: crate::approval::DecisionRecord,
    },
    /// Bounded reason without tool arguments, credentials, or backend error text.
    ApprovalDecision {
        /// Correlated session-unique call.
        id: crate::CallId,
        /// Safe policy record.
        record: crate::approval::DecisionRecord,
    },
    /// Persistent mode state, including dangerous permission-file bypass.
    ApprovalMode {
        /// Configured mode.
        mode: crate::config::ApprovalMode,
        /// Whether dangerous bypass is effective.
        dangerous: bool,
    },
    /// An MCP server's lifecycle state changed. Carries only fixed, safe text.
    McpStatus {
        /// Configured server.
        server: ServerId,
        /// New status, including the connection generation.
        status: ServerStatus,
    },
    /// A recoverable, sanitized error message.
    Error(String),
    /// A turn began.
    TurnStarted(TurnId),
    /// Best-effort streamed assistant text; may be coalesced or dropped under backpressure.
    /// [`RuntimeEvent::AssistantMessage`] is authoritative.
    TextDelta {
        /// Owning turn.
        turn: TurnId,
        /// New text since the last delivered delta.
        text: String,
    },
    /// Complete assistant text for one model reply, delivered losslessly.
    AssistantMessage {
        /// Owning turn.
        turn: TurnId,
        /// Complete text.
        text: String,
    },
    /// A tool call entered the approval gate. Arguments are available only via the broker.
    ToolProposed {
        /// Owning turn.
        turn: TurnId,
        /// Runtime-generated, session-unique call identity (never the model's).
        call: CallId,
        /// Registered tool name.
        tool: String,
    },
    /// The gate allowed the call and dispatch was attempted. The terminal
    /// [`RuntimeEvent::ToolFinished`] is authoritative; revalidation can still deny.
    ToolStarted(CallId),
    /// Best-effort sanitized incremental tool output; may be dropped.
    ToolOutput {
        /// Originating call.
        call: CallId,
        /// True for standard error.
        stderr: bool,
        /// Sanitized text.
        text: String,
    },
    /// Authoritative terminal result, delivered losslessly even if output was dropped.
    ToolFinished {
        /// Owning turn.
        turn: TurnId,
        /// Runtime call identity.
        call: CallId,
        /// Terminal status.
        status: ToolStatus,
        /// Bounded sanitized text also given to the model.
        content: String,
    },
    /// A turn ended; history is consistent and the runtime is ready for the next.
    TurnFinished {
        /// Ended turn.
        turn: TurnId,
        /// Why it ended.
        outcome: TurnOutcome,
    },
    /// The active model changed at a turn boundary.
    ModelSelected(ModelSelection),
    /// Queued submissions were dropped by a cancel.
    QueueDropped(usize),
    /// The effective model choices changed (settings reload or new session). Sent before the
    /// `ConfigReloaded` or `SessionReset` that caused it, so a frontend can refresh its menus.
    ModelsChanged {
        /// Every configured model, sorted by provider then as listed.
        models: Vec<ModelSelection>,
        /// The model the next turn will use, if any.
        selected: Option<ModelSelection>,
    },
    /// Settings were reloaded at a turn boundary.
    ConfigReloaded {
        /// New generation.
        generation: u64,
    },
    /// History cannot be continued; send `NewSession` to proceed. History is retained.
    NewSessionRequired,
    /// History and approval state were reset by `NewSession`.
    SessionReset,
    /// The session now in use (at start, after `NewSession`). It is saved after each turn.
    SessionActive(crate::SessionId),
    /// Saved sessions of this project, newest first (at start and after anything changes).
    SessionsListed(Vec<crate::sessions::SessionSummary>),
    /// A saved session replaced the current one. Context was restored; nothing was run.
    SessionResumed {
        /// The resumed session.
        session: crate::SessionId,
        /// The model the next turn will use.
        model: Option<ModelSelection>,
        /// The most recent transcript items (at most 500); `total_events` counts them all.
        events: Vec<crate::sessions::VisibleEvent>,
        /// Transcript items the session holds.
        total_events: usize,
        /// Tool calls that had no recorded result and were marked uncertain.
        uncertain_calls: usize,
        /// The last turn was cut off before it replied.
        interrupted_turn: bool,
    },
    /// A resume was refused; the current session is unchanged. `NewSession` starts fresh.
    SessionResumeFailed {
        /// The session asked for.
        session: crate::SessionId,
        /// Why.
        reason: crate::sessions::ResumeFailure,
    },
    /// A saved session was deleted.
    SessionDeleted(crate::SessionId),
}
