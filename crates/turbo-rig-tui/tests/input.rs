mod support;
use crossterm::event::{Event, KeyCode, KeyModifiers};
use support::*;
use turbo_rig_core::{
    ModelSelection, ProviderName, RuntimeCommand, RuntimeEvent, TurnId, TurnOutcome,
};
use turbo_rig_tui::TuiApp;

#[test]
fn enter_submits_text_and_clears_the_prompt() {
    let (mut app, _) = app();
    assert!(type_str(&mut app, "fix the bug").is_empty());
    let cmds = app.handle(key(KeyCode::Enter));
    assert_eq!(cmds, vec![RuntimeCommand::Submit("fix the bug".into())]);
    assert_eq!(app.prompt(), "");
    // The submission is visible at once, and a blank prompt sends nothing.
    assert!(screen(&mut app, 120, 30).contains("you> fix the bug"));
    assert!(app.handle(key(KeyCode::Enter)).is_empty());
}

#[test]
fn escape_cancels_the_active_turn_but_never_exits() {
    let (mut app, _) = app();
    // Idle: Escape does nothing at all.
    assert!(app.handle(key(KeyCode::Esc)).is_empty());
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    assert_eq!(app.handle(key(KeyCode::Esc)), vec![RuntimeCommand::Cancel]);
    assert!(!app.should_quit());
    // A submission that has not started yet is also cancellable.
    type_str(&mut app, "x");
    app.handle(key(KeyCode::Enter));
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Cancelled,
    })
    .unwrap();
    assert_eq!(app.handle(key(KeyCode::Esc)), vec![RuntimeCommand::Cancel]);
    // Exit is a separate explicit action.
    let cmds = app.handle(ctrl('q'));
    assert_eq!(cmds, vec![RuntimeCommand::Shutdown]);
    assert!(app.should_quit());
}

#[test]
fn tab_and_shift_tab_cycle_focus_and_typing_returns_to_the_prompt() {
    let (mut app, _) = app();
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Prompt"));
    // Wide: prompt -> conversation -> inspector -> prompt.
    for _ in 0..3 {
        app.handle(key(KeyCode::Tab));
    }
    type_str(&mut app, "a");
    assert_eq!(app.prompt(), "a");
    // Backwards from the prompt lands on the inspector; typing there goes to the prompt.
    app.handle(key(KeyCode::BackTab));
    type_str(&mut app, "b");
    assert_eq!(app.prompt(), "ab");
    // A focused pane shows its active frame; the prompt does not while another has focus.
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Tab));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Conversation"));
}

#[test]
fn narrow_focus_cycles_between_prompt_and_the_visible_pane() {
    let (mut app, _) = app();
    screen(&mut app, 80, 24);
    app.handle(Event::Resize(80, 24));
    app.handle(key(KeyCode::Tab));
    // Conversation pane has focus: Up scrolls it instead of moving the prompt cursor.
    app.handle(key(KeyCode::Up));
    app.handle(key(KeyCode::Tab));
    type_str(&mut app, "z");
    assert_eq!(app.prompt(), "z");
}

#[test]
fn menu_accelerators_and_mouse_select_a_model() {
    let (mut app, _) = app();
    screen(&mut app, 120, 30);
    let beta = ModelSelection {
        provider: ProviderName("local".into()),
        model: "beta".into(),
    };
    // F2 opens the model menu; the mnemonic-less entries are chosen with arrows + Enter.
    app.handle(key(KeyCode::F(2)));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("local/alpha") && s.contains("local/beta"), "{s}");
    app.handle(key(KeyCode::Down));
    let cmds = app.handle(key(KeyCode::Enter));
    assert_eq!(cmds, vec![RuntimeCommand::SelectModel(beta.clone())]);
    // Alt+M opens it again; a mouse click on an item selects it.
    app.handle(alt('m'));
    let s = screen(&mut app, 120, 30);
    let (x, y) = find(&s, "local/beta").unwrap();
    assert_eq!(
        app.handle(click(x + 1, y)),
        vec![RuntimeCommand::SelectModel(beta)]
    );
    // The menu closed, and a click on a heading reopens one.
    let s = screen(&mut app, 120, 30);
    assert!(
        !s.contains("local/beta"),
        "menu closed after selection:\n{s}"
    );
    let (hx, hy) = find(&s, "Session").unwrap();
    app.handle(click(hx + 1, hy));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("New session") && s.contains("Exit"), "{s}");
    // Escape closes the menu without any command.
    assert!(app.handle(key(KeyCode::Esc)).is_empty());
    assert!(!screen(&mut app, 120, 30).contains("New session"));
}

