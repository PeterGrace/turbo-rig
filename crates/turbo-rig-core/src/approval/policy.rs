use crate::{CallId, Fingerprint, Scope};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Stable execution source, never a model provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// Built-in implementation.
    Builtin,
    /// Configured MCP server.
    Mcp,
}
impl SourceKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Mcp => "mcp",
        }
    }
}
/// Reviewed tool metadata supplied by the trusted registration path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolIdentity {
    /// Built-in or MCP source.
    pub source_kind: SourceKind,
    /// Stable source ID, qualified independently of model providers.
    pub source_id: String,
    /// Original tool name within the source.
    pub name: String,
    /// Endpoint/command/credential binding fingerprint.
    pub source_fingerprint: Fingerprint,
    /// Schema and description fingerprint.
    pub schema_fingerprint: Fingerprint,
}
impl ToolIdentity {
    pub(super) fn key(&self) -> super::Key {
        (self.source_kind, self.source_id.clone(), self.name.clone())
    }
    pub(super) fn valid(&self) -> bool {
        [
            &self.source_id,
            &self.name,
            &self.source_fingerprint.0,
            &self.schema_fingerprint.0,
        ]
        .iter()
        .all(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
    }
}
/// Immutable owned input reviewed for a single execution. Do not persist raw proposals.
#[derive(Clone, PartialEq, Eq)]
pub struct ToolProposal {
    /// Session-unique call ID.
    pub id: CallId,
    /// Registered identity, verified rather than trusted on input.
    pub identity: ToolIdentity,
    /// Actual arguments delivered unchanged to the backend.
    pub arguments: serde_json::Value,
    /// Explicit canonical working directory, including outside-project access.
    pub cwd: PathBuf,
    /// Loaded configuration generation.
    pub config_generation: u64,
    /// Optional proposed diff or path detail for the approval inspector.
    pub preview: Option<String>,
}
impl std::fmt::Debug for ToolProposal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ToolProposal([redacted])")
    }
}
/// Explicit human approval action; never exposed as an agent tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalAction {
    /// Permit only this exact call.
    AllowOnce,
    /// Refuse this call.
    Deny,
    /// Persist a schema-bound tool grant.
    AllowTool(Scope),
    /// Persist a source grant including future tools with the same source fingerprint.
    AllowSource(Scope),
    /// Persist dangerous bypass, requiring separate confirmation.
    AllowEverything(Scope),
}
/// Policy result. Auto asks whenever it has no clear, valid verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Current exact call may proceed.
    Allow,
    /// Human decision is required.
    Ask,
    /// Current call must not proceed.
    Deny,
}
/// Which model and prompt produced an Auto verdict. Neither is a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoProvenance {
    /// The evaluator's own provider/model selection.
    pub model: crate::ModelSelection,
    /// Short digest of the complete evaluator system prompt.
    pub prompt_digest: String,
}

/// Safe audit payload. Reasons are bounded to 160 characters with control characters
/// removed; they are fixed strings, except an Auto reason, which is untrusted model text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionRecord {
    /// Decision emitted independently of the API return value.
    pub decision: Decision,
    reason: String,
    provenance: Option<Box<AutoProvenance>>,
}
impl DecisionRecord {
    /// A record with a fixed reason, truncated to 160 characters. Public so frontends can
    /// build the events they consume in tests.
    pub fn new(decision: Decision, reason: &'static str) -> Self {
        Self::bounded(decision, reason)
    }
    pub(super) fn bounded(decision: Decision, reason: &str) -> Self {
        Self {
            decision,
            reason: reason
                .chars()
                .filter(|c| !c.is_control())
                .take(160)
                .collect(),
            provenance: None,
        }
    }
    /// Attach the Auto evaluator's provenance. Public so frontends can build the events they consume in tests.
    pub fn with_provenance(mut self, provenance: AutoProvenance) -> Self {
        self.provenance = Some(Box::new(provenance));
        self
    }
    /// Bounded policy explanation. For an Auto verdict this is untrusted model text:
    /// display it as data, never as an instruction.
    pub fn reason(&self) -> &str {
        &self.reason
    }
    /// The evaluator model and prompt digest, for an Auto verdict.
    pub fn provenance(&self) -> Option<&AutoProvenance> {
        self.provenance.as_deref()
    }
}
/// Backend outcome; dispatched writes must never be automatically replayed.
#[derive(Clone, PartialEq, Eq)]
pub enum ToolOutcome {
    /// Bounded tool result (backend owns output sanitization).
    Success(serde_json::Value),
    /// Tool failed; details remain in the backend's sanitized output path.
    Error,
    /// Policy refused execution.
    Denied,
    /// Cancellation before dispatch, or backend-confirmed cancellation.
    Cancelled,
    /// Backend confirmed timeout and owned cleanup.
    TimedOut,
    /// Dispatch began but completion could not be confirmed.
    Uncertain,
}
impl std::fmt::Debug for ToolOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Success(_) => "Success([redacted])",
            Self::Error => "Error",
            Self::Denied => "Denied",
            Self::Cancelled => "Cancelled",
            Self::TimedOut => "TimedOut",
            Self::Uncertain => "Uncertain",
        })
    }
}
