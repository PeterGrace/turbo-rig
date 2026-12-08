//! Drawing with the widget crate. Rendering also rebuilds the hit map, so regions can never
//! disagree with what is on screen.

use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
};
use ratatui_turbovision::{
    MenuBar, MenuItem, PopupMenu, StatusBar, Surface, Theme, Window, centered, ega, fill, text,
};
use turbo_rig_core::ToolStatus;

use crate::{
    app::{EntryKind, Focus, MENUS, Modal, Tab, Target, TuiApp},
    dialogs::approval::{self, diff_kind},
    layout::{self, InspectorMode, Layout},
    text::{clip, width, wrap},
};

/// Semantic class of a drawn line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    /// Plain text.
    Normal,
    /// A section heading.
    Heading,
    /// An added diff line, or success.
    Add,
    /// A removed diff line.
    Del,
    /// A diff hunk header.
    Hunk,
    /// De-emphasized text.
    Dim,
    /// User message.
    User,
    /// Assistant message.
    Assistant,
    /// Informational note.
    Note,
    /// Error text.
    Error,
    /// Tool call summary.
    Tool,
    /// The selected row.
    Selected,
}

/// Minimum WCAG 2.x contrast ratio (relative luminance, sRGB) of drawn text over its
/// background. Ratio = (L1 + 0.05) / (L2 + 0.05), L1 the lighter, from the cells' RGB values.
pub(crate) const MIN_CONTRAST: f64 = 4.5;

/// A light red that clears [`MIN_CONTRAST`] on the editor's blue, which EGA `BRIGHT_RED` misses.
const LIGHT_RED: Color = Color::Rgb(255, 128, 128);

/// WCAG relative luminance of an RGB colour; `None` for indexed or reset colours.
fn luminance(color: Color) -> Option<f64> {
    let Color::Rgb(r, g, b) = color else {
        return None;
    };
    let lin = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    Some(0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b))
}

/// WCAG contrast ratio between two RGB colours, or `None` if either is not RGB.
pub(crate) fn contrast(a: Color, b: Color) -> Option<f64> {
    let (la, lb) = (luminance(a)?, luminance(b)?);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    Some((hi + 0.05) / (lo + 0.05))
}

/// First of `candidates` that reaches [`MIN_CONTRAST`] over `bg`, else the best of them.
/// A background that is not RGB cannot be measured, so the first (preferred) one is used.
fn readable(bg: Option<Color>, candidates: &[Color]) -> Color {
    let Some(bg) = bg else { return candidates[0] };
    let mut best = (candidates[0], 0.0_f64);
    for &c in candidates {
        let Some(ratio) = contrast(c, bg) else {
            return candidates[0];
        };
        if ratio >= MIN_CONTRAST {
            return c;
        }
        if ratio > best.1 {
            best = (c, ratio);
        }
    }
    best.0
}

/// Style for a line kind drawn over `base`. The colour is chosen by contrast against the
/// background actually drawn on (`base.bg`), so it is readable on every surface.
#[must_use]
pub fn style_for(kind: LineKind, theme: &Theme, base: Style) -> Style {
    use ega::{
        BLACK, BLUE, BRIGHT_CYAN, BRIGHT_GREEN, BRIGHT_MAGENTA, DARK_GRAY, GRAY, GREEN, MAGENTA,
        RED, WHITE,
    };
    let pick = |candidates: &[Color]| base.fg(readable(base.bg, candidates));
    match kind {
        LineKind::Normal | LineKind::Assistant => base,
        LineKind::Heading => base.add_modifier(Modifier::BOLD),
        LineKind::Add => pick(&[GREEN, BRIGHT_GREEN, BLUE, BLACK, WHITE]),
        LineKind::Del => pick(&[RED, LIGHT_RED, BLACK, WHITE]),
        LineKind::Error => pick(&[RED, LIGHT_RED, BLACK, WHITE]).add_modifier(Modifier::BOLD),
        LineKind::Hunk | LineKind::Note => pick(&[BLUE, BRIGHT_CYAN, BLACK, WHITE]),
        LineKind::Dim => pick(&[DARK_GRAY, GRAY, BLUE, BLACK, WHITE]),
        LineKind::User => base.fg(WHITE).add_modifier(Modifier::BOLD),
        LineKind::Tool => pick(&[MAGENTA, BRIGHT_MAGENTA, BLUE, BLACK, WHITE]),
        LineKind::Selected => theme.selection,
    }
}

/// Shown above the Tools tab's rows while none is selected.
const TOOLS_HINT: &str = "Click a call or use \u{2191}/\u{2193} to see its details";

