//! The status bar's activity: what a running turn waits on, elapsed time and the glyph.
//! The clock is fed by hand (`TuiApp::set_now`), so nothing sleeps.
mod support;

use std::time::Duration;

use crossterm::event::KeyCode;
use support::*;
use turbo_rig_core::{RuntimeCommand, RuntimeEvent, ToolStatus, TurnId, TurnOutcome};
use turbo_rig_tui::TuiApp;

const W: u16 = 140;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The status row, found by its `turn N` field.
fn status(app: &mut TuiApp) -> String {
    screen(app, W, 30)
        .lines()
        .find(|l| l.contains("| MCP: n/a |"))
        .expect("status row")
        .to_string()
}

fn start_turn(app: &mut TuiApp) {
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
}

fn propose(app: &mut TuiApp, call: &str, tool: &str) {
    app.update(RuntimeEvent::ToolProposed {
        turn: TurnId(1),
        call: id(call),
        tool: tool.into(),
    })
    .unwrap();
}

fn finish(app: &mut TuiApp, outcome: TurnOutcome) {
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome,
    })
    .unwrap();
}

#[test]
fn an_idle_interface_says_idle_and_needs_no_timer() {
    let (mut app, _) = app();
    assert!(status(&mut app).contains("| idle |"));
    assert_eq!(app.next_wakeup(), None);
    assert!(!app.set_now(Duration::from_secs(3600)));
    assert_eq!(app.next_wakeup(), None);
}

#[test]
fn waiting_for_the_model_counts_seconds_from_the_phase_start() {
    let (mut app, _) = app();
    app.set_now(Duration::from_secs(100));
    start_turn(&mut app);
    assert!(status(&mut app).contains("Waiting for model… 0s"));
    app.set_now(Duration::from_secs(145));
    assert!(status(&mut app).contains("Waiting for model… 45s"));
    app.set_now(Duration::from_secs(100 + 125));
    assert!(status(&mut app).contains("Waiting for model… 2m05s"));
}

#[test]
fn the_glyph_cycles_dot_o_big_o_o_dot() {
    let (mut app, _) = app();
    start_turn(&mut app);
    let frames: Vec<char> = [0, 250, 500, 750, 1000]
        .into_iter()
        .map(|t| {
            app.set_now(ms(t));
            let line = status(&mut app);
            let at = line.find("Waiting").unwrap();
            line[..at].trim_end().chars().last().unwrap()
        })
        .collect();
    assert_eq!(frames, ['.', 'o', 'O', 'o', '.']);
}

#[test]
fn redraws_are_wanted_only_when_the_status_text_changes() {
    let (mut app, _) = app();
    start_turn(&mut app);
    assert_eq!(app.next_wakeup(), Some(ms(250)));
    assert!(!app.set_now(ms(100)), "same glyph, same second");
    assert!(app.set_now(ms(250)), "next glyph");
    assert_eq!(app.next_wakeup(), Some(ms(500)));
    app.set_now(ms(900));
    assert_eq!(app.next_wakeup(), Some(ms(1000)));
    // Time never runs backwards.
    assert!(!app.set_now(ms(10)));
}

#[test]
fn a_running_tool_is_named_and_restarts_the_clock() {
    let (mut app, _) = app();
    start_turn(&mut app);
    app.set_now(Duration::from_secs(30));
    propose(&mut app, "c1", "shell");
    assert!(status(&mut app).contains("Checking approval… 0s"));
    app.update(RuntimeEvent::ToolStarted(id("c1"))).unwrap();
    app.set_now(Duration::from_secs(42));
    assert!(status(&mut app).contains("Running shell… 12s"));
    // The result sends the next request to the model: a new phase, a new clock.
    app.update(RuntimeEvent::ToolFinished {
        turn: TurnId(1),
        call: id("c1"),
        status: ToolStatus::Success,
        content: String::new(),
    })
    .unwrap();
    app.set_now(Duration::from_secs(44));
    assert!(status(&mut app).contains("Waiting for model… 2s"));
}

#[test]
fn a_pending_approval_is_named() {
    let (mut app, _) = app();
    start_turn(&mut app);
    propose(&mut app, "c1", "write_file");
    app.update(RuntimeEvent::ApprovalRequested(id("c1")))
        .unwrap();
    app.set_now(Duration::from_secs(7));
    assert!(status(&mut app).contains("Waiting for your approval… 7s"));
}

#[test]
fn streamed_text_changes_the_phase_to_replying() {
    let (mut app, _) = app();
    start_turn(&mut app);
    app.update(RuntimeEvent::TextDelta {
        turn: TurnId(1),
        text: "Hel".into(),
    })
    .unwrap();
    assert!(status(&mut app).contains("Model replying… 0s"));
}

