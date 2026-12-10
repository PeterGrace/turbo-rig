//! Permissions (F4): approval mode, saved grants with breadth warnings and revocation,
//! leaving dangerous mode, and the project trust preview. Revocation and approval are
//! requests; the list changes only when the runtime reports the real outcome.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use turbo_rig_core::{
    Fingerprint, RevokeTarget, RuntimeCommand, Scope, SettingsAction, SettingsError,
    approval::ApprovalMode,
    config::{Grant, McpServer, Origin, SettingsPatch},
};

use super::{Act, DRow, Env, Sheet, cell, plain, scope_label, settings::origin_label};
use crate::{
    render::LineKind,
    text::{exact_parts, reveal, width},
};

enum Mode {
    List,
    /// Approving the project files with this digest, the one previewed when `a` was pressed.
    ConfirmApprove(Fingerprint),
    ConfirmRevoke(Grant),
}

/// Widest preview row. Every allowed dialog size (60 columns and up) shows at least this
/// many cells, so a row never wraps and each is its own cursor stop.
const PREVIEW_WIDTH: usize = 52;
/// Indent of a value continued on its own rows.
const PREVIEW_INDENT: usize = 6;
/// Preview text beyond this is not shown, and the project cannot be approved here.
pub const MAX_PREVIEW_BYTES: usize = 128 * 1024;

/// The project preview for one digest: every value the digest covers, in full.
struct Preview {
    digest: Fingerprint,
    rows: Vec<(String, LineKind)>,
    /// False when the preview had to stop early; approval is then refused.
    complete: bool,
}

struct PreviewBuilder {
    rows: Vec<(String, LineKind)>,
    bytes: usize,
    complete: bool,
}

impl PreviewBuilder {
    fn push(&mut self, text: String, kind: LineKind) {
        if !self.complete {
            return;
        }
        self.bytes += text.len();
        if self.bytes > MAX_PREVIEW_BYTES {
            self.complete = false;
            self.rows.push((
                "  TOO LARGE TO SHOW IN FULL. Trim the files in".to_owned(),
                LineKind::Error,
            ));
            self.rows.push((
                "  .turbo-rig, then reload; approval is refused.".to_owned(),
                LineKind::Error,
            ));
            return;
        }
        self.rows.push((text, kind));
    }

    /// Our own text; never untrusted content.
    fn label(&mut self, text: impl Into<String>, kind: LineKind) {
        self.push(text.into(), kind);
    }

    /// `label` and the exact value: on one row when it fits, otherwise on indented rows of
    /// at most [`PREVIEW_WIDTH`] cells. Nothing is clipped.
    fn value(&mut self, label: &str, value: &str, kind: LineKind) {
        let parts = exact_parts(value);
        let total: usize = parts.iter().map(|p| width(p)).sum();
        if width(label) + 1 + total <= PREVIEW_WIDTH {
            self.push(format!("{label} {}", parts.concat()), kind);
            return;
        }
        self.push(label.to_owned(), kind);
        let mut row = " ".repeat(PREVIEW_INDENT);
        let mut used = PREVIEW_INDENT;
        for part in parts {
            let w = width(&part);
            if used + w > PREVIEW_WIDTH && used > PREVIEW_INDENT {
                self.push(
                    std::mem::replace(&mut row, " ".repeat(PREVIEW_INDENT)),
                    kind,
                );
                used = PREVIEW_INDENT;
            }
            row.push_str(&part);
            used += w;
        }
        self.push(row, kind);
    }

    fn opt(&mut self, label: &str, value: Option<&str>, kind: LineKind) {
        if let Some(v) = value {
            self.value(label, v, kind);
        }
    }
}

