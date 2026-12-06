//! Whole keyboard workflows against the interface alone: every key press is turned into
//! the runtime commands it should send, every runtime event into what the person sees. No
//! runtime, terminal or network; the cross-crate runs are in `turbo-rig/tests`.
mod support;

use support::*;
use turbo_rig_core::{
    RuntimeCommand, RuntimeEvent, SessionId, ToolStatus, TurnId, TurnOutcome,
    approval::{ApprovalAction, ApprovalMode, Decision, DecisionRecord},
};

const W: u16 = 120;
const H: u16 = 40;

fn resolve(call: &str, action: ApprovalAction, confirmation: bool) -> RuntimeCommand {
    RuntimeCommand::ResolveApproval {
        call: id(call),
        action,
        confirmation,
    }
}

#[test]
fn a_session_from_prompt_to_uncertain_tool_to_resume_reads_back_correctly() {
    let (mut app, root) = app();
    // A prompt is a single Submit, with pasted control characters neutralised before it is sent.
    let mut sent = app.handle(crossterm::event::Event::Paste(
        "fix\u{7}the\u{1b}[31m bug".into(),
    ));
    sent.extend(app.handle(key(crossterm::event::KeyCode::Enter)));
    let [RuntimeCommand::Submit(text)] = sent.as_slice() else {
        panic!("one submission expected: {sent:?}");
    };
    assert!(text.starts_with("fix") && text.ends_with("bug"), "{text:?}");
    assert!(!text.chars().any(char::is_control), "{text:?}");

    // Streamed text with hostile characters is drawn without them.
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    app.update(RuntimeEvent::TextDelta {
        turn: TurnId(1),
        text: "Looking\u{1b}[2J\u{7} now".into(),
    })
    .unwrap();
    let drawn = screen(&mut app, W, H);
    assert!(drawn.contains("Looking"), "{drawn}");
    assert!(!drawn.contains('\u{1b}') && !drawn.contains('\u{7}'));

    // The call waits for the person; one key allows exactly that call.
    open_approval_in_turn(&mut app, &root, "t1-c1", "shell");
    let waiting = screen(&mut app, W, H);
    assert!(
        waiting.contains("Approve tool call") && waiting.contains("shell"),
        "{waiting}"
    );
    assert_eq!(
        type_str(&mut app, "o"),
        vec![resolve("t1-c1", ApprovalAction::AllowOnce, false)]
    );
    app.update(RuntimeEvent::ApprovalDecision {
        id: id("t1-c1"),
        record: DecisionRecord::new(Decision::Allow, "human decision"),
    })
    .unwrap();
    assert!(
        !screen(&mut app, W, H).contains("Approve tool call"),
        "the decision closes the dialog"
    );

    // A call whose outcome is unknown is called that, never "ok" or "failed".
    app.update(RuntimeEvent::ToolFinished {
        turn: TurnId(1),
        call: id("t1-c1"),
        status: ToolStatus::Uncertain,
        content: "outcome uncertain: it may have run".into(),
    })
    .unwrap();
    app.update(RuntimeEvent::TurnFinished {
        turn: TurnId(1),
        outcome: TurnOutcome::Cancelled,
    })
    .unwrap();
    let after = screen(&mut app, W, H);
    assert!(after.to_lowercase().contains("uncertain"), "{after}");

    // A resumed session says what it could not know, and sends nothing by itself.
    app.update(RuntimeEvent::SessionResumed {
        session: SessionId("s1".into()),
        model: None,
        events: Vec::new(),
        total_events: 0,
        uncertain_calls: 2,
        interrupted_turn: true,
    })
    .unwrap();
    let resumed = screen(&mut app, W, H).to_lowercase();
    assert!(
        resumed.contains("uncertain") && resumed.contains('2'),
        "{resumed}"
    );
}

fn open_approval_in_turn(
    app: &mut turbo_rig_tui::TuiApp,
    root: &std::path::Path,
    call: &str,
    tool: &str,
) {
    app.update(RuntimeEvent::ToolProposed {
        turn: TurnId(1),
        call: id(call),
        tool: tool.into(),
    })
    .unwrap();
    app.update(RuntimeEvent::ApprovalRequested(id(call)))
        .unwrap();
    let p = proposal(
        call,
        tool,
        serde_json::json!({"command": "echo hi"}),
        root.to_path_buf(),
        None,
    );
    app.set_proposal(&id(call), Some(&p));
}

#[test]
fn dangerous_mode_needs_two_deliberate_steps_and_leaving_is_visible() {
    let (mut app, root) = app();
    open_approval(&mut app, &root, "t1-c1", "shell", None);
    screen(&mut app, W, H);
    assert!(
        type_str(&mut app, "e").is_empty(),
        "the first step sends nothing"
    );
    assert!(screen(&mut app, W, H).to_lowercase().contains("confirm"));
    // Escape backs out without a command; the dialog is still the approval.
    assert!(
        app.handle(key(crossterm::event::KeyCode::Esc))
            .iter()
            .all(|c| !matches!(c, RuntimeCommand::ResolveApproval { .. }))
    );
    assert!(!screen(&mut app, W, H).contains("DANGEROUS"));
    // Confirm for real, in the second step only.
    let again = type_str(&mut app, "e");
    assert!(again.is_empty());
    let confirmed = type_str(&mut app, "y");
    assert_eq!(
        confirmed,
        vec![resolve(
            "t1-c1",
            ApprovalAction::AllowEverything(turbo_rig_core::Scope::Project),
            true
        )]
    );
    app.update(RuntimeEvent::ApprovalMode {
        mode: ApprovalMode::Ask,
        dangerous: true,
    })
    .unwrap();
    let banner = screen(&mut app, W, H);
    assert!(banner.contains("DANGEROUS"), "{banner}");
    app.update(RuntimeEvent::ApprovalMode {
        mode: ApprovalMode::Ask,
        dangerous: false,
    })
    .unwrap();
    assert!(
        !screen(&mut app, W, H).contains("DANGEROUS"),
        "the banner goes with the mode"
    );
}

#[test]
fn a_tiny_terminal_hides_dialogs_and_keeps_only_exit_and_cancel() {
    let (mut app, root) = app();
    open_approval(&mut app, &root, "t1-c1", "shell", None);
    let small = screen(&mut app, 30, 8);
    assert!(!small.contains("Approve tool call"), "{small}");
    assert!(
        type_str(&mut app, "o").is_empty(),
        "no hidden dialog takes keys"
    );
    // Grown again, the same dialog is back and still answers.
    assert!(screen(&mut app, W, H).contains("Approve tool call"));
    assert_eq!(
        type_str(&mut app, "d"),
        vec![resolve("t1-c1", ApprovalAction::Deny, false)]
    );
}
