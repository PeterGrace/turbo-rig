//! Configured MCP connections whose tools are reachable only through the guarded executor.
//!
//! [`McpManager`] owns the connections. It registers each discovered tool with the
//! [`GuardedExecutor`](crate::approval::GuardedExecutor) it is bound to; the backend closure
//! that talks to the server is owned by that registration, so there is no second execution
//! path. Everything a status or event carries is a fixed, safe string.

mod bearer;
mod config;
mod manager;
mod names;
mod results;
mod transport;

pub(crate) use config::{AuthMode, Endpoint, OAuthSettings, ServerSpec};
pub use manager::{McpManager, ServerEntry};
pub use names::{MAX_MODEL_NAME, model_name, parse_model_name};

use futures::future::BoxFuture;
use secrecy::SecretString;

use crate::{ServerId, approval::ToolIdentity};

/// Lifecycle of one configured server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpState {
    /// Configured but switched off; never connected automatically.
    Disabled,
    /// Not connected.
    Disconnected,
    /// Handshake and tool listing in progress.
    Connecting,
    /// The server needs credentials that are not available yet (OAuth completes later).
    AuthenticationRequired,
    /// Connected; its tools are registered.
    Connected,
    /// The entry is invalid or the last connect, listing or connection failed.
    Failed,
}

/// Why a server is in [`McpState::Failed`] or [`McpState::AuthenticationRequired`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum McpErrorKind {
    /// The entry in `mcp.json` is invalid.
    InvalidConfig,
    /// The child process could not be started.
    Launch,
    /// The transport failed or refused the connection.
    Transport,
    /// The protocol handshake failed or was refused.
    Handshake,
    /// A deadline passed.
    Timeout,
    /// The connect was cancelled by a disconnect.
    Cancelled,
    /// The tool listing was malformed (repeated cursor, duplicate names, too large).
    Listing,
    /// The server or transport ended an established connection.
    ConnectionLost,
    /// The server rejected the credentials or none were supplied.
    Authentication,
}

/// A safe error: a kind and a fixed message, never server text or a credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpError {
    kind: McpErrorKind,
    message: &'static str,
}
impl McpError {
    pub(crate) fn new(kind: McpErrorKind, message: &'static str) -> Self {
        Self { kind, message }
    }
    /// The failure class.
    pub fn kind(&self) -> McpErrorKind {
        self.kind
    }
    /// Fixed, non-sensitive explanation.
    pub fn message(&self) -> &'static str {
        self.message
    }
}
impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

/// Connection status. `generation` increases with every connect attempt of the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerStatus {
    /// Lifecycle state.
    pub state: McpState,
    /// Connection generation; a call is bound to the generation it was approved against.
    pub generation: u64,
    /// Safe error, set for `Failed` and `AuthenticationRequired`.
    pub error: Option<McpError>,
    /// Tools currently registered with the executor.
    pub tools: usize,
    /// Tools the server listed that were refused (invalid or colliding names).
    pub rejected_tools: usize,
}

/// One model-visible tool: a descriptor plus the stable identity it executes under.
///
/// The backend that reaches the server is registered with the guarded executor, not held
/// here; executing a tool means building a proposal for `identity` and submitting it to
/// [`GuardedExecutor::execute`](crate::approval::GuardedExecutor::execute).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardedToolRegistration {
    /// Server the tool belongs to.
    pub server: ServerId,
    /// Connection generation the registration was made for.
    pub generation: u64,
    /// Deterministic, namespaced name shown to the model.
    pub model_name: String,
    /// Sanitized, bounded server description.
    pub description: String,
    /// The server's input schema.
    pub input_schema: serde_json::Value,
    /// Full stable identity (server, original tool name, fingerprints).
    pub identity: ToolIdentity,
}

/// Access tokens for one OAuth binding, refreshed on demand. Implemented by the OAuth service;
/// every call may read the credential store or contact the issuer.
pub trait AccessTokens: Send + Sync + 'static {
    /// The current access token, refreshed when it is near expiry. `None` means the user has
    /// to sign in; an error means the refresh could not be done now.
    fn access_token(&self) -> BoxFuture<'_, Result<Option<SecretString>, McpError>>;
    /// A replacement for `rejected`, which the server just refused: a newer stored token, or
    /// a refreshed one. `None` when signing in again is the only way forward.
    fn refresh_rejected<'a>(
        &'a self,
        rejected: &'a SecretString,
    ) -> BoxFuture<'a, Result<Option<SecretString>, McpError>>;
}

/// Supplies credentials for a server. The default reads the environment variable the
/// entry names; OAuth servers take refreshed tokens from [`CredentialSource::oauth`].
pub trait CredentialSource: Send + Sync + 'static {
    /// OAuth access tokens for `server`, or `None` when no sign-in is configured for it.
    /// Servers with `auth: "oauth"` stay [`McpState::AuthenticationRequired`] without one.
    fn oauth(&self, _server: &ServerId) -> Option<std::sync::Arc<dyn AccessTokens>> {
        None
    }

    /// The bearer token for `server`, or `None` when it is not available. `reference` is
    /// the configured environment-variable name, never a secret.
    fn bearer(&self, server: &ServerId, reference: Option<&str>) -> Option<SecretString>;
}

/// Reads the credential from the process environment.
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvCredentials;
impl CredentialSource for EnvCredentials {
    fn bearer(&self, _server: &ServerId, reference: Option<&str>) -> Option<SecretString> {
        let value = std::env::var(reference?).ok()?;
        (!value.is_empty()).then(|| SecretString::from(value))
    }
}
