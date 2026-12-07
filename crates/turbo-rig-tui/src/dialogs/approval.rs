//! Manual approval dialog and the separate dangerous-mode confirmation.
//!
//! The dialog shows the exact pending proposal (fetched transiently from the broker, never
//! from events) and offers the five granular actions. It only produces
//! [`Outcome`]s; `TuiApp` turns them into `ResolveApproval` commands for the guarded broker.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{Frame, layout::Rect, style::Modifier};
use ratatui_turbovision::{Button, Choice, HitMap, Surface, Theme, Window, centered, ega, text};
use turbo_rig_core::{
    CallId, Scope,
    approval::{ApprovalAction, ToolProposal},
};

use crate::{
    app::Target,
    render::{LineKind, draw_lines},
    text::{clip, reveal, reveal_json, truncate_bytes, width, wrap},
};

/// Buttons, in focus order.
pub const BUTTONS: [&str; 5] = [
    "Allow ~once",
    "~Deny",
    "Always ~tool",
    "Always ~source",
    "Allow ~everything",
];
/// Focus slots: five buttons, then the Project and Global scope choices.
pub const FOCUS_COUNT: usize = 7;
const DENY: usize = 1;
/// Arguments beyond this are not shown, and the call can then only be denied.
pub const MAX_ARGS_BYTES: usize = 128 * 1024;
/// Upper bound on retained preview text (a proposed diff).
pub const MAX_PREVIEW_BYTES: usize = 32 * 1024;

/// A line of proposal detail.
pub type Detail = (String, LineKind);

/// What the human is shown about one call; every string is already made safe to draw, with
/// hidden and reordering characters shown as escapes (`text::reveal`).
#[derive(Clone, Debug)]
pub struct ProposalView {
    /// `kind/source-id`.
    pub source: String,
    /// Tool name within the source.
    pub tool: String,
    /// Working directory.
    pub cwd: String,
    /// True when the working directory is outside the project root.
    pub outside: bool,
    /// Argument and preview lines.
    pub details: Vec<Detail>,
    /// Sanitized preview text, kept for the Changes tab.
    pub preview: Option<String>,
    /// False when the arguments were too large to show in full: only Deny is offered.
    pub complete: bool,
}

impl ProposalView {
    /// Build the view of a proposal. Nothing here is persisted.
    #[must_use]
    pub fn new(proposal: &ToolProposal, project_root: &Path) -> Self {
        let source = reveal(&format!(
            "{}/{}",
            match proposal.identity.source_kind {
                turbo_rig_core::approval::SourceKind::Builtin => "builtin",
                turbo_rig_core::approval::SourceKind::Mcp => "mcp",
            },
            proposal.identity.source_id
        ));
        let tool = reveal(&proposal.identity.name);
        let cwd = reveal(&proposal.cwd.to_string_lossy());
        // What is approved is shown whole: identity first, then every argument.
        let mut details = vec![
            (format!("Source: {source}"), LineKind::Normal),
            (format!("Tool: {tool}"), LineKind::Normal),
            (format!("Cwd: {cwd}"), LineKind::Normal),
        ];
        let args =
            reveal_json(&serde_json::to_string_pretty(&proposal.arguments).unwrap_or_default());
        let complete = args.len() <= MAX_ARGS_BYTES;
        details.push(("Arguments:".to_string(), LineKind::Heading));
        if complete {
            details.extend(args.lines().map(|l| (l.to_string(), LineKind::Normal)));
        } else {
            details.push((
                format!(
                    "[arguments are {} bytes, too large to show in full: this call can only be denied]",
                    args.len()
                ),
                LineKind::Heading,
            ));
        }
        let preview_cut = proposal
            .preview
            .as_deref()
            .is_some_and(|p| p.len() > MAX_PREVIEW_BYTES);
        let preview = proposal
            .preview
            .as_deref()
            .map(|p| reveal(truncate_bytes(p, MAX_PREVIEW_BYTES)));
        if let Some(preview) = &preview {
            details.push(("Preview:".to_string(), LineKind::Heading));
            details.extend(preview.lines().map(|l| (l.to_string(), diff_kind(l))));
            if preview_cut {
                details.push((
                    "[preview truncated: the rest was NOT shown; the arguments above are complete]"
                        .to_string(),
                    LineKind::Heading,
                ));
            }
        }
        Self {
            source,
            tool,
            cwd,
            outside: !proposal.cwd.starts_with(project_root),
            details,
            preview,
            complete,
        }
    }
}

