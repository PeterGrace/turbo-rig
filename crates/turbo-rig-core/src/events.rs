use crate::ModelSelection;

/// Commands accepted by the runtime; later tasks add their own typed payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeCommand {
    /// Submit user text for a turn.
    Submit(String),
    /// Cancel the current turn.
    Cancel,
    /// Select a configured model.
    SelectModel(ModelSelection),
    /// Stop the runtime.
    Shutdown,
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
    /// A recoverable, sanitized error message.
    Error(String),
}
