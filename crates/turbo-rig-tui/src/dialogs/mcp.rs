//! MCP server manager (F3): add, edit, enable or disable, delete, connect, reconnect and
//! sign in or out. Saves go to the runtime and the list changes only when the runtime
//! reports the real outcome; credentials are environment variable names, never values.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use turbo_rig_core::{
    RuntimeCommand, Scope, ServerId, SettingsAction, SettingsError,
    config::{McpServer, Origin, SettingsPatch},
    mcp::McpState,
};

use super::{
    Act, DRow, Env, Sheet, cell,
    form::{Field, Form, FormOut},
    plain,
};
use crate::render::LineKind;

const MAX_ID: usize = 32;
const CREDENTIAL_HELP: &str = "Credential variable must be the NAME of an environment variable (A-Z, 0-9, _), not the secret itself. The value was cleared.";

#[allow(
    clippy::large_enum_variant,
    reason = "one short-lived value per open dialog"
)]
/// Arguments are edited as a JSON list of strings, so spaces and empty arguments survive.
fn parse_args(text: &str) -> Result<Vec<String>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str::<Vec<String>>(text)
        .map_err(|_| "Arguments must be a JSON list of strings, e.g. [\"--flag\", \"a b\"].".into())
}

enum Mode {
    List,
    Edit {
        form: Form,
        existing: Option<McpServer>,
    },
    ConfirmDelete(ServerId),
}

/// The MCP manager.
pub struct McpDialog {
    mode: Mode,
    selected: usize,
    status: Option<(String, bool)>,
    /// First visible line, kept by the renderer.
    pub scroll: usize,
}

/// Valid server IDs mirror the runtime's rule: `[A-Za-z0-9_-]`, no `__`, no trailing `_`.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && !id.contains("__")
        && !id.ends_with('_')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Environment variable names only: a pasted token is refused, not stored.
fn valid_credential(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_uppercase())
        && chars.all(|c| c == '_' || c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn parts(server: &McpServer) -> (bool, Option<&str>) {
    match server {
        McpServer::Stdio { enabled, auth, .. } | McpServer::Http { enabled, auth, .. } => {
            (*enabled, auth.as_deref())
        }
    }
}

fn scope_of(env: &Env<'_>, id: &ServerId) -> Scope {
    if env.snapshot.origins.servers.get(id) == Some(&Origin::Project) {
        Scope::Project
    } else {
        Scope::Global
    }
}

fn state_text(state: Option<&McpState>) -> &'static str {
    match state {
        None => "not started",
        Some(McpState::Disabled) => "disabled",
        Some(McpState::Disconnected) => "disconnected",
        Some(McpState::Connecting) => "connecting",
        Some(McpState::AuthenticationRequired) => "needs sign-in",
        Some(McpState::Connected) => "connected",
        Some(McpState::Failed) => "FAILED",
    }
}

impl McpDialog {
    /// A fresh dialog on the server list.
    #[must_use]
    pub fn new() -> Self {
        Self {
            mode: Mode::List,
            selected: 0,
            status: None,
            scroll: 0,
        }
    }

    fn ids(env: &Env<'_>) -> Vec<ServerId> {
        env.snapshot.settings.servers.keys().cloned().collect()
    }

    fn form_for(id: Option<(&ServerId, &McpServer)>) -> Form {
        let (name, transport, target, args, auth, credential, enabled) = match id {
            Some((
                id,
                McpServer::Stdio {
                    command,
                    args,
                    enabled,
                    auth,
                    credential,
                },
            )) => (
                id.0.clone(),
                "stdio",
                command.clone(),
                serde_json::to_string(args).unwrap_or_default(),
                auth.clone().unwrap_or_else(|| "none".into()),
                credential.clone().unwrap_or_default(),
                *enabled,
            ),
            Some((
                id,
                McpServer::Http {
                    url,
                    enabled,
                    auth,
                    credential,
                    ..
                },
            )) => (
                id.0.clone(),
                "http",
                url.clone(),
                String::new(),
                auth.clone().unwrap_or_else(|| "none".into()),
                credential.clone().unwrap_or_default(),
                *enabled,
            ),
            None => (
                String::new(),
                "stdio",
                String::new(),
                String::new(),
                "none".into(),
                String::new(),
                true,
            ),
        };
        let editing = id.is_some();
        let mut fields = vec![
            if editing {
                Field::fixed("Name", &name)
            } else {
                Field::text("Name", &name)
            },
            if editing {
                Field::fixed("Transport", transport)
            } else {
                Field::choice("Transport", &["stdio", "http"], transport)
            },
            Field::text("Command or URL", &target),
            Field::text("Arguments (JSON list)", &args),
            Field::choice("Auth", &["none", "bearer", "oauth"], &auth),
            Field::text("Credential variable", &credential),
            Field::choice(
                "Enabled",
                &["yes", "no"],
                if enabled { "yes" } else { "no" },
            ),
        ];
        if !editing {
            fields.push(Field::choice("Scope", &["Global", "Project"], "Global"));
        }
        Form::new(if editing { "Edit server" } else { "Add server" }, fields)
    }

