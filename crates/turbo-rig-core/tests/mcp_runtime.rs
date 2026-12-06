//! MCP tools reach the model only through the runtime's guarded path.

#[path = "support/mcp.rs"]
mod mcp;
#[path = "support/runtime.rs"]
mod support;

use serde_json::json;
use support::{FakeService, Harness, Setup, Step};
use turbo_rig_core::{RuntimeCommand, RuntimeEvent, ToolStatus, TurnOutcome, mcp::McpState};

fn connected(e: &RuntimeEvent) -> bool {
    matches!(e, RuntimeEvent::McpStatus { status, .. } if status.state == McpState::Connected)
}

#[tokio::test]
async fn model_calls_an_mcp_tool_only_after_approval() {
    let server = mcp::HttpServer::start(mcp::Fake::new(&[&["write"]])).await;
    let service = FakeService::scripted([
        Step::tool("call_1", "mcp__alpha__write", json!({})),
        Step::chunks(&["done"]),
    ]);
    let mut setup = Setup::new(&service);
    setup.mcp = Some(json!({"mcpServers":{"alpha": mcp::http_entry(&server.url)}}).to_string());
    let mut h = Harness::start(setup);
    h.until(connected).await;

    h.submit("write something").await;
    let call = h.approval_request().await;
    assert_eq!(server.fake.writes(), 0, "dispatched before approval");
    h.resolve(&call, turbo_rig_core::approval::ApprovalAction::AllowOnce)
        .await;
    assert_eq!(
        h.auto_approve_until_finished().await,
        TurnOutcome::Completed
    );
    h.drain();
    assert_eq!(server.fake.writes(), 1);
    assert_eq!(h.proposed(), vec!["mcp__alpha__write"]);
    assert!(
        h.finished()
            .iter()
            .all(|(_, s, _)| *s == ToolStatus::Success)
    );
    // The tool was offered to the model under its stable model-facing name.
    let request = &service.requests()[0];
    assert!(format!("{request:?}").contains("mcp__alpha__write"));
    h.send(RuntimeCommand::Shutdown).await;
}

#[tokio::test]
async fn disconnect_and_connect_commands_change_the_offered_tools() {
    let server = mcp::HttpServer::start(mcp::Fake::new(&[&["read"]])).await;
    let service = FakeService::scripted([Step::chunks(&["one"]), Step::chunks(&["two"])]);
    let mut setup = Setup::new(&service);
    setup.mcp = Some(json!({"mcpServers":{"alpha": mcp::http_entry(&server.url)}}).to_string());
    let mut h = Harness::start(setup);
    h.until(connected).await;
    let alpha = || turbo_rig_core::ServerId("alpha".into());

    h.send(RuntimeCommand::DisconnectMcp(alpha())).await;
    h.until(|e| matches!(e, RuntimeEvent::McpStatus { status, .. } if status.state == McpState::Disconnected)).await;
    h.submit("first").await;
    h.auto_approve_until_finished().await;
    assert!(!format!("{:?}", service.requests()[0]).contains("mcp__alpha__read"));

    h.send(RuntimeCommand::ConnectMcp(alpha())).await;
    h.until(connected).await;
    h.submit("second").await;
    h.auto_approve_until_finished().await;
    assert!(format!("{:?}", service.requests()[1]).contains("mcp__alpha__read"));
    h.send(RuntimeCommand::Shutdown).await;
}

fn alpha() -> turbo_rig_core::ServerId {
    turbo_rig_core::ServerId("alpha".into())
}

/// The state an `McpStatus` event reports for `name`.
fn state_of(e: &RuntimeEvent, name: &str) -> Option<McpState> {
    match e {
        RuntimeEvent::McpStatus { server, status } if server.0 == name => Some(status.state),
        _ => None,
    }
}

/// Watches one server across a manager replacement: true once a `Disconnected` was seen
/// and a later `Connected` followed it.
fn reconnected(name: &'static str) -> impl FnMut(&RuntimeEvent) -> bool {
    let mut down = false;
    move |e| match state_of(e, name) {
        Some(McpState::Disconnected) => {
            down = true;
            false
        }
        Some(McpState::Connected) => down,
        _ => false,
    }
}

