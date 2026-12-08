//! The Window menu, F6 / Ctrl+F5, docking, resizing, fallbacks and hiding, asserted on the
//! screen cells of a TestBackend frame.
mod support;
use crossterm::event::{Event, KeyCode, KeyModifiers};
use support::*;
use turbo_rig_core::{RuntimeEvent, TurnId};
use turbo_rig_tui::{Dock, InspectorMode, TuiApp};

const W: u16 = 120;
const H: u16 = 30;
/// A body row clear of titles and the tab row: the borders of both panes are drawn here.
const MID: usize = 8;

fn shown(app: &mut TuiApp) -> String {
    screen(app, W, H)
}

/// Columns of the vertical border glyphs on one screen row.
fn borders(s: &str, y: usize) -> Vec<usize> {
    s.lines()
        .nth(y)
        .unwrap()
        .chars()
        .enumerate()
        .filter(|(_, c)| matches!(c, '\u{2551}' | '\u{2502}'))
        .map(|(i, _)| i)
        .collect()
}

/// Width of the conversation pane when docked right (its right border column plus one).
fn conv_width(s: &str) -> usize {
    let b = borders(s, MID);
    assert_eq!(b.len(), 4, "two panes side by side:\n{s}");
    b[2]
}

/// Height of the conversation pane when docked bottom: the body starts on row 1.
fn conv_height(s: &str) -> usize {
    find(s, "Tool details").unwrap().1 as usize - 1
}

fn shift(code: KeyCode) -> crossterm::event::Event {
    keym(code, KeyModifiers::SHIFT)
}

fn ctrl_f5() -> crossterm::event::Event {
    keym(KeyCode::F(5), KeyModifiers::CONTROL)
}

fn dock_bottom(app: &mut TuiApp) {
    shown(app);
    app.handle(alt('w'));
    app.handle(ch('b'));
}

#[test]
fn window_menu_sits_between_settings_and_help_and_shows_its_states() {
    let (mut app, _) = app();
    shown(&mut app);
    app.handle(alt('w'));
    let s = shown(&mut app);
    let bar = s.lines().next().unwrap();
    assert!(
        bar.find("Settings").unwrap() < bar.find("Window").unwrap()
            && bar.find("Window").unwrap() < bar.find("Help").unwrap(),
        "{bar}"
    );
    for item in [
        "\u{221a} Changes / Tool details",
        "F6",
        "\u{2022} Dock right",
        "\u{25cb} Dock bottom",
        "Resize split...",
        "Ctrl+F5",
        "Reset split size",
    ] {
        assert!(s.contains(item), "missing {item:?}:\n{s}");
    }
}

#[test]
fn f10_arrows_reach_the_window_menu() {
    let (mut app, _) = app();
    shown(&mut app);
    app.handle(key(KeyCode::F(10)));
    for _ in 0..5 {
        app.handle(key(KeyCode::Right));
    }
    let s = shown(&mut app);
    assert!(
        s.contains("Dock right") && s.contains("Reset split size"),
        "{s}"
    );
    assert!(!s.contains("Reload settings"), "{s}");
}

#[test]
fn hidden_clears_the_check_and_disables_resize() {
    let (mut app, _) = app();
    shown(&mut app);
    app.handle(key(KeyCode::F(6)));
    app.handle(alt('w'));
    let s = shown(&mut app);
    assert!(
        !s.contains('\u{221a}') && s.contains(" Changes / Tool details"),
        "{s}"
    );
    let buf = render_buffer(&mut app, W, H);
    let (rx, ry) = find(&s, "Resize split").unwrap();
    let (ex, ey) = find(&s, "Reset split").unwrap();
    assert_ne!(
        buf[(rx, ry)].fg,
        buf[(ex, ey)].fg,
        "a disabled item is drawn differently"
    );
    // Its mnemonic does nothing and Enter on it cannot be reached.
    app.handle(ch('s'));
    app.handle(key(KeyCode::Enter));
    let s = shown(&mut app);
    assert!(!s.contains("RESIZE"), "{s}");
}

#[test]
fn resize_is_disabled_in_tab_mode() {
    let (mut app, _) = app();
    screen(&mut app, 62, 20);
    type_str(&mut app, "a");
    app.handle(keym(KeyCode::Enter, KeyModifiers::ALT));
    type_str(&mut app, "b");
    let s = screen(&mut app, 62, 20);
    assert!(s.contains("1 Conversation"), "tab mode:\n{s}");
    app.handle(ctrl_f5());
    let s = screen(&mut app, 62, 20);
    assert!(!s.contains("RESIZE"), "{s}");
}

