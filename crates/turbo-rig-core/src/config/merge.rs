use std::collections::BTreeMap;

use super::schema::McpFile;
use super::trust::{fingerprint, read_files};
use super::{ApprovalMode, ConfigPaths, Permissions, Settings, SettingsPatch, TrustStore};
use crate::{AppError, Fingerprint, ProjectId, ProviderName, ServerId};

/// Source of an effective setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Origin {
    /// Built-in default.
    #[default]
    Default,
    /// User-global files.
    Global,
    /// Approved project files.
    Project,
    /// Explicit environment overrides.
    Environment,
    /// Command-line overrides.
    Cli,
}

/// Origin of effective settings and each named entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origins {
    /// UI origin.
    pub ui: Origin,
    /// Provider entry origins.
    pub providers: BTreeMap<ProviderName, Origin>,
    /// Server entry origins.
    pub servers: BTreeMap<ServerId, Origin>,
    /// Coding model origin.
    pub selected_model: Origin,
    /// Evaluator model origin.
    pub auto_model: Origin,
    /// Approval mode origin.
    pub approval_mode: Origin,
    /// Origin by individual limits field.
    pub limits: BTreeMap<&'static str, Origin>,
    /// Permission file origin.
    pub permissions: Origin,
    /// Evaluator prompt origin.
    pub auto_prompt: Origin,
    /// System prompt origin.
    pub system_prompt: Origin,
    /// Tool set origin.
    pub tools: Origin,
}

impl Default for Origins {
    fn default() -> Self {
        let limits = [
            "provider_request_seconds",
            "mcp_request_seconds",
            "auto_request_seconds",
            "shell_seconds",
            "oauth_flow_seconds",
            "shutdown_grace_seconds",
            "tool_output_bytes",
            "file_read_bytes",
            "evaluator_input_bytes",
            "tool_calls_per_turn",
            "control_events",
            "session_window_bytes",
        ]
        .into_iter()
        .map(|name| (name, Origin::Default))
        .collect();
        Self {
            ui: Origin::Default,
            providers: BTreeMap::new(),
            servers: BTreeMap::new(),
            selected_model: Origin::Default,
            auto_model: Origin::Default,
            approval_mode: Origin::Default,
            limits,
            permissions: Origin::Default,
            auto_prompt: Origin::Default,
            system_prompt: Origin::Default,
            tools: Origin::Default,
        }
    }
}

/// Explicit environment values; raw credentials are never configuration values.
#[derive(Clone, Debug, Default)]
pub struct EnvOverrides {
    /// Supported override values.
    pub patch: SettingsPatch,
}
impl EnvOverrides {
    /// Read documented environment overrides without reading `.env` files.
    ///
    /// # Errors
    /// Returns an error for invalid override values.
    pub fn from_process() -> Result<Self, AppError> {
        let mut patch = SettingsPatch::default();
        if let Some(value) = std::env::var_os("TURBO_RIG_APPROVAL_MODE") {
            patch.approval_mode = Some(match value.to_str() {
                Some("ask") => ApprovalMode::Ask,
                Some("auto") => ApprovalMode::Auto,
                Some("dangerous") => ApprovalMode::Dangerous,
                _ => return Err(AppError::InvalidConfig("TURBO_RIG_APPROVAL_MODE")),
            });
        }
        Ok(Self { patch })
    }
}

/// Explicit command-line settings overrides.
#[derive(Clone, Debug, Default)]
pub struct CliOverrides {
    /// Supported override values.
    pub patch: SettingsPatch,
}
impl CliOverrides {
    /// Build the overrides for `--system-prompt-file` and `--tools`. The prompt file gets the
    /// checks a `prompts/system.md` gets: regular file, no symlink, 256 KiB, UTF-8.
    ///
    /// # Errors
    /// Returns an error when the prompt file cannot be read or fails those checks.
    pub fn from_args(
        system_prompt_file: Option<&std::path::Path>,
        tools: Option<super::ToolSet>,
    ) -> Result<Self, AppError> {
        let mut patch = SettingsPatch::default();
        if let Some(path) = system_prompt_file {
            patch.system_prompt = Some(super::trust::read_prompt_file(path)?);
        }
        if tools.is_some() {
            patch.agent = Some(super::AgentSettings { tools });
        }
        Ok(Self { patch })
    }
}