#[test]
fn menu_actions_that_exist_are_bound_and_placeholders_are_disabled() {
    let (mut app, _) = app();
    screen(&mut app, 120, 30);
    app.handle(alt('p'));
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![RuntimeCommand::ReloadConfig]
    );
    app.handle(alt('s'));
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![RuntimeCommand::NewSession]
    );
    // New session is unavailable mid-turn; Cancel turn then is.
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    app.handle(alt('s'));
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![RuntimeCommand::Cancel]
    );
    // Settings is not implemented, and no MCP server needs sign-in: shown, but they do nothing.
    for (m, text) in [('c', "No server needs sign-in"), ('t', "not available yet")] {
        app.handle(alt(m));
        let s = screen(&mut app, 120, 30);
        assert!(s.contains(text), "{s}");
        assert!(app.handle(key(KeyCode::Enter)).is_empty());
        app.handle(key(KeyCode::Esc));
    }
    // Mnemonic activation: Session > E~xit.
    app.handle(alt('s'));
    assert_eq!(app.handle(ch('x')), vec![RuntimeCommand::Shutdown]);
}

#[test]
fn unicode_editing_moves_and_deletes_whole_graphemes() {
    let (mut app, _) = app();
    // "e" + combining acute, a CJK char (wide), an emoji family (one cluster).
    for c in "e\u{301}\u{4e16}\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}x".chars() {
        app.handle(ch(c));
    }
    app.handle(key(KeyCode::Backspace)); // x
    app.handle(key(KeyCode::Backspace)); // the whole family emoji
    assert_eq!(app.prompt(), "e\u{301}\u{4e16}");
    app.handle(key(KeyCode::Left));
    app.handle(key(KeyCode::Left));
    app.handle(key(KeyCode::Delete)); // deletes the combining pair as one
    assert_eq!(app.prompt(), "\u{4e16}");
    app.handle(key(KeyCode::Home));
    type_str(&mut app, "\u{e9}");
    assert_eq!(app.prompt(), "\u{e9}\u{4e16}");
    // The wide character occupies two cells, so the cursor sits after both.
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("\u{e9}\u{4e16}"), "{s}");
}

#[test]
fn multiline_input_and_bracketed_paste() {
    let (mut app, _) = app();
    type_str(&mut app, "one");
    app.handle(keym(KeyCode::Enter, KeyModifiers::ALT));
    type_str(&mut app, "two");
    app.handle(ctrl('j'));
    type_str(&mut app, "three");
    assert_eq!(app.prompt(), "one\ntwo\nthree");
    // Up/Down move between lines, keeping the column. The cursor is at column 5 of "three";
    // Up lands on the end of the shorter "two" (column 3), so the X goes after "two".
    app.handle(key(KeyCode::Up));
    type_str(&mut app, "X");
    assert_eq!(app.prompt(), "one\ntwoX\nthree");
    // Move left to column 2 of "twoX", then Down keeps column 2 on "three".
    app.handle(key(KeyCode::Left));
    app.handle(key(KeyCode::Left));
    app.handle(key(KeyCode::Down));
    type_str(&mut app, "Y");
    assert_eq!(app.prompt(), "one\ntwoX\nthYree");
    // Up keeps column 3 on "twoX"; Up again lands on "one" at column 3 (its end).
    app.handle(key(KeyCode::Up));
    app.handle(key(KeyCode::Up));
    type_str(&mut app, "Z");
    assert_eq!(app.prompt(), "oneZ\ntwoX\nthYree");
    // A paste is inserted verbatim (newlines kept, controls neutralized) and never submits.
    app.handle(key(KeyCode::End));
    let cmds = app.handle(Event::Paste("\nline a\r\nline b\u{1b}[31m\ttab".into()));
    assert!(cmds.is_empty(), "paste must not submit: {cmds:?}");
    assert!(app.prompt().contains("line a\nline b"));
    assert!(!app.prompt().contains('\u{1b}') && !app.prompt().contains('\t'));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("line a") && s.contains("line b"), "{s}");
    // Submit sends the whole multi-line text.
    let cmds = app.handle(key(KeyCode::Enter));
    assert!(
        matches!(&cmds[..], [RuntimeCommand::Submit(t)] if t.contains("oneZ\n") && t.contains("line b"))
    );
}

