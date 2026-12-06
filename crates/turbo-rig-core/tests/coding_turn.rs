#[path = "support/runtime.rs"]
mod support;

use serde_json::json;
use support::{FakeService, Harness, Setup, Step};
use turbo_rig_core::{
    RuntimeCommand, RuntimeEvent, ToolStatus, TurnOutcome, approval::ApprovalAction,
    runtime::Record,
};

fn script() -> Vec<Step> {
    vec![
        Step::tool("call_1", "read_file", json!({"path":"target.txt"})),
        Step::tool(
            "call_2",
            "edit_file",
            json!({"path":"target.txt","old_text":"broken","new_text":"fixed"}),
        ),
        Step::tool(
            "call_3",
            "shell",
            json!({"command":"test \"$(cat target.txt)\" = fixed","cwd":"."}),
        ),
        Step::chunks(&["All ", "done."]),
    ]
}

#[tokio::test]
async fn approved_coding_turn_edits_and_tests_fixture() {
    let service = FakeService::scripted(script());
    let mut h = Harness::start(Setup::new(&service));
    h.submit("fix the fixture").await;
    assert_eq!(
        h.auto_approve_until_finished().await,
        TurnOutcome::Completed
    );
    h.drain();

    let fixture_file_after = h.file("target.txt");
    assert_eq!(fixture_file_after, b"fixed\n");
    let finished = h.finished();
    let shell = &finished[2].2;
    let fixture_test_exit_code =
        serde_json::from_str::<serde_json::Value>(shell).unwrap()["exit_code"]
            .as_i64()
            .unwrap();
    assert_eq!(fixture_test_exit_code, 0);
    let executed_tool_names = h.proposed();
    assert_eq!(executed_tool_names, vec!["read_file", "edit_file", "shell"]);
    assert!(finished.iter().all(|(_, s, _)| *s == ToolStatus::Success));
    // Every model-visible tool is a guarded closure; no model reply reached a raw backend.
    // The only mutation happened after its approval decision, shown by the ordering below.
    let unguarded_backend_calls = h
        .trace
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::ToolFinished { .. }))
        .count()
        - h.trace
            .iter()
            .filter(|e| matches!(e, RuntimeEvent::ToolProposed { .. }))
            .count();
    assert_eq!(unguarded_backend_calls, 0);

    // Per call: proposed, then approval requested, then started, then finished.
    for call in finished.iter().map(|f| &f.0) {
        let position =
            |pred: &dyn Fn(&RuntimeEvent) -> bool| h.trace.iter().position(pred).unwrap();
        let proposed =
            position(&|e| matches!(e, RuntimeEvent::ToolProposed { call: c, .. } if c == call));
        let requested = position(&|e| matches!(e, RuntimeEvent::ApprovalRequested(c) if c == call));
        let started = position(&|e| matches!(e, RuntimeEvent::ToolStarted(c) if c == call));
        let done =
            position(&|e| matches!(e, RuntimeEvent::ToolFinished { call: c, .. } if c == call));
        assert!(
            proposed < requested && requested < started && started < done,
            "{call:?}"
        );
    }
    // Streamed text reached the consumer and the final text is the authoritative message.
    assert!(h.trace.iter().any(|e| matches!(e,
        RuntimeEvent::AssistantMessage { text, .. } if text == "All done.")));
    support::assert_turn_order(&h.trace);

    // Normalized history: user, then call/result pairs, then the answer; the second model
    // request carried the first tool exchange.
    let history = h.handle.history().await.unwrap();
    let kinds: Vec<&str> = history
        .records()
        .iter()
        .map(|r| match r {
            Record::User(_) => "user",
            Record::Assistant(_) => "assistant",
            Record::ToolCall { .. } => "call",
            Record::ToolResult { .. } => "result",
            _ => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "user",
            "call",
            "result",
            "call",
            "result",
            "call",
            "result",
            "assistant"
        ]
    );
    assert_eq!(service.request_count(), 4);
    // Evidence capture for docs and the PR: set TURBO_RIG_TRACE_OUT to a file path.
    if let Ok(path) = std::env::var("TURBO_RIG_TRACE_OUT") {
        let lines: Vec<String> = h.trace.iter().map(|e| format!("{e:?}")).collect();
        std::fs::write(path, lines.join("\n")).unwrap();
    }
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn denied_edit_leaves_bytes_unchanged_and_never_reaches_a_backend() {
    let service = FakeService::scripted([
        Step::tool(
            "call_1",
            "edit_file",
            json!({"path":"target.txt","old_text":"broken","new_text":"fixed"}),
        ),
        Step::text("understood"),
    ]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("fix it").await;
    let call = h.approval_request().await;
    // The file is untouched while the decision is pending.
    assert_eq!(h.file("target.txt"), b"broken\n");
    h.resolve(&call, ApprovalAction::Deny).await;
    h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    h.drain();
    assert_eq!(h.file("target.txt"), b"broken\n");
    let finished = h.finished();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].1, ToolStatus::Denied);
    assert!(
        !h.trace
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ToolStarted(_))),
        "a denied call must never be started"
    );
    // The model saw the denial and the turn still ended cleanly.
    assert_eq!(service.request_count(), 2);
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn unregistered_tool_fails_the_turn_without_executing() {
    let service = FakeService::scripted([
        Step::tool("call_1", "format_disk", json!({})),
        Step::text("ok"),
    ]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("go").await;
    let outcome = h.auto_approve_until_finished().await;
    h.drain();
    // Rig fails the run on a tool that is not registered: nothing is proposed or run.
    assert_eq!(outcome, TurnOutcome::Failed);
    assert!(h.finished().is_empty());
    assert!(h.proposed().is_empty());
    assert!(
        !h.trace
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ApprovalRequested(_)))
    );
    h.handle.shutdown().await.unwrap();
}

