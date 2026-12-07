mod support;
use crossterm::event::{Event, KeyCode};
use support::*;
use turbo_rig_core::{
    RuntimeCommand, RuntimeEvent, Scope, TurnId, TurnOutcome,
    approval::{ApprovalAction, ApprovalMode, Decision, DecisionRecord},
};

fn resolve(call: &str, action: ApprovalAction, confirmation: bool) -> RuntimeCommand {
    RuntimeCommand::ResolveApproval {
        call: id(call),
        action,
        confirmation,
    }
}

/// An app whose project settings are approved, so the dialog starts on Project scope.
fn trusted_app() -> (turbo_rig_tui::TuiApp, std::path::PathBuf) {
    let snap = snapshot_trusted(CONFIG, &[]);
    assert!(snap.project_trusted);
    let root = std::path::PathBuf::from(&snap.project_id.0);
    (turbo_rig_tui::TuiApp::new(snap), root)
}

fn open(app: &mut turbo_rig_tui::TuiApp, root: &std::path::Path) {
    open_approval(app, root, "t1-c1", "shell", None);
    screen(app, 100, 30);
}

fn keys(app: &mut turbo_rig_tui::TuiApp, s: &str) -> Vec<RuntimeCommand> {
    type_str(app, s)
}

#[test]
fn all_five_actions_resolve_the_exact_call() {
    let (mut app, root) = trusted_app();
    for (k, action) in [
        ('o', ApprovalAction::AllowOnce),
        ('d', ApprovalAction::Deny),
        ('t', ApprovalAction::AllowTool(Scope::Project)),
        ('s', ApprovalAction::AllowSource(Scope::Project)),
    ] {
        open(&mut app, &root);
        assert_eq!(
            keys(&mut app, &k.to_string()),
            vec![resolve("t1-c1", action, false)],
            "key {k}"
        );
        app.update(RuntimeEvent::TurnFinished {
            turn: TurnId(1),
            outcome: TurnOutcome::Completed,
        })
        .unwrap();
    }
    // Allow everything is the fifth action; see the confirmation tests below.
    open(&mut app, &root);
    assert!(
        keys(&mut app, "e").is_empty(),
        "no command before confirmation"
    );
}

#[test]
fn scope_choice_emits_project_and_global() {
    let (mut app, root) = trusted_app();
    open(&mut app, &root);
    assert_eq!(
        keys(&mut app, "gt"),
        vec![resolve(
            "t1-c1",
            ApprovalAction::AllowTool(Scope::Global),
            false
        )]
    );
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Completed,
    })
    .unwrap();
    open(&mut app, &root);
    assert_eq!(
        keys(&mut app, "gpt"),
        vec![resolve(
            "t1-c1",
            ApprovalAction::AllowTool(Scope::Project),
            false
        )]
    );
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Completed,
    })
    .unwrap();
    open(&mut app, &root);
    assert_eq!(
        keys(&mut app, "gs"),
        vec![resolve(
            "t1-c1",
            ApprovalAction::AllowSource(Scope::Global),
            false
        )]
    );
    // The dialog states the consequences of the chosen scope.
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Completed,
    })
    .unwrap();
    open(&mut app, &root);
    assert!(screen(&mut app, 100, 30).contains("suspends project trust"));
    keys(&mut app, "g");
    assert!(screen(&mut app, 100, 30).contains("applies to all your projects"));
}