#[test]
fn the_indicator_is_gone_after_the_turn_ends() {
    for outcome in [
        TurnOutcome::Completed,
        TurnOutcome::Failed,
        TurnOutcome::Cancelled,
    ] {
        let (mut app, _) = app();
        start_turn(&mut app);
        app.set_now(Duration::from_secs(5));
        finish(&mut app, outcome);
        let line = status(&mut app);
        assert!(line.contains("| idle |"), "{outcome:?}: {line}");
        assert!(!line.contains("Waiting for model"));
        assert_eq!(app.next_wakeup(), None);
    }
}

#[test]
fn esc_cancels_and_the_indicator_clears_when_the_turn_reports_it() {
    let (mut app, _) = app();
    start_turn(&mut app);
    assert!(status(&mut app).contains("Waiting for model"));
    let commands = app.handle(key(KeyCode::Esc));
    assert!(commands.contains(&RuntimeCommand::Cancel));
    finish(&mut app, TurnOutcome::Cancelled);
    assert!(status(&mut app).contains("| idle |"));
}

#[test]
fn a_queued_submission_shows_in_the_running_status() {
    let (mut app, _) = app();
    start_turn(&mut app);
    type_str(&mut app, "next");
    app.handle(key(KeyCode::Enter));
    assert!(status(&mut app).contains("(+1 queued)"));
}

#[test]
fn animation_off_keeps_text_and_seconds_but_no_glyph() {
    let config = format!("{CONFIG}\n[ui]\nanimation = false\n");
    let (snap, _) = snapshot(&config);
    let mut app = TuiApp::new(snap);
    start_turn(&mut app);
    assert_eq!(app.next_wakeup(), Some(ms(1000)), "seconds only");
    assert!(!app.set_now(ms(250)));
    let line = status(&mut app);
    assert!(line.contains("| Waiting for model… 0s |"), "{line}");
}

#[test]
fn a_sub_millisecond_phase_start_wakes_exactly_when_the_seconds_change() {
    let config = format!("{CONFIG}\n[ui]\nanimation = false\n");
    let (snap, _) = snapshot(&config);
    let mut app = TuiApp::new(snap);
    app.set_now(Duration::from_micros(100_500));
    start_turn(&mut app);
    // One second after the phase began, not one second after its start rounded down.
    let wake = app.next_wakeup().unwrap();
    assert_eq!(wake, Duration::from_micros(1_100_500));
    assert!(!app.set_now(wake - Duration::from_micros(1)), "still 0s");
    assert!(app.set_now(wake), "1s");
    assert_eq!(app.next_wakeup(), Some(Duration::from_micros(2_100_500)));
}

#[test]
fn at_80_columns_a_long_model_name_cannot_hide_the_phase_or_seconds() {
    let config = r#"
approval_mode = "ask"
[providers.anthropic-gateway]
backend = "ollama"
endpoint = "http://localhost:11434"
models = ["claude-sonnet-4-5-with-a-very-long-configured-name"]
[selected_model]
provider = "anthropic-gateway"
model = "claude-sonnet-4-5-with-a-very-long-configured-name"
"#;
    let (snap, _) = snapshot(config);
    let mut app = TuiApp::new(snap);
    start_turn(&mut app);
    app.set_now(Duration::from_secs(45));
    let text = screen(&mut app, 80, 24);
    let row = text.lines().find(|l| l.contains("Waiting")).expect("row");
    assert!(row.contains("Waiting for model… 45s"), "{row}");
    assert!(row.contains('…') && row.starts_with(" anthropic"), "{row}");
    // Idle with the same long name still fits the row without a panic or overflow.
    finish(&mut app, TurnOutcome::Completed);
    let text = screen(&mut app, 80, 24);
    assert!(text.lines().any(|l| l.contains("| idle")), "{text}");
}

#[test]
fn a_very_long_tool_name_is_cut_but_never_the_seconds_at_any_supported_width() {
    let long = "t".repeat(80);
    for width in [60, 80] {
        let (mut app, _) = app();
        start_turn(&mut app);
        propose(&mut app, "c1", &long);
        app.update(RuntimeEvent::ToolStarted(id("c1"))).unwrap();
        app.set_now(Duration::from_secs(125));
        // Queued submissions add the longest suffix.
        type_str(&mut app, "next");
        app.handle(key(KeyCode::Enter));
        let text = screen(&mut app, width, 24);
        let row = text.lines().find(|l| l.contains("Running")).expect("row");
        assert!(row.contains("… 2m05s (+1 queued)"), "{width}: {row}");
        assert!(row.contains("Running t"), "{width}: {row}");
        assert!(!row.contains(&long), "{width}: {row}");
    }
}