/// Every field of the waiting project settings. These parsed values are exactly what the
/// digest's files apply (unknown fields are rejected when they load).
fn preview_rows(p: &SettingsPatch) -> (Vec<(String, LineKind)>, bool) {
    use LineKind::{Error, Normal};
    let mut b = PreviewBuilder {
        rows: Vec::new(),
        bytes: 0,
        complete: true,
    };
    if let Some(ui) = &p.ui {
        b.opt("  theme:", ui.theme.as_deref(), Normal);
    }
    for (label, m) in [
        ("  coding model", &p.selected_model),
        ("  Auto model", &p.auto_model),
    ] {
        if let Some(m) = m {
            b.value(&format!("{label}, provider:"), &m.provider.0, Normal);
            b.value(&format!("{label}, model:"), &m.model, Normal);
        }
    }
    if let Some(mode) = p.approval_mode {
        b.label(format!("  approval mode: {mode:?}"), Error);
    }
    for (name, provider) in &p.providers {
        b.value("  provider:", &name.0, Normal);
        b.value("    backend:", &provider.backend, Normal);
        b.opt("    endpoint:", provider.endpoint.as_deref(), Normal);
        b.opt(
            "    credential variable:",
            provider.credential.as_deref(),
            Normal,
        );
        for model in &provider.models {
            b.value("    model:", model, Normal);
        }
    }
    if let Some(l) = &p.limits {
        macro_rules! limits { ($($f:ident),* $(,)?) => { $(if let Some(v) = l.$f {
            b.label(format!("  limit {}: {v}", stringify!($f)), Normal);
        })* }; }
        limits!(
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
            session_window_bytes,
        );
    }
    for (id, server) in &p.servers {
        match server {
            McpServer::Stdio {
                command,
                args,
                enabled,
                auth,
                credential,
            } => {
                b.label(
                    format!(
                        "  RUNS A PROGRAM (stdio server, {})",
                        if *enabled { "enabled" } else { "disabled" }
                    ),
                    Error,
                );
                b.value("    server:", &id.0, Error);
                b.value("    command:", command, Error);
                for (i, arg) in args.iter().enumerate() {
                    b.value(&format!("    arg {}:", i + 1), arg, Error);
                }
                b.opt("    auth:", auth.as_deref(), Normal);
                b.opt("    credential variable:", credential.as_deref(), Normal);
            }
            McpServer::Http {
                url,
                enabled,
                auth,
                credential,
                client_id,
                redirect_uri,
                scopes,
            } => {
                b.label(
                    format!(
                        "  http server ({})",
                        if *enabled { "enabled" } else { "disabled" }
                    ),
                    Normal,
                );
                b.value("    server:", &id.0, Normal);
                b.value("    url:", url, Normal);
                b.opt("    auth:", auth.as_deref(), Normal);
                b.opt("    credential variable:", credential.as_deref(), Normal);
                b.opt("    OAuth client id:", client_id.as_deref(), Normal);
                b.opt("    OAuth redirect:", redirect_uri.as_deref(), Normal);
                for scope in scopes {
                    b.value("    OAuth scope:", scope, Normal);
                }
            }
        }
    }
    for id in &p.removed_servers {
        b.value("  removes server:", &id.0, Error);
    }
    if let Some(perms) = &p.permissions {
        if perms.dangerous {
            b.label("  permissions: DANGEROUS bypass (no prompts)", Error);
        }
        b.label(
            format!("  permissions: {} grant(s)", perms.grants.len()),
            Error,
        );
        for grant in &perms.grants {
            b.label(
                format!(
                    "    grant{}",
                    breadth(grant).map_or(String::new(), |w| format!(": {w}"))
                ),
                Error,
            );
            b.value("      kind:", &grant.source_kind, Error);
            b.value("      source:", &grant.source_id, Error);
            match &grant.tool {
                Some(tool) => b.value("      tool:", tool, Error),
                None => b.label("      tool: (every tool)", Error),
            }
            b.value(
                "      source fingerprint:",
                &grant.source_fingerprint.0,
                Normal,
            );
            b.opt(
                "      schema fingerprint:",
                grant.schema_fingerprint.as_ref().map(|f| f.0.as_str()),
                Normal,
            );
        }
    }
    if let Some(prompt) = &p.auto_prompt {
        b.label(
            format!("  replaces the Auto prompt ({} bytes):", prompt.len()),
            Error,
        );
        for (i, line) in prompt.split('\n').enumerate() {
            b.value(&format!("    line {}:", i + 1), line, Normal);
        }
    }
    if let Some(tools) = p.agent.as_ref().and_then(|agent| agent.tools) {
        b.label(format!("  tools offered to the model: {tools:?}"), Error);
    }
    if let Some(prompt) = &p.system_prompt {
        b.label(
            format!("  replaces the system prompt ({} bytes):", prompt.len()),
            Error,
        );
        for (i, line) in prompt.split('\n').enumerate() {
            b.value(&format!("    line {}:", i + 1), line, Normal);
        }
    }
    if p == &SettingsPatch::default() {
        b.label("  (no recognised settings)", LineKind::Dim);
    }
    (b.rows, b.complete)
}