#[test]
fn buttons_and_keyboard_focus_work_and_default_focus_is_deny() {
    let (mut app, root) = app();
    // A stray Enter (for example the one that submitted the prompt) must not allow anything.
    open(&mut app, &root);
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![resolve("t1-c1", ApprovalAction::Deny, false)]
    );
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Completed,
    })
    .unwrap();
    // Shift-Tab moves back to Allow once.
    open(&mut app, &root);
    app.handle(key(KeyCode::BackTab));
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![resolve("t1-c1", ApprovalAction::AllowOnce, false)]
    );
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Completed,
    })
    .unwrap();
    // Mouse: click the visible button.
    open(&mut app, &root);
    let s = screen(&mut app, 100, 30);
    let (x, y) = find(&s, "Always source").unwrap();
    assert_eq!(
        app.handle(click(x + 1, y)),
        vec![resolve(
            "t1-c1",
            ApprovalAction::AllowSource(Scope::Global),
            false
        )]
    );
    // Scope radio by mouse changes what a later action emits.
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Completed,
    })
    .unwrap();
    open(&mut app, &root);
    let s = screen(&mut app, 100, 30);
    let (gx, gy) = find(&s, "Global").unwrap();
    assert!(app.handle(click(gx, gy)).is_empty());
    assert_eq!(
        keys(&mut app, "t"),
        vec![resolve(
            "t1-c1",
            ApprovalAction::AllowTool(Scope::Global),
            false
        )]
    );
}

#[test]
fn dangerous_mode_requires_second_confirmation() {
    let (mut app, root) = app();
    open(&mut app, &root);
    let mut enable_commands_before_confirmation = 0;
    let count = |cmds: &[RuntimeCommand]| {
        cmds.iter()
            .filter(|c| {
                matches!(
                    c,
                    RuntimeCommand::ResolveApproval {
                        action: ApprovalAction::AllowEverything(_),
                        ..
                    }
                )
            })
            .count()
    };
    enable_commands_before_confirmation += count(&keys(&mut app, "e"));
    let s = screen(&mut app, 100, 30);
    assert!(s.contains("Confirm: allow everything"), "{s}");
    assert!(
        s.contains("no sandbox") || s.contains("There is no sandbox"),
        "{s}"
    );
    let enable_commands_after_confirmation = count(&keys(&mut app, "y"));
    assert_eq!(enable_commands_before_confirmation, 0);
    assert_eq!(enable_commands_after_confirmation, 1);
    // The command carries the explicit confirmation the broker requires.
    app.update(RuntimeEvent::ApprovalMode {
        mode: ApprovalMode::Ask,
        dangerous: true,
    })
    .unwrap();
    let rendered_status = screen(&mut app, 100, 30);
    assert!(rendered_status.contains("ALL"), "{rendered_status}");
    assert!(
        rendered_status.contains("DANGEROUS MODE"),
        "{rendered_status}"
    );
}

#[test]
fn confirmation_command_carries_the_confirmation_flag_and_scope() {
    let (mut app, root) = app();
    open(&mut app, &root);
    keys(&mut app, "ge");
    assert_eq!(
        keys(&mut app, "y"),
        vec![resolve(
            "t1-c1",
            ApprovalAction::AllowEverything(Scope::Global),
            true
        )]
    );
}

#[test]
fn a_repeating_key_cannot_skip_the_confirmation() {
    let (mut app, root) = app();
    open(&mut app, &root);
    let mut all = Vec::new();
    // Hold `e`: the first press opens the confirmation, the rest must do nothing.
    for _ in 0..50 {
        all.extend(app.handle(ch('e')));
    }
    // Terminals that report repeats send them as such; they never act.
    for _ in 0..50 {
        all.extend(app.handle(repeat(KeyCode::Char('y'))));
        all.extend(app.handle(repeat(KeyCode::Enter)));
    }
    // Hold Enter: it lands on Cancel (the default) and re-opening needs `e` again.
    for _ in 0..50 {
        all.extend(app.handle(key(KeyCode::Enter)));
    }
    // Hold Space the same way.
    for _ in 0..50 {
        all.extend(app.handle(ch(' ')));
    }
    assert_eq!(all, Vec::<RuntimeCommand>::new());
    // A deliberate `y` after reopening still works exactly once.
    keys(&mut app, "e");
    let cmds = keys(&mut app, "yyyy");
    assert_eq!(cmds.len(), 1, "{cmds:?}");
}

#[test]
fn confirmation_is_bound_to_its_call_and_dies_with_it() {
    let (mut app, root) = app();
    open(&mut app, &root);
    keys(&mut app, "e");
    // The call is cancelled while the confirmation is up; it must not linger or act.
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Cancelled,
    })
    .unwrap();
    let s = screen(&mut app, 100, 30);
    assert!(
        !s.contains("Confirm: allow everything") && !s.contains("Approve tool call"),
        "{s}"
    );
    assert!(keys(&mut app, "y").is_empty());
}

