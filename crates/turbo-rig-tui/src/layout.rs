//! Responsive screen geometry. Pure functions of the terminal size, so a resize recomputes
//! both drawing and hit regions from one source.

use ratatui::layout::Rect;

/// Smallest usable terminal; anything smaller shows a resize prompt.
pub const MIN_WIDTH: u16 = 60;
/// Smallest usable terminal height.
pub const MIN_HEIGHT: u16 = 20;
/// Minimum conversation size in a split, in cells.
pub const MIN_CONV_COLS: u16 = 40;
/// Minimum conversation height in a split.
pub const MIN_CONV_ROWS: u16 = 8;
/// Minimum inspector width in a split.
pub const MIN_INSP_COLS: u16 = 24;
/// Minimum inspector height in a split.
pub const MIN_INSP_ROWS: u16 = 6;
/// Default conversation share of the body, in thousandths (60/40).
pub const DEFAULT_FRACTION: u16 = 600;

/// Where the inspector sits when there is room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dock {
    /// Beside the conversation (vertical divider).
    Right,
    /// Under the conversation (horizontal divider).
    Bottom,
}

/// What the user chose for the inspector. Fallbacks for small terminals never change it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InspectorLayout {
    /// Shown at all.
    pub visible: bool,
    /// Preferred dock.
    pub dock: Dock,
    /// Conversation share of the body width when docked right, in thousandths.
    pub right_fraction: u16,
    /// Conversation share of the body height when docked bottom, in thousandths.
    pub bottom_fraction: u16,
}

impl Default for InspectorLayout {
    fn default() -> Self {
        Self {
            visible: true,
            dock: Dock::Right,
            right_fraction: DEFAULT_FRACTION,
            bottom_fraction: DEFAULT_FRACTION,
        }
    }
}

impl InspectorLayout {
    /// Give the conversation `cells` of `total` along `dock`'s axis, clamped to the minimums,
    /// and store it as that dock's fraction. The result converts back to exactly the clamped
    /// size for any `total` up to 1000.
    pub fn set_cells(&mut self, dock: Dock, total: u16, cells: i32) {
        let (min_conv, min_insp) = Self::minimums(dock);
        let max = total.saturating_sub(min_insp).max(min_conv);
        let cells = u16::try_from(cells.clamp(i32::from(min_conv), i32::from(max))).unwrap_or(max);
        let total = u32::from(total).max(1);
        let fraction = (u32::from(cells) * 1000).div_ceil(total).clamp(1, 999);
        let fraction = u16::try_from(fraction).unwrap_or(DEFAULT_FRACTION);
        match dock {
            Dock::Right => self.right_fraction = fraction,
            Dock::Bottom => self.bottom_fraction = fraction,
        }
    }

    /// Restore the 60/40 default of `dock`.
    pub fn reset_split(&mut self, dock: Dock) {
        match dock {
            Dock::Right => self.right_fraction = DEFAULT_FRACTION,
            Dock::Bottom => self.bottom_fraction = DEFAULT_FRACTION,
        }
    }

    fn minimums(dock: Dock) -> (u16, u16) {
        match dock {
            Dock::Right => (MIN_CONV_COLS, MIN_INSP_COLS),
            Dock::Bottom => (MIN_CONV_ROWS, MIN_INSP_ROWS),
        }
    }
}

/// How the body is arranged after fitting the preference to the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectorMode {
    /// Side by side.
    Right,
    /// One above the other.
    Bottom,
    /// One pane at a time, selected by tabs.
    Tabs,
    /// Not shown.
    Hidden,
}

impl InspectorMode {
    /// True for the two modes with a divider.
    #[must_use]
    pub fn is_split(self) -> bool {
        matches!(self, Self::Right | Self::Bottom)
    }
}