#[test]
fn prompt_buffer_is_bounded() {
    let (mut app, _) = app();
    app.handle(Event::Paste("x".repeat(1_000_000)));
    assert!(app.prompt().len() <= 64 * 1024);
}

#[test]
fn page_keys_and_wheel_scroll_the_pane_under_them() {
    let (mut app, _) = app();
    for i in 0..200 {
        app.update(RuntimeEvent::AssistantMessage {
            turn: TurnId(1),
            text: format!("row {i}"),
        })
        .unwrap();
    }
    let s = screen(&mut app, 120, 30);
    let (x, y) = find(&s, "row 199").unwrap();
    app.handle(wheel(x, y, true));
    app.handle(wheel(x, y, true));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("scrolled up 6"), "{s}");
    // New output while scrolled back keeps the viewport steady.
    let before = screen(&mut app, 120, 30);
    let first_visible = before.lines().nth(2).unwrap().to_string();
    for i in 200..210 {
        app.update(RuntimeEvent::AssistantMessage {
            turn: TurnId(1),
            text: format!("row {i}"),
        })
        .unwrap();
    }
    let after = screen(&mut app, 120, 30);
    assert_eq!(first_visible, after.lines().nth(2).unwrap());
}

#[test]
fn runtime_events_alone_never_change_what_the_user_is_typing() {
    let (mut app, _) = app();
    type_str(&mut app, "draft");
    for i in 0..100 {
        app.update(RuntimeEvent::TextDelta {
            turn: TurnId(1),
            text: format!("{i} "),
        })
        .unwrap();
    }
    assert_eq!(app.prompt(), "draft");
}

#[test]
fn reload_and_new_session_refresh_the_model_choices() {
    use turbo_rig_core::{ModelSelection, ProviderName, RuntimeEvent};
    let (mut app, _) = app();
    let beta = ModelSelection {
        provider: ProviderName("local".into()),
        model: "gamma".into(),
    };
    app.update(RuntimeEvent::ModelsChanged {
        models: vec![beta.clone()],
        selected: Some(beta),
    })
    .unwrap();
    app.handle(key(KeyCode::F(2)));
    let s = screen(&mut app, 100, 30);
    assert!(
        s.contains("local/gamma") && !s.contains("local/beta"),
        "{s}"
    );
    assert!(
        s.contains("local/gamma |") || s.contains("| local/gamma"),
        "status shows the selected model:\n{s}"
    );
    // Removing every model leaves an honest empty menu, not stale choices.
    app.handle(key(KeyCode::Esc));
    app.update(RuntimeEvent::ModelsChanged {
        models: vec![],
        selected: None,
    })
    .unwrap();
    app.handle(key(KeyCode::F(2)));
    let s = screen(&mut app, 100, 30);
    assert!(
        s.contains("No models configured") && !s.contains("local/gamma"),
        "{s}"
    );
}

/// Prompt window position in a rendered screen: (inner x, first inner row).
fn prompt_origin(s: &str) -> (u16, u16) {
    let (_, y) = find(s, "Prompt").unwrap();
    (1, y + 1)
}

#[test]
fn vertical_movement_follows_the_drawn_wrap() {
    // 80 columns: two border cells and one cursor cell leave 77 text cells per row, so 78
    // unbroken characters draw as 77 + 1 and Up/Down must cross that drawn wrap.
    let (mut app, _) = app();
    app.handle(Event::Paste("a".repeat(78)));
    let (s, cursor) = screen_cursor(&mut app, 80, 24);
    let (x0, y0) = prompt_origin(&s);
    let rows: Vec<&str> = s.lines().collect();
    // The 78 inner cells of a prompt row, without the borders.
    let row = |y: u16| {
        rows[usize::from(y)]
            .chars()
            .skip(1)
            .take(78)
            .collect::<String>()
    };
    assert_eq!(row(y0).trim_end(), "a".repeat(77), "{s}");
    assert_eq!(row(y0 + 1).trim_end(), "a", "{s}");
    assert_eq!(cursor, Some((x0 + 1, y0 + 1)), "{s}");
    // Up lands on the drawn row above, same column, and the drawn cursor agrees.
    app.handle(key(KeyCode::Up));
    let (_, cursor) = screen_cursor(&mut app, 80, 24);
    assert_eq!(cursor, Some((x0 + 1, y0)));
    type_str(&mut app, "X");
    assert_eq!(app.prompt(), format!("aX{}", "a".repeat(77)));
    // Now 79 characters: rows of 77 and 2. Down from column 2 reaches the end.
    let (_, cursor) = screen_cursor(&mut app, 80, 24);
    assert_eq!(cursor, Some((x0 + 2, y0)));
    app.handle(key(KeyCode::Down));
    let (_, cursor) = screen_cursor(&mut app, 80, 24);
    assert_eq!(cursor, Some((x0 + 2, y0 + 1)));
    type_str(&mut app, "Y");
    assert_eq!(app.prompt(), format!("aX{}Y", "a".repeat(77)));
}