#[test]
fn modal_blocks_background_keys_mouse_and_paste() {
    let (mut app, root) = app();
    type_str(&mut app, "draft");
    open(&mut app, &root);
    let before = screen(&mut app, 100, 30);
    for event in [
        key(KeyCode::F(1)),
        key(KeyCode::F(2)),
        key(KeyCode::F(10)),
        alt('m'),
        alt('s'),
        key(KeyCode::PageUp),
        Event::Paste("pasted".into()),
        ch('x'),
    ] {
        app.handle(event);
    }
    assert_eq!(
        app.prompt(),
        "draft",
        "background prompt must not receive input"
    );
    // Clicking the menu bar underneath does nothing.
    let (x, y) = find(&before, "Session").unwrap();
    assert!(app.handle(click(x + 1, y)).is_empty());
    let after = screen(&mut app, 100, 30);
    assert!(
        after.contains("Approve tool call") && !after.contains("New session"),
        "{after}"
    );
    // Escape cancels the turn rather than silently closing an unresolved approval.
    assert_eq!(app.handle(key(KeyCode::Esc)), vec![RuntimeCommand::Cancel]);
    // Exit stays reachable.
    assert_eq!(app.handle(ctrl('q')), vec![RuntimeCommand::Shutdown]);
}

#[test]
fn approval_stays_usable_under_high_rate_runtime_text() {
    let (mut app, root) = app();
    open(&mut app, &root);
    let started = std::time::Instant::now();
    for i in 0..20_000 {
        app.update(RuntimeEvent::TextDelta {
            turn: TurnId(1),
            text: format!("chunk {i} "),
        })
        .unwrap();
        if i % 5_000 == 0 {
            let s = screen(&mut app, 100, 30);
            assert!(s.contains("Approve tool call"), "dialog must stay on top");
        }
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    // Input arriving in between is still handled promptly.
    assert_eq!(
        keys(&mut app, "o"),
        vec![resolve("t1-c1", ApprovalAction::AllowOnce, false)]
    );
    // Streamed text stays bounded.
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Completed,
    })
    .unwrap();
    let s = screen(&mut app, 100, 30);
    assert!(s.contains("[interrupted]"), "{s}");
}

#[test]
fn rejected_attempt_and_ask_do_not_dismiss_the_original_prompt() {
    let (mut app, root) = app();
    open(&mut app, &root);
    app.update(RuntimeEvent::ApprovalAttemptRejected {
        id: id("t1-c1"),
        record: DecisionRecord::new(Decision::Deny, "duplicate call id"),
    })
    .unwrap();
    app.update(RuntimeEvent::ApprovalDecision {
        id: id("t1-c1"),
        record: DecisionRecord::new(Decision::Ask, "needs a decision"),
    })
    .unwrap();
    let s = screen(&mut app, 100, 30);
    assert!(s.contains("Approve tool call"), "{s}");
    assert_eq!(keys(&mut app, "o").len(), 1);
    // Only the terminal decision removes it and shows the reason.
    app.update(RuntimeEvent::ApprovalDecision {
        id: id("t1-c1"),
        record: DecisionRecord::new(Decision::Allow, "approved once"),
    })
    .unwrap();
    let s = screen(&mut app, 100, 30);
    assert!(!s.contains("Approve tool call"), "{s}");
    assert!(s.contains("Approval t1-c1: Allow (approved once)"), "{s}");
}

