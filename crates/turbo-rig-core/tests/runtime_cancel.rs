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
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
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
    let mut setup = Setup::new(&service);
    setup.mode = ApprovalMode::Dangerous;
    // Tuned so executor events fit and the terminal `ToolFinished` send blocks (3 is the smallest passing size; 2 blocks the executor itself).
    setup.events = 3;
    setup.limits.control_events = Some(1);
    let mut h = Harness::start(setup);
    // Nobody reads events yet, so the queues fill and the terminal send blocks.
    h.submit("run").await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    h.send(RuntimeCommand::Cancel).await;
    // The actor handles messages in order: once history answers, the cancel was applied.
    h.handle.history().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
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
