#[path = "support/runtime.rs"]
mod support;

use serde_json::json;
use support::{FakeService, Harness, Setup, Step};
use turbo_rig_core::{RuntimeCommand, RuntimeEvent, ToolStatus, TurnOutcome};

fn is_finished(e: &RuntimeEvent) -> bool {
    matches!(e, RuntimeEvent::TurnFinished { .. })
}

#[tokio::test]
async fn cancel_during_stream_keeps_partial_text_and_ends_cancelled() {
    let service = FakeService::scripted([Step::partial_then_hang("partial")]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("go").await;
    h.until(|e| matches!(e, RuntimeEvent::TextDelta { .. }))
        .await;
    h.send(RuntimeCommand::Cancel).await;
    let done = h.until(is_finished).await;
    assert!(matches!(
        done,
        RuntimeEvent::TurnFinished {
            outcome: TurnOutcome::Cancelled,
            ..
        }
    ));
    h.drain();
    assert!(h.trace.iter().any(|e| matches!(e,
        RuntimeEvent::AssistantMessage { text, .. } if text == "partial")));
    let history = h.handle.history().await.unwrap();
    assert_eq!(history.records().len(), 2);
    // The runtime remains usable.
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_with_pending_approval_never_dispatches() {
    let service = FakeService::scripted([Step::tool(
        "c1",
        "edit_file",
        json!({"path":"target.txt","old_text":"broken","new_text":"fixed"}),
    )]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("fix").await;
    let _call = h.approval_request().await;
    h.send(RuntimeCommand::Cancel).await;
    h.until(is_finished).await;
    h.drain();
    assert_eq!(h.file("target.txt"), b"broken\n");
    let finished = h.finished();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].1, ToolStatus::Cancelled);
    assert!(
        !h.trace
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ToolStarted(_)))
    );
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_running_command_cleans_up_and_is_not_replayed() {
    let service = FakeService::scripted([Step::tool(
        "c1",
        "shell",
        json!({"command":"echo started > marker; sleep 30","cwd":"."}),
    )]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("run").await;
    let call = h.approval_request().await;
    h.resolve(&call, turbo_rig_core::approval::ApprovalAction::AllowOnce)
        .await;
    h.until(|e| matches!(e, RuntimeEvent::ToolStarted(_))).await;
    // Wait for the command to be demonstrably running.
    let marker = h.project.join("marker");
    let deadline = std::time::Instant::now() + support::WAIT;
    while !marker.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "command never started"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    h.send(RuntimeCommand::Cancel).await;
    h.until(is_finished).await;
    h.drain();
    let finished = h.finished();
    assert_eq!(finished.len(), 1);
    assert!(
        matches!(finished[0].1, ToolStatus::Cancelled | ToolStatus::Uncertain),
        "{:?}",
        finished[0].1
    );
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_work_and_later_commands_fail_bounded() {
    let service = FakeService::scripted([Step::partial_then_hang("x")]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("go").await;
    h.until(|e| matches!(e, RuntimeEvent::TextDelta { .. }))
        .await;
    h.handle.shutdown().await.unwrap();
    h.handle.shutdown().await.unwrap();
    let err = h.handle.send(RuntimeCommand::Cancel).await.unwrap_err();
    assert!(matches!(err, turbo_rig_core::AppError::RuntimeUnavailable));
}

#[tokio::test]
async fn stalled_event_consumer_does_not_block_cancel_or_shutdown() {
    let service = FakeService::scripted([Step::chunks(&["a"; 400].map(|s| s))]);
    let mut setup = Setup::new(&service);
    setup.events = 6;
    setup.limits.control_events = Some(4);
    let h = Harness::start(setup);
    // Nobody reads events.
    h.submit("flood").await;
    h.send(RuntimeCommand::Cancel).await;
    tokio::time::timeout(support::WAIT, h.handle.shutdown())
        .await
        .expect("shutdown must be bounded")
        .unwrap();
}

#[tokio::test]
async fn cancel_with_blocked_terminal_send_still_delivers_one_tool_finished() {
    use turbo_rig_core::{CallId, approval::ApprovalMode};
    let service =
        FakeService::scripted([Step::tool("c1", "read_file", json!({"path":"target.txt"}))]);
    let mut blocked = support::blocked_on(|e| matches!(e, RuntimeEvent::ToolFinished { .. }));
    let mut setup = Setup::new(&service);
    setup.mode = ApprovalMode::Dangerous;
    // Smallest queues in which the executor's own events fit and the terminal send waits.
    setup.events = 3;
    setup.limits.control_events = Some(1);
    setup.probe = Some(blocked.probe.clone());
    let mut h = Harness::start(setup);
    // Nobody reads events: the terminal send waits for space.
    h.submit("run").await;
    blocked.next().await;
    h.send(RuntimeCommand::Cancel).await;
    // Settlement must re-emit the result the interrupted send never delivered; it waits too.
    blocked.next().await;
    h.until(is_finished).await;
    let call = CallId("t1-c1".into());
    let finished: Vec<_> = h
        .trace
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::ToolFinished { call: c, .. } if *c == call))
        .collect();
    assert_eq!(
        finished.len(),
        1,
        "exactly one terminal event: {:#?}",
        h.trace
    );
    let history = h.handle.history().await.unwrap();
    assert!(history.records().iter().any(|r| matches!(r,
        turbo_rig_core::runtime::Record::ToolResult { call: c, .. } if *c == call)));
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn blocked_assistant_message_does_not_keep_a_cancelled_turn_running() {
    use turbo_rig_core::approval::ApprovalMode;
    let service = FakeService::scripted([
        Step::tool("c1", "read_file", json!({"path":"target.txt"})),
        Step::text_then_tool("thinking", "c2", "read_file", json!({"path":"target.txt"})),
    ]);
    let mut blocked = support::blocked_on(|e| matches!(e, RuntimeEvent::AssistantMessage { .. }));
    let mut setup = Setup::new(&service);
    setup.mode = ApprovalMode::Dangerous;
    // Everything of the first tool exchange fits; the assistant message is the first to wait.
    setup.events = 5;
    setup.limits.control_events = Some(1);
    setup.probe = Some(blocked.probe.clone());
    let mut h = Harness::start(setup);
    h.submit("go").await;
    blocked.next().await;
    h.send(RuntimeCommand::Cancel).await;
    // Only reachable once the turn left its blocked send: the message is re-sent afterwards.
    blocked.next().await;
    h.until(is_finished).await;
    h.drain();
    assert_eq!(
        h.proposed(),
        vec!["read_file"],
        "the second call was never proposed"
    );
    let messages = h
        .trace
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::AssistantMessage { .. }))
        .count();
    assert_eq!(messages, 1);
    assert!(h.trace.iter().any(|e| matches!(
        e,
        RuntimeEvent::TurnFinished {
            outcome: TurnOutcome::Cancelled,
            ..
        }
    )));
    h.handle.shutdown().await.unwrap();
}