#[test]
fn queued_approvals_are_resolved_one_at_a_time() {
    let (mut app, root) = app();
    open_approval(&mut app, &root, "t1-c1", "read_file", None);
    open_approval(&mut app, &root, "t1-c2", "shell", None);
    let s = screen(&mut app, 100, 30);
    assert!(s.contains("1 more call"), "{s}");
    // One action resolves only the front call.
    let cmds = keys(&mut app, "o");
    assert_eq!(
        cmds,
        vec![resolve("t1-c1", ApprovalAction::AllowOnce, false)]
    );
    // Until the decision arrives the same call cannot be resolved twice.
    assert!(keys(&mut app, "d").is_empty());
    app.update(RuntimeEvent::ApprovalDecision {
        id: id("t1-c1"),
        record: DecisionRecord::new(Decision::Allow, "ok"),
    })
    .unwrap();
    let s = screen(&mut app, 100, 30);
    assert!(s.contains("Tool: shell"), "{s}");
    assert_eq!(
        keys(&mut app, "d"),
        vec![resolve("t1-c2", ApprovalAction::Deny, false)]
    );
}

#[test]
fn a_failed_resolution_can_be_retried() {
    let (mut app, root) = app();
    open(&mut app, &root);
    assert_eq!(keys(&mut app, "t").len(), 1);
    assert!(keys(&mut app, "t").is_empty());
    app.update(RuntimeEvent::Error("settings changed; reload".into()))
        .unwrap();
    screen(&mut app, 100, 30);
    assert_eq!(keys(&mut app, "o").len(), 1);
}

#[test]
fn dialog_shows_exact_proposal_details_sanitized() {
    let (mut app, root) = app();
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    app.update(RuntimeEvent::ToolProposed {
        turn: TurnId(1),
        call: id("t1-c1"),
        tool: "edit_file".into(),
    })
    .unwrap();
    app.update(RuntimeEvent::ApprovalRequested(id("t1-c1")))
        .unwrap();
    // Before the proposal is fetched, the dialog says so and offers no action.
    let s = screen(&mut app, 100, 30);
    assert!(s.contains("Loading the exact proposal"), "{s}");
    assert!(keys(&mut app, "o").is_empty());
    let outside = std::path::PathBuf::from("/");
    let mut p = proposal(
        "t1-c1",
        "edit_file",
        serde_json::json!({"path": "src/a~b.rs", "note": "\u{1b}[31mred\u{7}"}),
        outside,
        Some("src/a~b.rs\n@@ -1 +1 @@\n-old\n+new"),
    );
    p.identity.source_kind = turbo_rig_core::approval::SourceKind::Mcp;
    p.identity.source_id = "files".into();
    app.set_proposal(&id("t1-c1"), Some(&p));
    screen(&mut app, 100, 40);
    // The diff follows the identity and arguments; scrolling reaches it.
    for _ in 0..4 {
        app.handle(key(KeyCode::Down));
    }
    let lower = screen(&mut app, 100, 40);
    assert!(lower.contains("-old") && lower.contains("+new"), "{lower}");
    for _ in 0..4 {
        app.handle(key(KeyCode::Up));
    }
    let s = screen(&mut app, 100, 40);
    for expected in [
        "mcp/files",
        "edit_file",
        "src/a~b.rs",
        "OUTSIDE the project",
        "Tool grant",
        "Source grant",
        "Allow once",
        "Deny",
        "Allow everything",
    ] {
        assert!(s.contains(expected), "missing {expected:?}:\n{s}");
    }
    assert!(!s.contains('\u{1b}') && !s.contains('\u{7}'), "{s:?}");
    // Tool-level and source-level warnings stay visible on small terminals too.
    let small = screen(&mut app, 60, 20);
    assert!(
        small.contains("Tool grant") && small.contains("Allow everything")
            || small.contains("Always source"),
        "{small}"
    );
    let _ = root;
}

#[test]
fn missing_proposal_dismisses_and_fetch_failure_denies() {
    let (mut app, root) = app();
    open_approval(&mut app, &root, "t1-c1", "shell", None);
    app.set_proposal(&id("t1-c1"), None);
    assert!(!screen(&mut app, 100, 30).contains("Approve tool call"));
    app.update(RuntimeEvent::ApprovalRequested(id("t1-c2")))
        .unwrap();
    app.proposal_unavailable(&id("t1-c2"));
    assert_eq!(
        app.take_commands(),
        vec![resolve("t1-c2", ApprovalAction::Deny, false)]
    );
    assert!(!screen(&mut app, 100, 30).contains("Approve tool call"));
}

