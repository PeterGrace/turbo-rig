//! Connection lifecycle against the guarded executor.

#[path = "support/mcp.rs"]
mod support;

use serde_json::json;
use support::*;
use turbo_rig_core::{RuntimeEvent, approval::ToolOutcome, mcp::*};

/// Red without the fix: a reconnect must never replay a write that may have happened.
#[tokio::test]
async fn disconnect_does_not_replay_write() {
    let server = HttpServer::start(Fake::new(&[&["hold_write", "read"]])).await;
    let mut rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();

    let job = rig.start(rig.proposal("w1", "mcp__alpha__hold_write", json!({})));
    let call = rig.requested().await;
    rig.allow_once(&call);
    tokio::time::timeout(WAIT, server.fake.entered.notified())
        .await
        .unwrap();

    rig.manager.disconnect(&Rig::id("alpha")).await.unwrap();
    let outcome = done(job).await;
    assert!(matches!(outcome, ToolOutcome::Uncertain), "{outcome:?}");

    rig.connect("alpha").await.unwrap();
    // A replay would be sent while reconnecting, ahead of these round trips on the new
    // session; the fake counts a request when its handler starts, so no timing is needed.
    for id in ["r1", "r2"] {
        let read = rig.call(id, "mcp__alpha__read", json!({})).await;
        assert!(matches!(read, ToolOutcome::Success(_)), "{read:?}");
    }
    server.fake.release.notify_waiters();
    assert_eq!(server.fake.writes(), 1, "the write was replayed");
    assert!(
        tokio::time::timeout(std::time::Duration::ZERO, server.fake.entered.notified())
            .await
            .is_err(),
        "the write was dispatched again"
    );
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn reconnect_changes_generation_and_keeps_tools_callable() {
    let server = HttpServer::start(Fake::new(&[&["read"]])).await;
    let mut rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    assert_eq!(rig.manager.status(&Rig::id("alpha")).unwrap().generation, 1);
    let stale = rig.proposal("old", "mcp__alpha__read", json!({}));
    rig.manager.disconnect(&Rig::id("alpha")).await.unwrap();
    let refused = rig
        .executor
        .execute(stale, tokio_util::sync::CancellationToken::new())
        .await;
    assert!(
        !matches!(refused, Ok(ToolOutcome::Success(_))),
        "{refused:?}"
    );
    let down = rig.manager.status(&Rig::id("alpha")).unwrap();
    assert_eq!((down.state, down.generation), (McpState::Disconnected, 1));
    assert!(rig.names().is_empty());
    rig.connect("alpha").await.unwrap();
    assert_eq!(rig.manager.status(&Rig::id("alpha")).unwrap().generation, 2);
    assert!(matches!(
        rig.call("c1", "mcp__alpha__read", json!({})).await,
        ToolOutcome::Success(_)
    ));
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn disconnect_while_awaiting_approval_never_dispatches() {
    let server = HttpServer::start(Fake::new(&[&["write"]])).await;
    let mut rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    let job = rig.start(rig.proposal("w1", "mcp__alpha__write", json!({})));
    let call = rig.requested().await;
    rig.manager.disconnect(&Rig::id("alpha")).await.unwrap();
    let outcome = done(job).await;
    assert!(!matches!(outcome, ToolOutcome::Success(_)), "{outcome:?}");
    assert!(
        rig.broker
            .resolve(
                &call,
                turbo_rig_core::approval::ApprovalAction::AllowOnce,
                false
            )
            .is_err()
    );
    assert_eq!(server.fake.writes(), 0);
}

#[tokio::test]
async fn a_dropped_response_after_a_write_is_uncertain_and_not_replayed() {
    let server = HttpServer::start(Fake::new(&[&["hold_write"]])).await;
    let mut rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    let job = rig.start(rig.proposal("w1", "mcp__alpha__hold_write", json!({})));
    let call = rig.requested().await;
    rig.allow_once(&call);
    tokio::time::timeout(WAIT, server.fake.entered.notified())
        .await
        .unwrap();
    // The server goes away with the response unsent.
    drop(
        server
            .fake
            .peers
            .lock()
            .unwrap()
            .drain(..)
            .collect::<Vec<_>>(),
    );
    let fake = server.fake.clone();
    drop(server);
    let outcome = done(job).await;
    assert!(matches!(outcome, ToolOutcome::Uncertain), "{outcome:?}");
    assert_eq!(fake.writes(), 1);
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn connect_is_idempotent_and_disconnect_preempts_a_slow_connect() {
    let server = HttpServer::start(Fake::new(&[&["read"]])).await;
    let rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    rig.connect("alpha").await.unwrap();
    assert_eq!(rig.manager.status(&Rig::id("alpha")).unwrap().generation, 1);
    rig.manager.shutdown().await;
    assert!(
        rig.connect("alpha").await.is_err(),
        "connect after shutdown"
    );
}

#[tokio::test]
async fn reload_reconnects_enabled_servers() {
    let server = HttpServer::start(Fake::new(&[&["read"]])).await;
    let rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    let failed = rig.manager.reload(&Default::default()).await;
    assert_eq!(failed, 0);
    let status = rig.manager.status(&Rig::id("alpha")).unwrap();
    assert_eq!((status.state, status.generation), (McpState::Connected, 2));
    rig.manager.shutdown().await;
}

/// The server closes while the connection's status delivery is blocked by a full queue:
/// the closure must not be overwritten by the publication that follows.
#[tokio::test]
async fn a_close_during_publication_is_not_overwritten() {
    let limits = turbo_rig_core::config::LimitsPatch {
        mcp_request_seconds: Some(5),
        shutdown_grace_seconds: Some(1),
        ..Default::default()
    };
    // One rejected tool makes the establishment emit an Error event before it can finish.
    let entry = stdio_entry_with("fake_stdio_lifecycle_server", &["die_after_list"]);
    let mut rig = Rig::with_capacity(json!({"alpha": entry}), limits, 1);
    // The broker's startup event fills the queue; nothing reads it until the connect returns.
    rig.connect("alpha").await.unwrap();
    // Drain every queued event, then require the lost connection to be what remains.
    while rig.events.try_recv().is_ok() {}
    let status = rig.until("alpha", |s| s.state == McpState::Failed).await;
    assert_eq!(status.error.unwrap().kind(), McpErrorKind::ConnectionLost);
    assert!(
        rig.names().is_empty(),
        "tools of a dead connection stay registered"
    );
}

/// Red on the old code: the establishment announced its cached `Connected` after the
/// connection task had already announced the loss, so the last event showed a dead server
/// as connected. Single-threaded runtime: once `status()` reads Failed, the task's
/// announcement is already waiting for queue space behind the establishment's.
#[tokio::test]
async fn a_close_during_publication_is_announced_last() {
    let limits = turbo_rig_core::config::LimitsPatch {
        mcp_request_seconds: Some(5),
        // Long enough that no announcement is abandoned while the queue is held full.
        shutdown_grace_seconds: Some(30),
        ..Default::default()
    };
    let entry = stdio_entry_with("fake_stdio_lifecycle_server", &["die_after_list"]);
    let mut rig = Rig::with_capacity(json!({"alpha": entry}), limits, 1);
    // Take the broker's startup event so the queue's one slot is free for Connecting.
    while rig.events.try_recv().is_ok() {}
    let manager = rig.manager.clone();
    let mut attempt = tokio::spawn(async move {
        manager
            .connect(
                &Rig::id("alpha"),
                tokio_util::sync::CancellationToken::new(),
            )
            .await
    });
    // Connecting fills the queue; the refused-tool Error waits, and the server exits.
    rig.until("alpha", |s| s.state == McpState::Failed).await;
    assert!(!attempt.is_finished(), "the announcements did not wait");
    let mut statuses = Vec::new();
    let mut record = |event: RuntimeEvent| {
        if let RuntimeEvent::McpStatus { status, .. } = event {
            statuses.push(status.state);
        }
    };
    let result = loop {
        tokio::select! {
            r = &mut attempt => break r.unwrap(),
            e = rig.events.recv() => record(e.unwrap()),
        }
    };
    while let Ok(e) = rig.events.try_recv() {
        record(e);
    }
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(statuses.last(), Some(&McpState::Failed), "{statuses:?}");
    let failed = statuses
        .iter()
        .position(|s| *s == McpState::Failed)
        .unwrap();
    assert!(
        !statuses[failed..].contains(&McpState::Connected),
        "Connected announced after the loss: {statuses:?}"
    );
    assert_eq!(
        rig.manager.status(&Rig::id("alpha")).unwrap().state,
        McpState::Failed
    );
}

/// Red on the old code: cancelling a connect that is only announcing a finished
/// establishment (full event queue) left a Failed status over live tools and a live connection.
#[tokio::test]
async fn cancelling_during_the_announcement_leaves_one_consistent_connection() {
    let server = HttpServer::start(Fake::new(&[&["read"]])).await;
    // The broker's startup event fills the one-slot queue and nothing reads it, so the
    // announcement after publication blocks.
    let rig = Rig::with_capacity(json!({"alpha": http_entry(&server.url)}), fast(), 1);
    let cancel = tokio_util::sync::CancellationToken::new();
    let manager = rig.manager.clone();
    let token = cancel.clone();
    let attempt = tokio::spawn(async move { manager.connect(&Rig::id("alpha"), token).await });
    let deadline = tokio::time::Instant::now() + WAIT;
    while rig.names().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "tools never published"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(!attempt.is_finished(), "the announcement did not block");
    cancel.cancel();
    let result = tokio::time::timeout(WAIT, attempt).await.unwrap().unwrap();
    let status = rig.manager.status(&Rig::id("alpha")).unwrap();
    let connected = status.state == McpState::Connected;
    assert_eq!(
        connected,
        !rig.names().is_empty(),
        "state {:?} disagrees with the registered tools",
        status.state
    );
    assert_eq!(result.is_ok(), connected, "result {result:?} vs {status:?}");

    // Whatever the outcome, the entry owns exactly what is running: disconnect clears
    // all of it, and a reconnect owns exactly one new connection.
    rig.manager.disconnect(&Rig::id("alpha")).await.unwrap();
    assert!(rig.names().is_empty());
    let before = server.fake.peers.lock().unwrap().len();
    rig.connect("alpha").await.unwrap();
    assert_eq!(server.fake.peers.lock().unwrap().len(), before + 1);
    assert_eq!(rig.names().len(), 1);
    rig.manager.shutdown().await;
}

/// Server fixture for the test above.
#[tokio::test]
async fn fake_stdio_lifecycle_server() {
    stdio_server_main(&[&["read", "bad.name"]]).await;
}
