//! Refresh, 401 recovery, cross-process serialisation and logout.

#[path = "support/mcp.rs"]
mod mcp_support;
#[path = "support/oauth.rs"]
mod support;

use std::{sync::Arc, time::Duration};

use serde_json::json;
use support::*;
use turbo_rig_core::auth::{OAuthErrorKind as K, OAuthOptions};
use turbo_rig_core::mcp::{McpErrorKind, McpState};

fn expiring(c: &mut Cfg) {
    // Inside the refresh margin: every token is stale the moment it is issued.
    c.expires_in = 1;
}

#[tokio::test]
async fn a_stale_token_is_refreshed_before_connecting() {
    let env = Env::with(expiring, json!({}), options()).await;
    env.sign_in().await;
    assert_eq!(env.fake.refreshes(), 0);
    env.fake.cfg().expires_in = 3600; // refreshed tokens last
    env.rig.connect(SERVER).await.unwrap();
    assert_eq!(env.fake.refreshes(), 1);
    env.rig.manager.shutdown().await;
}

/// Red without the cross-process lock or the reread: two processes, one refresh.
#[tokio::test]
async fn two_processes_refresh_a_shared_credential_once() {
    let env = Env::with(expiring, json!({}), options()).await;
    env.sign_in().await;
    // A second "process": its own service and in-process state, the same store and lock dir.
    let other = service(Arc::new(env.backend.clone()), env.locks.clone(), options());
    other.configure(&env.rig.snapshot);
    env.fake.cfg().hold_refresh = true;

    let tokens_a = turbo_rig_core::mcp::CredentialSource::oauth(&env.service, &id()).unwrap();
    let tokens_b = turbo_rig_core::mcp::CredentialSource::oauth(&other, &id()).unwrap();
    let a = tokio::spawn(async move { tokens_a.access_token().await });
    // Wait until the first refresh is in flight at the issuer.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while env
        .fake
        .state
        .refresh_entered
        .load(std::sync::atomic::Ordering::SeqCst)
        == 0
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "first refresh never started"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let b = tokio::spawn(async move { tokens_b.access_token().await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        env.fake
            .state
            .refresh_entered
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the second process must wait for the lock, not refresh too"
    );
    env.fake.cfg().expires_in = 3600;
    env.fake.state.refresh_release.notify_waiters();
    let (a, b) = (
        a.await.unwrap().unwrap().unwrap(),
        b.await.unwrap().unwrap().unwrap(),
    );
    assert_eq!(env.fake.refreshes(), 1);
    assert_eq!(
        env.fake
            .state
            .refresh_rejections
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    use secrecy::ExposeSecret;
    assert_eq!(a.expose_secret(), b.expose_secret());
}

#[tokio::test]
async fn concurrent_callers_in_one_process_refresh_once() {
    let env = Env::with(expiring, json!({}), options()).await;
    env.sign_in().await;
    env.fake.cfg().expires_in = 3600;
    // Stale cached credentials: make the stored token stale by letting the issuer's short
    // lifetime apply only to the first mint (already stored with expires_in = 1).
    let tokens = turbo_rig_core::mcp::CredentialSource::oauth(&env.service, &id()).unwrap();
    let mut jobs = Vec::new();
    for _ in 0..8 {
        let t = tokens.clone();
        jobs.push(tokio::spawn(async move {
            t.access_token().await.unwrap().is_some()
        }));
    }
    for j in jobs {
        assert!(j.await.unwrap());
    }
    assert_eq!(env.fake.refreshes(), 1);
}

#[tokio::test]
async fn a_401_mid_session_refreshes_and_retries_once() {
    let env = Env::with(|c| c.expires_in = 3600, json!({}), options()).await;
    env.sign_in().await;
    env.rig.connect(SERVER).await.unwrap();
    let before = env.fake.refreshes();
    // The issuer invalidates the access token behind the client's back.
    env.fake.cfg().access = "fixture-revoked".into();
    // The next request is rejected with 401; the wrapper refreshes and retries.
    let mut rig = env.rig;
    let ok = rig.call("c1", "mcp__alpha__read", json!({})).await;
    assert!(
        matches!(ok, turbo_rig_core::approval::ToolOutcome::Success(_)),
        "{ok:?}"
    );
    assert_eq!(env.fake.refreshes(), before + 1);
    rig.manager.shutdown().await;
}

/// The refresh token is rejected: credentials are removed and sign-in is required again.
#[tokio::test]
async fn a_rejected_refresh_clears_credentials_and_requires_sign_in() {
    let env = Env::with(expiring, json!({}), options()).await;
    env.sign_in().await;
    env.fake.cfg().refresh = "fixture-different".into();
    let e = env.rig.connect(SERVER).await.unwrap_err();
    assert!(e.to_string().contains("sign-in"), "{e}");
    assert!(!env.service.is_signed_in(&id()).await.unwrap());
}

/// Red without logout clearing: credentials and the connection are both gone afterwards.
#[tokio::test]
async fn logout_clears_credentials_and_the_connection() {
    let env = Env::with(|c| c.expires_in = 3600, json!({}), options()).await;
    env.sign_in().await;
    env.rig.connect(SERVER).await.unwrap();
    assert_eq!(
        env.rig.manager.status(&id()).unwrap().state,
        McpState::Connected
    );

    env.service.logout(&id()).await.unwrap();
    env.rig.manager.disconnect(&id()).await.unwrap();
    assert!(!env.service.is_signed_in(&id()).await.unwrap());
    assert_eq!(
        env.rig.manager.status(&id()).unwrap().state,
        McpState::Disconnected
    );
    let e = env.rig.connect(SERVER).await.unwrap_err();
    assert!(e.to_string().contains("sign-in"), "{e}");
    let _ = McpErrorKind::Authentication;
}

#[tokio::test]
async fn waiting_for_another_process_is_bounded() {
    let mut short = options();
    short.lock_bound = Duration::from_millis(200);
    let env = Env::with(expiring, json!({}), short).await;
    env.sign_in().await;
    env.fake.cfg().hold_refresh = true;
    let a = turbo_rig_core::mcp::CredentialSource::oauth(&env.service, &id()).unwrap();
    let other = service(Arc::new(env.backend.clone()), env.locks.clone(), {
        let mut o: OAuthOptions = options();
        o.lock_bound = Duration::from_millis(200);
        o
    });
    other.configure(&env.rig.snapshot);
    let b = turbo_rig_core::mcp::CredentialSource::oauth(&other, &id()).unwrap();
    let first = tokio::spawn(async move { a.access_token().await });
    while env
        .fake
        .state
        .refresh_entered
        .load(std::sync::atomic::Ordering::SeqCst)
        == 0
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let started = std::time::Instant::now();
    let second = b.access_token().await;
    assert!(second.is_err(), "the waiter must give up, not hang");
    assert!(started.elapsed() < Duration::from_secs(4));
    env.fake.state.refresh_release.notify_waiters();
    let _ = first.await;
    let _ = K::Timeout;
}

/// Red if the SDK manager is reused across refreshes: A refreshes, B rotates, A refreshes again
/// and must start from B's refresh token, not its own stale one.
#[tokio::test]
async fn alternating_processes_always_refresh_from_the_latest_token() {
    let env = Env::with(expiring, json!({}), options()).await;
    env.sign_in().await;
    let other = service(Arc::new(env.backend.clone()), env.locks.clone(), options());
    other.configure(&env.rig.snapshot);
    let a = turbo_rig_core::mcp::CredentialSource::oauth(&env.service, &id()).unwrap();
    let b = turbo_rig_core::mcp::CredentialSource::oauth(&other, &id()).unwrap();
    // Every token is stale on arrival, so each call refreshes.
    a.access_token().await.unwrap().unwrap(); // A: R0 -> R1
    b.access_token().await.unwrap().unwrap(); // B: R1 -> R2
    a.access_token().await.unwrap().unwrap(); // A again: must use R2
    assert_eq!(env.fake.refreshes(), 3);
    assert_eq!(
        env.fake
            .state
            .refresh_rejections
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(
        env.service.is_signed_in(&id()).await.unwrap(),
        "credentials were erased"
    );
}

/// Red without logout taking the cross-process lock: B's refresh is held at the issuer, A logs
/// out, B's save must not recreate the entry afterwards.
#[tokio::test]
async fn logout_waits_for_a_refresh_in_flight_in_another_process() {
    let env = Env::with(expiring, json!({}), options()).await;
    env.sign_in().await;
    let other = service(Arc::new(env.backend.clone()), env.locks.clone(), options());
    other.configure(&env.rig.snapshot);
    env.fake.cfg().hold_refresh = true;

    let tokens_b = turbo_rig_core::mcp::CredentialSource::oauth(&other, &id()).unwrap();
    let b = tokio::spawn(async move { tokens_b.access_token().await });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while env
        .fake
        .state
        .refresh_entered
        .load(std::sync::atomic::Ordering::SeqCst)
        == 0
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "refresh never started"
        );
        tokio::task::yield_now().await;
    }
    env.fake.cfg().expires_in = 3600;
    let svc = env.service.clone();
    let mut logout = tokio::spawn(async move { svc.logout(&id()).await });
    // Bounded negative check: logout must still be waiting for B's lock.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut logout)
            .await
            .is_err(),
        "logout finished while a refresh held the lock"
    );
    env.fake.state.refresh_release.notify_waiters();
    b.await.unwrap().unwrap();
    logout.await.unwrap().unwrap();
    assert!(
        env.backend.keys().is_empty(),
        "the late refresh save recreated the credential"
    );
    assert!(!env.service.is_signed_in(&id()).await.unwrap());
}