/// Classify a diff line.
#[must_use]
pub fn diff_kind(line: &str) -> LineKind {
    if line.starts_with("@@") {
        LineKind::Hunk
    } else if line.starts_with('+') && !line.starts_with("+++") {
        LineKind::Add
    } else if line.starts_with('-') && !line.starts_with("---") {
        LineKind::Del
    } else {
        LineKind::Normal
    }
}

/// One call awaiting a human decision.
#[derive(Clone, Debug)]
pub struct Pending {
    /// The call named by `ApprovalRequested`.
    pub call: CallId,
    /// Proposal details; `None` while they are being fetched.
    pub view: Option<ProposalView>,
    /// Scope for persistent actions.
    pub scope: Scope,
    /// Focused slot.
    pub focus: usize,
    /// True once an action was sent; further actions are ignored until the decision arrives.
    pub submitted: bool,
    /// Details scroll offset.
    pub scroll: usize,
    /// Whether the project's settings are approved; Project grants fail without it.
    pub project_trusted: bool,
    /// Why Auto declined to decide, when it did. Untrusted model text: sanitized and bounded.
    pub auto_reason: Option<String>,
}

/// What a key or click asked the app to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing.
    None,
    /// Cancel the active turn.
    CancelTurn,
    /// Resolve the call with this action (never `AllowEverything`).
    Resolve(ApprovalAction),
    /// Open the separate dangerous confirmation.
    ConfirmEverything,
}

impl Pending {
    /// A new pending approval. Focus starts on Deny so a stray Enter cannot allow a call.
    /// `project_trusted` picks the initial grant scope: a Project grant is refused in an
    /// untrusted project, so it starts on Global there.
    #[must_use]
    pub fn new(call: CallId, project_trusted: bool) -> Self {
        Self {
            call,
            view: None,
            scope: if project_trusted {
                Scope::Project
            } else {
                Scope::Global
            },
            focus: DENY,
            submitted: false,
            scroll: 0,
            project_trusted,
            auto_reason: None,
        }
    }

    /// Activate a focus slot (Enter, Space, or a click). Every allowing action is refused
    /// when the arguments could not be shown in full.
    pub fn activate(&mut self, slot: usize) -> Outcome {
        let shown_in_full = self.view.as_ref().is_some_and(|v| v.complete);
        if matches!(slot, 0 | 2 | 3 | 4) && !shown_in_full {
            return Outcome::None;
        }
        match slot {
            0 => Outcome::Resolve(ApprovalAction::AllowOnce),
            1 => Outcome::Resolve(ApprovalAction::Deny),
            2 => Outcome::Resolve(ApprovalAction::AllowTool(self.scope)),
            3 => Outcome::Resolve(ApprovalAction::AllowSource(self.scope)),
            4 => Outcome::ConfirmEverything,
            5 => {
                self.scope = Scope::Project;
                Outcome::None
            }
            6 => {
                self.scope = Scope::Global;
                Outcome::None
            }
            _ => Outcome::None,
        }
    }

    /// Handle a key press. Repeats and releases never act, so a held key cannot approve.
    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        if key.kind != KeyEventKind::Press {
            return Outcome::None;
        }
        if key.code == KeyCode::Esc {
            return Outcome::CancelTurn;
        }
        if self.submitted || self.view.is_none() {
            return Outcome::None;
        }
        match key.code {
            KeyCode::Tab | KeyCode::Right => self.focus = (self.focus + 1) % FOCUS_COUNT,
            KeyCode::BackTab | KeyCode::Left => {
                self.focus = (self.focus + FOCUS_COUNT - 1) % FOCUS_COUNT;
            }
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
            KeyCode::Enter | KeyCode::Char(' ') => return self.activate(self.focus),
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                let slot = match c.to_ascii_lowercase() {
                    'o' => 0,
                    'd' => 1,
                    't' => 2,
                    's' => 3,
                    'e' => 4,
                    'p' => 5,
                    'g' => 6,
                    _ => return Outcome::None,
                };
                self.focus = slot;
                return self.activate(slot);
            }
            _ => {}
        }
        Outcome::None
    }
}

/// The second, separate confirmation for dangerous bypass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirm {
    /// Call the confirmation belongs to.
    pub call: CallId,
    /// Scope to persist the bypass in.
    pub scope: Scope,
    /// 0 is Cancel (the default), 1 is Confirm.
    pub focus: usize,
}

