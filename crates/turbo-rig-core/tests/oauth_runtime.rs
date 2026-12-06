//! Sign-in and sign-out through runtime commands and the auth-only channel.

#[path = "support/mcp.rs"]
mod mcp_support;
#[path = "support/runtime.rs"]
mod runtime_support;
#[path = "support/oauth.rs"]
mod support;

use std::{sync::Arc, time::Duration};

use runtime_support::*;
use serde_json::json;
use support::*;
use turbo_rig_core::{
    RuntimeCommand, RuntimeEvent,
    auth::{AuthEvent, MemoryBackend, SensitiveUrl},
    mcp::McpState,
};

async fn next(rx: &mut tokio::sync::mpsc::Receiver<AuthEvent>) -> AuthEvent {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("auth event")
        .expect("channel open")
}

#[tokio::test]
async fn sign_in_and_out_through_commands_never_enters_the_event_stream() {
    let fake = FakeOAuth::start_with(|c| c.expires_in = 3600).await;
    let tmp = tempfile::tempdir().unwrap();
    let svc = service(
        Arc::new(MemoryBackend::new()),
        tmp.path().join("locks"),
        options(),
    );
    let provider = FakeService::scripted([]);
    let mut setup = Setup::new(&provider);
    setup.mcp = Some(json!({"mcpServers": {SERVER: entry(&fake.mcp_url, json!({}))}}).to_string());
    setup.oauth = Some(svc);
    let mut h = Harness::start(setup);
    let mut auth = h.handle.take_auth_events().expect("auth channel");
    assert!(h.handle.take_auth_events().is_none(), "taken once");

    h.send(RuntimeCommand::BeginSignIn(id())).await;
    let AuthEvent::SignInReady { pending, .. } = next(&mut auth).await else {
        panic!("expected a consent URL")
    };
    let url = pending.authorization_url.expose().to_owned();
    let code = fake.arm(&url);
    let back = redirect_back(&url, &code, Some(&fake.origin));

    // A bad paste is a recoverable failure; the right one signs in and connects.
    let bad = back.replace("/callback", "/x");
    h.send(RuntimeCommand::CompleteSignIn {
        server: id(),
        flow: pending.id.clone(),
        callback: SensitiveUrl::new(&bad),
    })
    .await;
    assert!(matches!(next(&mut auth).await, AuthEvent::Failed { .. }));
    h.send(RuntimeCommand::CompleteSignIn {
        server: id(),
        flow: pending.id.clone(),
        callback: SensitiveUrl::new(&back),
    })
    .await;
    assert!(matches!(next(&mut auth).await, AuthEvent::SignedIn(_)));
    h.until(|e| matches!(e, RuntimeEvent::McpStatus { status, .. } if status.state == McpState::Connected)).await;

    h.send(RuntimeCommand::SignOut(id())).await;
    assert!(matches!(next(&mut auth).await, AuthEvent::SignedOut(_)));
    h.until(|e| matches!(e, RuntimeEvent::McpStatus { status, .. } if status.state == McpState::Disconnected)).await;

    let seen = format!("{:?}", h.trace);
    let access = fake.cfg().access.clone();
    for secret in [url.as_str(), code.as_str(), back.as_str(), access.as_str()] {
        assert!(
            !seen.contains(secret),
            "{secret} reached the runtime event stream"
        );
    }
}

#[tokio::test]
async fn sign_in_without_a_service_is_a_plain_error() {
    let provider = FakeService::scripted([]);
    let mut h = Harness::start(Setup::new(&provider));
    h.send(RuntimeCommand::BeginSignIn(id())).await;
    h.until(|e| matches!(e, RuntimeEvent::Error(_))).await;
}