    /// Validate the form, returning the server entry or the reason it is refused.
    fn build(form: &Form, existing: Option<&McpServer>) -> Result<(ServerId, McpServer), String> {
        let name = form.get("Name").trim();
        if !valid_id(name) {
            return Err(
                "Name: letters, digits, - and _ only (no double underscore, at most 32).".into(),
            );
        }
        let target = form.get("Command or URL").trim().to_owned();
        if target.is_empty() {
            return Err("Command or URL is required.".into());
        }
        let auth = form.get("Auth");
        let credential = form.get("Credential variable").trim().to_owned();
        if !credential.is_empty() && !valid_credential(&credential) {
            return Err(CREDENTIAL_HELP.into());
        }
        if auth == "bearer" && credential.is_empty() {
            return Err("Bearer auth needs a credential variable name.".into());
        }
        let enabled = form.get("Enabled") == "yes";
        let credential = (!credential.is_empty()).then_some(credential);
        let auth_value = (auth != "none").then(|| auth.to_owned());
        let server = if form.get("Transport") == "http" {
            let host = target
                .strip_prefix("https://")
                .or_else(|| target.strip_prefix("http://"));
            if host.is_none_or(|h| {
                h.is_empty() || h.starts_with('/') || h.contains(char::is_whitespace)
            }) {
                return Err("URL must start with http:// or https:// and name a host.".into());
            }
            if auth == "oauth" && credential.is_some() {
                return Err("OAuth does not use a credential variable.".into());
            }
            let (client_id, redirect_uri, scopes) = match existing {
                Some(McpServer::Http {
                    client_id,
                    redirect_uri,
                    scopes,
                    ..
                }) => (client_id.clone(), redirect_uri.clone(), scopes.clone()),
                _ => (None, None, Vec::new()),
            };
            McpServer::Http {
                url: target,
                enabled,
                auth: auth_value,
                credential,
                client_id,
                redirect_uri,
                scopes,
            }
        } else {
            if auth == "oauth" {
                return Err("OAuth needs an http server.".into());
            }
            McpServer::Stdio {
                command: target,
                args: parse_args(form.get("Arguments (JSON list)"))?,
                enabled,
                auth: auth_value,
                credential,
            }
        };
        Ok((ServerId(name.to_owned()), server))
    }

    fn save(scope: Scope, id: ServerId, server: McpServer, generation: u64) -> RuntimeCommand {
        let mut patch = SettingsPatch::default();
        patch.servers.insert(id, server);
        RuntimeCommand::SaveSettings {
            scope,
            patch,
            expected_generation: generation,
        }
    }

    /// Select the server at list position `index` (a click).
    pub fn select(&mut self, index: usize) {
        if matches!(self.mode, Mode::List) {
            self.selected = index;
        }
    }