/// One-cell status mark for a tool row, so status reads without colour. The word that
/// follows the call id says the same in full.
fn status_glyph(status: Option<ToolStatus>, started: bool) -> char {
    match status {
        Some(ToolStatus::Success) => '\u{2713}',
        Some(ToolStatus::Error | ToolStatus::Denied | ToolStatus::TimedOut) => '\u{2717}',
        Some(ToolStatus::Uncertain) => '?',
        Some(_) => '-',
        None if started => '\u{2026}',
        None => '.',
    }
}

/// Draw already-wrapped lines top-down in `area`.
pub fn draw_lines(
    frame: &mut Frame,
    area: Rect,
    lines: &[(String, LineKind)],
    theme: Theme,
    base: Style,
) {
    for (i, (line, kind)) in lines.iter().take(usize::from(area.height)).enumerate() {
        let y = area.y + u16::try_from(i).unwrap_or(0);
        let style = style_for(*kind, &theme, base);
        if *kind == LineKind::Selected {
            fill(
                Rect::new(area.x, y, area.width, 1),
                frame.buffer_mut(),
                " ",
                style,
            );
        }
        text(
            Rect::new(area.x, y, area.width, 1),
            frame.buffer_mut(),
            line,
            style,
        );
    }
}

/// Status row text while the keyboard resizes the split.
const RESIZE_KEYS: &str = " RESIZE  Arrows move 1  Shift+Arrows move 5  Enter keeps  Esc cancels";

const HINTS: [(&str, &str); 6] = [
    ("F1", "Help"),
    ("F2", "Model"),
    ("F3", "MCP"),
    ("F4", "Perm"),
    ("Esc", "Stop"),
    ("^Q", "Exit"),
];

const HELP: [&str; 10] = [
    "F1 help  F2 models  F3 MCP  F4 permissions  F10 or Alt+letter opens a menu",
    "Enter sends. Alt+Enter or Ctrl+J adds a line. Pasting is safe.",
    "Tab / Shift+Tab move focus. Alt+1/2/3 pick Conversation, Changes, Tools.",
    "F6 hides or shows the inspector. Ctrl+F5 resizes it.",
    "PageUp/PageDown or the wheel scroll the pane under it.",
    "Esc cancels the running turn. It never exits: use Ctrl+Q or Ctrl+C.",
    "Approvals: o allow once, d deny, t always tool, s always source,",
    "  e allow everything (asks a second time), p / g choose Project / Global.",
    "Dangerous mode shows a banner; leave it in Permissions (F4).",
    "Dialogs save only when confirmed; a refusal keeps your edits.",
];

/// The prompt's frame. Only its borders matter to [`prompt_text_width`].
fn prompt_window(title: &str, active: bool, theme: Theme) -> Window<'_> {
    Window {
        active,
        shadow: false,
        ..Window::new(title, Surface::Editor, theme)
    }
}

/// Text cells per prompt row in a prompt window `width` columns wide: its inner width less
/// one cell kept for the cursor at a row end. Layout sizing, editor movement and drawing
/// all wrap at this width, so the cursor moves across exactly the rows that are drawn.
pub(crate) fn prompt_text_width(width: u16, theme: Theme) -> usize {
    let inner = prompt_window("", false, theme).inner(Rect::new(0, 0, width, 3));
    usize::from(inner.width.saturating_sub(1)).max(1)
}

/// First visible index so that `selected` is inside a `visible`-row window over `len`
/// items, moving `top` as little as possible.
pub(crate) fn scroll_into_view(top: usize, selected: usize, visible: usize, len: usize) -> usize {
    let visible = visible.max(1);
    let top = top.min(len.saturating_sub(visible));
    if selected < top {
        selected
    } else if selected >= top + visible {
        selected + 1 - visible
    } else {
        top
    }
}

impl TuiApp {
    /// Draw the whole interface and rebuild the hit map for this frame.
    pub fn render(&mut self, frame: &mut Frame) {
        let area = frame.area();
        self.size = area;
        self.hits.clear(area);
        let theme = self.theme;
        fill(area, frame.buffer_mut(), " ", theme.dialog);
        self.sync_layout();
        let layout = self.layout(area);
        if layout.too_small {
            self.render_too_small(frame, area);
            return;
        }
        self.render_menu_bar(frame, &layout);
        self.render_banner(frame, &layout);
        self.render_conversation(frame, &layout);
        self.render_inspector(frame, &layout);
        self.render_divider(frame, &layout);
        self.render_prompt(frame, &layout);
        self.render_status(frame, &layout);
        self.render_modals(frame, &layout);
    }

