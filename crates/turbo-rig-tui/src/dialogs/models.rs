//! Model picker (F2 > Browse models): every configured provider's models, filtered as you
//! type, labelled live, cached or manual, with each provider's listing status. A provider
//! that fails never hides another's list, and nothing is invented for a failure.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use turbo_rig_core::{
    ModelSelection, ProviderName, RuntimeCommand,
    providers::{Capability, InventoryOrigin, InventoryStatus, ModelInventory},
};

use super::{Act, DRow, Env, Sheet, cell, plain};
use crate::render::LineKind;

const MAX_FILTER: usize = 64;

/// Picker state: the filter text and the highlighted model.
#[derive(Debug, Default)]
pub struct ModelPicker {
    filter: String,
    selected: usize,
    /// First visible line, kept by the renderer.
    pub scroll: usize,
}

enum Line {
    Header(String, bool),
    Model(ModelSelection, String),
}

fn status_text(inventory: Option<&ModelInventory>, manual: usize) -> (String, bool) {
    let Some(inv) = inventory else {
        return (format!("not listed yet; {manual} configured"), false);
    };
    let cached = if inv.origin == InventoryOrigin::Cached {
        ", showing the cached list"
    } else {
        ""
    };
    match inv.status {
        InventoryStatus::Ready => (format!("live, {} models", inv.entries.len()), false),
        InventoryStatus::DiscoveryUnsupported => (
            "listing not supported; configured models only".to_owned(),
            false,
        ),
        InventoryStatus::UnsupportedAuth => (
            "needs subscription sign-in, which is not supported".to_owned(),
            true,
        ),
        InventoryStatus::MissingCredential => (
            format!("FAILED: credential variable is not set{cached}"),
            true,
        ),
        InventoryStatus::AuthenticationFailed => (
            format!("FAILED: the provider rejected the credential{cached}"),
            true,
        ),
        InventoryStatus::RequestFailed => (format!("FAILED: request failed{cached}"), true),
        InventoryStatus::Cancelled => (format!("cancelled{cached}"), true),
        InventoryStatus::TimedOut => (format!("FAILED: timed out{cached}"), true),
        InventoryStatus::InvalidInventory => {
            (format!("FAILED: the listing was invalid{cached}"), true)
        }
    }
}

impl ModelPicker {
    /// Open the picker and ask every provider for its models.
    #[must_use]
    pub fn open(env: &Env<'_>) -> (Self, Vec<RuntimeCommand>) {
        let picker = Self::default();
        let commands = picker.refresh_all(env);
        (picker, commands)
    }

    fn refresh_all(&self, env: &Env<'_>) -> Vec<RuntimeCommand> {
        env.snapshot
            .settings
            .providers
            .keys()
            .cloned()
            .map(RuntimeCommand::RefreshModels)
            .collect()
    }

    fn lines(&self, env: &Env<'_>) -> Vec<Line> {
        let needle = self.filter.to_lowercase();
        let mut out = Vec::new();
        for (name, provider) in &env.snapshot.settings.providers {
            let inventory = env.inventories.get(name);
            let mut models: Vec<(String, String)> = Vec::new();
            // IDs the provider says cannot complete; the manual fallback must not re-add them.
            let mut unsupported = std::collections::BTreeSet::new();
            if let Some(inv) = inventory {
                let tag = match inv.origin {
                    InventoryOrigin::Live => "live",
                    InventoryOrigin::Cached => "cached",
                    InventoryOrigin::Manual => "manual",
                };
                for entry in &inv.entries {
                    // A model that cannot complete is not a coding choice.
                    if entry.completion == Capability::Unsupported {
                        unsupported.insert(entry.id.as_str());
                        continue;
                    }
                    let tools = match entry.tools {
                        Capability::Supported => "",
                        Capability::Unknown => "  tools: unknown",
                        Capability::Unsupported => "  NO tool support",
                    };
                    models.push((entry.id.clone(), format!("[{tag}]{tools}")));
                }
            }
            for id in &provider.models {
                if !unsupported.contains(id.as_str()) && !models.iter().any(|(m, _)| m == id) {
                    models.push((id.clone(), "[manual]".to_owned()));
                }
            }
            let matching: Vec<_> = models
                .into_iter()
                .filter(|(id, _)| {
                    needle.is_empty() || format!("{}/{id}", name.0).to_lowercase().contains(&needle)
                })
                .collect();
            let (status, bad) = status_text(inventory, provider.models.len());
            if needle.is_empty() || !matching.is_empty() {
                out.push(Line::Header(
                    format!(
                        "{} ({}): {status}",
                        cell(&name.0, 40),
                        cell(&provider.backend, 20)
                    ),
                    bad,
                ));
            }
            for (id, label) in matching {
                out.push(Line::Model(
                    ModelSelection {
                        provider: ProviderName(name.0.clone()),
                        model: id.clone(),
                    },
                    format!("  {}  {label}", cell(&id, 48)),
                ));
            }
        }
        out
    }