    /// Handle a key.
    pub fn key(&mut self, key: KeyEvent, env: &Env<'_>) -> Act {
        if key.kind == KeyEventKind::Release {
            return Act::none();
        }
        if env.saving {
            // The runtime has not answered yet; a second change could race the first.
            return if key.code == KeyCode::Esc && matches!(self.mode, Mode::List) {
                Act::close()
            } else {
                Act::none()
            };
        }
        match &mut self.mode {
            Mode::Edit { form, existing } => {
                match form.key(key) {
                    FormOut::None => {}
                    FormOut::Cancel => self.mode = Mode::List,
                    FormOut::Submit => {
                        // A pasted secret is dropped from the screen, not just refused.
                        let credential = form.get("Credential variable").trim();
                        if !credential.is_empty() && !valid_credential(credential) {
                            if let Some(field) = form
                                .fields
                                .iter_mut()
                                .find(|f| f.label == "Credential variable")
                            {
                                field.value.clear();
                            }
                            form.error = Some(CREDENTIAL_HELP.into());
                            return Act::none();
                        }
                        match Self::build(form, existing.as_ref()) {
                            Err(reason) => form.error = Some(reason),
                            Ok((id, server)) => {
                                let scope = if form.get("Scope") == "Project" {
                                    Scope::Project
                                } else if existing.is_some() {
                                    scope_of(env, &id)
                                } else {
                                    Scope::Global
                                };
                                form.submitting = true;
                                self.status = None;
                                return Act::send(vec![Self::save(
                                    scope,
                                    id,
                                    server,
                                    env.generation,
                                )]);
                            }
                        }
                    }
                }
                Act::none()
            }
            Mode::ConfirmDelete(id) => {
                let id = id.clone();
                match key.code {
                    KeyCode::Char('y' | 'Y') => {
                        self.mode = Mode::List;
                        let mut patch = SettingsPatch::default();
                        patch.removed_servers.insert(id.clone());
                        Act::send(vec![
                            RuntimeCommand::DisconnectMcp(id.clone()),
                            RuntimeCommand::SaveSettings {
                                scope: scope_of(env, &id),
                                patch,
                                expected_generation: env.generation,
                            },
                        ])
                    }
                    KeyCode::Esc | KeyCode::Char(_) | KeyCode::Enter => {
                        self.mode = Mode::List;
                        Act::none()
                    }
                    _ => Act::none(),
                }
            }
            Mode::List => self.list_key(key, env),
        }
    }