    fn render_too_small(&mut self, frame: &mut Frame, area: Rect) {
        let theme = self.theme;
        self.hits.block(area);
        let lines = [
            "Terminal too small".to_string(),
            format!(
                "Need at least {}x{}, have {}x{}",
                layout::MIN_WIDTH,
                layout::MIN_HEIGHT,
                area.width,
                area.height
            ),
            "Resize to continue. Ctrl+Q exits.".to_string(),
        ];
        let y0 = area.y + area.height.saturating_sub(3) / 2;
        for (i, line) in lines.iter().enumerate() {
            let shown = clip(line, usize::from(area.width));
            let w = u16::try_from(width(&shown)).unwrap_or(0);
            let x = area.x + area.width.saturating_sub(w) / 2;
            text(
                Rect::new(x, y0 + u16::try_from(i).unwrap_or(0), w.max(1), 1),
                frame.buffer_mut(),
                &shown,
                theme.dialog,
            );
        }
    }

    fn open_menu_index(&self) -> Option<usize> {
        self.modals.iter().rev().find_map(|m| match m {
            Modal::Menu(s) => Some(s.menu),
            _ => None,
        })
    }

    fn render_menu_bar(&mut self, frame: &mut Frame, layout: &Layout) {
        let bar = MenuBar {
            items: &MENUS,
            selected: self.open_menu_index(),
            theme: self.theme,
        };
        frame.render_widget(
            MenuBar {
                items: &MENUS,
                selected: bar.selected,
                theme: self.theme,
            },
            layout.menu,
        );
        for i in 0..MENUS.len() {
            if let Some(r) = bar.item_area(layout.menu, i) {
                self.hits.register(r, Target::MenuHeader(i));
            }
        }
    }

    fn render_banner(&mut self, frame: &mut Frame, layout: &Layout) {
        if let Some(row) = layout.banner {
            let style = Style::new()
                .fg(ega::WHITE)
                .bg(ega::RED)
                .add_modifier(Modifier::BOLD);
            fill(row, frame.buffer_mut(), " ", style);
            text(
                row,
                frame.buffer_mut(),
                " DANGEROUS MODE: every tool call runs without asking. No sandbox. Leave it in Permissions (F4).",
                style,
            );
        }
    }

    fn tab_row(&mut self, frame: &mut Frame, row: Rect, tabs: &[(Tab, &str)], current: Tab) {
        let theme = self.theme;
        fill(row, frame.buffer_mut(), " ", theme.menu);
        let mut x = row.x;
        for (tab, label) in tabs {
            let shown = format!(" {label} ");
            let w = u16::try_from(width(&shown)).unwrap_or(0);
            let r = Rect::new(x, row.y, w, 1).intersection(row);
            let style = if *tab == current {
                theme.selection
            } else {
                theme.menu
            };
            text(r, frame.buffer_mut(), &shown, style);
            self.hits.register(r, Target::Tab(*tab));
            x += w + 1;
        }
    }