/// The permissions dialog.
pub struct PermissionsDialog {
    mode: Mode,
    /// Built once per project digest.
    preview: Option<Preview>,
    selected: usize,
    /// Highest selectable slot (mode, grants, then the project preview's lines, so a long
    /// preview can be scrolled to); kept by the last draw.
    last_slot: usize,
    status: Option<(String, bool)>,
    /// First visible line, kept by the renderer.
    pub scroll: usize,
}

/// A warning for a grant that covers more than one reviewed tool.
#[must_use]
pub fn breadth(grant: &Grant) -> Option<&'static str> {
    match (grant.source_kind.as_str(), grant.tool.as_deref()) {
        (_, None) => Some("WIDE: every tool of this source, including ones added later"),
        ("builtin", Some("shell")) => Some("WIDE: runs any shell command"),
        ("builtin", Some("edit" | "write")) => Some("WIDE: changes any file in the project"),
        _ => None,
    }
}

fn describe(grant: &Grant) -> String {
    let tool = grant.tool.as_deref().unwrap_or("(whole source)");
    format!(
        "{}:{} / {}",
        cell(&grant.source_kind, 12),
        cell(&grant.source_id, 24),
        cell(tool, 24)
    )
}

/// The whole grant, for the confirmation (it may wrap; nothing is clipped).
fn describe_full(grant: &Grant) -> String {
    let show = |s: &str| plain(&reveal(s));
    format!(
        "{}:{} / {}",
        show(&grant.source_kind),
        show(&grant.source_id),
        grant
            .tool
            .as_deref()
            .map_or("(whole source)".to_owned(), show)
    )
}

fn permission_scope(env: &Env<'_>) -> Scope {
    if env.snapshot.origins.permissions == Origin::Project {
        Scope::Project
    } else {
        Scope::Global
    }
}

impl PermissionsDialog {
    /// A fresh dialog on the grant list.
    #[must_use]
    pub fn new() -> Self {
        Self {
            mode: Mode::List,
            preview: None,
            selected: 0,
            last_slot: 0,
            status: None,
            scroll: 0,
        }
    }

    /// Select a row (a click). Row 0 is the mode.
    pub fn select(&mut self, slot: usize) {
        if matches!(self.mode, Mode::List) {
            self.selected = slot;
        }
    }