/// Loaded state and the fingerprints needed to reject stale decisions and saves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigSnapshot {
    /// Monotonically increasing generation within a store.
    pub generation: u64,
    /// Fingerprint of all observed files and trust state.
    pub digest: Fingerprint,
    /// Fingerprint of the project files and prompt.
    pub project_digest: Fingerprint,
    /// Canonical project identity.
    pub project_id: ProjectId,
    /// Whether current project contents have been approved.
    pub project_trusted: bool,
    /// Effective settings.
    pub settings: Settings,
    /// Effective-value provenance.
    pub origins: Origins,
    /// Unapplied project settings when trust is absent.
    pub unapplied_project: Option<SettingsPatch>,
}
impl ConfigSnapshot {
    /// Check whether the project and global inputs still match this snapshot.
    ///
    /// # Errors
    /// Returns an error if a configuration file or trust record cannot be read.
    pub fn revalidate(&self, paths: &ConfigPaths) -> Result<bool, AppError> {
        let current =
            ConfigLoader::load(paths, &EnvOverrides::default(), &CliOverrides::default())?;
        Ok(self.project_id == current.project_id && self.digest == current.digest)
    }
}

/// Loads configuration without side effects or network operations.
pub struct ConfigLoader;
impl ConfigLoader {
    /// Load global and project files, applying project values only after matching trust.
    ///
    /// # Errors
    /// Returns an error for unreadable, malformed, or invalid configuration.
    pub fn load(
        paths: &ConfigPaths,
        env: &EnvOverrides,
        cli: &CliOverrides,
    ) -> Result<ConfigSnapshot, AppError> {
        super::paths::validate_external(paths)?;
        let global_files = read_files(&paths.global)?;
        let project_files = read_files(&paths.project)?;
        let project_digest = fingerprint(&project_files);
        let trusted = TrustStore::new(paths).trusted(&paths.project_id, &project_digest)?;
        let global = parse(&global_files)?;
        let project = parse(&project_files)?;
        let has_project = project_files.iter().any(|(_, value)| value.is_some());
        let mut settings = Settings::default();
        let mut origins = Origins::default();
        apply(&mut settings, &mut origins, &global, Origin::Global)?;
        if trusted {
            apply(&mut settings, &mut origins, &project, Origin::Project)?;
        }
        apply(&mut settings, &mut origins, &env.patch, Origin::Environment)?;
        apply(&mut settings, &mut origins, &cli.patch, Origin::Cli)?;
        validate(&settings)?;
        let parts = vec![
            ("global", Some(fingerprint(&global_files).0.into_bytes())),
            ("project", Some(project_digest.0.as_bytes().to_vec())),
            ("trust", Some(vec![u8::from(trusted)])),
        ];
        Ok(ConfigSnapshot {
            generation: 0,
            digest: fingerprint(&parts),
            project_digest,
            project_id: paths.project_id.clone(),
            project_trusted: trusted,
            settings,
            origins,
            unapplied_project: (has_project && !trusted).then_some(project),
        })
    }
}

