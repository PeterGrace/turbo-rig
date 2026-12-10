use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{AppError, Limits, ModelSelection, ProviderName, ServerId};

/// User-facing approval mode; execution policy belongs to the approval subsystem.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Ask for a decision.
    #[default]
    Ask,
    /// Use the configured evaluator.
    Auto,
    /// Explicit dangerous bypass.
    Dangerous,
}

/// A named provider's complete configuration, including a reference rather than a secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    /// Rig backend identifier.
    pub backend: String,
    /// Optional provider endpoint.
    pub endpoint: Option<String>,
    /// Name of an environment variable containing the credential.
    pub credential: Option<String>,
    /// Manually configured model IDs.
    #[serde(default)]
    pub models: Vec<String>,
}

/// MCP transport settings; credentials are references only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpServer {
    /// Child process transport.
    Stdio {
        /// Executable path or name.
        command: String,
        /// Process arguments.
        #[serde(default)]
        args: Vec<String>,
        /// Whether the server is enabled.
        #[serde(default = "enabled")]
        enabled: bool,
        /// Authentication method.
        auth: Option<String>,
        /// Environment variable credential reference.
        credential: Option<String>,
    },
    /// Streamable HTTP transport.
    Http {
        /// Server endpoint.
        url: String,
        /// Whether the server is enabled.
        #[serde(default = "enabled")]
        enabled: bool,
        /// Authentication method.
        auth: Option<String>,
        /// Environment variable credential reference.
        credential: Option<String>,
        /// Explicit OAuth client identifier.
        client_id: Option<String>,
        /// Explicit OAuth redirect URI.
        redirect_uri: Option<String>,
        /// OAuth scopes to request; empty lets the server's metadata decide.
        #[serde(default)]
        scopes: Vec<String>,
    },
}

fn enabled() -> bool {
    true
}

/// Presentation settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiSettings {
    /// Optional theme name.
    pub theme: Option<String>,
    /// Animate the activity indicator in the status bar; `None` means yes. `false` keeps the
    /// phase text and elapsed time but stops the moving glyph.
    pub animation: Option<bool>,
}

/// Which tools the coding model is offered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSet {
    /// Every built-in tool and every MCP tool (the default).
    #[default]
    All,
    /// No tools at all: a plain chat.
    None,
}

impl std::str::FromStr for ToolSet {
    type Err = AppError;

    fn from_str(value: &str) -> Result<Self, AppError> {
        match value {
            "all" => Ok(Self::All),
            "none" => Ok(Self::None),
            _ => Err(AppError::InvalidConfig("tools")),
        }
    }
}

/// Coding-agent settings (`[agent]` in `config.toml`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentSettings {
    /// Tool set offered to the model; `None` keeps the lower layer's value.
    pub tools: Option<ToolSet>,
}

/// Persisted permission configuration, not an authorization decision.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    /// Explicit dangerous bypass setting.
    pub dangerous: bool,
    /// Tool and source grants represented as structured records.
    pub grants: Vec<Grant>,
}

/// Persistent tool or source grant bound to reviewed fingerprints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    /// Source kind such as builtin or MCP.
    pub source_kind: String,
    /// Stable source identity.
    pub source_id: String,
    /// Optional tool name; absent for source-wide grants.
    pub tool: Option<String>,
    /// Endpoint, command, and credential-binding fingerprint.
    pub source_fingerprint: crate::Fingerprint,
    /// Reviewed schema fingerprint for tool-specific grants.
    pub schema_fingerprint: Option<crate::Fingerprint>,
}

/// Partial resource limits. Durations are expressed in seconds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsPatch {
    /// Provider request seconds.
    pub provider_request_seconds: Option<u64>,
    /// MCP request seconds.
    pub mcp_request_seconds: Option<u64>,
    /// Auto request seconds.
    pub auto_request_seconds: Option<u64>,
    /// Shell seconds.
    pub shell_seconds: Option<u64>,
    /// OAuth flow seconds.
    pub oauth_flow_seconds: Option<u64>,
    /// Shutdown grace seconds.
    pub shutdown_grace_seconds: Option<u64>,
    /// Captured output limit.
    pub tool_output_bytes: Option<usize>,
    /// File read limit.
    pub file_read_bytes: Option<usize>,
    /// Evaluator input limit.
    pub evaluator_input_bytes: Option<usize>,
    /// Calls per turn.
    pub tool_calls_per_turn: Option<usize>,
    /// Control event capacity.
    pub control_events: Option<usize>,
    /// Session window limit.
    pub session_window_bytes: Option<usize>,
}

