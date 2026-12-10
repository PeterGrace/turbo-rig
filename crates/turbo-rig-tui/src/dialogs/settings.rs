//! Settings editor (Settings > Edit settings): the coding model, the independent Auto model
//! and prompt, theme and limits, each saved to Global or Project scope. Each row shows its
//! effective value and where it comes from. Only changed rows are written, and success is
//! reported only after the runtime says the save happened.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use turbo_rig_core::{
    ModelSelection, ProviderName, RuntimeCommand, Scope, SettingsAction, SettingsError,
    config::{LimitsPatch, Origin, SettingsPatch, UiSettings},
};

use super::{
    Act, DRow, Env, Sheet, cell,
    form::{Field, Form, FormOut},
    plain, scope_label,
};
use crate::render::LineKind;

/// Largest value accepted for a seconds limit (one day).
const MAX_SECONDS: u64 = 86_400;

const LIMITS: [(&str, &str); 4] = [
    ("Provider timeout (s)", "provider_request_seconds"),
    ("MCP timeout (s)", "mcp_request_seconds"),
    ("Auto timeout (s)", "auto_request_seconds"),
    ("Shell timeout (s)", "shell_seconds"),
];

/// The settings editor.
pub struct SettingsDialog {
    form: Form,
    initial: Vec<String>,
    discard_warned: bool,
    status: Option<(String, bool)>,
    /// First visible line, kept by the renderer.
    pub scroll: usize,
}

/// Where a value comes from, for display.
#[must_use]
pub const fn origin_label(origin: Origin) -> &'static str {
    match origin {
        Origin::Default => "default",
        Origin::Global => "global file",
        Origin::Project => "project file",
        Origin::Environment => "environment",
        Origin::Cli => "command line",
    }
}

fn model_text(m: Option<&ModelSelection>) -> String {
    m.map_or(String::new(), |m| format!("{}/{}", m.provider.0, m.model))
}

fn parse_model(text: &str, env: &Env<'_>) -> Result<ModelSelection, String> {
    let (provider, model) = text
        .split_once('/')
        .filter(|(p, m)| !p.is_empty() && !m.is_empty())
        .ok_or("Model must look like provider/model.")?;
    if !env
        .snapshot
        .settings
        .providers
        .contains_key(&ProviderName(provider.to_owned()))
    {
        return Err(format!(
            "Provider {} is not configured.",
            cell(provider, 30)
        ));
    }
    Ok(ModelSelection {
        provider: ProviderName(provider.to_owned()),
        model: model.to_owned(),
    })
}

fn limit_value(env: &Env<'_>, key: &str) -> u64 {
    let l = &env.snapshot.settings.limits;
    match key {
        "provider_request_seconds" => l.provider_request.as_secs(),
        "mcp_request_seconds" => l.mcp_request.as_secs(),
        "auto_request_seconds" => l.auto_request.as_secs(),
        _ => l.shell.as_secs(),
    }
}

impl SettingsDialog {
    /// A dialog showing the effective values.
    #[must_use]
    pub fn new(env: &Env<'_>) -> Self {
        let s = &env.snapshot.settings;
        let mut fields = vec![
            Field::choice("Save to", &["Global", "Project"], "Global"),
            Field::text("Coding model", &model_text(s.selected_model.as_ref())),
            Field::text("Auto model", &model_text(s.auto_model.as_ref())),
            Field::multiline("Auto prompt", s.auto_prompt.as_deref().unwrap_or("")),
            Field::text("Theme", s.ui.theme.as_deref().unwrap_or("")),
        ];
        for (label, key) in LIMITS {
            fields.push(Field::text(label, &limit_value(env, key).to_string()));
        }
        let form = Form::new("Settings", fields);
        let initial = form.fields.iter().map(|f| f.value.clone()).collect();
        let mut dialog = Self {
            form,
            initial,
            discard_warned: false,
            status: None,
            scroll: 0,
        };
        dialog.form.focus = 1;
        dialog
    }

    fn dirty_indices(&self) -> Vec<usize> {
        // The scope selector alone is not a change.
        (1..self.form.fields.len())
            .filter(|&i| self.form.fields[i].value != self.initial[i])
            .collect()
    }