    /// Handle a key.
    pub fn key(&mut self, key: KeyEvent, env: &Env<'_>) -> Act {
        if key.kind == KeyEventKind::Release {
            return Act::none();
        }
        if env.saving {
            return Act::none();
        }
        let grants = &env.snapshot.settings.permissions.grants;
        match &self.mode {
            Mode::ConfirmApprove(digest) => {
                let digest = digest.clone();
                self.mode = Mode::List;
                return match key.code {
                    // Only the content previewed when `a` was pressed: if the files changed
                    // since, the user has not read the new preview.
                    KeyCode::Char('y' | 'Y') if digest != env.snapshot.project_digest => {
                        self.status = Some((
                            "The project files changed; read the new preview, then press a again."
                                .into(),
                            false,
                        ));
                        Act::none()
                    }
                    KeyCode::Char('y' | 'Y') => {
                        self.status = None;
                        Act::send(vec![RuntimeCommand::ApproveProject { digest }])
                    }
                    _ => Act::none(),
                };
            }
            Mode::ConfirmRevoke(grant) => {
                let grant = grant.clone();
                self.mode = Mode::List;
                return match key.code {
                    KeyCode::Char('y' | 'Y') => {
                        self.status = None;
                        Act::send(vec![RuntimeCommand::RevokeGrant {
                            target: RevokeTarget::Grant(grant),
                            scope: permission_scope(env),
                            expected_generation: env.generation,
                        }])
                    }
                    _ => Act::none(),
                };
            }
            Mode::List => {}
        }
        let last = self.last_slot.max(grants.len());
        self.selected = self.selected.min(last);
        match key.code {
            KeyCode::Esc => return Act::close(),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(last),
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(10),
            KeyCode::PageDown => self.selected = (self.selected + 10).min(last),
            KeyCode::Char('m') | KeyCode::Enter
                if self.selected == 0 || key.code == KeyCode::Char('m') =>
            {
                return self.toggle_mode(env);
            }
            KeyCode::Char('x') | KeyCode::Delete | KeyCode::Enter => {
                if self.selected >= 1
                    && let Some(grant) = grants.get(self.selected - 1)
                {
                    self.mode = Mode::ConfirmRevoke(grant.clone());
                }
            }
            KeyCode::Char('l') => return self.leave_dangerous(env),
            KeyCode::Char('a') => {
                // A project with no files yet is untrusted too: approving it (an empty
                // preview) is the only way to make a first project save.
                if env.snapshot.project_trusted {
                    self.status = Some(("This project is already approved.".into(), false));
                } else if env.snapshot.unapplied_project.is_some() && !self.preview(env).complete {
                    // What cannot be shown cannot be approved.
                    self.status = Some((
                        "The project settings are too large to show in full, so they cannot be approved here."
                            .into(),
                        false,
                    ));
                } else {
                    self.mode = Mode::ConfirmApprove(env.snapshot.project_digest.clone());
                }
            }
            _ => {}
        }
        Act::none()
    }

    fn toggle_mode(&mut self, env: &Env<'_>) -> Act {
        let origin = env.snapshot.origins.approval_mode;
        if matches!(origin, Origin::Environment | Origin::Cli) {
            self.status = Some((
                format!(
                    "The mode is set by the {}; change it there.",
                    origin_label(origin)
                ),
                false,
            ));
            return Act::none();
        }
        let next = match env.snapshot.settings.approval_mode {
            ApprovalMode::Ask => ApprovalMode::Auto,
            ApprovalMode::Auto | ApprovalMode::Dangerous => ApprovalMode::Ask,
        };
        self.status = None;
        Act::send(vec![RuntimeCommand::SetMode {
            mode: next,
            // A repository must not choose how its own tool calls are approved.
            scope: Scope::Global,
            expected_generation: env.generation,
        }])
    }