/// Result of a confirmation key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmOutcome {
    /// Nothing.
    None,
    /// Dismiss without enabling.
    Cancel,
    /// Enable dangerous bypass.
    Confirm,
}

impl Confirm {
    /// A confirmation that defaults to Cancel.
    #[must_use]
    pub fn new(call: CallId, scope: Scope) -> Self {
        Self {
            call,
            scope,
            focus: 0,
        }
    }

    /// Activate a button.
    #[must_use]
    pub fn activate(&self, slot: usize) -> ConfirmOutcome {
        if slot == 1 {
            ConfirmOutcome::Confirm
        } else {
            ConfirmOutcome::Cancel
        }
    }

    /// Handle a key press. Only a distinct, deliberate key (`y`, or Enter on the focused
    /// Confirm button) confirms; the key that opened this dialog and repeats do not.
    pub fn key(&mut self, key: KeyEvent) -> ConfirmOutcome {
        if key.kind != KeyEventKind::Press {
            return ConfirmOutcome::None;
        }
        match key.code {
            KeyCode::Esc => ConfirmOutcome::Cancel,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                self.focus ^= 1;
                ConfirmOutcome::None
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.activate(self.focus),
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                match c.to_ascii_lowercase() {
                    'y' => ConfirmOutcome::Confirm,
                    'c' | 'n' => ConfirmOutcome::Cancel,
                    _ => ConfirmOutcome::None,
                }
            }
            _ => ConfirmOutcome::None,
        }
    }
}

fn button_width(label: &str) -> u16 {
    let visible = label.chars().filter(|c| *c != '~').collect::<String>();
    u16::try_from(width(&visible))
        .unwrap_or(u16::MAX)
        .saturating_add(4)
}