pub(crate) fn parse(files: &[(&str, Option<Vec<u8>>)]) -> Result<SettingsPatch, AppError> {
    fn text<'a>(
        files: &'a [(&str, Option<Vec<u8>>)],
        name: &'static str,
    ) -> Result<Option<&'a str>, AppError> {
        files
            .iter()
            .find(|(n, _)| *n == name)
            .and_then(|(_, v)| v.as_deref())
            .map(|v| std::str::from_utf8(v).map_err(|_| AppError::InvalidConfig(name)))
            .transpose()
    }
    let mut patch: SettingsPatch = match text(files, "config.toml")? {
        Some(s) => toml::from_str(s).map_err(|_| AppError::InvalidConfig("config.toml"))?,
        None => SettingsPatch::default(),
    };
    if let Some(s) = text(files, "mcp.json")? {
        patch.servers = serde_json::from_str::<McpFile>(s)
            .map_err(|_| AppError::InvalidConfig("mcp.json"))?
            .servers;
    }
    if let Some(s) = text(files, "permissions.toml")? {
        patch.permissions = Some(
            toml::from_str::<Permissions>(s)
                .map_err(|_| AppError::InvalidConfig("permissions.toml"))?,
        );
    }
    patch.auto_prompt = text(files, "prompts/auto-approval.md")?.map(str::to_owned);
    patch.system_prompt = text(files, "prompts/system.md")?.map(str::to_owned);
    let mut settings = Settings::default();
    apply(
        &mut settings,
        &mut Origins::default(),
        &patch,
        Origin::Default,
    )?;
    validate(&settings)?;
    Ok(patch)
}

fn validate(settings: &Settings) -> Result<(), AppError> {
    for provider in settings.providers.values() {
        if provider.backend.trim().is_empty()
            || provider
                .credential
                .as_ref()
                .is_some_and(|s| !is_env_name(s))
        {
            return Err(AppError::InvalidConfig(
                "provider credential reference or backend",
            ));
        }
    }
    for server in settings.servers.values() {
        let credential = match server {
            super::McpServer::Stdio { credential, .. }
            | super::McpServer::Http { credential, .. } => credential,
        };
        if credential.as_ref().is_some_and(|s| !is_env_name(s)) {
            return Err(AppError::InvalidConfig("server credential reference"));
        }
    }
    Ok(())
}
fn is_env_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_uppercase())
        && chars.all(|c| c == '_' || c.is_ascii_uppercase() || c.is_ascii_digit())
}

pub(crate) fn apply(
    settings: &mut Settings,
    origins: &mut Origins,
    patch: &SettingsPatch,
    origin: Origin,
) -> Result<(), AppError> {
    macro_rules! scalar { ($($field:ident),* $(,)?) => { $(if let Some(value) = &patch.$field { settings.$field = value.clone(); origins.$field = origin; })* }; }
    scalar!(approval_mode, permissions);
    if let Some(ui) = &patch.ui {
        if let Some(theme) = &ui.theme {
            settings.ui.theme = Some(theme.clone());
            origins.ui = origin;
        }
        if let Some(animation) = ui.animation {
            settings.ui.animation = Some(animation);
            origins.ui = origin;
        }
    }
    if let Some(value) = &patch.selected_model {
        settings.selected_model = Some(value.clone());
        origins.selected_model = origin;
    }
    if let Some(value) = &patch.auto_model {
        settings.auto_model = Some(value.clone());
        origins.auto_model = origin;
    }
    if let Some(value) = &patch.auto_prompt {
        settings.auto_prompt = Some(value.clone());
        origins.auto_prompt = origin;
    }
    if let Some(value) = &patch.system_prompt {
        settings.system_prompt = Some(value.clone());
        origins.system_prompt = origin;
    }
    if let Some(tools) = patch.agent.as_ref().and_then(|agent| agent.tools) {
        settings.tools = tools;
        origins.tools = origin;
    }
    for (name, value) in &patch.providers {
        settings.providers.insert(name.clone(), value.clone());
        origins.providers.insert(name.clone(), origin);
    }
    for (name, value) in &patch.servers {
        settings.servers.insert(name.clone(), value.clone());
        origins.servers.insert(name.clone(), origin);
    }
    if let Some(limits) = &patch.limits {
        limits.apply(&mut settings.limits)?;
        macro_rules! mark { ($($field:ident),* $(,)?) => { $(if limits.$field.is_some() { origins.limits.insert(stringify!($field), origin); })* }; }
        mark!(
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
    Ok(())
}