#[test]
fn f6_hides_and_shows_the_inspector_and_the_conversation_fills_the_body() {
    let (mut app, _) = app();
    let s = shown(&mut app);
    assert!(s.contains("Tool details"), "{s}");
    assert_eq!(borders(&s, MID).len(), 4, "{s}");
    app.handle(key(KeyCode::F(6)));
    let s = shown(&mut app);
    assert!(
        !s.contains("Tool details") && !s.contains("2 Changes"),
        "{s}"
    );
    assert_eq!(
        borders(&s, MID),
        vec![0, usize::from(W) - 1],
        "one pane across the whole body:\n{s}"
    );
    assert!(
        s.contains("Prompt") && s.contains("[Ask]"),
        "full-width chrome stays:\n{s}"
    );
    app.handle(key(KeyCode::F(6)));
    let s = shown(&mut app);
    assert!(s.contains("Tool details"), "{s}");
}

#[test]
fn toggle_from_the_menu_works_and_keeps_tool_data() {
    let (mut app, _) = app();
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    app.update(RuntimeEvent::ToolProposed {
        turn: TurnId(1),
        call: id("t1-c1"),
        tool: "read_file".into(),
    })
    .unwrap();
    shown(&mut app);
    app.handle(alt('w'));
    app.handle(ch('c'));
    let s = shown(&mut app);
    assert!(!s.contains("Tool details"), "hidden:\n{s}");
    assert!(
        s.contains("[tool] read_file t1-c1"),
        "the event stays in the log:\n{s}"
    );
    app.handle(alt('w'));
    app.handle(ch('c'));
    let s = shown(&mut app);
    assert!(
        s.contains("\u{25be} . read_file t1-c1 - waiting"),
        "selection kept:\n{s}"
    );
}

#[test]
fn dock_radio_moves_the_inspector_under_the_conversation_and_back() {
    let (mut app, _) = app();
    shown(&mut app);
    app.handle(alt('w'));
    app.handle(ch('b'));
    let s = shown(&mut app);
    let (cx, cy) = find(&s, "Conversation").unwrap();
    let (ix, iy) = find(&s, "Tool details").unwrap();
    assert!(iy > cy + 5, "inspector under the conversation:\n{s}");
    assert!(ix.abs_diff(cx) < 60, "{s}");
    assert_eq!(borders(&s, MID), vec![0, usize::from(W) - 1], "{s}");
    assert_eq!(app.inspector_layout().dock, Dock::Bottom);
    app.handle(alt('w'));
    let s = shown(&mut app);
    assert!(
        s.contains("\u{2022} Dock bottom") && s.contains("\u{25cb} Dock right"),
        "{s}"
    );
    app.handle(ch('r'));
    let s = shown(&mut app);
    assert_eq!(
        find(&s, "Conversation").unwrap().1,
        find(&s, "Tool details").unwrap().1
    );
}

#[test]
fn keyboard_resize_moves_one_or_five_cells_and_enter_keeps_it() {
    let (mut app, _) = app();
    let s = shown(&mut app);
    assert_eq!(conv_width(&s), 72);
    app.handle(ctrl_f5());
    let s = shown(&mut app);
    assert!(
        s.contains("RESIZE")
            && s.contains("Shift+Arrows")
            && s.contains("Enter")
            && s.contains("Esc"),
        "keys shown in the status row:\n{s}"
    );
    app.handle(key(KeyCode::Left));
    assert_eq!(conv_width(&shown(&mut app)), 71);
    app.handle(shift(KeyCode::Left));
    assert_eq!(conv_width(&shown(&mut app)), 66);
    app.handle(repeat(KeyCode::Right));
    app.handle(shift(KeyCode::Right));
    assert_eq!(conv_width(&shown(&mut app)), 72);
    app.handle(key(KeyCode::Left));
    app.handle(key(KeyCode::Enter));
    let s = shown(&mut app);
    assert!(!s.contains("RESIZE"), "{s}");
    assert_eq!(conv_width(&s), 71, "Enter keeps the size");
}