    fn render_conversation(&mut self, frame: &mut Frame, layout: &Layout) {
        let theme = self.theme;
        let narrow = layout.mode == InspectorMode::Tabs;
        if narrow && self.tab != Tab::Conversation {
            self.render_inspector_into(frame, layout.left, layout);
            return;
        }
        let area = layout.left;
        let active = self.focus == Focus::Conversation;
        let title = if self.conv_scroll > 0 {
            format!("Conversation (scrolled up {})", self.conv_scroll)
        } else {
            "Conversation".to_string()
        };
        let win = Window {
            active,
            shadow: false,
            ..Window::new(&title, Surface::Editor, theme)
        };
        frame.render_widget(win, area);
        self.hits.register(area, Target::Pane(Focus::Conversation));
        let mut inner = win.inner(area);
        if narrow && inner.height > 1 {
            let row = Rect::new(inner.x, inner.y, inner.width, 1);
            self.tab_row(
                frame,
                row,
                &[
                    (Tab::Conversation, "1 Conversation"),
                    (Tab::Changes, "2 Changes"),
                    (Tab::Tools, "3 Tools"),
                ],
                Tab::Conversation,
            );
            inner = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1);
        }
        if inner.is_empty() {
            return;
        }
        let w = usize::from(inner.width);
        let h = usize::from(inner.height);
        // Pass 1: refresh wrapped caches and total.
        let mut total = 0;
        for entry in &mut self.entries {
            if !matches!(entry.kind, EntryKind::Tool(_)) {
                let fresh = entry.cache.as_ref().is_some_and(|(cw, _)| *cw == w);
                if !fresh {
                    entry.cache = Some((w, wrap_entry(&entry.kind, &entry.text, w)));
                }
                total += entry.cache.as_ref().map_or(0, |(_, rows)| rows.len());
            } else {
                total += 1;
            }
        }
        if let Some(stream) = &mut self.streaming {
            let fresh = stream.cache.as_ref().is_some_and(|(cw, _)| *cw == w);
            if !fresh {
                stream.cache = Some((w, wrap_entry(&EntryKind::Assistant, &stream.text, w)));
            }
            total += stream.cache.as_ref().map_or(0, |(_, rows)| rows.len());
        }
        // Keep the viewport still while the user is scrolled back and output arrives.
        if self.conv_scroll > 0 && total > self.conv_total {
            self.conv_scroll += total - self.conv_total;
        }
        self.conv_total = total;
        self.conv_page = h;
        self.conv_scroll = self.conv_scroll.min(total.saturating_sub(h));
        let end = total - self.conv_scroll;
        let start = end.saturating_sub(h);
        // Pass 2: collect only the visible rows.
        let mut visible: Vec<(String, LineKind)> = Vec::with_capacity(h);
        let mut tool_rows: Vec<(usize, usize)> = Vec::new();
        let mut index = 0;
        let mut push = |rows: Vec<(String, LineKind)>, index: &mut usize| {
            for row in rows {
                if *index >= start && *index < end {
                    visible.push(row);
                }
                *index += 1;
            }
        };
        for entry in &self.entries {
            match &entry.kind {
                EntryKind::Tool(call) => {
                    if index >= start
                        && index < end
                        && let Some(tool) = self.tool_index(call)
                    {
                        tool_rows.push((index - start, tool));
                    }
                    let (line, kind) = self.tool_summary(call);
                    push(vec![(clip(&line, w), kind)], &mut index);
                }
                kind => {
                    let line_kind = match kind {
                        EntryKind::User => LineKind::User,
                        EntryKind::Note => LineKind::Note,
                        EntryKind::Error => LineKind::Error,
                        _ => LineKind::Assistant,
                    };
                    let rows = entry
                        .cache
                        .as_ref()
                        .map(|(_, r)| r.as_slice())
                        .unwrap_or(&[]);
                    let skip_all = index + rows.len() <= start || index >= end;
                    if skip_all {
                        index += rows.len();
                    } else {
                        push(
                            rows.iter().map(|r| (r.clone(), line_kind)).collect(),
                            &mut index,
                        );
                    }
                }
            }
        }
        if let Some(stream) = &self.streaming
            && let Some((_, rows)) = &stream.cache
        {
            push(
                rows.iter()
                    .map(|r| (r.clone(), LineKind::Assistant))
                    .collect(),
                &mut index,
            );
        }
        draw_lines(frame, inner, &visible, theme, theme.editor);
        for (row, tool) in tool_rows {
            let y = inner.y + u16::try_from(row).unwrap_or(0);
            self.hits.register(
                Rect::new(inner.x, y, inner.width, 1),
                Target::ConversationTool(tool),
            );
        }
    }

    /// Mark the shared border while it is being moved, and make it the drag handle. The
    /// registered cells are exactly the drawn ones, from the same arrangement as the panes.
    fn render_divider(&mut self, frame: &mut Frame, layout: &Layout) {
        let Some(divider) = layout.divider else {
            return;
        };
        if self.resize.is_some() || self.is_dragging() {
            let style = self.theme.selection;
            for y in divider.y..divider.bottom() {
                for x in divider.x..divider.right() {
                    frame.buffer_mut()[(x, y)].set_style(style);
                }
            }
        }
        self.hits.register(divider, Target::Divider);
    }

    fn render_inspector(&mut self, frame: &mut Frame, layout: &Layout) {
        if let Some(area) = layout.inspector {
            self.render_inspector_into(frame, area, layout);
        }
    }

    fn render_inspector_into(&mut self, frame: &mut Frame, area: Rect, layout: &Layout) {
        let theme = self.theme;
        let tabbed = layout.mode == InspectorMode::Tabs;
        let current = if tabbed { self.tab } else { self.inspector_tab };
        let current = if current == Tab::Conversation {
            Tab::Tools
        } else {
            current
        };
        let title = if current == Tab::Changes {
            "Changes"
        } else {
            "Tool details"
        };
        let win = Window {
            active: self.focus == Focus::Inspector,
            shadow: false,
            ..Window::new(title, Surface::Panel, theme)
        };
        frame.render_widget(win, area);
        self.hits.register(area, Target::Pane(Focus::Inspector));
        let mut inner = win.inner(area);
        if inner.height > 1 {
            let row = Rect::new(inner.x, inner.y, inner.width, 1);
            let tabs: &[(Tab, &str)] = if tabbed {
                &[
                    (Tab::Conversation, "1 Conversation"),
                    (Tab::Changes, "2 Changes"),
                    (Tab::Tools, "3 Tools"),
                ]
            } else {
                &[(Tab::Changes, "2 Changes"), (Tab::Tools, "3 Tools")]
            };
            self.tab_row(frame, row, tabs, current);
            inner = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1);
        }
        if inner.is_empty() {
            return;
        }
        let w = usize::from(inner.width);
        let h = usize::from(inner.height);
        let mut lines: Vec<(String, LineKind)> = Vec::new();
        let mut header_rows: Vec<usize> = Vec::new();
        if current == Tab::Changes {
            for tool in &self.tools {
                if let Some(preview) = &tool.preview {
                    lines.push((
                        clip(&format!("{} {}", tool.name, tool.call.0), w),
                        LineKind::Heading,
                    ));
                    for line in preview.lines() {
                        for row in wrap(line, w) {
                            lines.push((row, diff_kind(line)));
                        }
                    }
                }
            }
            if lines.is_empty() {
                lines.push((
                    "No proposed or applied changes yet.".to_string(),
                    LineKind::Dim,
                ));
            }
        } else {
            if !self.tools.is_empty() && self.selected_tool.is_none() {
                lines.push((clip(TOOLS_HINT, w), LineKind::Dim));
            }
            for (i, tool) in self.tools.iter().enumerate() {
                let selected = self.selected_tool == Some(i);
                header_rows.push(lines.len());
                let (summary, kind) = self.tool_summary(&tool.call);
                let marker = if selected { '\u{25be}' } else { '\u{25b8}' };
                let glyph = status_glyph(tool.status, tool.started);
                lines.push((
                    clip(
                        &format!("{marker} {glyph} {}", summary.trim_start_matches("[tool] ")),
                        w,
                    ),
                    if selected { LineKind::Selected } else { kind },
                ));
                if selected {
                    if let Some(decision) = &tool.decision {
                        for row in wrap(&format!("  approval {decision}"), w) {
                            lines.push((row, LineKind::Dim));
                        }
                    }
                    for line in tool.output.split('\n') {
                        for row in wrap(&format!("  {line}"), w) {
                            lines.push((row, LineKind::Normal));
                        }
                    }
                    if tool.truncated {
                        lines.push((
                            "  [output truncated in this view]".to_string(),
                            LineKind::Dim,
                        ));
                    }
                }
            }
            if lines.is_empty() {
                lines.push(("No tool calls yet.".to_string(), LineKind::Dim));
            }
        }
        self.insp_page = h;
        if current == Tab::Tools && self.selected_tool != self.selected_seen {
            if let Some(row) = self.selected_tool.and_then(|i| header_rows.get(i).copied()) {
                if row < self.insp_top {
                    self.insp_top = row;
                } else if row >= self.insp_top + h {
                    self.insp_top = row + 1 - h;
                }
            }
            self.selected_seen = self.selected_tool;
        }
        self.insp_top = self.insp_top.min(lines.len().saturating_sub(h));
        let shown = &lines[self.insp_top..];
        draw_lines(frame, inner, shown, theme, theme.panel);
        if current == Tab::Tools {
            for (i, row) in header_rows.iter().enumerate() {
                if *row >= self.insp_top && *row < self.insp_top + h {
                    let y = inner.y + u16::try_from(*row - self.insp_top).unwrap_or(0);
                    self.hits
                        .register(Rect::new(inner.x, y, inner.width, 1), Target::ToolRow(i));
                }
            }
        }
    }

    fn render_prompt(&mut self, frame: &mut Frame, layout: &Layout) {
        let theme = self.theme;
        let area = layout.prompt;
        let active = self.focus == Focus::Prompt;
        let title = if self.needs_new_session {
            "Prompt (new session required)"
        } else {
            "Prompt"
        };
        let win = prompt_window(title, active, theme);
        frame.render_widget(win, area);
        self.hits.register(area, Target::Prompt);
        let inner = win.inner(area);
        if inner.is_empty() {
            return;
        }
        fill(inner, frame.buffer_mut(), " ", theme.input);
        let w = prompt_text_width(area.width, theme);
        self.editor.set_width(w);
        let h = usize::from(inner.height);
        if self.editor.is_empty() {
            text(
                Rect::new(inner.x, inner.y, inner.width, 1),
                frame.buffer_mut(),
                "Type a request. Enter sends; Alt+Enter adds a line.",
                theme.input.fg(ega::GRAY),
            );
        }
        let rows = self.editor.rows(w);
        let (cursor_row, cursor_col) = self.editor.cursor_cell(w);
        let first = (cursor_row + 1).saturating_sub(h);
        for (i, row) in rows.iter().skip(first).take(h).enumerate() {
            text(
                Rect::new(
                    inner.x,
                    inner.y + u16::try_from(i).unwrap_or(0),
                    inner.width,
                    1,
                ),
                frame.buffer_mut(),
                &self.editor.text()[row.start..row.end],
                theme.input,
            );
        }
        if active && self.modals.is_empty() && self.approvals.is_empty() {
            let x = inner.x + u16::try_from(cursor_col).unwrap_or(0);
            let y = inner.y + u16::try_from(cursor_row - first).unwrap_or(0);
            frame.set_cursor_position(Position::new(x.min(inner.right().saturating_sub(1)), y));
        }
    }

    fn render_status(&mut self, frame: &mut Frame, layout: &Layout) {
        let theme = self.theme;
        let model = self.model.as_ref().map_or_else(
            || "no model".to_string(),
            |m| format!("{}/{}", m.provider.0, m.model),
        );
        self.sync_activity();
        let mut activity = self.activity_text();
        let unviewed = self.unviewed_changes();
        if unviewed > 0 {
            activity = format!("{activity} | \u{394} {unviewed}");
        }
        if let Some(warning) = &self.ui_warning {
            activity = format!("{activity} | {warning}");
        }
        let line = status_line(
            &format!(
                " {model} | {} | MCP: n/a | turn {}",
                self.project_name, self.last_turn
            ),
            &activity,
            usize::from(layout.status.width),
        );
        // Resize mode delivers no other input, so the row says which keys it takes.
        let line = if self.resize.is_some() {
            clip(RESIZE_KEYS, usize::from(layout.status.width))
        } else {
            line
        };
        fill(layout.status, frame.buffer_mut(), " ", theme.menu);
        text(
            layout.status,
            frame.buffer_mut(),
            &crate::text::sanitize(&line),
            theme.menu,
        );
        frame.render_widget(
            StatusBar {
                hints: &HINTS,
                theme,
            },
            layout.hints,
        );
        let mut x = layout.hints.x;
        for (i, (key, desc)) in HINTS.iter().enumerate() {
            let w = u16::try_from(width(&format!(" {key} {desc} "))).unwrap_or(0);
            self.hits.register(
                Rect::new(x, layout.hints.y, w, 1).intersection(layout.hints),
                Target::Hint(i),
            );
            x += w;
        }
        let mode = format!("[{}]", self.mode_label());
        let w = u16::try_from(width(&mode)).unwrap_or(0);
        let style = if self.mode_label() == "ALL" {
            Style::new()
                .fg(ega::WHITE)
                .bg(ega::RED)
                .add_modifier(Modifier::BOLD)
        } else {
            theme.menu.add_modifier(Modifier::BOLD)
        };
        let mx = layout.hints.right().saturating_sub(w + 1);
        text(
            Rect::new(mx, layout.hints.y, w, 1),
            frame.buffer_mut(),
            &mode,
            style,
        );
    }

    fn render_modals(&mut self, frame: &mut Frame, layout: &Layout) {
        let theme = self.theme;
        let behind = self.approvals.len().saturating_sub(1);
        if let Some(pending) = self.approvals.front_mut() {
            approval::render(frame, theme, &mut self.hits, pending, behind);
            if let Some(Modal::Confirm(confirm)) = self.modals.last() {
                approval::render_confirm(frame, theme, &mut self.hits, confirm);
            }
            return;
        }
        if let Some(Modal::OAuth(dialog)) = self.modals.last() {
            crate::dialogs::oauth::render(frame, theme, &mut self.hits, dialog);
            return;
        }
        if matches!(
            self.modals.last(),
            Some(Modal::Models(_) | Modal::Mcp(_) | Modal::Settings(_) | Modal::Permissions(_))
        ) && let Some(mut modal) = self.modals.pop()
        {
            let env = self.env();
            let (sheet, mut scroll) = match &mut modal {
                Modal::Models(d) => (d.sheet(&env), d.scroll),
                Modal::Mcp(d) => (d.sheet(&env), d.scroll),
                Modal::Settings(d) => (d.sheet(&env), d.scroll),
                Modal::Permissions(d) => (d.sheet(&env), d.scroll),
                _ => return,
            };
            crate::dialogs::draw_sheet(frame, theme, &mut self.hits, &sheet, &mut scroll);
            match &mut modal {
                Modal::Models(d) => d.scroll = scroll,
                Modal::Mcp(d) => d.scroll = scroll,
                Modal::Settings(d) => d.scroll = scroll,
                Modal::Permissions(d) => d.scroll = scroll,
                _ => {}
            }
            self.modals.push(modal);
            return;
        }
        match self.modals.last() {
            Some(Modal::Help) => {
                let screen = frame.area();
                self.hits.block(screen);
                // Wrap rather than clip, so a narrow screen still shows every key.
                let pw = 76.min(screen.width);
                let rows: Vec<String> = HELP
                    .iter()
                    .flat_map(|line| wrap(line, usize::from(pw.saturating_sub(4))))
                    .collect();
                let area = centered(screen, pw, u16::try_from(rows.len() + 4).unwrap_or(13));
                let win = Window::new("Keys", Surface::Dialog, theme);
                frame.render_widget(win, area);
                self.hits.block(area);
                let inner = win.inner(area);
                for (i, line) in rows.iter().take(usize::from(inner.height)).enumerate() {
                    text(
                        Rect::new(
                            inner.x + 1,
                            inner.y + u16::try_from(i).unwrap_or(0),
                            inner.width.saturating_sub(2),
                            1,
                        ),
                        frame.buffer_mut(),
                        line,
                        theme.dialog,
                    );
                }
            }
            Some(Modal::Menu(state)) => {
                let state = *state;
                let screen = frame.area();
                self.hits.block(screen);
                for i in 0..MENUS.len() {
                    let bar = MenuBar {
                        items: &MENUS,
                        selected: None,
                        theme,
                    };
                    if let Some(r) = bar.item_area(layout.menu, i) {
                        self.hits.register(r, Target::MenuHeader(i));
                    }
                }
                let entries = self.menu_entries(state.menu);
                let items: Vec<MenuItem<'_>> = entries
                    .iter()
                    .map(|e| MenuItem {
                        label: &e.label,
                        shortcut: e.shortcut,
                        enabled: e.enabled,
                    })
                    .collect();
                let bar = MenuBar {
                    items: &MENUS,
                    selected: None,
                    theme,
                };
                let anchor = bar
                    .item_area(layout.menu, state.menu)
                    .map_or(layout.menu.x, |r| r.x);
                let content = entries
                    .iter()
                    .map(|e| {
                        let visible = e.label.replace('~', "");
                        width(&visible) + width(e.shortcut) + 4
                    })
                    .max()
                    .unwrap_or(10)
                    .max(16);
                let pw = u16::try_from(content + 2).unwrap_or(40).min(screen.width);
                let ph = u16::try_from(items.len() + 2).unwrap_or(3);
                let x = anchor.min(screen.right().saturating_sub(pw));
                let area = Rect::new(x, layout.menu.y + 1, pw, ph).intersection(screen);
                // A clipped popup scrolls: draw only the window holding the selection.
                let visible = usize::from(area.height.saturating_sub(2)).max(1);
                let top = scroll_into_view(state.top, state.item, visible, items.len());
                if let Some(Modal::Menu(open)) = self.modals.last_mut() {
                    open.top = top;
                }
                let end = (top + visible).min(items.len());
                let popup = PopupMenu {
                    items: &items[top..end],
                    selected: state.item.saturating_sub(top),
                    theme,
                };
                frame.render_widget(popup, area);
                self.hits.block(area);
                let more = theme.dialog.fg(ega::BLACK);
                let arrow_x = area.right().saturating_sub(3);
                if top > 0 {
                    text(
                        Rect::new(arrow_x, area.y, 1, 1),
                        frame.buffer_mut(),
                        "\u{25B2}",
                        more,
                    );
                }
                if end < items.len() {
                    let y = area.bottom().saturating_sub(1);
                    text(
                        Rect::new(arrow_x, y, 1, 1),
                        frame.buffer_mut(),
                        "\u{25BC}",
                        more,
                    );
                }
                let popup = PopupMenu {
                    items: &items[top..end],
                    selected: state.item.saturating_sub(top),
                    theme,
                };
                for (i, entry) in entries.iter().enumerate().take(end).skip(top) {
                    if entry.enabled
                        && let Some(r) = popup.item_area(area, i - top)
                    {
                        self.hits.register(r, Target::MenuItem(i));
                    }
                }
            }
            _ => {}
        }
    }
}

