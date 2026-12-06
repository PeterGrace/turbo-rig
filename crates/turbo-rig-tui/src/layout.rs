//! Responsive screen geometry. Pure functions of the terminal size, so a resize recomputes
//! both drawing and hit regions from one source.

use ratatui::layout::Rect;

/// Smallest usable terminal; anything smaller shows a resize prompt.
pub const MIN_WIDTH: u16 = 60;
/// Smallest usable terminal height.
pub const MIN_HEIGHT: u16 = 20;
/// Below this width the inspector becomes a tab of the single primary pane.
pub const WIDE_FROM: u16 = 100;

/// Regions of the main screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The whole terminal.
    pub area: Rect,
    /// True when the terminal is too small for the interface.
    pub too_small: bool,
    /// True when one pane at a time is shown, selected by tabs.
    pub narrow: bool,
    /// Menu bar row.
    pub menu: Rect,
    /// Dangerous-mode banner row, present only while bypass is effective.
    pub banner: Option<Rect>,
    /// Conversation pane (the only pane when narrow).
    pub left: Rect,
    /// Inspector pane, wide layouts only.
    pub right: Option<Rect>,
    /// Prompt window.
    pub prompt: Rect,
    /// Status information row.
    pub status: Rect,
    /// Key hints row.
    pub hints: Rect,
}

/// Compute the layout. `prompt_rows` is the number of text rows the prompt would like.
#[must_use]
pub fn compute(area: Rect, dangerous: bool, prompt_rows: usize) -> Layout {
    let too_small = area.width < MIN_WIDTH || area.height < MIN_HEIGHT;
    let narrow = area.width < WIDE_FROM;
    let row = |y: u16| Rect::new(area.x, y, area.width, 1.min(area.height.saturating_sub(y)));
    let menu = row(area.y);
    let banner = dangerous.then(|| row(area.y.saturating_add(1)));
    let top = area.y + 1 + u16::from(dangerous);
    let hints = row(area.bottom().saturating_sub(1));
    let status = row(area.bottom().saturating_sub(2));
    let chrome = top.saturating_sub(area.y) + 2;
    let free = area.height.saturating_sub(chrome);
    let wanted = u16::try_from(prompt_rows)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .clamp(3, 8);
    let prompt_h = wanted.min(free.saturating_sub(5)).max(3.min(free));
    let body_h = free.saturating_sub(prompt_h);
    let body = Rect::new(area.x, top, area.width, body_h);
    let prompt = Rect::new(area.x, top + body_h, area.width, prompt_h);
    let (left, right) = if narrow {
        (body, None)
    } else {
        let lw = area.width * 3 / 5;
        (
            Rect::new(body.x, body.y, lw, body.height),
            Some(Rect::new(body.x + lw, body.y, area.width - lw, body.height)),
        )
    };
    Layout {
        area,
        too_small,
        narrow,
        menu,
        banner,
        left,
        right,
        prompt,
        status,
        hints,
    }
}