#[test]
fn escape_restores_the_size_from_before_resize_mode() {
    let (mut app, _) = app();
    shown(&mut app);
    app.handle(ctrl_f5());
    app.handle(shift(KeyCode::Left));
    app.handle(shift(KeyCode::Left));
    assert_eq!(conv_width(&shown(&mut app)), 62);
    app.handle(key(KeyCode::Esc));
    let s = shown(&mut app);
    assert_eq!(conv_width(&s), 72);
    assert!(!s.contains("RESIZE"), "{s}");
    assert_eq!(app.inspector_layout().right_fraction, 600);
}

#[test]
fn resize_mode_delivers_no_other_input_and_bottom_dock_uses_up_down() {
    let (mut app, _) = app();
    dock_bottom(&mut app);
    shown(&mut app);
    let before = conv_height(&shown(&mut app));
    assert_eq!(before, 14);
    app.handle(ctrl_f5());
    // Typing, focus keys, the toggle, menus and the wrong-axis arrows all do nothing.
    type_str(&mut app, "hello");
    for code in [
        KeyCode::Tab,
        KeyCode::F(6),
        KeyCode::F(10),
        KeyCode::Left,
        KeyCode::Right,
    ] {
        assert!(app.handle(key(code)).is_empty());
    }
    app.handle(alt('w'));
    app.handle(wheel(10, 5, true));
    app.handle(click(5, 5));
    assert_eq!(app.prompt(), "");
    assert!(app.inspector_layout().visible);
    assert_eq!(conv_height(&shown(&mut app)), before);
    app.handle(key(KeyCode::Up));
    assert_eq!(conv_height(&shown(&mut app)), before - 1);
    app.handle(shift(KeyCode::Down));
    assert_eq!(conv_height(&shown(&mut app)), before + 4);
    app.handle(key(KeyCode::Enter));
    type_str(&mut app, "ok");
    assert_eq!(app.prompt(), "ok", "input is delivered again");
}

#[test]
fn the_split_is_clamped_to_the_minimums_in_both_docks() {
    let (mut app, _) = app();
    shown(&mut app);
    app.handle(ctrl_f5());
    for _ in 0..30 {
        app.handle(shift(KeyCode::Left));
    }
    assert_eq!(
        conv_width(&shown(&mut app)),
        40,
        "conversation keeps 40 columns"
    );
    for _ in 0..30 {
        app.handle(shift(KeyCode::Right));
    }
    assert_eq!(
        usize::from(W) - conv_width(&shown(&mut app)),
        24,
        "inspector keeps 24 columns"
    );
    app.handle(key(KeyCode::Esc));
    dock_bottom(&mut app);
    app.handle(ctrl_f5());
    for _ in 0..10 {
        app.handle(shift(KeyCode::Up));
    }
    assert_eq!(
        conv_height(&shown(&mut app)),
        8,
        "conversation keeps 8 rows"
    );
    for _ in 0..10 {
        app.handle(shift(KeyCode::Down));
    }
    let s = shown(&mut app);
    assert_eq!(24 - conv_height(&s), 6, "inspector keeps 6 rows:\n{s}");
}

#[test]
fn dragging_the_divider_resizes_live_when_docked_right() {
    let (mut app, _) = app();
    let s = shown(&mut app);
    assert_eq!(borders(&s, MID), vec![0, 71, 72, 119]);
    // Press on the conversation's side of the shared border.
    app.handle(click(71, 5));
    app.handle(drag(60, 5));
    assert_eq!(
        conv_width(&shown(&mut app)),
        61,
        "moves with the pointer, mid-drag"
    );
    app.handle(drag(50, 5));
    app.handle(release(50, 5));
    assert_eq!(conv_width(&shown(&mut app)), 51);
    // The inspector's side of the border grabs it too; a later drag ignores a stray move.
    app.handle(click(51, 5));
    app.handle(drag(80, 5));
    app.handle(release(80, 5));
    assert_eq!(conv_width(&shown(&mut app)), 80);
    app.handle(drag(10, 5));
    assert_eq!(conv_width(&shown(&mut app)), 80, "no drag without a press");
}