    /// True while edits are not saved.
    #[must_use]
    pub fn dirty(&self) -> bool {
        !self.dirty_indices().is_empty()
    }

    /// Build the commands for the changed rows, or the reason they cannot be saved.
    fn commands(&self, env: &Env<'_>) -> Result<Vec<RuntimeCommand>, String> {
        let dirty = self.dirty_indices();
        if dirty.is_empty() {
            return Err("Nothing has changed.".into());
        }
        let scope = if self.form.get("Save to") == "Project" {
            Scope::Project
        } else {
            Scope::Global
        };
        let mut patch = SettingsPatch::default();
        let mut limits = LimitsPatch::default();
        let mut limits_changed = false;
        let mut prompt = None;
        for &i in &dirty {
            let field = &self.form.fields[i];
            let value = field.value.trim();
            match field.label {
                "Coding model" | "Auto model" => {
                    if value.is_empty() {
                        return Err(format!(
                            "{} cannot be cleared here; choose a model.",
                            field.label
                        ));
                    }
                    let m = parse_model(value, env)?;
                    if field.label == "Coding model" {
                        patch.selected_model = Some(m);
                    } else {
                        patch.auto_model = Some(m);
                    }
                }
                "Auto prompt" => prompt = Some(field.value.clone()),
                "Theme" => {
                    if value.len() > 64 || value.chars().any(char::is_control) {
                        return Err("Theme name is not valid.".into());
                    }
                    if value.is_empty() {
                        // The save contract can only set a theme, not remove one.
                        return Err(
                            "Theme cannot be cleared here; choose a theme name (or edit the file)."
                                .into(),
                        );
                    }
                    patch.ui = Some(UiSettings {
                        theme: Some(value.to_owned()),
                        ..Default::default()
                    });
                }
                label => {
                    let n: u64 = value
                        .parse()
                        .ok()
                        .filter(|n| (1..=MAX_SECONDS).contains(n))
                        .ok_or_else(|| {
                            format!("{label} must be a whole number from 1 to {MAX_SECONDS}.")
                        })?;
                    limits_changed = true;
                    match label {
                        "Provider timeout (s)" => limits.provider_request_seconds = Some(n),
                        "MCP timeout (s)" => limits.mcp_request_seconds = Some(n),
                        "Auto timeout (s)" => limits.auto_request_seconds = Some(n),
                        _ => limits.shell_seconds = Some(n),
                    }
                }
            }
        }
        if limits_changed {
            patch.limits = Some(limits);
        }
        let has_config = patch != SettingsPatch::default();
        if has_config && prompt.is_some() && scope == Scope::Project {
            // Each project save suspends trust, and the second would be refused.
            return Err(
                "Save the Auto prompt and the other settings to Project separately: each project save needs re-approval."
                    .into(),
            );
        }
        let save = |patch| RuntimeCommand::SaveSettings {
            scope,
            patch,
            expected_generation: env.generation,
        };
        let mut out = Vec::new();
        if has_config {
            out.push(save(patch));
        }
        if let Some(text) = prompt {
            out.push(save(SettingsPatch {
                auto_prompt: Some(text),
                ..SettingsPatch::default()
            }));
        }
        Ok(out)
    }

    /// Handle a key.
    pub fn key(&mut self, key: KeyEvent, env: &Env<'_>) -> Act {
        if key.kind == KeyEventKind::Release {
            return Act::none();
        }
        if env.saving {
            return Act::none();
        }
        let was_warned = std::mem::take(&mut self.discard_warned);
        if key.code == KeyCode::Esc {
            if self.dirty() && !was_warned {
                self.discard_warned = true;
                return Act::none();
            }
            return Act::close();
        }
        match self.form.key(key) {
            FormOut::None | FormOut::Cancel => Act::none(),
            FormOut::Submit => match self.commands(env) {
                Ok(commands) => {
                    self.status = None;
                    self.form.error = None;
                    self.form.submitting = true;
                    Act::send(commands)
                }
                Err(reason) => {
                    self.form.error = Some(reason);
                    Act::none()
                }
            },
        }
    }