#[test]
fn excess_pending_approvals_fail_closed() {
    let (mut app, _) = app();
    for i in 0..200 {
        app.update(RuntimeEvent::ApprovalRequested(id(&format!("t1-c{i}"))))
            .unwrap();
    }
    let denied = app.take_commands();
    assert!(!denied.is_empty());
    assert!(denied.iter().all(|c| matches!(
        c,
        RuntimeCommand::ResolveApproval {
            action: ApprovalAction::Deny,
            confirmation: false,
            ..
        }
    )));
}

#[test]
fn oversized_proposals_say_what_was_not_shown() {
    let (mut app, root) = app();
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    app.update(RuntimeEvent::ToolProposed {
        turn: TurnId(1),
        call: id("t1-c1"),
        tool: "shell".into(),
    })
    .unwrap();
    app.update(RuntimeEvent::ApprovalRequested(id("t1-c1")))
        .unwrap();
    let big = "x".repeat(140_000);
    let p = proposal(
        "t1-c1",
        "shell",
        serde_json::json!({ "command": big }),
        root,
        Some(&"+y\n".repeat(20_000)),
    );
    app.set_proposal(&id("t1-c1"), Some(&p));
    let v = turbo_rig_tui::dialogs::approval::ProposalView::new(&p, std::path::Path::new("/"));
    let text: Vec<&str> = v.details.iter().map(|(l, _)| l.as_str()).collect();
    assert!(!v.complete);
    assert!(
        text.iter()
            .any(|l| l.contains("too large to show in full: this call can only be denied")),
        "{text:?}"
    );
    assert!(
        !text.iter().any(|l| l.contains("xxxx")),
        "no partial arguments"
    );
    // What was not shown cannot be allowed: every allowing key and click does nothing.
    let s = screen(&mut app, 100, 30);
    assert!(s.contains("Arguments too large: Deny only."), "{s}");
    assert!(keys(&mut app, "otse").is_empty());
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Enter));
    assert!(app.take_commands().is_empty());
    assert_eq!(
        keys(&mut app, "d"),
        vec![resolve("t1-c1", ApprovalAction::Deny, false)]
    );
    // A large diff alone is only a convenience view: arguments in full still allow.
    let p = proposal(
        "t1-c1",
        "shell",
        serde_json::json!({ "command": "ls" }),
        std::path::PathBuf::from("/"),
        Some(&"+y\n".repeat(20_000)),
    );
    let v = turbo_rig_tui::dialogs::approval::ProposalView::new(&p, std::path::Path::new("/"));
    assert!(v.complete);
    assert!(
        v.details
            .iter()
            .any(|(l, _)| l.starts_with("[preview truncated"))
    );
}

#[test]
fn identity_and_arguments_are_shown_whole_with_hidden_characters_escaped() {
    let (mut app, root) = app();
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    app.update(RuntimeEvent::ToolProposed {
        turn: TurnId(1),
        call: id("t1-c1"),
        tool: "run".into(),
    })
    .unwrap();
    app.update(RuntimeEvent::ApprovalRequested(id("t1-c1")))
        .unwrap();
    // A tool name long enough that the old two-row header cut it, ending in a marker.
    let name = format!("{}_TAILMARK", "n".repeat(300));
    let mut p = proposal(
        "t1-c1",
        &name,
        serde_json::json!({"command": "echo ok \u{202E}gnp.exe\u{2066} # \u{200B}x"}),
        root,
        None,
    );
    p.identity.source_kind = turbo_rig_core::approval::SourceKind::Mcp;
    p.identity.source_id = "files".into();
    let v = turbo_rig_tui::dialogs::approval::ProposalView::new(&p, std::path::Path::new("/"));
    let all: String = v.details.iter().map(|(l, _)| l.as_str()).collect();
    assert!(all.contains("_TAILMARK"), "{all}");
    // Bidi and invisible characters appear as escapes, never as themselves.
    assert!(
        all.contains("\\u202e") && all.contains("\\u2066") && all.contains("\\u200b"),
        "{all}"
    );
    assert!(!all.contains('\u{202E}') && !all.contains('\u{2066}') && !all.contains('\u{200B}'));
    app.set_proposal(&id("t1-c1"), Some(&p));
    // The whole name is reachable on screen before deciding.
    let mut seen = String::new();
    for _ in 0..12 {
        seen.push_str(&screen(&mut app, 100, 30));
        app.handle(key(KeyCode::Down));
    }
    assert!(seen.contains("TAILMARK"), "{seen}");
    assert!(seen.contains("\\u202egnp.exe"), "{seen}");
}