    fn leave_dangerous(&mut self, env: &Env<'_>) -> Act {
        let s = &env.snapshot.settings;
        let mode_dangerous = s.approval_mode == ApprovalMode::Dangerous;
        if !mode_dangerous && !s.permissions.dangerous {
            self.status = Some(("Dangerous mode is not on.".into(), false));
            return Act::none();
        }
        let origin = env.snapshot.origins.approval_mode;
        if mode_dangerous && matches!(origin, Origin::Environment | Origin::Cli) {
            self.status = Some((
                format!(
                    "Dangerous mode comes from the {}; restart without it.",
                    origin_label(origin)
                ),
                false,
            ));
            return Act::none();
        }
        if mode_dangerous
            && s.permissions.dangerous
            && origin == Origin::Project
            && permission_scope(env) == Scope::Project
        {
            // Each project write suspends trust, so the second could never be saved, and
            // approving the first alone would arm the flag that is left. Do not start it.
            self.status = Some((
                "Both dangerous settings come from this project's files. Saving either here would leave the other armed once the project is approved again. Remove the dangerous mode and the permissions flag from the project's config.toml and permissions.toml, then approve the project here."
                    .into(),
                false,
            ));
            return Act::none();
        }
        let mut commands = Vec::new();
        if mode_dangerous {
            commands.push(RuntimeCommand::SetMode {
                mode: ApprovalMode::Ask,
                scope: if origin == Origin::Project {
                    Scope::Project
                } else {
                    Scope::Global
                },
                expected_generation: env.generation,
            });
        }
        if s.permissions.dangerous {
            commands.push(RuntimeCommand::RevokeGrant {
                target: RevokeTarget::Dangerous,
                scope: permission_scope(env),
                expected_generation: env.generation,
            });
        }
        self.status = None;
        Act::send(commands)
    }

    /// The preview of the current project files, rebuilt when their digest changes.
    fn preview(&mut self, env: &Env<'_>) -> &Preview {
        let digest = &env.snapshot.project_digest;
        if self.preview.as_ref().is_some_and(|p| &p.digest != digest) {
            self.preview = None;
        }
        self.preview.get_or_insert_with(|| {
            let (rows, complete) = env
                .snapshot
                .unapplied_project
                .as_ref()
                .map_or((Vec::new(), true), preview_rows);
            Preview {
                digest: digest.clone(),
                rows,
                complete,
            }
        })
    }

    /// The runtime's answer to the last change.
    pub fn result(&mut self, action: SettingsAction, outcome: Result<u64, SettingsError>) {
        self.status = Some(match outcome {
            Ok(_) => (
                match action {
                    SettingsAction::ApproveProject => {
                        "Project settings approved and applied.".to_owned()
                    }
                    SettingsAction::RevokeGrant(scope) => {
                        format!("Revoked in {}.", scope_label(scope))
                    }
                    SettingsAction::SetMode(scope) => {
                        format!("Mode saved to {}.", scope_label(scope))
                    }
                    SettingsAction::Save(scope) => format!("Saved to {}.", scope_label(scope)),
                },
                true,
            ),
            Err(error) => (format!("Not changed: {}", error.message()), false),
        });
    }

