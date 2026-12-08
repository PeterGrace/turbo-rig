//! The Tool details pane: status glyphs, expand markers and the selection hint.
mod support;
use crossterm::event::KeyCode;
use support::*;
use turbo_rig_core::{RuntimeEvent, ToolStatus, TurnId};

const HINT: &str = "Click a call or use \u{2191}/\u{2193} to see its details";

fn propose(app: &mut turbo_rig_tui::TuiApp, call: &str, tool: &str) {
    app.update(RuntimeEvent::ToolProposed {
        turn: TurnId(1),
        call: id(call),
        tool: tool.into(),
    })
    .unwrap();
}

fn finish(app: &mut turbo_rig_tui::TuiApp, call: &str, status: ToolStatus) {
    app.update(RuntimeEvent::ToolFinished {
        turn: TurnId(1),
        call: id(call),
        status,
        content: "body".into(),
    })
    .unwrap();
}

/// The inspector's tool rows (everything right of the conversation pane).
fn rows(s: &str) -> Vec<String> {
    s.lines()
        .filter(|l| l.contains("t1-c"))
        .map(str::to_string)
        .collect()
}

#[test]
fn rows_carry_status_glyphs_and_expand_markers() {
    let (mut app, _) = app();
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    for (c, st) in [
        ("t1-c1", ToolStatus::Success),
        ("t1-c2", ToolStatus::Error),
        ("t1-c3", ToolStatus::Uncertain),
    ] {
        propose(&mut app, c, "read_file");
        finish(&mut app, c, st);
    }
    propose(&mut app, "t1-c4", "read_file");
    let s = screen(&mut app, 140, 40);
    // The first call is auto-selected (expanded); the rest are collapsed.
    for expected in [
        "\u{25be} \u{2713} read_file t1-c1 - ok",
        "\u{25b8} \u{2717} read_file t1-c2 - error",
        "\u{25b8} ? read_file t1-c3 - UNCERTAIN",
        "\u{25b8} . read_file t1-c4 - waiting",
    ] {
        assert!(s.contains(expected), "missing {expected:?}:\n{s}");
    }
    assert!(!s.contains(HINT), "a row is selected, so no hint:\n{s}");
    // The keyboard path: focus the pane, then Down moves the selection and expands it.
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Down));
    let s = screen(&mut app, 140, 40);
    assert!(s.contains("\u{25b8} \u{2713} read_file t1-c1"), "{s}");
    assert!(s.contains("\u{25be} \u{2717} read_file t1-c2"), "{s}");
    assert_eq!(
        rows(&s).iter().filter(|r| r.contains('\u{25be}')).count(),
        1,
        "{s}"
    );
}

#[test]
fn hint_is_absent_without_tool_calls() {
    let (mut app, _) = app();
    let s = screen(&mut app, 140, 40);
    assert!(s.contains("No tool calls yet"), "{s}");
    assert!(!s.contains(HINT), "{s}");
}