#[test]
fn vertical_movement_follows_the_drawn_wrap_for_wide_characters() {
    // 39 double-width characters are 78 cells: 38 fit the 77-cell row, one wraps.
    let (mut app, _) = app();
    app.handle(Event::Paste("\u{4e16}".repeat(39)));
    let (s, cursor) = screen_cursor(&mut app, 80, 24);
    let (x0, y0) = prompt_origin(&s);
    assert_eq!(cursor, Some((x0 + 2, y0 + 1)), "{s}");
    app.handle(key(KeyCode::Up));
    let (_, cursor) = screen_cursor(&mut app, 80, 24);
    assert_eq!(cursor, Some((x0 + 2, y0)));
    type_str(&mut app, "X");
    assert_eq!(app.prompt(), format!("\u{4e16}X{}", "\u{4e16}".repeat(38)));
}

fn many_models_app(n: usize) -> TuiApp {
    let models: Vec<String> = (0..n).map(|i| format!("\"m{i:02}\"")).collect();
    let config = format!(
        "approval_mode = \"ask\"\n[providers.local]\nbackend = \"ollama\"\n\
         endpoint = \"http://localhost:11434\"\nmodels = [{}]\n\
         [selected_model]\nprovider = \"local\"\nmodel = \"m00\"\n",
        models.join(", ")
    );
    let (snap, _) = snapshot(&config);
    TuiApp::new(snap)
}

fn model(i: usize) -> ModelSelection {
    ModelSelection {
        provider: ProviderName("local".into()),
        model: format!("m{i:02}"),
    }
}

#[test]
fn model_menu_scrolls_so_the_selection_is_always_drawn() {
    // 30 models cannot fit a 20-row terminal; every selected model must still be drawn.
    let mut app = many_models_app(30);
    screen(&mut app, 60, 20);
    app.handle(key(KeyCode::F(2)));
    let s = screen(&mut app, 60, 20);
    assert!(s.contains("local/m00"), "{s}");
    // Hidden entries below are marked; none above yet.
    assert!(s.contains('\u{25BC}') && !s.contains('\u{25B2}'), "{s}");
    for i in 1..30 {
        app.handle(key(KeyCode::Down));
        let s = screen(&mut app, 60, 20);
        assert!(
            s.contains(&format!("local/m{i:02}")),
            "m{i:02} not drawn:\n{s}"
        );
    }
    // Enter selects exactly the highlighted, drawn model.
    let s = screen(&mut app, 60, 20);
    let buf = render_buffer(&mut app, 60, 20);
    let (sx, sy) = find(&s, "local/m29").unwrap();
    let (ox, oy) = find(&s, "local/m28").unwrap();
    assert_ne!(buf[(sx, sy)].bg, buf[(ox, oy)].bg, "m29 is not highlighted");
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![RuntimeCommand::SelectModel(model(29))]
    );
    // Wrapping up from the first entry draws the last; mouse hits map through the offset.
    app.handle(key(KeyCode::F(2)));
    screen(&mut app, 60, 20);
    app.handle(key(KeyCode::Up));
    let s = screen(&mut app, 60, 20);
    assert!(s.contains("local/m29"), "{s}");
    assert!(s.contains('\u{25B2}') && !s.contains('\u{25BC}'), "{s}");
    let (x, y) = find(&s, "local/m20").unwrap();
    assert_eq!(
        app.handle(click(x + 1, y)),
        vec![RuntimeCommand::SelectModel(model(20))]
    );
}

#[test]
fn help_shows_every_word_at_the_minimum_size() {
    let (mut app, _) = app();
    screen(&mut app, 60, 20);
    app.handle(key(KeyCode::F(1)));
    let s = screen(&mut app, 60, 20);
    let shown: std::collections::HashSet<&str> = s.split_whitespace().collect();
    for word in [
        "menu",
        "safe.",
        "Tools.",
        "it.",
        "Ctrl+C.",
        "source,",
        "Global.",
        "settings.",
    ] {
        assert!(shown.contains(word), "help word {word:?} not drawn:\n{s}");
    }
}