fn edit(id: &str) -> Step {
    Step::tool(
        id,
        "edit_file",
        json!({"path":"target.txt","old_text":"broken","new_text":"fixed"}),
    )
}

#[tokio::test]
async fn forged_and_repeated_model_call_ids_get_runtime_ids() {
    let long = "x".repeat(300);
    let service = FakeService::scripted([
        Step::tool(&long, "read_file", json!({"path":"target.txt"})),
        Step::tool("same", "read_file", json!({"path":"target.txt"})),
        Step::tool("same", "read_file", json!({"path":"target.txt"})),
        Step::text("done"),
    ]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("read").await;
    assert_eq!(
        h.auto_approve_until_finished().await,
        TurnOutcome::Completed
    );
    h.drain();
    let finished = h.finished();
    assert_eq!(finished.len(), 3);
    let ids: std::collections::BTreeSet<_> = finished.iter().map(|f| f.0.clone()).collect();
    assert_eq!(ids.len(), 3, "runtime ids must be unique");
    assert!(
        ids.iter()
            .all(|c| c.0.len() <= 128 && !c.0.contains("same"))
    );
    assert!(finished.iter().all(|f| f.1 == ToolStatus::Success));
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn tool_call_budget_stops_the_turn_before_excess_calls_run() {
    let service = FakeService::scripted([
        Step::tools(&[
            ("a", "read_file", json!({"path":"target.txt"})),
            ("b", "read_file", json!({"path":"target.txt"})),
            ("c", "read_file", json!({"path":"target.txt"})),
        ]),
        Step::text("never"),
    ]);
    let mut setup = Setup::new(&service);
    setup.limits.tool_calls_per_turn = Some(2);
    let mut h = Harness::start(setup);
    h.submit("read").await;
    assert_eq!(
        h.auto_approve_until_finished().await,
        TurnOutcome::ToolBudgetExceeded
    );
    h.drain();
    assert_eq!(h.proposed().len(), 2, "only budgeted calls reach the gate");
    // The refused call is known not to have run: never `Uncertain`.
    let statuses: Vec<_> = h.finished().iter().map(|f| f.1).collect();
    assert_eq!(
        statuses,
        vec![
            ToolStatus::Success,
            ToolStatus::Success,
            ToolStatus::NotExecuted
        ]
    );
    let history = h.handle.history().await.unwrap();
    let results: Vec<_> = history
        .records()
        .iter()
        .filter_map(|r| match r {
            Record::ToolResult { status, .. } => Some(*status),
            _ => None,
        })
        .collect();
    assert_eq!(results, statuses);
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn submission_during_a_turn_is_queued_and_cancel_drops_the_queue() {
    let service = FakeService::scripted([Step::partial_then_hang("working"), Step::text("second")]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("first").await;
    h.until(|e| matches!(e, RuntimeEvent::TextDelta { .. }))
        .await;
    h.submit("queued").await;
    h.send(RuntimeCommand::Cancel).await;
    h.until(|e| matches!(e, RuntimeEvent::QueueDropped(1)))
        .await;
    let outcome = h
        .until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    assert!(matches!(
        outcome,
        RuntimeEvent::TurnFinished {
            outcome: TurnOutcome::Cancelled,
            ..
        }
    ));
    assert_eq!(service.request_count(), 1, "queued turn must not run");
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn queued_submission_runs_after_the_current_turn() {
    let service = FakeService::scripted([Step::text("one"), Step::text("two")]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("a").await;
    h.submit("b").await;
    for _ in 0..2 {
        h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
            .await;
    }
    assert_eq!(service.request_count(), 2);
    support::assert_turn_order(&h.trace);
    let history = h.handle.history().await.unwrap();
    assert_eq!(history.records().len(), 4);
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_switch_applies_at_the_next_turn_boundary() {
    let first = FakeService::scripted([Step::text("one")]);
    let second = FakeService::scripted([Step::text("two")]);
    let mut setup = Setup::new(&first);
    let other = support::selection("fake", "m2");
    setup.models.push((other.clone(), second.clone()));
    let mut h = Harness::start(setup);
    h.submit("a").await;
    h.send(RuntimeCommand::SelectModel(other.clone())).await;
    h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    h.until(|e| matches!(e, RuntimeEvent::ModelSelected(_)))
        .await;
    assert_eq!((first.request_count(), second.request_count()), (1, 0));
    h.submit("b").await;
    h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    assert_eq!((first.request_count(), second.request_count()), (1, 1));
    // An unknown model is refused and the selection is unchanged.
    h.send(RuntimeCommand::SelectModel(support::selection(
        "fake", "nope",
    )))
    .await;
    h.until(|e| matches!(e, RuntimeEvent::Error(_))).await;
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn unsupported_content_requires_a_new_session_and_keeps_history() {
    let service = FakeService::scripted([Step::image(), Step::text("fresh")]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("show").await;
    h.until(|e| matches!(e, RuntimeEvent::NewSessionRequired))
        .await;
    h.submit("again").await;
    h.until(|e| matches!(e, RuntimeEvent::NewSessionRequired))
        .await;
    assert_eq!(service.request_count(), 1, "no further model call is made");
    assert!(!h.handle.history().await.unwrap().records().is_empty());
    h.send(RuntimeCommand::NewSession).await;
    h.until(|e| matches!(e, RuntimeEvent::SessionReset)).await;
    assert!(h.handle.history().await.unwrap().records().is_empty());
    h.submit("go").await;
    h.until(|e| {
        matches!(
            e,
            RuntimeEvent::TurnFinished {
                outcome: TurnOutcome::Completed,
                ..
            }
        )
    })
    .await;
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn context_exhaustion_retains_history_and_makes_no_model_call() {
    let service = FakeService::scripted([Step::text("ok")]);
    let mut setup = Setup::new(&service);
    setup.limits.session_window_bytes = Some(4096);
    let mut h = Harness::start(setup);
    h.submit(&"x".repeat(2500)).await;
    h.until(|e| {
        matches!(
            e,
            RuntimeEvent::TurnFinished {
                outcome: TurnOutcome::Completed,
                ..
            }
        )
    })
    .await;
    let before = h.handle.history().await.unwrap().records().len();
    h.submit(&"y".repeat(2500)).await;
    h.until(|e| {
        matches!(
            e,
            RuntimeEvent::TurnFinished {
                outcome: TurnOutcome::ContextExhausted,
                ..
            }
        )
    })
    .await;
    assert_eq!(service.request_count(), 1);
    assert_eq!(h.handle.history().await.unwrap().records().len(), before);
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn provider_failure_after_dispatch_does_not_rerun_the_tool() {
    let service = FakeService::scripted([edit("e1"), Step::provider_error(), Step::text("later")]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("fix").await;
    assert_eq!(h.auto_approve_until_finished().await, TurnOutcome::Failed);
    assert_eq!(h.file("target.txt"), b"fixed\n");
    // The call stays in history as a completed pair and is never replayed.
    h.submit("continue").await;
    h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    h.drain();
    assert_eq!(
        h.proposed(),
        vec!["edit_file"],
        "edit must not be re-proposed"
    );
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn text_only_reply_larger_than_the_window_is_not_retained() {
    let service = FakeService::scripted([Step::chunks(&[&"a".repeat(3000), &"b".repeat(3000)])]);
    let mut setup = Setup::new(&service);
    setup.limits.session_window_bytes = Some(4096);
    let mut h = Harness::start(setup);
    h.submit("hi").await;
    h.until(|e| {
        matches!(
            e,
            RuntimeEvent::TurnFinished {
                outcome: TurnOutcome::ContextExhausted,
                ..
            }
        )
    })
    .await;
    let history = h.handle.history().await.unwrap();
    assert!(history.bytes() <= 4096, "{}", history.bytes());
    assert_eq!(
        history.records().len(),
        1,
        "only the accepted user record remains"
    );
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn partial_stream_crossing_the_window_stops_the_turn_midway() {
    let service = FakeService::scripted([Step::partial_then_hang(&"a".repeat(5000))]);
    let mut setup = Setup::new(&service);
    setup.limits.session_window_bytes = Some(4096);
    let mut h = Harness::start(setup);
    h.submit("hi").await;
    // The stream never finishes; only the window check can end this turn.
    h.until(|e| {
        matches!(
            e,
            RuntimeEvent::TurnFinished {
                outcome: TurnOutcome::ContextExhausted,
                ..
            }
        )
    })
    .await;
    assert!(h.handle.history().await.unwrap().bytes() <= 4096);
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn unstartable_queued_submission_does_not_strand_later_ones() {
    let service = FakeService::scripted([
        Step::tool("c1", "read_file", json!({"path":"target.txt"})),
        Step::text(&"a".repeat(2000)),
        Step::text("small reply"),
    ]);
    let mut setup = Setup::new(&service);
    setup.limits.session_window_bytes = Some(4096);
    let mut h = Harness::start(setup);
    h.submit("go").await;
    // The pending approval keeps the first turn active while both submissions queue.
    let call = h.approval_request().await;
    h.submit(&"b".repeat(3000)).await;
    h.submit("small").await;
    h.resolve(&call, turbo_rig_core::approval::ApprovalAction::AllowOnce)
        .await;
    let mut outcomes = Vec::new();
    while outcomes.len() < 3 {
        if let RuntimeEvent::TurnFinished { outcome, .. } = h
            .until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
            .await
        {
            outcomes.push(outcome);
        }
    }
    assert_eq!(
        outcomes,
        [
            TurnOutcome::Completed,
            TurnOutcome::ContextExhausted,
            TurnOutcome::Completed
        ]
    );
    assert_eq!(service.request_count(), 3, "the small submission ran");
    h.handle.shutdown().await.unwrap();
}

fn assert_paired_and_bounded(history: &turbo_rig_core::runtime::History, window: usize) {
    assert!(history.bytes() <= window, "{} > {window}", history.bytes());
    let calls = history
        .records()
        .iter()
        .filter(|r| matches!(r, Record::ToolCall { .. }))
        .count();
    let results = history
        .records()
        .iter()
        .filter(|r| matches!(r, Record::ToolResult { .. }))
        .count();
    assert_eq!(calls, results, "every retained call has its answer");
}

#[tokio::test]
async fn oversized_tool_result_is_cut_to_the_window_and_ends_the_turn() {
    let service = FakeService::scripted([
        Step::tool("c1", "read_file", json!({"path":"big.txt"})),
        Step::text("never"),
    ]);
    let mut setup = Setup::new(&service);
    setup.limits.session_window_bytes = Some(4096);
    let mut h = Harness::start(setup);
    std::fs::write(h.project.join("big.txt"), "z".repeat(6000)).unwrap();
    h.submit("read").await;
    assert_eq!(
        h.auto_approve_until_finished().await,
        TurnOutcome::ContextExhausted
    );
    let history = h.handle.history().await.unwrap();
    assert_paired_and_bounded(&history, 4096);
    let Some(Record::ToolResult { content, .. }) = history.records().last() else {
        panic!("{:?}", history.records());
    };
    assert!(content.ends_with("[truncated: session window]"));
    assert_eq!(
        service.request_count(),
        1,
        "no continuation after exhaustion"
    );
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn oversized_tool_arguments_are_rejected_before_dispatch() {
    let service = FakeService::scripted([Step::tool(
        "c1",
        "write_file",
        json!({"path":"out.txt","content":"q".repeat(5000),"overwrite":false}),
    )]);
    let mut setup = Setup::new(&service);
    setup.limits.session_window_bytes = Some(4096);
    let mut h = Harness::start(setup);
    h.submit("write").await;
    assert_eq!(
        h.auto_approve_until_finished().await,
        TurnOutcome::ContextExhausted
    );
    h.drain();
    assert!(h.proposed().is_empty(), "nothing reached the gate");
    assert!(!h.project.join("out.txt").exists());
    let history = h.handle.history().await.unwrap();
    assert_paired_and_bounded(&history, 4096);
    assert_eq!(history.records().len(), 1, "only the user record");
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn multi_call_batch_is_admitted_only_while_every_answer_still_fits() {
    let path = "p".repeat(1500);
    let service = FakeService::scripted([Step::tools(&[
        ("a", "read_file", json!({"path":path})),
        ("b", "read_file", json!({"path":path})),
        ("c", "read_file", json!({"path":path})),
    ])]);
    let mut setup = Setup::new(&service);
    setup.limits.session_window_bytes = Some(4096);
    let mut h = Harness::start(setup);
    h.submit("batch").await;
    assert_eq!(
        h.auto_approve_until_finished().await,
        TurnOutcome::ContextExhausted
    );
    let history = h.handle.history().await.unwrap();
    assert_paired_and_bounded(&history, 4096);
    let calls = history
        .records()
        .iter()
        .filter(|r| matches!(r, Record::ToolCall { .. }))
        .count();
    assert_eq!(calls, 2, "the third call did not fit and was not recorded");
    h.handle.shutdown().await.unwrap();
}
