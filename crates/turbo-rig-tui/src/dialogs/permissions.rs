//! Permissions (F4): approval mode, saved grants with breadth warnings and revocation,
//! leaving dangerous mode, and the project trust preview. Revocation and approval are
//! requests; the list changes only when the runtime reports the real outcome.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use turbo_rig_core::{
    RevokeTarget, RuntimeCommand, Scope, SettingsAction, SettingsError,
    approval::ApprovalMode,
    config::{Grant, McpServer, Origin, SettingsPatch},
};

use super::{Act, DRow, Env, Sheet, cell, plain, scope_label, settings::origin_label};
use crate::render::LineKind;

enum Mode {
    List,
    ConfirmApprove,
    ConfirmRevoke(Grant),
}

/// The permissions dialog.
pub struct PermissionsDialog {
    mode: Mode,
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
            Mode::ConfirmApprove => {
                self.mode = Mode::List;
                return match key.code {
                    KeyCode::Char('y' | 'Y') => {
                        self.status = None;
                        Act::send(vec![RuntimeCommand::ApproveProject {
                            digest: env.snapshot.project_digest.clone(),
                        }])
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
                if !env.snapshot.project_trusted {
                    self.mode = Mode::ConfirmApprove;
                } else {
                    self.status = Some(("This project is already approved.".into(), false));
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
        if let Some(project) = &env.snapshot.unapplied_project {
            rows.push(DRow::plain(String::new(), LineKind::Normal));
            rows.push(DRow::plain(
                "PROJECT SETTINGS WAITING FOR APPROVAL (not in effect)",
                LineKind::Heading,
            ));
            if let Some(m) = &project.selected_model {
                rows.push(DRow::plain(
                    format!(
                        "  coding model: {}/{}",
                        cell(&m.provider.0, 30),
                        cell(&m.model, 40)
                    ),
                    LineKind::Normal,
                ));
            }
            if let Some(m) = &project.auto_model {
                rows.push(DRow::plain(
                    format!(
                        "  Auto model: {}/{}",
                        cell(&m.provider.0, 30),
                        cell(&m.model, 40)
                    ),
                    LineKind::Normal,
                ));
            }
            if let Some(mode) = project.approval_mode {
                rows.push(DRow::plain(
                    format!("  approval mode: {mode:?}"),
                    LineKind::Error,
                ));
            }
            for (name, p) in &project.providers {
                rows.push(DRow::plain(
                    format!(
                        "  provider {}: {} {}",
                        cell(&name.0, 20),
                        cell(&p.backend, 16),
                        cell(p.endpoint.as_deref().unwrap_or("(default endpoint)"), 40)
                    ),
                    LineKind::Normal,
                ));
            }
            for (id, server) in &project.servers {
                let (line, kind) = match server {
                    McpServer::Stdio { command, args, .. } => (
                        format!(
                            "  RUNS A PROGRAM, server {}: {} {}",
                            cell(&id.0, 20),
                            cell(command, 40),
                            cell(&args.join(" "), 40)
                        ),
                        LineKind::Error,
                    ),
                    McpServer::Http { url, .. } => (
                        format!("  server {}: {}", cell(&id.0, 20), cell(url, 60)),
                        LineKind::Normal,
                    ),
                };
                rows.push(DRow::plain(line, kind));
            }
            if let Some(p) = &project.permissions {
                rows.push(DRow::plain(
                    format!(
                        "  permissions: {} grant(s){}",
                        p.grants.len(),
                        if p.dangerous {
                            ", DANGEROUS bypass"
                        } else {
                            ""
                        }
                    ),
                    LineKind::Error,
                ));
            }
            if project.auto_prompt.is_some() {
                rows.push(DRow::plain("  replaces the Auto prompt", LineKind::Error));
            }
            if project == &SettingsPatch::default() {
                rows.push(DRow::plain("  (no recognised settings)", LineKind::Dim));
            }
            rows.push(DRow::plain(
                "  Press a to approve exactly this content.",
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
            Mode::ConfirmApprove => footer.push(DRow::plain(
                "Approve the project settings above? Press y to approve, any other key to cancel.",
                LineKind::Error,
            )),
            Mode::ConfirmRevoke(g) => footer.push(DRow::plain(
                format!(
                    "Revoke {}? Press y to revoke, any other key to cancel.",
                    describe(g)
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