    /// Paste into the focused field.
    pub fn paste(&mut self, text: &str) {
        self.form.paste(text);
    }

    /// The runtime's answer to the last save.
    pub fn result(&mut self, action: SettingsAction, outcome: Result<u64, SettingsError>) {
        self.form.submitting = false;
        match outcome {
            Ok(_) => {
                self.initial = self.form.fields.iter().map(|f| f.value.clone()).collect();
                self.form.error = None;
                let scope = match action {
                    SettingsAction::Save(scope) => scope,
                    _ => Scope::Global,
                };
                let more = if scope == Scope::Project {
                    " Project changes apply after you approve them (Settings > Permissions)."
                } else {
                    ""
                };
                self.status = Some((format!("Saved to {}.{more}", scope_label(scope)), true));
            }
            Err(error) => {
                // A refused save leaves the edits in place for another try.
                self.status = None;
                self.form.error = Some(format!("Not saved: {}", error.message()));
            }
        }
    }

    /// The sheet to draw.
    #[must_use]
    pub fn sheet(&mut self, env: &Env<'_>) -> Sheet<'static> {
        let mut rows = self.form.rows();
        let s = &env.snapshot.settings;
        let o = &env.snapshot.origins;
        rows.push(DRow::plain(String::new(), LineKind::Normal));
        rows.push(DRow::plain("Effective now", LineKind::Heading));
        let mut line = |text: String| rows.push(DRow::plain(text, LineKind::Normal));
        line(format!(
            "Coding model: {} ({})",
            plain(&model_text(s.selected_model.as_ref())),
            origin_label(o.selected_model)
        ));
        line(format!(
            "Auto model: {} ({})",
            plain(&model_text(s.auto_model.as_ref())),
            origin_label(o.auto_model)
        ));
        line(format!(
            "Auto prompt: {} ({})",
            if s.auto_prompt.is_some() {
                "custom"
            } else {
                "built in"
            },
            origin_label(o.auto_prompt)
        ));
        line(format!(
            "Approval mode: {:?} ({})",
            s.approval_mode,
            origin_label(o.approval_mode)
        ));
        for (label, key) in LIMITS {
            line(format!(
                "{label}: {} ({})",
                limit_value(env, key),
                origin_label(o.limits.get(key).copied().unwrap_or_default())
            ));
        }
        line(format!(
            "System prompt: {} ({})",
            if s.system_prompt.is_some() {
                "custom"
            } else {
                "built in"
            },
            origin_label(o.system_prompt)
        ));
        line(format!("Tools: {:?} ({})", s.tools, origin_label(o.tools)));
        for (name, origin) in &o.providers {
            line(format!(
                "Provider {}: {}",
                cell(&name.0, 30),
                origin_label(*origin)
            ));
        }
        let mut footer = Vec::new();
        if let Some(e) = &self.form.error {
            footer.push(DRow::plain(plain(e), LineKind::Error));
        }
        if let Some((text, ok)) = &self.status {
            footer.push(DRow::plain(
                plain(text),
                if *ok { LineKind::Add } else { LineKind::Error },
            ));
        }
        if env.saving || self.form.submitting {
            footer.push(DRow::plain("Saving...", LineKind::Dim));
        }
        if env.busy {
            footer.push(DRow::plain(
                "A turn is running: saving is refused until it ends.",
                LineKind::Dim,
            ));
        }
        if self.discard_warned {
            footer.push(DRow::plain(
                "Unsaved changes. Press Esc again to discard them, or any other key to keep editing.",
                LineKind::Error,
            ));
        } else if self.dirty() {
            footer.push(DRow::plain("* Unsaved changes", LineKind::Dim));
        }
        Sheet {
            title: if self.dirty() {
                "Settings *"
            } else {
                "Settings"
            },
            rows,
            selected: Some(self.form.focus),
            footer,
            buttons: vec![("~Save", '\u{13}'), ("Close", '\u{1b}')],
        }
    }

    /// Focus the form field at `slot` (a click).
    pub fn select(&mut self, slot: usize) {
        if slot < self.form.fields.len() && !self.form.fields[slot].fixed {
            self.form.focus = slot;
        }
    }
}