    fn list_key(&mut self, key: KeyEvent, env: &Env<'_>) -> Act {
        let ids = Self::ids(env);
        self.selected = self.selected.min(ids.len().saturating_sub(1));
        let current = ids.get(self.selected).cloned();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return Act::close(),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(ids.len().saturating_sub(1)),
            KeyCode::Char(c) if !ctrl => match (c.to_ascii_lowercase(), current) {
                ('a', _) => {
                    self.mode = Mode::Edit {
                        form: Self::form_for(None),
                        existing: None,
                    };
                }
                ('e', Some(id)) | ('\n', Some(id)) => {
                    if let Some(server) = env.snapshot.settings.servers.get(&id) {
                        self.mode = Mode::Edit {
                            form: Self::form_for(Some((&id, server))),
                            existing: Some(server.clone()),
                        };
                    }
                }
                ('t', Some(id)) => {
                    if let Some(server) = env.snapshot.settings.servers.get(&id) {
                        let mut next = server.clone();
                        match &mut next {
                            McpServer::Stdio { enabled, .. } | McpServer::Http { enabled, .. } => {
                                *enabled = !*enabled;
                            }
                        }
                        self.status = None;
                        return Act::send(vec![Self::save(
                            scope_of(env, &id),
                            id,
                            next,
                            env.generation,
                        )]);
                    }
                }
                ('x', Some(id)) => self.mode = Mode::ConfirmDelete(id),
                ('c', Some(id)) => return Act::send(vec![RuntimeCommand::ConnectMcp(id)]),
                ('d', Some(id)) => return Act::send(vec![RuntimeCommand::DisconnectMcp(id)]),
                ('r', Some(id)) => {
                    return Act::send(vec![
                        RuntimeCommand::DisconnectMcp(id.clone()),
                        RuntimeCommand::ConnectMcp(id),
                    ]);
                }
                ('i', Some(id)) if env.oauth.contains_key(&id) => {
                    return Act::send(vec![RuntimeCommand::BeginSignIn(id)]);
                }
                ('o', Some(id)) if env.oauth.get(&id) == Some(&true) => {
                    return Act::send(vec![RuntimeCommand::SignOut(id)]);
                }
                _ => {}
            },
            KeyCode::Enter => {
                if let Some(id) = current
                    && let Some(server) = env.snapshot.settings.servers.get(&id)
                {
                    self.mode = Mode::Edit {
                        form: Self::form_for(Some((&id, server))),
                        existing: Some(server.clone()),
                    };
                }
            }
            _ => {}
        }
        Act::none()
    }

    /// Paste into the open form.
    pub fn paste(&mut self, text: &str) {
        if let Mode::Edit { form, .. } = &mut self.mode {
            form.paste(text);
        }
    }

    /// The runtime's answer to the last configuration change.
    pub fn result(&mut self, action: SettingsAction, outcome: Result<u64, SettingsError>) {
        let scope = match action {
            SettingsAction::Save(scope) => super::scope_label(scope),
            _ => "settings",
        };
        match outcome {
            Ok(_) => {
                if matches!(self.mode, Mode::Edit { .. }) {
                    self.mode = Mode::List;
                }
                self.status = Some((format!("Saved to {scope}."), true));
            }
            Err(error) => {
                let message = format!("Not saved: {}", error.message());
                if let Mode::Edit { form, .. } = &mut self.mode {
                    form.submitting = false;
                    form.error = Some(message);
                } else {
                    self.status = Some((message, false));
                }
            }
        }
    }

    /// The sheet to draw.
    #[must_use]
    pub fn sheet(&mut self, env: &Env<'_>) -> Sheet<'static> {
        match &self.mode {
            Mode::Edit { form, .. } => {
                let mut footer = Vec::new();
                if let Some(e) = &form.error {
                    footer.push(DRow::plain(plain(e), LineKind::Error));
                } else if form.submitting {
                    footer.push(DRow::plain("Saving...", LineKind::Dim));
                }
                footer.push(DRow::plain(
                    "Credentials are read from the named environment variable; the value is never stored.",
                    LineKind::Dim,
                ));
                Sheet {
                    title: "MCP server",
                    rows: form.rows(),
                    selected: Some(form.focus),
                    footer,
                    buttons: vec![("~Save", '\u{13}'), ("Cancel", '\u{1b}')],
                }
            }
            Mode::ConfirmDelete(id) => Sheet {
                title: "Delete MCP server",
                rows: vec![
                    DRow::plain(
                        format!("Delete {} from its configuration file?", cell(&id.0, 40)),
                        LineKind::Error,
                    ),
                    DRow::plain(
                        "Its connection is closed first. Grants for it stay in the permission file until revoked.",
                        LineKind::Dim,
                    ),
                ],
                selected: None,
                footer: vec![DRow::plain(
                    "Press y to delete; any other key keeps it.",
                    LineKind::Normal,
                )],
                buttons: vec![("~Yes, delete", 'y'), ("No", '\u{1b}')],
            },
            Mode::List => self.list_sheet(env),
        }
    }

    fn list_sheet(&mut self, env: &Env<'_>) -> Sheet<'static> {
        let ids = Self::ids(env);
        self.selected = self.selected.min(ids.len().saturating_sub(1));
        let mut rows = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            let Some(server) = env.snapshot.settings.servers.get(id) else {
                continue;
            };
            let (enabled, auth) = parts(server);
            let transport = match server {
                McpServer::Stdio { command, .. } => format!("stdio {}", cell(command, 28)),
                McpServer::Http { url, .. } => format!("http {}", cell(url, 28)),
            };
            let state = if enabled {
                state_text(env.mcp.get(id))
            } else {
                "disabled"
            };
            let sign = match (auth, env.oauth.get(id)) {
                (Some("oauth"), Some(true)) => ", signed in",
                (Some("oauth"), _) => ", not signed in",
                _ => "",
            };
            let origin = match env.snapshot.origins.servers.get(id) {
                Some(Origin::Project) => "project",
                Some(_) => "global",
                None => "?",
            };
            rows.push(DRow::item(
                format!(
                    "{:<14} {transport}  [{state}{sign}]  ({origin})",
                    cell(&id.0, 14)
                ),
                i,
            ));
        }
        if rows.is_empty() {
            rows.push(DRow::plain(
                "No MCP servers are configured. Press a to add one.",
                LineKind::Dim,
            ));
        }
        let mut footer = Vec::new();
        if let Some((text, ok)) = &self.status {
            footer.push(DRow::plain(
                plain(text),
                if *ok { LineKind::Add } else { LineKind::Error },
            ));
        }
        if env.saving {
            footer.push(DRow::plain("Saving...", LineKind::Dim));
        }
        if env.busy {
            footer.push(DRow::plain(
                "A turn is running: changes are refused until it ends.",
                LineKind::Dim,
            ));
        }
        footer.push(DRow::plain(
            "a add  e edit  t enable/disable  x delete  c connect  d disconnect  r reconnect  i sign in  o sign out",
            LineKind::Dim,
        ));
        Sheet {
            title: "MCP servers",
            rows,
            selected: Some(self.selected),
            footer,
            buttons: vec![
                ("~Add", 'a'),
                ("~Edit", 'e'),
                ("~Toggle", 't'),
                ("Delete", 'x'),
                ("~Connect", 'c'),
                ("Re~connect", 'r'),
                ("Close", '\u{1b}'),
            ],
        }
    }
}

impl Default for McpDialog {
    fn default() -> Self {
        Self::new()
    }
}