    /// The sheet to draw.
    #[must_use]
    pub fn sheet(&mut self, env: &Env<'_>) -> Sheet<'static> {
        let s = &env.snapshot.settings;
        let grants = &s.permissions.grants;
        let mut rows = vec![DRow::item(
            format!(
                "Approval mode: {:?} ({})   [m] changes Ask/Auto",
                s.approval_mode,
                origin_label(env.snapshot.origins.approval_mode)
            ),
            0,
        )];
        if s.permissions.dangerous || s.approval_mode == ApprovalMode::Dangerous {
            rows.push(DRow::plain(
                "DANGEROUS MODE IS ON: tool calls run without asking. Press l to leave it.",
                LineKind::Error,
            ));
        }
        rows.push(DRow::plain(String::new(), LineKind::Normal));
        rows.push(DRow::plain(
            format!(
                "Saved grants ({}), from the {}",
                grants.len(),
                origin_label(env.snapshot.origins.permissions)
            ),
            LineKind::Heading,
        ));
        if grants.is_empty() {
            rows.push(DRow::plain(
                "None. Always-allow decisions are saved here.",
                LineKind::Dim,
            ));
        }
        for (i, grant) in grants.iter().enumerate() {
            let warn = breadth(grant).map_or(String::new(), |w| format!("  {w}"));
            rows.push(DRow {
                text: format!("{}{warn}", describe(grant)),
                kind: if warn.is_empty() {
                    LineKind::Normal
                } else {
                    LineKind::Error
                },
                slot: Some(i + 1),
            });
        }
        let preview_start = rows.len();
        if env.snapshot.unapplied_project.is_some() {
            let preview = self.preview(env);
            rows.push(DRow::plain(String::new(), LineKind::Normal));
            rows.push(DRow::plain(
                "PROJECT SETTINGS WAITING FOR APPROVAL (not in effect)",
                LineKind::Heading,
            ));
            rows.push(DRow::plain(
                "  Values in full, quoted; \u{2423} is a space.",
                LineKind::Dim,
            ));
            rows.extend(
                preview
                    .rows
                    .iter()
                    .map(|(text, kind)| DRow::plain(text.clone(), *kind)),
            );
            rows.push(DRow::plain(
                if preview.complete {
                    "  Press a to approve exactly this content."
                } else {
                    "  Approval refused: too large to show in full here."
                },
                LineKind::Dim,
            ));
        }
        if !env.snapshot.project_trusted && env.snapshot.unapplied_project.is_none() {
            rows.push(DRow::plain(String::new(), LineKind::Normal));
            rows.push(DRow::plain(
                "PROJECT NOT APPROVED (it has no settings files yet)",
                LineKind::Heading,
            ));
            rows.push(DRow::plain(
                "  Saving to Project needs approval first. Press a to approve the project as it is now.",
                LineKind::Dim,
            ));
        }
        // The preview's lines are selectable too, so the cursor (and the view) can reach all
        // of them before the user approves.
        let mut slot = grants.len();
        for row in &mut rows[preview_start..] {
            slot += 1;
            row.slot = Some(slot);
        }
        self.last_slot = slot;
        self.selected = self.selected.min(slot);
        let mut footer = Vec::new();
        match &self.mode {
            Mode::ConfirmApprove(_) => footer.push(DRow::plain(
                "Approve the project settings above? Press y to approve, any other key to cancel.",
                LineKind::Error,
            )),
            Mode::ConfirmRevoke(g) => footer.push(DRow::plain(
                format!(
                    "Revoke {}? Press y to revoke, any other key to cancel.",
                    describe_full(g)
                ),
                LineKind::Error,
            )),
            Mode::List => {}
        }
        if let Some((text, ok)) = &self.status {
            footer.push(DRow::plain(
                plain(text),
                if *ok { LineKind::Add } else { LineKind::Error },
            ));
        }
        if env.saving {
            footer.push(DRow::plain("Working...", LineKind::Dim));
        }
        if env.busy {
            footer.push(DRow::plain(
                "A turn is running: changes are refused until it ends.",
                LineKind::Dim,
            ));
        }
        Sheet {
            title: "Permissions",
            rows,
            selected: Some(self.selected),
            footer,
            buttons: vec![
                ("~Mode", 'm'),
                ("Re~voke", 'x'),
                ("~Approve project", 'a'),
                ("~Leave dangerous", 'l'),
                ("Close", '\u{1b}'),
            ],
        }
    }
}

impl Default for PermissionsDialog {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use turbo_rig_core::config::{AgentSettings, ToolSet};

    #[test]
    fn preview_shows_a_waiting_system_prompt_and_tool_set() {
        let patch = SettingsPatch {
            system_prompt: Some("You are Pip.\nBe kind.".into()),
            agent: Some(AgentSettings {
                tools: Some(ToolSet::None),
            }),
            ..SettingsPatch::default()
        };
        let (rows, _) = preview_rows(&patch);
        let text: Vec<&str> = rows.iter().map(|(t, _)| t.as_str()).collect();
        let all = text.join("\n");
        assert!(all.contains("tools offered to the model: None"), "{all}");
        assert!(
            all.contains("replaces the system prompt (21 bytes)"),
            "{all}"
        );
        assert!(
            all.contains("You␣are␣Pip.") && all.contains("Be␣kind."),
            "{all}"
        );
        assert!(!all.contains("no recognised settings"));
    }
}
