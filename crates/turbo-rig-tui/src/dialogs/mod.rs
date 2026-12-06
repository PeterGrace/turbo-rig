//! Modal dialogs. Each owns its own state and key handling; `TuiApp` owns the modal stack.
//!
//! The management dialogs (models, MCP, settings, permissions) share one drawing routine
//! ([`draw_sheet`]) and one contract: they read the runtime's state through [`Env`], never
//! change it themselves, and turn every action into [`RuntimeCommand`]s in an [`Act`]. What
//! happened is learned only from the runtime's reply, so a failed change is never shown as
//! a success.

use std::collections::BTreeMap;

use ratatui::{Frame, layout::Rect};
use ratatui_turbovision::{Button, HitMap, Surface, Theme, Window, centered, ega, text};
use turbo_rig_core::{
    ModelSelection, ProviderName, RuntimeCommand, ServerId, config::ConfigSnapshot, mcp::McpState,
    providers::ModelInventory,
};

use crate::{
    app::Target,
    render::{LineKind, draw_lines},
    text::{clip, sanitize, width, wrap},
};

pub mod approval;
pub mod form;
pub mod mcp;
pub mod models;
pub mod oauth;
pub mod permissions;
pub mod settings;

/// What a management dialog may look at. Nothing here can be changed through it.
pub struct Env<'a> {
    /// Effective settings, origins and project trust, as last reported by the runtime.
    pub snapshot: &'a ConfigSnapshot,
    /// Generation to name in a change.
    pub generation: u64,
    /// A configuration change is already waiting for its result.
    pub saving: bool,
    /// A turn is running; the runtime refuses configuration changes meanwhile.
    pub busy: bool,
    /// Last known state of each MCP server.
    pub mcp: &'a BTreeMap<ServerId, McpState>,
    /// Servers configured for OAuth, and whether credentials are stored.
    pub oauth: &'a BTreeMap<ServerId, bool>,
    /// Latest model listing of each provider.
    pub inventories: &'a BTreeMap<ProviderName, ModelInventory>,
    /// The model the next turn uses.
    pub model: Option<&'a ModelSelection>,
}

/// What a dialog asks the application to do after a key.
#[derive(Debug, Default)]
pub struct Act {
    /// Close the dialog.
    pub close: bool,
    /// Commands to send. Several configuration commands run one after another, each only
    /// after the previous one succeeded.
    pub commands: Vec<RuntimeCommand>,
}

impl Act {
    /// Nothing happened.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }
    /// Close the dialog.
    #[must_use]
    pub fn close() -> Self {
        Self {
            close: true,
            commands: Vec::new(),
        }
    }
    /// Send commands and stay open.
    #[must_use]
    pub fn send(commands: Vec<RuntimeCommand>) -> Self {
        Self {
            close: false,
            commands,
        }
    }
}

/// One logical line of a sheet. `slot` makes it selectable and clickable.
#[derive(Clone, Debug)]
pub struct DRow {
    /// Already sanitized text.
    pub text: String,
    /// Style class.
    pub kind: LineKind,
    /// Selection index, if the row can be selected.
    pub slot: Option<usize>,
}

impl DRow {
    /// A plain, unselectable line.
    #[must_use]
    pub fn plain(text: impl Into<String>, kind: LineKind) -> Self {
        Self {
            text: text.into(),
            kind,
            slot: None,
        }
    }
    /// A selectable row.
    #[must_use]
    pub fn item(text: impl Into<String>, slot: usize) -> Self {
        Self {
            text: text.into(),
            kind: LineKind::Normal,
            slot: Some(slot),
        }
    }
}

/// Everything [`draw_sheet`] needs.
pub struct Sheet<'a> {
    /// Window title.
    pub title: &'a str,
    /// Scrolling body.
    pub rows: Vec<DRow>,
    /// Selected `slot`, if any.
    pub selected: Option<usize>,
    /// Fixed lines under the body (status, warnings).
    pub footer: Vec<DRow>,
    /// Buttons, `~` marking the mnemonic; a click acts as pressing the key.
    pub buttons: Vec<(&'static str, char)>,
}

/// Name of a configuration scope for messages.
#[must_use]
pub const fn scope_label(scope: turbo_rig_core::Scope) -> &'static str {
    match scope {
        turbo_rig_core::Scope::Project => "Project",
        turbo_rig_core::Scope::Global => "Global",
    }
}

/// Replace the widget crate's `~` mnemonic marker in external text.
#[must_use]
pub fn plain(s: &str) -> String {
    sanitize(s).replace('~', "\u{223C}")
}

fn button_width(label: &str) -> u16 {
    let visible = label.chars().filter(|c| *c != '~').collect::<String>();
    u16::try_from(width(&visible))
        .unwrap_or(u16::MAX)
        .saturating_add(4)
}