fn shrink(app: &mut turbo_rig_tui::TuiApp) -> String {
    app.handle(Event::Resize(40, 10));
    screen(app, 40, 10)
}

fn restore(app: &mut turbo_rig_tui::TuiApp) {
    app.handle(Event::Resize(100, 30));
    screen(app, 100, 30);
}

#[test]
fn no_decision_is_accepted_while_the_dialog_is_hidden() {
    let (mut app, root) = app();
    open(&mut app, &root);
    let small = shrink(&mut app);
    assert!(
        small.contains("Terminal too small") && !small.contains("Approve tool call"),
        "{small}"
    );
    // Every shortcut, focus key, paste and click is inert; none resolves the hidden approval.
    let mut cmds = Vec::new();
    for c in "odtsegpy ".chars() {
        cmds.extend(app.handle(ch(c)));
    }
    for k in [
        KeyCode::Enter,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Left,
        KeyCode::Right,
    ] {
        cmds.extend(app.handle(key(k)));
    }
    cmds.extend(app.handle(Event::Paste("o".into())));
    cmds.extend(app.handle(click(5, 5)));
    assert_eq!(cmds, vec![], "nothing may be decided while invisible");
    assert_eq!(app.prompt(), "");
    // Cancel and exit stay available.
    assert_eq!(app.handle(key(KeyCode::Esc)), vec![RuntimeCommand::Cancel]);
    // Once visible again the same shortcut works, and the dialog was untouched.
    restore(&mut app);
    assert_eq!(
        keys(&mut app, "o"),
        vec![resolve("t1-c1", ApprovalAction::AllowOnce, false)]
    );
}

#[test]
fn the_dangerous_confirmation_is_inert_while_hidden() {
    let (mut app, root) = app();
    open(&mut app, &root);
    keys(&mut app, "e");
    assert!(screen(&mut app, 100, 30).contains("Confirm: allow everything"));
    shrink(&mut app);
    let mut cmds = Vec::new();
    for c in "yY ".chars() {
        cmds.extend(app.handle(ch(c)));
    }
    cmds.extend(app.handle(key(KeyCode::Enter)));
    cmds.extend(app.handle(key(KeyCode::Tab)));
    assert_eq!(
        cmds,
        vec![],
        "a hidden confirmation must not enable dangerous mode"
    );
    assert_eq!(app.handle(ctrl('q')), vec![RuntimeCommand::Shutdown]);
    let (mut app, root) = self::app();
    open(&mut app, &root);
    keys(&mut app, "e");
    shrink(&mut app);
    restore(&mut app);
    assert!(
        screen(&mut app, 100, 30).contains("Confirm: allow everything"),
        "still waiting"
    );
    assert_eq!(keys(&mut app, "y").len(), 1);
}

#[test]
fn menus_and_help_are_inert_while_hidden() {
    let (mut app, _) = app();
    app.handle(key(KeyCode::F(10)));
    app.handle(key(KeyCode::Down));
    screen(&mut app, 100, 30);
    shrink(&mut app);
    let mut cmds = app.handle(key(KeyCode::Enter));
    cmds.extend(app.handle(ch('n')));
    assert_eq!(cmds, vec![], "a hidden menu must not run an action");
    restore(&mut app);
    assert!(
        screen(&mut app, 100, 30).contains("New session")
            || screen(&mut app, 100, 30).contains("Reload")
    );
    // Help also stays open rather than closing unseen.
    let (mut app, _) = self::app();
    app.handle(key(KeyCode::F(1)));
    shrink(&mut app);
    app.handle(key(KeyCode::Esc));
    restore(&mut app);
    assert!(screen(&mut app, 100, 30).contains("Keys"));
}