/// Poll a process-existence condition with a deadline (an external fact, not a timing guess).
async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + support::WAIT;
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn cancel_stops_a_running_command_even_when_actor_events_cannot_be_delivered() {
    use turbo_rig_core::approval::ApprovalMode;
    let service = FakeService::scripted([Step::tool(
        "c1",
        "shell",
        json!({"command":"echo $$ > pid; exec sleep 60","cwd":"."}),
    )]);
    let mut setup = Setup::new(&service);
    setup.mode = ApprovalMode::Dangerous;
    setup.events = 3;
    setup.limits.control_events = Some(1);
    let h = Harness::start(setup);
    h.submit("run").await;
    let pid_file = h.project.join("pid");
    wait_until("command started", || {
        std::fs::read_to_string(&pid_file).is_ok_and(|s| s.trim().parse::<u32>().is_ok())
    })
    .await;
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // The pipeline is full and nobody reads. The first command's event cannot be
    // delivered and the second waits for admission; neither may delay the cancel.
    for _ in 0..2 {
        h.send(RuntimeCommand::SelectModel(support::selection(
            "fake", "nope",
        )))
        .await;
    }
    h.send(RuntimeCommand::Cancel).await;
    let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
    wait_until("owned command stopped before any event was read", || {
        std::fs::read_to_string(proc.join("stat"))
            .map(|s| s.rsplit(") ").next().is_some_and(|t| t.starts_with('Z')))
            .unwrap_or(true)
    })
    .await;
    tokio::time::timeout(support::WAIT, h.handle.shutdown())
        .await
        .expect("shutdown must be bounded")
        .unwrap();
}

