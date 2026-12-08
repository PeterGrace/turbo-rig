mod support;
use support::*;
use turbo_rig_core::{RuntimeEvent, ToolStatus, TurnId, TurnOutcome};

#[test]
fn wide_layout_shows_menu_panes_prompt_status_and_mode() {
    let (mut app, _) = app();
    let s = screen(&mut app, 120, 30);
    for word in ["Project", "Session", "Model", "MCP", "Settings", "Help"] {
        assert!(s.contains(word), "menu {word} missing:\n{s}");
    }
    assert!(s.contains("Conversation"), "{s}");
    assert!(s.contains("Tool details") || s.contains("Changes"), "{s}");
    assert!(s.contains("Prompt"), "{s}");
    assert!(s.contains("local/alpha"), "model in status:\n{s}");
    assert!(s.contains("[Ask]"), "mode banner:\n{s}");
    assert!(s.contains("F1") && s.contains("Esc"), "{s}");
    // Both panes are tiled side by side on the same rows.
    let (cx, cy) = find(&s, "Conversation").unwrap();
    let (ix, iy) = find(&s, "Tool details").unwrap();
    assert_eq!(cy, iy);
    assert!(ix > cx);
}

/// A two-row prompt leaves 13 body rows at 62x20: too few for a bottom dock (8 + 6) and too
/// narrow for a right one (40 + 24), so the screen falls back to tabs.
fn tabbed_app() -> turbo_rig_tui::TuiApp {
    let (mut app, _) = app();
    type_str(&mut app, "a");
    app.handle(keym(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::ALT,
    ));
    type_str(&mut app, "b");
    app
}

#[test]
fn eighty_columns_now_split_side_by_side() {
    let (mut app, _) = app();
    let s = screen(&mut app, 80, 24);
    assert!(
        s.contains("Conversation") && s.contains("Tool details"),
        "{s}"
    );
    assert!(
        !s.contains("1 Conversation"),
        "no tabs when a split fits:\n{s}"
    );
    let (cx, cy) = find(&s, "Conversation").unwrap();
    let (ix, iy) = find(&s, "Tool details").unwrap();
    assert!(ix > cx && cy == iy, "{s}");
}

#[test]
fn narrow_layout_uses_one_pane_with_tabs() {
    let mut app = tabbed_app();
    let s = screen(&mut app, 62, 20);
    assert!(
        s.contains("1 Conversation") && s.contains("2 Changes") && s.contains("3 Tools"),
        "{s}"
    );
    assert!(
        !s.contains("Tool details"),
        "inspector must not overlap:\n{s}"
    );
    // Selecting the Tools tab swaps the primary pane.
    let (x, y) = find(&s, "3 Tools").unwrap();
    app.handle(click(x + 1, y));
    let s = screen(&mut app, 62, 20);
    assert!(s.contains("Tool details"), "{s}");
    assert!(s.contains("No tool calls yet"), "{s}");
}

#[test]
fn too_small_terminal_shows_resize_prompt_and_blocks_clicks() {
    let (mut app, _) = app();
    let s = screen(&mut app, 40, 10);
    assert!(s.contains("Terminal too small"), "{s}");
    assert!(s.contains("60x20"), "{s}");
    assert!(!s.contains("Conversation"), "{s}");
    // Nothing underneath can be clicked while the prompt is up.
    assert!(app.handle(click(1, 0)).is_empty());
    let s = screen(&mut app, 40, 10);
    assert!(!s.contains("Session"), "no menu opened:\n{s}");
}

#[test]
fn resize_refreshes_the_hit_map() {
    let mut app = tabbed_app();
    let wide = screen(&mut app, 120, 30);
    let (tx, ty) = find(&wide, "3 Tools").unwrap();
    // Shrink to the tabbed layout. Until the next render, stale regions must not act.
    app.handle(crossterm::event::Event::Resize(62, 20));
    app.handle(click(tx + 1, ty));
    let narrow = screen(&mut app, 62, 20);
    assert!(narrow.contains("1 Conversation"), "{narrow}");
    // The narrow layout's tab row now answers clicks at its own position.
    let (nx, ny) = find(&narrow, "2 Changes").unwrap();
    assert_ne!((nx, ny), (tx, ty), "layout moved");
    app.handle(click(nx + 1, ny));
    let s = screen(&mut app, 62, 20);
    assert!(s.contains("No proposed or applied changes yet"), "{s}");
    // And back out: the wide hit map is rebuilt for the larger screen.
    app.handle(crossterm::event::Event::Resize(120, 30));
    let wide = screen(&mut app, 120, 30);
    let (wx, wy) = find(&wide, "3 Tools").unwrap();
    app.handle(click(wx + 1, wy));
    let wide = screen(&mut app, 120, 30);
    assert!(wide.contains("No tool calls yet"), "{wide}");
}