#[test]
fn dragging_the_divider_resizes_live_when_docked_bottom() {
    let (mut app, _) = app();
    dock_bottom(&mut app);
    shown(&mut app);
    app.handle(click(10, 14));
    app.handle(drag(10, 10));
    assert_eq!(conv_height(&shown(&mut app)), 10);
    app.handle(release(10, 10));
    assert_eq!(conv_height(&shown(&mut app)), 10);
    app.handle(click(10, 10));
    app.handle(drag(10, 1));
    app.handle(release(10, 1));
    assert_eq!(conv_height(&shown(&mut app)), 8, "clamped to 8 rows");
}

#[test]
fn only_the_drawn_divider_cells_start_a_drag() {
    for bottom in [false, true] {
        let (mut app, _) = app();
        if bottom {
            dock_bottom(&mut app);
        }
        let s = shown(&mut app);
        let base = conv_size(&s, bottom);
        // One cell off either side of the two-cell divider does not grab it.
        let probes: [(u16, u16); 2] = if bottom {
            [(10, 12), (10, 17)]
        } else {
            [(69, 5), (74, 5)]
        };
        for (x, y) in probes {
            app.handle(click(x, y));
            app.handle(drag(x.saturating_sub(10), y.saturating_sub(4)));
            app.handle(release(x, y));
            assert_eq!(conv_size(&shown(&mut app), bottom), base);
        }
    }
}

fn conv_size(s: &str, bottom: bool) -> usize {
    if bottom {
        conv_height(s)
    } else {
        conv_width(s)
    }
}

#[test]
fn each_dock_remembers_its_own_split_and_reset_restores_only_the_current_one() {
    let (mut app, _) = app();
    shown(&mut app);
    app.handle(ctrl_f5());
    app.handle(shift(KeyCode::Left));
    app.handle(key(KeyCode::Enter));
    assert_eq!(conv_width(&shown(&mut app)), 67);
    dock_bottom(&mut app);
    assert_eq!(conv_height(&shown(&mut app)), 14, "bottom starts at 60/40");
    app.handle(ctrl_f5());
    app.handle(shift(KeyCode::Up));
    app.handle(key(KeyCode::Enter));
    assert_eq!(conv_height(&shown(&mut app)), 9);
    // Back to the right dock: its own size is still there.
    app.handle(alt('w'));
    app.handle(ch('r'));
    assert_eq!(conv_width(&shown(&mut app)), 67);
    // Reset restores 60/40 for this dock and leaves the other alone.
    app.handle(alt('w'));
    app.handle(ch('e'));
    assert_eq!(conv_width(&shown(&mut app)), 72);
    let layout = app.inspector_layout();
    assert_eq!(layout.right_fraction, 600);
    assert_ne!(layout.bottom_fraction, 600);
}

#[test]
fn hiding_moves_focus_to_the_conversation_and_tab_skips_the_hidden_inspector() {
    let (mut app, _) = app();
    shown(&mut app);
    // Prompt -> Conversation -> Inspector.
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Tab));
    assert_eq!(screen_cursor(&mut app, W, H).1, None);
    app.handle(key(KeyCode::F(6)));
    // Focus is on the conversation: Tab goes to the prompt (cursor), not to a hidden pane.
    app.handle(key(KeyCode::Tab));
    assert!(screen_cursor(&mut app, W, H).1.is_some());
    // Prompt -> Conversation -> Prompt: the inspector is skipped in both directions.
    app.handle(key(KeyCode::Tab));
    assert_eq!(screen_cursor(&mut app, W, H).1, None);
    app.handle(key(KeyCode::Tab));
    assert!(screen_cursor(&mut app, W, H).1.is_some());
    app.handle(key(KeyCode::BackTab));
    app.handle(key(KeyCode::BackTab));
    assert!(
        screen_cursor(&mut app, W, H).1.is_some(),
        "Shift+Tab skips it too"
    );
}

#[test]
fn unviewed_changes_show_while_hidden_and_clear_when_shown() {
    let (mut app, root) = app();
    screen(&mut app, W, 40);
    app.handle(key(KeyCode::F(6)));
    let s = screen(&mut app, W, 40);
    assert!(!s.contains('\u{394}'), "nothing to count yet:\n{s}");
    open_approval(
        &mut app,
        &root,
        "t1-c1",
        "edit_file",
        Some("a.rs\n@@ -1 +1 @@\n-x\n+y"),
    );
    let s = screen(&mut app, W, 40);
    assert!(s.contains("\u{394} 1"), "{s}");
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: turbo_rig_core::TurnOutcome::Completed,
    })
    .unwrap();
    app.handle(key(KeyCode::F(6)));
    let s = screen(&mut app, W, 40);
    assert!(!s.contains('\u{394}') && s.contains("Tool details"), "{s}");
    // Seen once, so hiding again does not make it new.
    app.handle(key(KeyCode::F(6)));
    let s = screen(&mut app, W, 40);
    assert!(!s.contains('\u{394}'), "{s}");
}

