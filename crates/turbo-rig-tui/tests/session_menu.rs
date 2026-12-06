//! The Session menu lists saved sessions; a resume rebuilds the view from validated events
//! and never runs anything.

mod support;

use support::*;
use turbo_rig_core::{
    CallId, RuntimeCommand, RuntimeEvent, SessionId, ToolStatus,
    sessions::{ResumeFailure, SessionSummary, VisibleEvent},
};

fn summary(id: &str, title: &str) -> SessionSummary {
    SessionSummary {
        session: SessionId(id.into()),
        sequence: 1,
        updated: 0,
        title: title.into(),
        turns: 1,
    }
}

fn open_session_menu(app: &mut turbo_rig_tui::TuiApp) -> String {
    app.handle(alt('s'));
    screen(app, 120, 40)
}

#[test]
fn saved_sessions_are_offered_and_resume_sends_the_command() {
    let (mut app, _root) = app();
    app.update(RuntimeEvent::SessionActive(SessionId("cur".into())))
        .unwrap();
    app.update(RuntimeEvent::SessionsListed(vec![
        summary("cur", "current work"),
        summary("old1", "fix ~the~ parser"),
    ]))
    .unwrap();
    let shown = open_session_menu(&mut app);
    assert!(shown.contains("Resume: fix"), "{shown}");
    assert!(
        !shown.contains("Resume: current"),
        "the active session is not offered"
    );
    // The title's tildes never become mnemonic markup.
    assert!(shown.contains("fix \u{223C}the\u{223C} parser"), "{shown}");
    app.take_commands();
    let (x, y) = find(&shown, "Resume: fix").unwrap();
    let mut sent = app.handle(click(x + 2, y));
    sent.extend(app.take_commands());
    assert_eq!(
        sent,
        vec![RuntimeCommand::ResumeSession(SessionId("old1".into()))]
    );
}

#[test]
fn a_resumed_session_rebuilds_the_view_and_warns_about_uncertain_calls() {
    let (mut app, _root) = app();
    app.update(RuntimeEvent::SessionResumed {
        session: SessionId("old1".into()),
        model: None,
        events: vec![
            VisibleEvent::User {
                text: "read it".into(),
            },
            VisibleEvent::Tool {
                call: CallId("t1-c1".into()),
                name: "shell".into(),
                status: ToolStatus::Uncertain,
                content: "outcome unknown".into(),
            },
            VisibleEvent::Assistant {
                text: "it said hello\u{1b}[31m".into(),
            },
        ],
        total_events: 3,
        uncertain_calls: 1,
        interrupted_turn: true,
    })
    .unwrap();
    let shown = screen(&mut app, 120, 40);
    assert!(
        shown.contains("read it") && shown.contains("it said hello"),
        "{shown}"
    );
    assert!(!shown.contains('\u{1b}'));
    assert!(shown.contains("not run again"), "{shown}");
    assert!(app.take_commands().is_empty(), "resuming emits no commands");
}

#[test]
fn a_failed_resume_says_why_and_leaves_the_conversation() {
    let (mut app, _root) = app();
    app.update(RuntimeEvent::SessionResumed {
        session: SessionId("a".into()),
        model: None,
        events: vec![VisibleEvent::User {
            text: "keep me".into(),
        }],
        total_events: 1,
        uncertain_calls: 0,
        interrupted_turn: false,
    })
    .unwrap();
    app.update(RuntimeEvent::SessionResumeFailed {
        session: SessionId("b".into()),
        reason: ResumeFailure::Corrupt,
    })
    .unwrap();
    let shown = screen(&mut app, 120, 40);
    assert!(shown.contains("keep me"), "{shown}");
    assert!(shown.contains("Could not resume session b"), "{shown}");
    assert!(shown.contains("starts a clean one"), "{shown}");
}