#[test]
fn conversation_streams_and_shows_tool_output_and_diffs() {
    let (mut app, root) = app();
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    app.update(RuntimeEvent::TextDelta {
        turn: TurnId(1),
        text: "Reading the ".into(),
    })
    .unwrap();
    app.update(RuntimeEvent::TextDelta {
        turn: TurnId(1),
        text: "file now".into(),
    })
    .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Reading the file now"), "{s}");
    app.update(RuntimeEvent::AssistantMessage {
        turn: TurnId(1),
        text: "Reading the file now".into(),
    })
    .unwrap();
    let diff = "src/a.rs\n@@ -1 +1 @@\n-old line\n+new line";
    open_approval(&mut app, &root, "t1-c1", "edit_file", Some(diff));
    app.update(RuntimeEvent::ToolStarted(id("t1-c1"))).unwrap();
    app.update(RuntimeEvent::ToolOutput {
        call: id("t1-c1"),
        stderr: false,
        text: "partial out\n".into(),
    })
    .unwrap();
    app.update(RuntimeEvent::ToolFinished {
        turn: TurnId(1),
        call: id("t1-c1"),
        status: ToolStatus::Success,
        content: "final result text".into(),
    })
    .unwrap();
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Completed,
    })
    .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("[tool] edit_file t1-c1 - ok"), "{s}");
    assert!(
        s.contains("final result text"),
        "tool detail shows the authoritative result:\n{s}"
    );
    assert!(s.contains("turn 1 completed"), "{s}");
    // The Changes tab shows the diff.
    app.handle(alt('2'));
    let s = screen(&mut app, 120, 30);
    assert!(
        s.contains("-old line") && s.contains("+new line") && s.contains("@@ -1 +1 @@"),
        "{s}"
    );
}

#[test]
fn dangerous_mode_shows_a_persistent_banner_and_all_indicator() {
    let (snap, _) = snapshot("approval_mode = \"dangerous\"\n");
    let mut app = turbo_rig_tui::TuiApp::new(snap);
    let s = screen(&mut app, 100, 30);
    assert!(s.contains("DANGEROUS MODE"), "{s}");
    assert!(s.contains("[ALL]"), "{s}");
}

#[test]
fn external_text_cannot_inject_terminal_control_sequences() {
    let (mut app, _) = app();
    app.update(RuntimeEvent::AssistantMessage {
        turn: TurnId(1),
        text: "hello \u{1b}[2J\u{1b}]0;pwn\u{7} world \u{202e}evil\r\nnext".into(),
    })
    .unwrap();
    app.update(RuntimeEvent::Error("bad \u{9b}31m thing".into()))
        .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(
        !s.contains('\u{1b}')
            && !s.contains('\u{7}')
            && !s.contains('\u{9b}')
            && !s.contains('\u{202e}'),
        "{s:?}"
    );
    assert!(
        s.contains("hello") && s.contains("world") && s.contains("next"),
        "{s}"
    );
}

#[test]
fn long_output_is_bounded_and_scrollback_reaches_old_lines() {
    let (mut app, _) = app();
    for i in 0..300 {
        app.update(RuntimeEvent::AssistantMessage {
            turn: TurnId(1),
            text: format!("line number {i}"),
        })
        .unwrap();
    }
    let s = screen(&mut app, 120, 30);
    assert!(
        s.contains("line number 299") && !s.contains("line number 100"),
        "{s}"
    );
    for _ in 0..30 {
        app.handle(key(crossterm::event::KeyCode::PageUp));
    }
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("scrolled up"), "{s}");
    assert!(!s.contains("line number 299"), "{s}");
    // End returns to following the tail.
    app.handle(key(crossterm::event::KeyCode::Tab));
    app.handle(key(crossterm::event::KeyCode::End));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("line number 299"), "{s}");
}