fn offers(service: &FakeService, turn: usize, tool: &str) -> bool {
    format!("{:?}", service.requests()[turn]).contains(tool)
}

/// Red on the old code: a `ConnectMcp` held behind backpressure on the ordered lane ran
/// after a later `DisconnectMcp` that overtook it on the urgent lane, leaving the server
/// connected against the user's last command.
#[tokio::test]
async fn a_connect_overtaken_by_a_later_disconnect_never_runs() {
    let server = mcp::HttpServer::start(mcp::Fake::new(&[&["read"]])).await;
    let service = FakeService::scripted([Step::chunks(&["after"])]);
    let mut blocked = support::blocked_on(|e| matches!(e, RuntimeEvent::Error(_)));
    let mut setup = Setup::new(&service);
    setup.mcp = Some(json!({"mcpServers":{"alpha": mcp::http_entry(&server.url)}}).to_string());
    setup.events = 1;
    setup.limits.control_events = Some(2);
    setup.probe = Some(blocked.probe.clone());
    let mut h = Harness::start(setup);
    h.until(connected).await;
    h.send(RuntimeCommand::DisconnectMcp(alpha())).await;
    h.until(|e| state_of(e, "alpha") == Some(McpState::Disconnected))
        .await;

    // Stop reading until the actor's own events back up, which closes the ordered lane.
    for _ in 0..8 {
        h.resolve(
            &turbo_rig_core::CallId("no-such-call".into()),
            turbo_rig_core::approval::ApprovalAction::AllowOnce,
        )
        .await;
    }
    blocked.next().await;
    h.send(RuntimeCommand::ConnectMcp(alpha())).await;
    h.send(RuntimeCommand::DisconnectMcp(alpha())).await;

    let verdict = h
        .until(|e| {
            state_of(e, "alpha") == Some(McpState::Connected)
                || matches!(e, RuntimeEvent::Error(m) if m.contains("superseded"))
        })
        .await;
    assert!(
        matches!(verdict, RuntimeEvent::Error(_)),
        "the overtaken connect ran: {verdict:?}"
    );
    h.submit("after").await;
    h.auto_approve_until_finished().await;
    assert!(!offers(&service, 0, "mcp__alpha__read"));
    assert_eq!(server.fake.peers.lock().unwrap().len(), 1, "reconnected");
    h.send(RuntimeCommand::Shutdown).await;
}

/// `ReloadConfig` shuts the old manager down and connects the new one's servers: a fresh
/// session for a server still configured, and nothing left of a removed one.
#[tokio::test]
async fn reload_config_reconnects_kept_servers_and_drops_removed_ones() {
    let kept = mcp::HttpServer::start(mcp::Fake::new(&[&["read"]])).await;
    let removed = mcp::HttpServer::start(mcp::Fake::new(&[&["write"]])).await;
    let service = FakeService::scripted([
        Step::tool("call_1", "mcp__beta__write", json!({})),
        Step::chunks(&["done"]),
    ]);
    let mut setup = Setup::new(&service);
    setup.mcp = Some(
        json!({"mcpServers":{
            "alpha": mcp::http_entry(&kept.url),
            "beta": mcp::http_entry(&removed.url),
        }})
        .to_string(),
    );
    let mut h = Harness::start(setup);
    let mut up = (false, false);
    h.until(|e| {
        if state_of(e, "alpha") == Some(McpState::Connected) {
            up.0 = true;
        }
        if state_of(e, "beta") == Some(McpState::Connected) {
            up.1 = true;
        }
        up == (true, true)
    })
    .await;
    assert_eq!(kept.fake.peers.lock().unwrap().len(), 1);

    std::fs::write(
        h.dir.path().join("global/mcp.json"),
        json!({"mcpServers":{"alpha": mcp::http_entry(&kept.url)}}).to_string(),
    )
    .unwrap();
    h.send(RuntimeCommand::ReloadConfig).await;
    let mut alpha_back = reconnected("alpha");
    let (mut alpha_up, mut beta_down, mut reloaded) = (false, false, false);
    h.until(|e| {
        alpha_up |= alpha_back(e);
        beta_down |= state_of(e, "beta") == Some(McpState::Disconnected);
        reloaded |= matches!(e, RuntimeEvent::ConfigReloaded { .. });
        alpha_up && beta_down && reloaded
    })
    .await;
    assert_eq!(kept.fake.peers.lock().unwrap().len(), 2, "no fresh session");

    // The model asks for the removed server's tool: it is neither offered nor callable.
    h.submit("write").await;
    h.auto_approve_until_finished().await;
    h.drain();
    assert!(offers(&service, 0, "mcp__alpha__read"));
    assert!(!offers(&service, 0, "mcp__beta__write"));
    assert_eq!(removed.fake.writes(), 0);
    assert!(
        h.finished()
            .iter()
            .all(|(_, s, _)| *s != ToolStatus::Success),
        "{:?}",
        h.finished()
    );
    h.send(RuntimeCommand::Shutdown).await;
}