/// The effective body layout: the one geometry that drawing and hit maps both use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrangement {
    /// What the preference became at this size.
    pub mode: InspectorMode,
    /// Conversation pane (the whole body unless split).
    pub conversation: Rect,
    /// Inspector pane, split modes only.
    pub inspector: Option<Rect>,
    /// The two border lines the panes share, split modes only. Drawn and clickable.
    pub divider: Option<Rect>,
}

/// Fit `pref` to `body`: the preferred dock if both minimums hold, else bottom, else tabs.
#[must_use]
pub fn arrange(body: Rect, pref: &InspectorLayout) -> Arrangement {
    let whole = |mode| Arrangement {
        mode,
        conversation: body,
        inspector: None,
        divider: None,
    };
    if !pref.visible {
        return whole(InspectorMode::Hidden);
    }
    let right_fits = body.width >= MIN_CONV_COLS + MIN_INSP_COLS && body.height >= MIN_CONV_ROWS;
    let bottom_fits = body.height >= MIN_CONV_ROWS + MIN_INSP_ROWS && body.width >= MIN_CONV_COLS;
    let mode = match pref.dock {
        Dock::Right if right_fits => InspectorMode::Right,
        Dock::Right | Dock::Bottom if bottom_fits => InspectorMode::Bottom,
        _ => InspectorMode::Tabs,
    };
    let share = |total: u16, fraction: u16, min_conv: u16, min_insp: u16| {
        let want = u32::from(total) * u32::from(fraction) / 1000;
        u16::try_from(want)
            .unwrap_or(total)
            .clamp(min_conv, total - min_insp)
    };
    match mode {
        InspectorMode::Right => {
            let w = share(
                body.width,
                pref.right_fraction,
                MIN_CONV_COLS,
                MIN_INSP_COLS,
            );
            Arrangement {
                mode,
                conversation: Rect::new(body.x, body.y, w, body.height),
                inspector: Some(Rect::new(body.x + w, body.y, body.width - w, body.height)),
                divider: Some(Rect::new(body.x + w - 1, body.y, 2, body.height)),
            }
        }
        InspectorMode::Bottom => {
            let h = share(
                body.height,
                pref.bottom_fraction,
                MIN_CONV_ROWS,
                MIN_INSP_ROWS,
            );
            Arrangement {
                mode,
                conversation: Rect::new(body.x, body.y, body.width, h),
                inspector: Some(Rect::new(body.x, body.y + h, body.width, body.height - h)),
                divider: Some(Rect::new(body.x, body.y + h - 1, body.width, 2)),
            }
        }
        _ => whole(mode),
    }
}

/// Regions of the main screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The whole terminal.
    pub area: Rect,
    /// True when the terminal is too small for the interface.
    pub too_small: bool,
    /// How the inspector is arranged at this size.
    pub mode: InspectorMode,
    /// The body between the menu rows and the prompt.
    pub body: Rect,
    /// Menu bar row.
    pub menu: Rect,
    /// Dangerous-mode banner row, present only while bypass is effective.
    pub banner: Option<Rect>,
    /// Conversation pane (the only pane when tabbed or the inspector is hidden).
    pub left: Rect,
    /// Inspector pane, split layouts only.
    pub inspector: Option<Rect>,
    /// Shared border of a split.
    pub divider: Option<Rect>,
    /// Prompt window.
    pub prompt: Rect,
    /// Status information row.
    pub status: Rect,
    /// Key hints row.
    pub hints: Rect,
}

/// Compute the layout. `prompt_rows` is the number of text rows the prompt would like.
#[must_use]
pub fn compute(area: Rect, dangerous: bool, prompt_rows: usize, pref: &InspectorLayout) -> Layout {
    let too_small = area.width < MIN_WIDTH || area.height < MIN_HEIGHT;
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
    let arranged = arrange(body, pref);
    Layout {
        area,
        too_small,
        mode: arranged.mode,
        body,
        menu,
        banner,
        left: arranged.conversation,
        inspector: arranged.inspector,
        divider: arranged.divider,
        prompt,
        status,
        hints,
    }
}
