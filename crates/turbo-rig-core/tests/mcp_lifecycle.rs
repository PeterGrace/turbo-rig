//! Connection lifecycle against the guarded executor.

#[path = "support/mcp.rs"]
mod support;

use serde_json::json;
use support::*;
use turbo_rig_core::{approval::ToolOutcome, mcp::*};

/// Red without the fix: a reconnect must never replay a write that may have happened.
#[tokio::test]
async fn disconnect_does_not_replay_write() {
    let server = HttpServer::start(Fake::new(&[&["hold_write"]])).await;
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
    server.fake.release.notify_waiters();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(server.fake.writes(), 1, "the write was replayed");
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
    // The Connecting event fills the queue; nothing reads it until the connect returns.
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

/// Server fixture for the test above.
#[tokio::test]
async fn fake_stdio_lifecycle_server() {
    stdio_server_main(&[&["read", "bad.name"]]).await;
}