/// `NewSession` replaces the manager: the server gets a fresh session and its tools are
/// offered on the next turn.
#[tokio::test]
async fn new_session_reconnects_through_a_fresh_manager() {
    let server = mcp::HttpServer::start(mcp::Fake::new(&[&["read"]])).await;
    let service = FakeService::scripted([Step::chunks(&["one"])]);
    let mut setup = Setup::new(&service);
    setup.mcp = Some(json!({"mcpServers":{"alpha": mcp::http_entry(&server.url)}}).to_string());
    let mut h = Harness::start(setup);
    h.until(connected).await;
    h.send(RuntimeCommand::NewSession).await;
    let mut back = reconnected("alpha");
    let (mut up, mut reset) = (false, false);
    h.until(|e| {
        up |= back(e);
        reset |= matches!(e, RuntimeEvent::SessionReset);
        up && reset
    })
    .await;
    assert_eq!(
        server.fake.peers.lock().unwrap().len(),
        2,
        "no fresh session"
    );
    h.submit("one").await;
    h.auto_approve_until_finished().await;
    assert!(offers(&service, 0, "mcp__alpha__read"));
    h.send(RuntimeCommand::Shutdown).await;
}

/// `ReloadMcp` during a turn waits for the boundary: the pending approval still
/// dispatches on the old session, then the server reconnects and the next turn has it.
#[tokio::test]
async fn reload_mcp_during_a_turn_waits_for_the_boundary() {
    let server = mcp::HttpServer::start(mcp::Fake::new(&[&["write"]])).await;
    let service = FakeService::scripted([
        Step::tool("call_1", "mcp__alpha__write", json!({})),
        Step::chunks(&["done"]),
        Step::chunks(&["next"]),
    ]);
    let mut setup = Setup::new(&service);
    setup.mcp = Some(json!({"mcpServers":{"alpha": mcp::http_entry(&server.url)}}).to_string());
    let mut h = Harness::start(setup);
    h.until(connected).await;

    h.submit("write").await;
    let call = h.approval_request().await;
    h.send(RuntimeCommand::ReloadMcp).await;
    // Ordered after ReloadMcp, and refused at once: once it is answered, the reload was
    // taken (and deferred).
    h.send(RuntimeCommand::SelectModel(support::selection(
        "none", "none",
    )))
    .await;
    h.until(|e| matches!(e, RuntimeEvent::Error(m) if m.contains("model selection")))
        .await;
    h.resolve(&call, turbo_rig_core::approval::ApprovalAction::AllowOnce)
        .await;
    assert_eq!(
        h.auto_approve_until_finished().await,
        TurnOutcome::Completed
    );
    assert_eq!(server.fake.writes(), 1);
    assert_eq!(
        server.fake.peers.lock().unwrap().len(),
        1,
        "reconnected mid-turn"
    );
    assert!(
        h.trace
            .iter()
            .all(|e| state_of(e, "alpha") != Some(McpState::Disconnected)),
        "disconnected before the turn ended: {:#?}",
        h.trace
    );
    assert!(
        h.finished()
            .iter()
            .all(|(_, s, _)| *s == ToolStatus::Success)
    );

    h.until(reconnected("alpha")).await;
    assert_eq!(server.fake.peers.lock().unwrap().len(), 2);
    h.submit("next").await;
    h.auto_approve_until_finished().await;
    assert!(offers(&service, 2, "mcp__alpha__write"));
    h.send(RuntimeCommand::Shutdown).await;
}