#[tokio::test]
async fn pending_proposal_is_inspectable_until_resolved_or_cancelled() {
    use turbo_rig_core::approval::ApprovalAction;
    let service = FakeService::scripted([
        Step::tool(
            "c1",
            "edit_file",
            json!({"path":"target.txt","old_text":"broken","new_text":"fixed"}),
        ),
        Step::text("ok"),
        Step::tool("c2", "shell", json!({"command":"true","cwd":"."})),
    ]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("one").await;
    let call = h.approval_request().await;
    let p = h
        .handle
        .proposal(&call)
        .await
        .unwrap()
        .expect("pending proposal");
    assert_eq!(p.id, call);
    assert_eq!(p.arguments["new_text"], "fixed");
    assert!(p.cwd.ends_with("project"));
    h.resolve(&call, ApprovalAction::Deny).await;
    h.until(is_finished).await;
    assert!(
        h.handle.proposal(&call).await.unwrap().is_none(),
        "gone after resolution"
    );
    h.submit("two").await;
    let second = h.approval_request().await;
    assert!(h.handle.proposal(&second).await.unwrap().is_some());
    h.send(RuntimeCommand::Cancel).await;
    h.until(is_finished).await;
    assert!(
        h.handle.proposal(&second).await.unwrap().is_none(),
        "gone after cancel"
    );
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn repeated_commands_against_a_stalled_consumer_get_bounded_backpressure() {
    use turbo_rig_core::AppError;
    let service = FakeService::scripted([]);
    let mut setup = Setup::new(&service);
    setup.events = 1;
    setup.limits.control_events = Some(1);
    let mut h = Harness::start(setup);
    let model = support::selection("fake", "m1");
    // Nobody reads. Each accepted command emits a lossless `ModelSelected`.
    let mut accepted = 0;
    let refused = loop {
        match h
            .handle
            .send(RuntimeCommand::SelectModel(model.clone()))
            .await
        {
            Ok(()) => accepted += 1,
            Err(e) => break e,
        }
        assert!(
            accepted < 64,
            "commands kept being taken while their events could not be delivered"
        );
    };
    assert!(matches!(refused, AppError::RuntimeUnavailable));
    // The urgent lane stays open behind the stalled consumer.
    h.send(RuntimeCommand::Cancel).await;
    // Nothing accepted was lost.
    for _ in 0..accepted {
        h.until(|e| matches!(e, RuntimeEvent::ModelSelected(_)))
            .await;
    }
    tokio::time::timeout(support::WAIT, h.handle.shutdown())
        .await
        .expect("shutdown must be bounded")
        .unwrap();
}

#[tokio::test]
async fn submission_sent_before_cancel_never_runs_even_when_held_by_backpressure() {
    let service = FakeService::scripted([Step::text("never")]);
    let mut waits = support::waits();
    let mut setup = Setup::new(&service);
    setup.events = 1;
    setup.limits.control_events = Some(1);
    setup.probe = Some(waits.probe.clone());
    let mut h = Harness::start(setup);
    let model = support::selection("fake", "m1");
    // Fill the pipeline until an actor event has to wait; the submission is then held.
    for _ in 0..3 {
        h.send(RuntimeCommand::SelectModel(model.clone())).await;
    }
    waits
        .until(|e| matches!(e, RuntimeEvent::ModelSelected(_)))
        .await;
    h.submit("held").await;
    h.send(RuntimeCommand::Cancel).await;
    h.until(|e| {
        matches!(
            e,
            RuntimeEvent::QueueDropped(_) | RuntimeEvent::TurnStarted(_)
        )
    })
    .await;
    assert!(
        h.trace.contains(&RuntimeEvent::QueueDropped(1)),
        "{:#?}",
        h.trace
    );
    assert!(
        !h.trace
            .iter()
            .any(|e| matches!(e, RuntimeEvent::TurnStarted(_)))
    );
    assert_eq!(service.request_count(), 0);
    h.handle.shutdown().await.unwrap();
}

/// Paused clock: every task runs until it blocks before the test continues, so a turn that
/// was (wrongly) free to run has run. Deterministic, not a timing guess.
#[tokio::test(start_paused = true)]
async fn turn_events_stay_between_their_lifecycle_markers_under_backpressure() {
    use turbo_rig_core::TurnId;
    let service = FakeService::scripted([Step::text("one"), Step::text("two")]);
    let mut waits = support::waits();
    let mut setup = Setup::new(&service);
    setup.events = 1;
    setup.limits.control_events = Some(1);
    setup.probe = Some(waits.probe.clone());
    let mut h = Harness::start(setup);
    h.submit("1").await;
    // Turn 1's message waits for space; the second submission queues behind it.
    waits
        .until(|e| matches!(e, RuntimeEvent::AssistantMessage { .. }))
        .await;
    h.submit("2").await;
    // One read lets turn 1's message in; its `TurnFinished` then has to wait.
    h.until(|_| true).await;
    waits
        .until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    support::quiescent().await;
    assert_eq!(
        service.request_count(),
        1,
        "turn 2 ran before turn 1's end was accepted"
    );
    // One more read lets `TurnFinished(1)` in; `TurnStarted(2)` then has to wait.
    h.until(|_| true).await;
    waits
        .until(|e| *e == RuntimeEvent::TurnStarted(TurnId(2)))
        .await;
    support::quiescent().await;
    assert_eq!(
        service.request_count(),
        1,
        "turn 2 ran before its start was accepted"
    );
    h.until(|e| {
        matches!(
            e,
            RuntimeEvent::TurnFinished {
                turn: TurnId(2),
                ..
            }
        )
    })
    .await;
    h.drain();
    support::assert_turn_order(&h.trace);
    assert!(h.trace.iter().any(|e| matches!(e,
        RuntimeEvent::AssistantMessage { text, .. } if text == "two")));
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_while_a_proposal_waits_for_space_settles_the_call_as_not_run() {
    let service =
        FakeService::scripted([Step::tool("c1", "read_file", json!({"path":"target.txt"}))]);
    let mut blocked = support::blocked_on(|e| matches!(e, RuntimeEvent::ToolProposed { .. }));
    let mut setup = Setup::new(&service);
    // Gate mode, selection and turn start exactly fill the pipeline; the proposal waits.
    setup.events = 1;
    setup.limits.control_events = Some(1);
    setup.probe = Some(blocked.probe.clone());
    let mut h = Harness::start(setup);
    h.send(RuntimeCommand::SelectModel(support::selection(
        "fake", "m1",
    )))
    .await;
    h.submit("read").await;
    blocked.next().await;
    h.send(RuntimeCommand::Cancel).await;
    h.until(is_finished).await;
    h.drain();
    let statuses: Vec<_> = h.finished().iter().map(|f| f.1).collect();
    assert_eq!(statuses, vec![ToolStatus::Cancelled], "{:#?}", h.trace);
    let history = h.handle.history().await.unwrap();
    assert!(history.records().iter().any(|r| matches!(
        r,
        turbo_rig_core::runtime::Record::ToolResult {
            status: ToolStatus::Cancelled,
            ..
        }
    )));
    h.handle.shutdown().await.unwrap();
}