fn wrap_entry(kind: &EntryKind, text: &str, w: usize) -> Vec<String> {
    let (prefix, indent) = match kind {
        EntryKind::User => ("you> ", "     "),
        EntryKind::Assistant => ("ai>  ", "     "),
        EntryKind::Error => ("! ", "  "),
        _ => ("* ", "  "),
    };
    let inner = w.saturating_sub(prefix.len()).max(1);
    let mut rows = Vec::new();
    for (i, row) in wrap(text, inner).into_iter().enumerate() {
        rows.push(format!("{}{row}", if i == 0 { prefix } else { indent }));
    }
    rows
}

/// The status row: `lead | activity | tokens: n/a`. When it does not fit, the tokens field goes
/// first, then the lead is cut, so the activity (phase and elapsed time) stays visible.
fn status_line(lead: &str, activity: &str, max: usize) -> String {
    let tail = format!(" | {activity}");
    let full = format!("{lead}{tail} | tokens: n/a");
    if crate::text::width(&full) <= max {
        return full;
    }
    let room = max.saturating_sub(crate::text::width(&tail));
    if crate::text::width(lead) <= room {
        return format!("{lead}{tail}");
    }
    if room == 0 {
        return clip(activity, max);
    }
    format!("{}{tail}", clip(lead, room))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every theme turbo-rig ships (only the widget crate's default for now).
    fn shipped_themes() -> Vec<(&'static str, Theme)> {
        vec![("default", Theme::default())]
    }

    const KINDS: [LineKind; 7] = [
        LineKind::Add,
        LineKind::Del,
        LineKind::Error,
        LineKind::Hunk,
        LineKind::Dim,
        LineKind::Note,
        LineKind::Tool,
    ];

    /// Measure: WCAG relative-luminance contrast >= 4.5:1, from the RGB values, of each
    /// status kind's foreground over every background `draw_lines` is called with.
    #[test]
    fn status_colours_meet_wcag_contrast_on_every_surface() {
        let mut failures = Vec::new();
        for (name, theme) in shipped_themes() {
            for (surface, base) in [
                ("editor", theme.editor),
                ("panel", theme.panel),
                ("dialog", theme.dialog),
            ] {
                let bg = base.bg.unwrap();
                let mut check = |label: String, fg: Color| {
                    let ratio = contrast(fg, bg).unwrap();
                    if ratio < MIN_CONTRAST {
                        failures.push(format!("{name}/{surface}/{label}: {ratio:.2}"));
                    }
                };
                check("Normal".into(), base.fg.unwrap());
                for kind in KINDS {
                    check(
                        format!("{kind:?}"),
                        style_for(kind, &theme, base).fg.unwrap(),
                    );
                }
            }
            check_user(&theme, &mut failures);
        }
        assert!(failures.is_empty(), "below 4.5:1: {failures:#?}");
    }

    fn check_user(theme: &Theme, failures: &mut Vec<String>) {
        let base = theme.editor;
        let ratio = contrast(
            style_for(LineKind::User, theme, base).fg.unwrap(),
            base.bg.unwrap(),
        )
        .unwrap();
        if ratio < MIN_CONTRAST {
            failures.push(format!("editor/User: {ratio:.2}"));
        }
    }

    #[test]
    fn contrast_matches_known_wcag_values() {
        let c = contrast(ega::BLACK, ega::WHITE).unwrap();
        assert!((c - 21.0).abs() < 1e-9, "{c}");
        assert!((contrast(ega::WHITE, ega::WHITE).unwrap() - 1.0).abs() < 1e-9);
    }

    fn draw(app: &mut TuiApp) -> String {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..40)
            .map(|y| {
                (0..140)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The hint needs calls with no selection. The first call is selected on arrival and a
    /// later one takes over after eviction, so this state is set directly.
    #[test]
    fn hint_shows_only_while_calls_exist_and_none_is_selected() {
        use turbo_rig_core::{
            CallId, RuntimeEvent, TurnId,
            config::{CliOverrides, ConfigLoader, ConfigPaths, EnvOverrides},
        };
        let dir = tempfile::tempdir().unwrap();
        let (project, global) = (dir.path().join("p"), dir.path().join("g"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&global).unwrap();
        let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
        let snap =
            ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
        let mut app = TuiApp::new(snap);
        assert!(!draw(&mut app).contains(TOOLS_HINT), "no calls, no hint");
        app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
        for c in ["t1-c1", "t1-c2"] {
            app.update(RuntimeEvent::ToolProposed {
                turn: TurnId(1),
                call: CallId(c.into()),
                tool: "read_file".into(),
            })
            .unwrap();
        }
        let s = draw(&mut app);
        assert!(!s.contains(TOOLS_HINT), "selected, so no hint:\n{s}");
        assert!(s.contains('\u{25be}'), "{s}");
        app.selected_tool = None;
        let s = draw(&mut app);
        assert!(s.contains(TOOLS_HINT), "{s}");
        assert!(!s.contains('\u{25be}') && s.contains('\u{25b8}'), "{s}");
        app.selected_tool = Some(1);
        let s = draw(&mut app);
        assert!(!s.contains(TOOLS_HINT), "{s}");
        assert!(s.contains("\u{25be} . read_file t1-c2"), "{s}");
    }
}
