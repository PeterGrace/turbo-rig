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
/// Rows the scrolling details keep, whatever the Auto reason and warnings need. Below this
/// the dialog cannot show what it authorizes and every allowing action is refused.
pub const MIN_DETAILS: u16 = 4;
/// Marker on an Auto reason cut to make room for the details.
const REASON_CUT: &str = " [reason cut]";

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

    /// True when the proposal details are drawn, and can be scrolled through, on a terminal
    /// of this size: the arguments were small enough to show in full and the dialog keeps at
    /// least [`MIN_DETAILS`] rows for them.
    #[must_use]
    pub fn details_readable(&self, screen: Rect) -> bool {
        self.view
            .as_ref()
            .is_some_and(|v| v.complete && plan(self, v, screen).ok)
    }

    /// Activate a focus slot (Enter, Space, or a click). Every allowing action is refused
    /// unless the details are shown in full and readable at this screen size.
    pub fn activate(&mut self, slot: usize, screen: Rect) -> Outcome {
        if matches!(slot, 0 | 2 | 3 | 4) && !self.details_readable(screen) {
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
    pub fn key(&mut self, key: KeyEvent, screen: Rect) -> Outcome {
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
            KeyCode::Enter | KeyCode::Char(' ') => return self.activate(self.focus, screen),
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
                return self.activate(slot, screen);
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
    pub fn activate(&self, slot: usize, screen: Rect) -> ConfirmOutcome {
        if slot == 1 && confirm_fits(self.scope, screen) {
            ConfirmOutcome::Confirm
        } else {
            ConfirmOutcome::Cancel
        }
    }

    /// Handle a key press. Only a distinct, deliberate key (`y`, or Enter on the focused
    /// Confirm button) confirms; the key that opened this dialog and repeats do not.
    pub fn key(&mut self, key: KeyEvent, screen: Rect) -> ConfirmOutcome {
        if key.kind != KeyEventKind::Press {
            return ConfirmOutcome::None;
        }
        match key.code {
            KeyCode::Esc => ConfirmOutcome::Cancel,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                self.focus ^= 1;
                ConfirmOutcome::None
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.activate(self.focus, screen),
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                match c.to_ascii_lowercase() {
                    'y' => self.activate(1, screen),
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

/// Geometry of the approval dialog for one screen size, shared by drawing and by the
/// decision to accept an allowing action, so what is refused is what is not shown.
struct Plan {
    area: Rect,
    inner: Rect,
    /// Text width in display columns.
    w: usize,
    /// First row of the scrolling details (below the call id and any outside warning).
    top: u16,
    warn_rows: Vec<String>,
    /// Button slots: `(index, x offset, y offset, width)`.
    slots: Vec<(usize, u16, u16, u16)>,
    details_h: u16,
    /// True when the details viewport has at least [`MIN_DETAILS`] rows.
    ok: bool,
}

fn plan(pending: &Pending, view: &ProposalView, screen: Rect) -> Plan {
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
    let inner = Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    let w = usize::from(inner.width.saturating_sub(2));
    let top = inner.y + 1 + u16::from(view.outside);
    let fixed = [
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
    ];
    let fixed_rows: Vec<String> = fixed.iter().flat_map(|l| wrap(l, w)).collect();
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
    let avail = inner.bottom().saturating_sub(top);
    let chrome = |warn: usize| u16::try_from(warn).unwrap_or(u16::MAX) + 1 + button_rows;
    // The Auto reason is model text: it yields first. It is cut, with a marker, to the rows
    // left once the details have their minimum; at least one row of it stays.
    let mut reason_rows = pending
        .auto_reason
        .as_ref()
        .map(|r| {
            wrap(
                &format!(
                    "Auto passed this to you. Its stated reason (model output, not verified): \"{r}\""
                ),
                w,
            )
        })
        .unwrap_or_default();
    let room = usize::from(
        avail
            .saturating_sub(MIN_DETAILS)
            .saturating_sub(chrome(fixed_rows.len())),
    );
    if reason_rows.len() > room.max(1) {
        reason_rows.truncate(room.max(1));
        if let Some(last) = reason_rows.last_mut() {
            let keep = w.saturating_sub(width(REASON_CUT));
            *last = format!("{}{REASON_CUT}", clip(last, keep).trim_end_matches('…'));
        }
    }
    let mut warn_rows = reason_rows;
    warn_rows.extend(fixed_rows);
    let footer_h = chrome(warn_rows.len());
    let details_h = avail.saturating_sub(footer_h);
    Plan {
        area,
        inner,
        w,
        top,
        warn_rows,
        slots,
        details_h,
        ok: details_h >= MIN_DETAILS,
    }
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
    let win = Window::new("Approve tool call", Surface::Dialog, theme);
    let Some(view) = pending.view.clone() else {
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
        frame.render_widget(win, area);
        hits.block(area);
        let inner = win.inner(area);
        text(
            Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), 1),
            frame.buffer_mut(),
            "Loading the exact proposal...  (Esc cancels the turn)",
            theme.dialog,
        );
        return;
    };
    let Plan {
        area,
        inner,
        w,
        top,
        warn_rows,
        slots,
        details_h,
        ok,
    } = plan(pending, &view, screen);
    frame.render_widget(win, area);
    hits.block(area);
    let x = inner.x + 1;
    let mut y = inner.y;
    let buf = frame.buffer_mut();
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
    debug_assert_eq!(y, top);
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
    } else if !ok {
        "Too small: Deny only.".to_string()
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

/// The text the confirmation authorizes; it must be shown whole.
fn confirm_message(scope: Scope) -> String {
    let scope = match scope {
        Scope::Project => "project",
        Scope::Global => "global",
    };
    format!(
        "This turns on dangerous bypass in {scope} settings: EVERY tool call, including shell commands and MCP tools, runs with no prompt until you revoke it. There is no sandbox. Press y or choose Confirm to enable; Esc cancels."
    )
}

/// Dialog area, text width in columns and message rows available on this screen.
fn confirm_layout(screen: Rect) -> (Rect, usize, usize) {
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
    let w = usize::from(area.width.saturating_sub(4));
    let rows = usize::from(area.height.saturating_sub(2).saturating_sub(3));
    (area, w, rows)
}

/// True when the whole confirmation message is drawn; otherwise Confirm is refused.
fn confirm_fits(scope: Scope, screen: Rect) -> bool {
    let (_, w, rows) = confirm_layout(screen);
    wrap(&confirm_message(scope), w).len() <= rows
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
    let (area, w, rows) = confirm_layout(screen);
    let win = Window::new("Confirm: allow everything", Surface::Dialog, theme);
    frame.render_widget(win, area);
    hits.block(area);
    let inner = win.inner(area);
    let message = confirm_message(confirm.scope);
    let fits = confirm_fits(confirm.scope, screen);
    for (y, row) in (inner.y..).zip(wrap(&message, w).into_iter().take(rows)) {
        text(
            Rect::new(inner.x + 1, y, inner.width.saturating_sub(2), 1),
            frame.buffer_mut(),
            &row,
            theme.dialog.fg(ega::RED),
        );
    }
    let by = inner.bottom().saturating_sub(3);
    if !fits {
        text(
            Rect::new(
                inner.x + 1,
                by.saturating_sub(1),
                inner.width.saturating_sub(2),
                1,
            ),
            frame.buffer_mut(),
            &clip(
                "Too small to show this in full: enlarge the window. Esc cancels.",
                w,
            ),
            theme.dialog.fg(ega::RED),
        );
    }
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