#[test]
fn opening_a_tool_event_from_the_conversation_shows_the_inspector() {
    let (mut app, _) = app();
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    for call in ["t1-c1", "t1-c2"] {
        app.update(RuntimeEvent::ToolProposed {
            turn: TurnId(1),
            call: id(call),
            tool: "read_file".into(),
        })
        .unwrap();
    }
    shown(&mut app);
    app.handle(key(KeyCode::F(6)));
    let s = shown(&mut app);
    assert!(!s.contains("Tool details"), "{s}");
    let (x, y) = find(&s, "[tool] read_file t1-c2").unwrap();
    app.handle(click(x + 2, y));
    let s = shown(&mut app);
    assert!(s.contains("Tool details"), "{s}");
    assert!(
        s.contains("\u{25be} . read_file t1-c2"),
        "that call is open:\n{s}"
    );
    assert!(s.contains("\u{25b8} . read_file t1-c1"), "{s}");
    assert!(app.inspector_layout().visible);
}

#[test]
fn alt_tab_keys_also_show_a_hidden_inspector() {
    let (mut app, _) = app();
    shown(&mut app);
    app.handle(key(KeyCode::F(6)));
    app.handle(alt('2'));
    let s = shown(&mut app);
    assert!(s.contains("No proposed or applied changes yet"), "{s}");
}

#[test]
fn a_right_dock_that_does_not_fit_falls_back_to_bottom_then_tabs_and_recovers() {
    let (mut app, _) = app();
    let pref = app.inspector_layout();
    assert!(!screen(&mut app, 70, 30).contains("1 Conversation"));
    assert_eq!(app.inspector_mode(), InspectorMode::Right);
    // 63 columns cannot hold 40 + 24: the inspector goes under the conversation.
    let s = screen(&mut app, 63, 30);
    let (_, cy) = find(&s, "Conversation").unwrap();
    let (_, iy) = find(&s, "Tool details").unwrap();
    assert!(iy > cy, "bottom dock:\n{s}");
    assert_eq!(app.inspector_mode(), InspectorMode::Bottom);
    // Too few rows for 8 + 6 as well: one pane with tabs.
    type_str(&mut app, "a");
    app.handle(keym(KeyCode::Enter, KeyModifiers::ALT));
    type_str(&mut app, "b");
    let s = screen(&mut app, 63, 20);
    assert!(s.contains("1 Conversation"), "tabs:\n{s}");
    assert_eq!(app.inspector_mode(), InspectorMode::Tabs);
    assert_eq!(
        app.inspector_layout(),
        pref,
        "fallbacks never change the choice"
    );
    // A bigger terminal restores the side-by-side layout.
    let s = screen(&mut app, 120, 40);
    assert_eq!(app.inspector_mode(), InspectorMode::Right);
    assert_eq!(borders(&s, 8).len(), 4, "{s}");
    assert_eq!(app.inspector_layout(), pref);
}

#[test]
fn a_bottom_dock_without_room_falls_back_to_tabs_even_on_a_wide_terminal() {
    let (mut app, _) = app();
    dock_bottom(&mut app);
    type_str(&mut app, "a");
    app.handle(keym(KeyCode::Enter, KeyModifiers::ALT));
    type_str(&mut app, "b");
    let s = screen(&mut app, 120, 20);
    assert!(s.contains("1 Conversation"), "{s}");
    assert_eq!(app.inspector_layout().dock, Dock::Bottom);
    let s = screen(&mut app, 120, 30);
    assert!(!s.contains("1 Conversation"), "{s}");
    assert_eq!(app.inspector_mode(), InspectorMode::Bottom);
}