/// Draw the approval dialog and register its hit regions on top of a blocker.
pub fn render(
    frame: &mut Frame,
    theme: Theme,
    hits: &mut HitMap<Target>,
    pending: &mut Pending,
    queued_behind: usize,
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
        78,
        screen.height.saturating_sub(1).min(24),
    );
    let win = Window::new("Approve tool call", Surface::Dialog, theme);
    frame.render_widget(win, area);
    hits.block(area);
    let inner = win.inner(area);
    let w = usize::from(inner.width.saturating_sub(2));
    let mut y = inner.y;
    let x = inner.x + 1;
    let buf = frame.buffer_mut();
    let Some(view) = pending.view.clone() else {
        text(
            Rect::new(x, y, inner.width.saturating_sub(2), 1),
            buf,
            "Loading the exact proposal...  (Esc cancels the turn)",
            theme.dialog,
        );
        return;
    };
    // Source, tool and cwd lead the scrolling details, so none of them is ever cut.
    text(
        Rect::new(x, y, inner.width.saturating_sub(2), 1),
        buf,
        &clip(&format!("Call: {}", reveal(&pending.call.0)), w),
        theme.dialog,
    );
    y += 1;
    if view.outside {
        text(
            Rect::new(x, y, inner.width.saturating_sub(2), 1),
            buf,
            "WARNING: working directory is OUTSIDE the project",
            theme.dialog.fg(ega::RED).add_modifier(Modifier::BOLD),
        );
        y += 1;
    }
    // Fixed footer, measured first so the scrollable details get whatever remains.
    let auto_note = pending.auto_reason.as_ref().map(|r| {
        format!("Auto passed this to you. Its stated reason (model output, not verified): \"{r}\"")
    });
    let warnings = auto_note.into_iter().chain([
        "Tool grant: all later calls of this tool, any arguments (shell: any command; no sandbox)."
            .to_string(),
        "Source grant: every tool of this source, including future ones.".to_string(),
        match pending.scope {
            Scope::Project if !pending.project_trusted => {
                "Project scope: refused, this project's settings are not approved. Press g for Global."
                    .to_string()
            }
            Scope::Project => {
                "Project scope: suspends project trust and denies THIS call.".to_string()
            }
            Scope::Global => "Global scope: applies to all your projects.".to_string(),
        },
    ]).collect::<Vec<String>>();
    let warn_rows: Vec<String> = warnings.iter().flat_map(|l| wrap(l, w)).collect();
    // Buttons flow onto as many two-row lines as the width needs.
    let mut slots = Vec::new();
    let (mut bx, mut by) = (0u16, 0u16);
    for (i, label) in BUTTONS.iter().enumerate() {
        let bw = button_width(label);
        if bx > 0 && usize::from(bx + bw) > w {
            bx = 0;
            by += 2;
        }
        slots.push((i, bx, by, bw));
        bx += bw + 2;
    }
    let button_rows = by + 2;
    let footer_h = u16::try_from(warn_rows.len()).unwrap_or(u16::MAX) + 1 + button_rows;
    let details_h = inner.bottom().saturating_sub(y).saturating_sub(footer_h);
    let area_details = Rect::new(x, y, inner.width.saturating_sub(2), details_h);
    let mut lines: Vec<Detail> = Vec::new();
    for (line, kind) in &view.details {
        for row in wrap(line, w) {
            lines.push((row, *kind));
        }
    }
    let max_scroll = lines.len().saturating_sub(usize::from(details_h));
    pending.scroll = pending.scroll.min(max_scroll);
    draw_lines(
        frame,
        area_details,
        &lines[pending.scroll..],
        theme,
        theme.dialog,
    );
    let buf = frame.buffer_mut();
    let mut fy = y + details_h;
    for row in &warn_rows {
        text(
            Rect::new(x, fy, inner.width.saturating_sub(2), 1),
            buf,
            row,
            theme.dialog.fg(ega::BROWN),
        );
        fy += 1;
    }
    // Scope choices on one row.
    let mut cx = x;
    for (slot, scope, label) in [
        (5, Scope::Project, "~Project"),
        (6, Scope::Global, "~Global"),
    ] {
        let shown = label.replace('~', "");
        let cw = u16::try_from(width(&shown)).unwrap_or(0) + 6;
        let r = Rect::new(cx, fy, cw, 1);
        frame.render_widget(
            Choice {
                label: &shown,
                checked: pending.scope == scope,
                radio: true,
                focused: pending.focus == slot,
                theme,
            },
            r,
        );
        hits.register(r, Target::ApprovalSlot(slot));
        cx += cw + 2;
    }
    let status = if !view.complete {
        "Arguments too large: Deny only.".to_string()
    } else if pending.submitted {
        "Sent; waiting for the decision...".to_string()
    } else if max_scroll > 0 {
        "Up/Down scrolls. Esc cancels the turn.".to_string()
    } else if queued_behind > 0 {
        format!("Esc cancels the turn. {queued_behind} more call(s) waiting.")
    } else {
        "Esc cancels the turn.".to_string()
    };
    text(
        Rect::new(cx, fy, (inner.right().saturating_sub(cx + 1)).max(1), 1),
        frame.buffer_mut(),
        &clip(&status, usize::from(inner.right().saturating_sub(cx + 1))),
        theme.dialog,
    );
    fy += 1;
    for (i, bx, by, bw) in slots {
        let r = Rect::new(x + bx, fy + by, bw, 1);
        frame.render_widget(
            Button {
                label: BUTTONS[i],
                focused: pending.focus == i,
                theme,
            },
            r,
        );
        hits.register(r, Target::ApprovalSlot(i));
    }
}

/// Draw the dangerous-mode confirmation.
pub fn render_confirm(
    frame: &mut Frame,
    theme: Theme,
    hits: &mut HitMap<Target>,
    confirm: &Confirm,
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
        62,
        13,
    );
    let win = Window::new("Confirm: allow everything", Surface::Dialog, theme);
    frame.render_widget(win, area);
    hits.block(area);
    let inner = win.inner(area);
    let w = usize::from(inner.width.saturating_sub(2));
    let scope = match confirm.scope {
        Scope::Project => "project",
        Scope::Global => "global",
    };
    let message = format!(
        "This turns on dangerous bypass in {scope} settings: EVERY tool call, including shell commands and MCP tools, runs with no prompt until you revoke it. There is no sandbox. Press y or choose Confirm to enable; Esc cancels."
    );
    for (y, row) in (inner.y..).zip(wrap(&message, w)) {
        if y + 3 >= inner.bottom() {
            break;
        }
        text(
            Rect::new(inner.x + 1, y, inner.width.saturating_sub(2), 1),
            frame.buffer_mut(),
            &row,
            theme.dialog.fg(ega::RED),
        );
    }
    let by = inner.bottom().saturating_sub(3);
    for (i, (label, bx)) in [("~Cancel", inner.x + 2), ("~Yes, enable ALL", inner.x + 14)]
        .into_iter()
        .enumerate()
    {
        let r = Rect::new(bx, by, button_width(label), 1);
        frame.render_widget(
            Button {
                label,
                focused: confirm.focus == i,
                theme,
            },
            r,
        );
        hits.register(r, Target::ConfirmSlot(i));
    }
}