    fn models(&self, env: &Env<'_>) -> Vec<ModelSelection> {
        self.lines(env)
            .into_iter()
            .filter_map(|l| match l {
                Line::Model(m, _) => Some(m),
                Line::Header(..) => None,
            })
            .collect()
    }

    /// Select the model at list position `index` (a click).
    pub fn select(&mut self, index: usize) {
        self.selected = index;
    }

    /// Handle a key.
    pub fn key(&mut self, key: KeyEvent, env: &Env<'_>) -> Act {
        if key.kind == KeyEventKind::Release {
            return Act::none();
        }
        let models = self.models(env);
        self.selected = self.selected.min(models.len().saturating_sub(1));
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return Act::close(),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(models.len().saturating_sub(1))
            }
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(8),
            KeyCode::PageDown => {
                self.selected = (self.selected + 8).min(models.len().saturating_sub(1));
            }
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = models.len().saturating_sub(1),
            KeyCode::Enter => {
                if let Some(choice) = models.get(self.selected) {
                    return Act {
                        close: true,
                        commands: vec![RuntimeCommand::SelectModel(choice.clone())],
                    };
                }
            }
            KeyCode::Char('r') if ctrl => return Act::send(self.refresh_all(env)),
            KeyCode::Char('u') if ctrl => {
                self.filter.clear();
                self.selected = 0;
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.selected = 0;
            }
            KeyCode::Char(c)
                if !ctrl
                    && !key.modifiers.contains(KeyModifiers::ALT)
                    && self.filter.chars().count() < MAX_FILTER
                    && !c.is_control() =>
            {
                self.filter.push(c);
                self.selected = 0;
            }
            _ => {}
        }
        Act::none()
    }

    /// Append pasted text to the filter.
    pub fn paste(&mut self, pasted: &str) {
        for c in pasted.chars().filter(|c| !c.is_control()) {
            if self.filter.chars().count() < MAX_FILTER {
                self.filter.push(c);
            }
        }
        self.selected = 0;
    }

    /// The sheet to draw.
    #[must_use]
    pub fn sheet(&mut self, env: &Env<'_>) -> Sheet<'static> {
        let models = self.models(env);
        self.selected = self.selected.min(models.len().saturating_sub(1));
        let mut rows = vec![
            DRow::plain(
                format!("Filter: {}_", plain(&self.filter)),
                LineKind::Heading,
            ),
            DRow::plain(String::new(), LineKind::Normal),
        ];
        let mut slot = 0;
        let mut any = false;
        for line in self.lines(env) {
            match line {
                Line::Header(text, bad) => {
                    rows.push(DRow::plain(
                        text,
                        if bad {
                            LineKind::Error
                        } else {
                            LineKind::Heading
                        },
                    ));
                }
                Line::Model(_, text) => {
                    any = true;
                    rows.push(DRow::item(text, slot));
                    slot += 1;
                }
            }
        }
        if !any {
            rows.push(DRow::plain(
                if env.snapshot.settings.providers.is_empty() {
                    "No providers are configured. Add one in Settings."
                } else {
                    "No model matches the filter."
                },
                LineKind::Dim,
            ));
        }
        let current = env.model.map_or("none".to_owned(), |m| {
            cell(&format!("{}/{}", m.provider.0, m.model), 50)
        });
        Sheet {
            title: "Models",
            rows,
            selected: Some(self.selected),
            footer: vec![
                DRow::plain(format!("Current model: {current}"), LineKind::Normal),
                DRow::plain(
                    "Type to filter. Enter uses the model for this session (Settings saves a default). Ctrl+R refreshes. Esc closes.",
                    LineKind::Dim,
                ),
            ],
            buttons: vec![("Select", '\n'), ("Refresh", '\u{12}'), ("Close", '\u{1b}')],
        }
    }
}
