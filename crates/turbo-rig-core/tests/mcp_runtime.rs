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