/// Draw a sheet and register its hit regions. `scroll` is the first visible body line and is
/// adjusted to keep the selection visible.
pub fn draw_sheet(
    frame: &mut Frame,
    theme: Theme,
    hits: &mut HitMap<Target>,
    sheet: &Sheet<'_>,
    scroll: &mut usize,
) {
    let screen = frame.area();
    hits.block(screen);
    let area = centered(
        Rect::new(
            screen.x,
            screen.y,
            screen.width.saturating_sub(2),
            screen.height.saturating_sub(1),
        ),
        82,
        screen.height.saturating_sub(1).min(26),
    );
    let win = Window::new(sheet.title, Surface::Dialog, theme);
    frame.render_widget(win, area);
    hits.block(area);
    let inner = win.inner(area);
    let w = usize::from(inner.width.saturating_sub(2)).max(1);
    let x = inner.x + 1;
    // Buttons flow onto as many lines as the width needs.
    let mut slots = Vec::new();
    let (mut bx, mut by) = (0u16, 0u16);
    for (label, key) in &sheet.buttons {
        let bw = button_width(label);
        if bx > 0 && usize::from(bx + bw) > w {
            bx = 0;
            by += 2;
        }
        slots.push((*label, *key, bx, by, bw));
        bx += bw + 1;
    }
    let button_rows = if slots.is_empty() { 0 } else { by + 2 };
    let footer: Vec<(String, LineKind)> = sheet
        .footer
        .iter()
        .flat_map(|r| wrap(&r.text, w).into_iter().map(|l| (l, r.kind)))
        .collect();
    let footer_h = u16::try_from(footer.len()).unwrap_or(u16::MAX);
    let body_h = inner
        .height
        .saturating_sub(footer_h)
        .saturating_sub(button_rows)
        .max(1);
    // Visual lines of the body, each remembering its row's slot.
    let mut lines: Vec<(String, LineKind, Option<usize>)> = Vec::new();
    let mut selected_line = None;
    for row in &sheet.rows {
        for (i, part) in wrap(&row.text, w).into_iter().enumerate() {
            if row.slot.is_some() && row.slot == sheet.selected && i == 0 {
                selected_line = Some(lines.len());
            }
            let kind = if row.slot.is_some() && row.slot == sheet.selected {
                LineKind::Selected
            } else {
                row.kind
            };
            lines.push((part, kind, row.slot));
        }
    }
    let visible = usize::from(body_h);
    if let Some(at) = selected_line {
        if at < *scroll {
            *scroll = at;
        } else if at >= *scroll + visible {
            *scroll = at + 1 - visible;
        }
    }
    *scroll = (*scroll).min(lines.len().saturating_sub(visible));
    let shown: Vec<(String, LineKind)> = lines
        .iter()
        .skip(*scroll)
        .take(visible)
        .map(|(t, k, _)| (t.clone(), *k))
        .collect();
    draw_lines(
        frame,
        Rect::new(x, inner.y, inner.width.saturating_sub(2), body_h),
        &shown,
        theme,
        theme.dialog,
    );
    for (i, (_, _, slot)) in lines.iter().skip(*scroll).take(visible).enumerate() {
        if let Some(slot) = slot {
            let r = Rect::new(
                inner.x,
                inner.y + u16::try_from(i).unwrap_or(0),
                inner.width,
                1,
            );
            hits.register(r, Target::DialogRow(*slot));
        }
    }
    if lines.len() > visible {
        let arrow = theme.dialog.fg(ega::BLACK);
        let ax = inner.right().saturating_sub(2);
        if *scroll > 0 {
            text(
                Rect::new(ax, inner.y, 1, 1),
                frame.buffer_mut(),
                "\u{25B2}",
                arrow,
            );
        }
        if *scroll + visible < lines.len() {
            text(
                Rect::new(ax, inner.y + body_h - 1, 1, 1),
                frame.buffer_mut(),
                "\u{25BC}",
                arrow,
            );
        }
    }
    let footer_lines: Vec<(String, LineKind)> = footer;
    draw_lines(
        frame,
        Rect::new(x, inner.y + body_h, inner.width.saturating_sub(2), footer_h),
        &footer_lines,
        theme,
        theme.dialog,
    );
    let top = inner.y + body_h + footer_h;
    for (label, key, bx, by, bw) in slots {
        let r = Rect::new(x + bx, top + by, bw, 1).intersection(inner);
        if r.width == 0 || r.height == 0 {
            continue;
        }
        frame.render_widget(
            Button {
                label,
                focused: false,
                theme,
            },
            r,
        );
        hits.register(r, Target::DialogKey(key));
    }
}

/// One-line summary used in rows: clipped, sanitized, free of `~` markup.
#[must_use]
pub fn cell(s: &str, max: usize) -> String {
    clip(&plain(s), max)
}