#[test]
fn a_resize_that_removes_the_split_ends_resize_mode_and_keeps_the_old_size() {
    let (mut app, _) = app();
    shown(&mut app);
    type_str(&mut app, "a");
    app.handle(keym(KeyCode::Enter, KeyModifiers::ALT));
    type_str(&mut app, "b");
    app.handle(ctrl_f5());
    app.handle(shift(KeyCode::Left));
    assert!(shown(&mut app).contains("RESIZE"));
    app.handle(crossterm::event::Event::Resize(62, 20));
    let s = screen(&mut app, 62, 20);
    assert!(s.contains("1 Conversation") && !s.contains("RESIZE"), "{s}");
    assert_eq!(
        app.inspector_layout().right_fraction,
        600,
        "the half-made change is undone"
    );
    type_str(&mut app, "z");
    assert!(app.prompt().ends_with("bz"), "keys are delivered again");
}

#[test]
fn an_approval_arriving_during_a_resize_ends_it_and_restores_the_layout() {
    let (mut app, root) = app();
    shown(&mut app);
    app.handle(ctrl_f5());
    app.handle(shift(KeyCode::Left));
    open_approval(&mut app, &root, "t1-c1", "edit_file", None);
    assert_eq!(app.inspector_layout().right_fraction, 600);
    let s = shown(&mut app);
    assert!(!s.contains("RESIZE"), "{s}");
    // The dialog, not the resize mode, owns the keyboard.
    let commands = app.handle(key(KeyCode::Char('d')));
    assert_eq!(commands.len(), 1, "{commands:?}");
}

#[test]
fn the_divider_is_drawn_as_border_cells_in_both_docks() {
    for bottom in [false, true] {
        let (mut app, _) = app();
        if bottom {
            dock_bottom(&mut app);
        }
        let s = shown(&mut app);
        let lines: Vec<Vec<char>> = s.lines().map(|l| l.chars().collect()).collect();
        let cells: Vec<(usize, usize)> = if bottom {
            // Away from the window controls and the inspector's centred title.
            (12..40)
                .chain(90..118)
                .flat_map(|x| [(x, 14), (x, 15)])
                .collect()
        } else {
            (1..25).flat_map(|y| [(71, y), (72, y)]).collect()
        };
        for (x, y) in cells {
            let c = lines[y][x];
            assert!(
                ('\u{2500}'..='\u{257f}').contains(&c),
                "({x},{y}) is {c:?}:\n{s}"
            );
        }
    }
}

fn two_tools(app: &mut TuiApp) {
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    for call in ["t1-c1", "t1-c2"] {
        app.update(RuntimeEvent::ToolProposed {
            turn: TurnId(1),
            call: id(call),
            tool: "read_file".into(),
        })
        .unwrap();
    }
}

#[test]
fn showing_the_inspector_again_in_tab_mode_keeps_the_arrows_on_the_visible_tab() {
    let (mut app, _) = app();
    two_tools(&mut app);
    type_str(&mut app, "a");
    app.handle(keym(KeyCode::Enter, KeyModifiers::ALT));
    type_str(&mut app, "b");
    screen(&mut app, 62, 20);
    app.handle(alt('3'));
    app.handle(key(KeyCode::F(6)));
    app.handle(key(KeyCode::F(6)));
    let s = screen(&mut app, 62, 20);
    assert!(
        s.contains("Tool details") && s.contains("\u{25be} . read_file t1-c1"),
        "{s}"
    );
    app.handle(key(KeyCode::Down));
    let s = screen(&mut app, 62, 20);
    assert!(
        s.contains("\u{25be} . read_file t1-c2"),
        "the arrow moved the displayed inspector's selection:\n{s}"
    );
}

#[test]
fn showing_the_inspector_keeps_prompt_focus() {
    let (mut app, _) = app();
    screen(&mut app, W, H);
    app.handle(key(KeyCode::F(6)));
    app.handle(key(KeyCode::F(6)));
    assert!(
        screen_cursor(&mut app, W, H).1.is_some(),
        "prompt still focused"
    );
}

#[test]
fn the_wheel_over_a_tool_row_or_the_divider_scrolls_the_conversation() {
    let (mut app, _) = app();
    for i in 0..300 {
        app.update(RuntimeEvent::AssistantMessage {
            turn: TurnId(1),
            text: format!("line number {i}"),
        })
        .unwrap();
    }
    two_tools(&mut app);
    let s = shown(&mut app);
    assert!(!s.contains("scrolled up"), "{s}");
    let (x, y) = find(&s, "[tool] read_file t1-c2").unwrap();
    app.handle(wheel(x + 2, y, true));
    let s = shown(&mut app);
    assert!(s.contains("scrolled up 3"), "wheel over a [tool] row:\n{s}");
    // The shared border's conversation side scrolls the conversation too.
    app.handle(wheel(71, MID as u16, true));
    let s = shown(&mut app);
    assert!(s.contains("scrolled up 6"), "wheel over the divider:\n{s}");
}