#[test]
fn every_focusable_control_is_drawn_at_the_minimum_size() {
    // Worst-case header: long tool name and cwd wrap, plus the outside-project warning.
    let (mut app, root) = app();
    let tool = format!("tool_{}", "n".repeat(90));
    open_approval(&mut app, &root, "t1-c1", &tool, None);
    let cwd = std::path::PathBuf::from(format!("/{}", "d".repeat(90)));
    let p = proposal(
        "t1-c1",
        &tool,
        serde_json::json!({"command": "ls"}),
        cwd,
        None,
    );
    app.set_proposal(&id("t1-c1"), Some(&p));
    let s = screen(&mut app, 60, 20);
    assert!(s.contains("OUTSIDE the project"), "{s}");
    for label in [
        "Allow once",
        "Deny",
        "Always tool",
        "Always source",
        "Allow everything",
        "Project",
        "Global",
    ] {
        assert!(s.contains(label), "control {label:?} not drawn:\n{s}");
    }
}

#[test]
fn untrusted_project_defaults_to_global_scope_for_every_persistent_action() {
    for (k, action) in [
        ('t', ApprovalAction::AllowTool(Scope::Global)),
        ('s', ApprovalAction::AllowSource(Scope::Global)),
    ] {
        let (mut app, root) = app();
        assert!(!app.snapshot().project_trusted);
        open(&mut app, &root);
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("applies to all your projects"), "{shown}");
        assert_eq!(
            keys(&mut app, &k.to_string()),
            vec![resolve("t1-c1", action, false)],
            "key {k}"
        );
    }
    // Allow everything: the confirmation carries the same default scope.
    let (mut app, root) = app();
    open(&mut app, &root);
    assert!(keys(&mut app, "e").is_empty());
    assert_eq!(
        keys(&mut app, "y"),
        vec![resolve(
            "t1-c1",
            ApprovalAction::AllowEverything(Scope::Global),
            true
        )]
    );
}

#[test]
fn project_scope_stays_selectable_in_an_untrusted_project_and_the_dialog_warns() {
    let (mut app, root) = app();
    open(&mut app, &root);
    keys(&mut app, "p");
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("settings are not approved"), "{shown}");
    assert!(!shown.contains("suspends project trust"), "{shown}");
    assert_eq!(
        keys(&mut app, "t"),
        vec![resolve(
            "t1-c1",
            ApprovalAction::AllowTool(Scope::Project),
            false
        )]
    );
}

/// A longest-possible Auto reason (the app keeps 160 characters) of double-width characters.
fn wide_auto_ask() -> DecisionRecord {
    DecisionRecord::new(
        Decision::Ask,
        Box::leak("\u{754c}".repeat(160).into_boxed_str()),
    )
    .with_provenance(turbo_rig_core::approval::AutoProvenance {
        model: turbo_rig_core::ModelSelection {
            provider: turbo_rig_core::ProviderName("local".into()),
            model: "judge".into(),
        },
        prompt_digest: "abc".into(),
    })
}

/// Open an approval at 60x20 whose Auto reason is the longest wide-character text.
fn open_with_wide_reason(
    app: &mut turbo_rig_tui::TuiApp,
    root: &std::path::Path,
    cwd: Option<&std::path::Path>,
) -> String {
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    app.update(RuntimeEvent::ApprovalDecision {
        id: id("w1"),
        record: wide_auto_ask(),
    })
    .unwrap();
    app.update(RuntimeEvent::ToolProposed {
        turn: TurnId(1),
        call: id("w1"),
        tool: "shell".into(),
    })
    .unwrap();
    app.update(RuntimeEvent::ApprovalRequested(id("w1")))
        .unwrap();
    let p = proposal(
        "w1",
        "shell",
        serde_json::json!({"command": "echo hi"}),
        cwd.unwrap_or(root).to_path_buf(),
        None,
    );
    app.set_proposal(&id("w1"), Some(&p));
    app.handle(Event::Resize(60, 20));
    screen(app, 60, 20)
}

