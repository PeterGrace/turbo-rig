use serde::{Deserialize, Serialize};

macro_rules! identifier {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);
    };
}

identifier!(ProjectId, "Stable project identity.");
identifier!(ProviderName, "Configured model-provider name.");
identifier!(ServerId, "Configured MCP server identity.");
identifier!(SessionId, "Conversation session identity.");
identifier!(CallId, "Tool call identity.");
identifier!(Fingerprint, "Content or configuration fingerprint.");
identifier!(FlowId, "OAuth flow identity.");

/// The settings scope selected by the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// Project-local settings.
    Project,
    /// User-global settings.
    Global,
}

/// A model within a configured provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSelection {
    /// Configured provider name.
    pub provider: ProviderName,
    /// Provider-specific model identifier.
    pub model: String,
}

/// Monotonic per-runtime turn identity, never reused within a runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TurnId(pub u64);
