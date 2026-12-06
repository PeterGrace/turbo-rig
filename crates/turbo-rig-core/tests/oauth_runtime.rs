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
    assert!(matches!(
        next(&mut auth).await,
        AuthEvent::Capability { .. }
    ));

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

/// A store that reads fine but can be made to refuse writes.
struct FailSet {
    inner: MemoryBackend,
    fail: std::sync::atomic::AtomicBool,
}
impl turbo_rig_core::auth::SecretBackend for FailSet {
    fn get(
        &self,
        key: &str,
    ) -> Result<Option<secrecy::SecretString>, turbo_rig_core::auth::BackendUnavailable> {
        self.inner.get(key)
    }
    fn set(
        &self,
        key: &str,
        value: &secrecy::SecretString,
    ) -> Result<(), turbo_rig_core::auth::BackendUnavailable> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(turbo_rig_core::auth::BackendUnavailable);
        }
        self.inner.set(key, value)
    }
    fn delete(&self, key: &str) -> Result<(), turbo_rig_core::auth::BackendUnavailable> {
        self.inner.delete(key)
    }
}

/// Red without the runtime forwarding the vault's first fallback: sign in with a working
/// store, make writes fail, force a refresh, and see exactly one SessionOnly with no command.
#[tokio::test]
async fn a_fallback_during_a_background_refresh_is_announced_once() {
    let fake = FakeOAuth::start_with(|c| c.expires_in = 3600).await;
    let tmp = tempfile::tempdir().unwrap();
    let backend = Arc::new(FailSet {
        inner: MemoryBackend::new(),
        fail: false.into(),
    });
    let svc = service(backend.clone(), tmp.path().join("locks"), options());
    let provider = FakeService::scripted([]);
    let mut setup = Setup::new(&provider);
    setup.mcp = Some(json!({"mcpServers": {SERVER: entry(&fake.mcp_url, json!({}))}}).to_string());
    setup.oauth = Some(svc.clone());
    let h = Harness::start(setup);
    let mut auth = h.handle.take_auth_events().expect("auth channel");
    assert!(matches!(
        next(&mut auth).await,
        AuthEvent::Capability {
            signed_in: false,
            ..
        }
    ));

    h.send(RuntimeCommand::BeginSignIn(id())).await;
    let AuthEvent::SignInReady { pending, .. } = next(&mut auth).await else {
        panic!("expected a consent URL")
    };
    let url = pending.authorization_url.expose().to_owned();
    let code = fake.arm(&url);
    let back = redirect_back(&url, &code, Some(&fake.origin));
    h.send(RuntimeCommand::CompleteSignIn {
        server: id(),
        flow: pending.id.clone(),
        callback: SensitiveUrl::new(&back),
    })
    .await;
    assert!(matches!(next(&mut auth).await, AuthEvent::SignedIn(_)));

    backend
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let tokens = turbo_rig_core::mcp::CredentialSource::oauth(&svc, &id()).unwrap();
    for _ in 0..2 {
        let old = tokens.access_token().await.unwrap().unwrap();
        tokens.refresh_rejected(&old).await.unwrap();
    }
    assert!(matches!(next(&mut auth).await, AuthEvent::SessionOnly));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), auth.recv())
            .await
            .is_err(),
        "the notice must be sent once"
    );
}

/// A restart with saved credentials reports them without any failure or command.
#[tokio::test]
async fn startup_reports_which_servers_hold_credentials() {
    let fake = FakeOAuth::start_with(|c| c.expires_in = 3600).await;
    let tmp = tempfile::tempdir().unwrap();
    let backend = Arc::new(MemoryBackend::new());
    let locks = tmp.path().join("locks");
    let first = service(backend.clone(), locks.clone(), options());
    let rig = mcp_support::Rig::new(
        json!({SERVER: entry(&fake.mcp_url, json!({}))}),
        mcp_support::fast(),
    );
    first.configure(&rig.snapshot);
    let (pending, _, back) = {
        let p = first
            .begin(&id(), tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        let code = fake.arm(p.authorization_url.expose());
        let back = redirect_back(p.authorization_url.expose(), &code, Some(&fake.origin));
        (p, code, back)
    };
    first
        .complete(&pending.id, SensitiveUrl::new(&back))
        .await
        .unwrap();

    let restarted = service(backend, locks, options());
    let provider = FakeService::scripted([]);
    let mut setup = Setup::new(&provider);
    setup.mcp = Some(json!({"mcpServers": {SERVER: entry(&fake.mcp_url, json!({}))}}).to_string());
    setup.oauth = Some(restarted);
    let h = Harness::start(setup);
    let mut auth = h.handle.take_auth_events().expect("auth channel");
    assert!(matches!(
        next(&mut auth).await,
        AuthEvent::Capability {
            signed_in: true,
            ..
        }
    ));
}

/// Red without the announcement: a reload that changes the server's binding tells the sign-in
/// dialog its pending sign-in was cancelled, and the old paste is refused.
#[tokio::test]
async fn a_reload_that_changes_the_binding_cancels_the_sign_in_visibly() {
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
    assert!(matches!(
        next(&mut auth).await,
        AuthEvent::Capability { .. }
    ));
    h.send(RuntimeCommand::BeginSignIn(id())).await;
    let AuthEvent::SignInReady { pending, .. } = next(&mut auth).await else {
        panic!("expected a consent URL")
    };
    let url = pending.authorization_url.expose().to_owned();
    let code = fake.arm(&url);
    let back = redirect_back(&url, &code, Some(&fake.origin));

    std::fs::write(
        h.dir.path().join("global/mcp.json"),
        json!({"mcpServers": {SERVER: entry(&fake.mcp_url, json!({"scopes": ["write"]}))}})
            .to_string(),
    )
    .unwrap();
    h.send(RuntimeCommand::ReloadConfig).await;
    h.until(|e| matches!(e, RuntimeEvent::ConfigReloaded { .. }))
        .await;
    let cancelled = loop {
        match next(&mut auth).await {
            AuthEvent::Failed { server, error } => break (server, error),
            AuthEvent::Capability { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    };
    assert_eq!(cancelled.0, id());
    assert_eq!(
        cancelled.1.kind(),
        turbo_rig_core::auth::OAuthErrorKind::Cancelled
    );

    h.send(RuntimeCommand::CompleteSignIn {
        server: id(),
        flow: pending.id.clone(),
        callback: SensitiveUrl::new(&back),
    })
    .await;
    let AuthEvent::Failed { error, .. } = next(&mut auth).await else {
        panic!("the stale paste must fail")
    };
    assert_eq!(
        error.kind(),
        turbo_rig_core::auth::OAuthErrorKind::UnknownFlow
    );
    assert_eq!(fake.exchanges(), 0);
}