fn two_line_prompt(app: &mut TuiApp) {
    type_str(app, "a");
    app.handle(keym(KeyCode::Enter, KeyModifiers::ALT));
    type_str(app, "b");
}

#[test]
fn a_dock_change_that_falls_back_to_tabs_keeps_focus_on_the_displayed_pane() {
    let (mut app, _) = app();
    two_tools(&mut app);
    two_line_prompt(&mut app);
    screen(&mut app, 120, 20);
    app.handle(alt('3'));
    assert_eq!(app.inspector_mode(), InspectorMode::Right);
    app.handle(alt('w'));
    app.handle(ch('b'));
    assert_eq!(app.inspector_mode(), InspectorMode::Tabs);
    let s = screen(&mut app, 120, 20);
    assert!(
        s.contains("Tool details") && s.contains("\u{25be} . read_file t1-c1"),
        "the focused inspector's tab is the one shown:\n{s}"
    );
    app.handle(key(KeyCode::Down));
    let s = screen(&mut app, 120, 20);
    assert!(
        s.contains("\u{25be} . read_file t1-c2"),
        "the arrow moved the displayed selection:\n{s}"
    );
}

#[test]
fn a_terminal_resize_from_split_to_tabs_keeps_focus_on_the_displayed_pane() {
    let (mut app, _) = app();
    two_tools(&mut app);
    two_line_prompt(&mut app);
    screen(&mut app, 120, 20);
    app.handle(alt('3'));
    app.handle(Event::Resize(62, 20));
    assert_eq!(app.inspector_mode(), InspectorMode::Tabs);
    let s = screen(&mut app, 62, 20);
    assert!(s.contains("Tool details"), "{s}");
    app.handle(key(KeyCode::Down));
    let s = screen(&mut app, 62, 20);
    assert!(s.contains("\u{25be} . read_file t1-c2"), "{s}");
}

#[test]
fn a_conversation_focus_stays_on_the_conversation_when_the_split_falls_back_to_tabs() {
    let (mut app, _) = app();
    two_tools(&mut app);
    two_line_prompt(&mut app);
    screen(&mut app, 120, 20);
    app.handle(alt('3'));
    app.handle(alt('1'));
    app.handle(Event::Resize(62, 20));
    let s = screen(&mut app, 62, 20);
    assert!(
        !s.contains("Tool details"),
        "the conversation is shown:\n{s}"
    );
    assert!(app.focus_is_displayed());
}

mod focus_invariant {
    use super::*;
    use proptest::prelude::*;

    #[derive(Clone, Copy, Debug)]
    enum Op {
        F6,
        Tab,
        Pane(char),
        Dock(char),
        Resize(u16, u16),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            Just(Op::F6),
            Just(Op::Tab),
            prop_oneof![Just('1'), Just('2'), Just('3')].prop_map(Op::Pane),
            prop_oneof![Just('r'), Just('b')].prop_map(Op::Dock),
            (60u16..160, 16u16..40).prop_map(|(w, h)| Op::Resize(w, h)),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn focus_always_names_a_displayed_pane(ops in proptest::collection::vec(op(), 1..24)) {
            let (mut app, _) = app();
            two_tools(&mut app);
            two_line_prompt(&mut app);
            let (mut w, mut h) = (120, 20);
            screen(&mut app, w, h);
            for op in ops {
                match op {
                    Op::F6 => { app.handle(key(KeyCode::F(6))); }
                    Op::Tab => { app.handle(key(KeyCode::Tab)); }
                    Op::Pane(c) => { app.handle(alt(c)); }
                    Op::Dock(c) => {
                        app.handle(alt('w'));
                        app.handle(ch(c));
                    }
                    Op::Resize(nw, nh) => {
                        (w, h) = (nw, nh);
                        app.handle(Event::Resize(w, h));
                    }
                }
                prop_assert!(app.focus_is_displayed(), "after {op:?}");
                screen(&mut app, w, h);
                prop_assert!(app.focus_is_displayed(), "after render of {op:?}");
            }
        }
    }
}