fn details_shown(s: &str) -> bool {
    ["Source:", "Tool:", "Cwd:", "Arguments:"]
        .iter()
        .all(|m| s.contains(m))
}

#[test]
fn a_maximum_wide_auto_reason_cannot_hide_the_details_it_would_approve() {
    let (mut app, root) = trusted_app();
    let s = open_with_wide_reason(&mut app, &root, None);
    assert!(s.contains("Auto passed this to you"), "{s}");
    // The reason yields to the details: they are drawn and the cut is marked.
    assert!(details_shown(&s), "{s}");
    assert!(s.contains("[reason cut]"), "{s}");
    let cmds = keys(&mut app, "o");
    assert_eq!(cmds, vec![resolve("w1", ApprovalAction::AllowOnce, false)]);
}

#[test]
fn allowing_is_refused_while_the_details_cannot_be_shown() {
    let (mut app, _root) = trusted_app();
    // A working directory outside the project adds a warning row; with the wide reason that
    // leaves fewer than the minimum rows for the details at 60x20.
    let root = std::path::PathBuf::from("/nonexistent-project-root");
    let outside = std::path::PathBuf::from("/elsewhere");
    let s = open_with_wide_reason(&mut app, &root, Some(&outside));
    assert!(!details_shown(&s), "the case must hide the arguments:\n{s}");
    assert!(s.contains("Too small: Deny only."), "{s}");
    // No key and no click on an allowing control resolves anything.
    let mut cmds = keys(&mut app, "otse");
    cmds.extend(app.handle(key(KeyCode::Enter)));
    let row = s.lines().position(|l| l.contains("Allow once")).unwrap();
    let col = s.lines().nth(row).unwrap().find("Allow once").unwrap();
    cmds.extend(app.handle(click(
        u16::try_from(col + 2).unwrap(),
        u16::try_from(row).unwrap(),
    )));
    assert_eq!(cmds, vec![], "nothing may be allowed while hidden:\n{s}");
    // The details can still be read by scrolling.
    for _ in 0..3 {
        app.handle(key(KeyCode::Down));
    }
    let scrolled = screen(&mut app, 60, 20);
    assert!(
        scrolled.contains("Arguments:") && scrolled.contains("echo hi"),
        "{scrolled}"
    );
    // Allowing stays refused after scrolling; Deny works.
    assert_eq!(keys(&mut app, "o"), vec![]);
    assert_eq!(
        keys(&mut app, "d"),
        vec![resolve("w1", ApprovalAction::Deny, false)]
    );
}

#[test]
fn allowing_works_once_the_window_is_large_enough_for_the_details() {
    let (mut app, _root) = trusted_app();
    let root = std::path::PathBuf::from("/nonexistent-project-root");
    let outside = std::path::PathBuf::from("/elsewhere");
    open_with_wide_reason(&mut app, &root, Some(&outside));
    assert_eq!(keys(&mut app, "o"), vec![]);
    app.handle(Event::Resize(100, 30));
    let s = screen(&mut app, 100, 30);
    assert!(details_shown(&s), "{s}");
    assert_eq!(
        keys(&mut app, "o"),
        vec![resolve("w1", ApprovalAction::AllowOnce, false)]
    );
}

#[test]
fn the_dangerous_confirmation_shows_its_whole_message_at_the_minimum_size() {
    let (mut app, root) = trusted_app();
    open(&mut app, &root);
    assert!(keys(&mut app, "e").is_empty());
    // At the minimum size the whole message fits and Confirm works.
    app.handle(Event::Resize(60, 20));
    let s = screen(&mut app, 60, 20);
    assert!(
        s.contains("is no sandbox") && s.contains("Esc cancels."),
        "{s}"
    );
    assert_eq!(
        keys(&mut app, "y"),
        vec![RuntimeCommand::ResolveApproval {
            call: id("t1-c1"),
            action: ApprovalAction::AllowEverything(Scope::Project),
            confirmation: true,
        }]
    );
}