impl LimitsPatch {
    pub(crate) fn merge(&mut self, other: Self) {
        macro_rules! update { ($($field:ident),* $(,)?) => { $(if other.$field.is_some() { self.$field = other.$field; })* }; }
        update!(
            provider_request_seconds,
            mcp_request_seconds,
            auto_request_seconds,
            shell_seconds,
            oauth_flow_seconds,
            shutdown_grace_seconds,
            tool_output_bytes,
            file_read_bytes,
            evaluator_input_bytes,
            tool_calls_per_turn,
            control_events,
            session_window_bytes
        );
    }

    pub(crate) fn apply(&self, limits: &mut Limits) -> Result<(), AppError> {
        macro_rules! secs { ($($src:ident => $dst:ident),* $(,)?) => { $(if let Some(v) = self.$src { limits.$dst = Duration::from_secs(v); })* }; }
        macro_rules! sizes { ($($field:ident),* $(,)?) => { $(if let Some(v) = self.$field { limits.$field = v; })* }; }
        secs!(provider_request_seconds => provider_request, mcp_request_seconds => mcp_request, auto_request_seconds => auto_request, shell_seconds => shell, oauth_flow_seconds => oauth_flow, shutdown_grace_seconds => shutdown_grace);
        sizes!(
            tool_output_bytes,
            file_read_bytes,
            evaluator_input_bytes,
            tool_calls_per_turn,
            control_events,
            session_window_bytes
        );
        limits.clone().validated()?;
        Ok(())
    }
}

/// Partial settings from one source; named entries replace complete entries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SettingsPatch {
    /// UI settings.
    pub ui: Option<UiSettings>,
    /// Configured providers.
    pub providers: BTreeMap<ProviderName, Provider>,
    /// Coding model selection.
    pub selected_model: Option<ModelSelection>,
    /// Independent evaluator model selection.
    pub auto_model: Option<ModelSelection>,
    /// Approval mode.
    pub approval_mode: Option<ApprovalMode>,
    /// Resource limits.
    pub limits: Option<LimitsPatch>,
    /// MCP servers, persisted in `mcp.json`.
    #[serde(skip)]
    pub servers: BTreeMap<ServerId, McpServer>,
    /// MCP servers to delete from `mcp.json` (save only; never part of a loaded file).
    #[serde(skip)]
    pub removed_servers: std::collections::BTreeSet<ServerId>,
    /// Permissions, persisted in `permissions.toml`.
    #[serde(skip)]
    pub permissions: Option<Permissions>,
    /// Evaluator prompt contents, persisted as a separate file.
    #[serde(skip)]
    pub auto_prompt: Option<String>,
    /// Coding-agent settings.
    pub agent: Option<AgentSettings>,
    /// Custom system prompt, loaded from `prompts/system.md`.
    #[serde(skip)]
    pub system_prompt: Option<String>,
}

/// Effective settings after trusted layering.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// UI preferences.
    pub ui: UiSettings,
    /// Provider entries.
    pub providers: BTreeMap<ProviderName, Provider>,
    /// Selected coding model.
    pub selected_model: Option<ModelSelection>,
    /// Selected evaluator model.
    pub auto_model: Option<ModelSelection>,
    /// Approval mode.
    pub approval_mode: ApprovalMode,
    /// Resource limits.
    pub limits: Limits,
    /// MCP servers.
    pub servers: BTreeMap<ServerId, McpServer>,
    /// Persisted permissions.
    pub permissions: Permissions,
    /// Configured evaluator prompt, if present.
    pub auto_prompt: Option<String>,
    /// Custom system prompt replacing the built-in coding-agent intro, if present.
    pub system_prompt: Option<String>,
    /// Tool set offered to the coding model.
    pub tools: ToolSet,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct McpFile {
    #[serde(rename = "mcpServers")]
    pub servers: BTreeMap<ServerId, McpServer>,
}
