//! Sign-in by pasted callback against fake issuer and resource services on loopback.

#[path = "support/mcp.rs"]
mod mcp_support;
#[path = "support/oauth.rs"]
mod support;

use serde_json::json;
use support::*;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::auth::{OAuthErrorKind as K, SensitiveUrl};

fn paste(s: &str) -> SensitiveUrl {
    SensitiveUrl::new(s)
}

#[tokio::test]
async fn sign_in_by_paste_connects_without_fetching_the_callback() {
    let env = Env::new().await;
    assert!(!env.service.is_signed_in(&id()).await.unwrap());
    // Not signed in: the connection is refused as an authentication failure.
    assert!(env.rig.connect(SERVER).await.is_err());

    let code = env.sign_in().await;
    assert!(env.service.is_signed_in(&id()).await.unwrap());
    assert_eq!(env.fake.exchanges(), 1);
    assert_eq!(
        env.fake.callback_gets(),
        0,
        "the pasted URL must never be fetched"
    );
    // PKCE: the exchange was verified against the S256 challenge from the consent URL.
    assert_eq!(env.fake.cfg().verifiers.len(), 1);
    assert!(env.fake.cfg().token_resources[0].contains("/mcp"));
    let _ = code;

    env.rig.connect(SERVER).await.unwrap();
    assert_eq!(env.rig.names(), ["mcp__alpha__read", "mcp__alpha__write"]);
    // Invoked through the approval gate, with the issued bearer token.
    let mut rig = env.rig;
    let outcome = rig.call("c1", "mcp__alpha__read", json!({})).await;
    assert!(
        matches!(outcome, turbo_rig_core::approval::ToolOutcome::Success(_)),
        "{outcome:?}"
    );
    assert!(
        env.fake
            .state
            .authorized_mcp
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
    );
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn consent_url_is_pkce_s256_with_state_and_exact_redirect() {
    let env = Env::new().await;
    let (pending, _, _) = env.begin().await;
    let url = pending.authorization_url.expose();
    assert_eq!(param(url, "code_challenge_method").as_deref(), Some("S256"));
    assert_eq!(param(url, "response_type").as_deref(), Some("code"));
    assert!(param(url, "state").is_some_and(|s| s.len() >= 16));
    assert_eq!(
        param(url, "redirect_uri").as_deref(),
        Some(turbo_rig_core::auth::DEFAULT_REDIRECT_URI)
    );
}

/// Red without the state check: a callback carrying another state must not be exchanged.
#[tokio::test]
async fn mismatched_state_is_rejected_and_the_flow_survives() {
    let env = Env::new().await;
    let (pending, code, back) = env.begin().await;
    let forged = back.replace(
        &param(pending.authorization_url.expose(), "state").unwrap(),
        "forged-state",
    );
    let e = env
        .service
        .complete(&pending.id, paste(&forged))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::StateMismatch);
    assert_eq!(env.fake.exchanges(), 0);
    assert!(!format!("{e} {e:?}").contains(&code));
    // The genuine redirect still works afterwards.
    env.service
        .complete(&pending.id, paste(&back))
        .await
        .unwrap();
    assert_eq!(env.fake.exchanges(), 1);
}

#[tokio::test]
async fn missing_state_is_rejected() {
    let env = Env::new().await;
    let (pending, code, _) = env.begin().await;
    let url = format!("{}?code={code}", turbo_rig_core::auth::DEFAULT_REDIRECT_URI);
    let e = env
        .service
        .complete(&pending.id, paste(&url))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::MissingState);
    assert_eq!(env.fake.exchanges(), 0);
}

/// Red without the redirect check: a callback to another origin or path must not be accepted.
#[tokio::test]
async fn mismatched_redirect_is_rejected() {
    let env = Env::new().await;
    let (pending, _, back) = env.begin().await;
    for bad in [
        back.replace("127.0.0.1:47683", "127.0.0.1:47684"),
        back.replace("127.0.0.1", "example.com"),
        back.replace("/callback", "/other"),
        back.replace("http://", "https://"),
    ] {
        let e = env
            .service
            .complete(&pending.id, paste(&bad))
            .await
            .unwrap_err();
        assert_eq!(kind_of(&e), K::RedirectMismatch, "{bad}");
    }
    assert_eq!(env.fake.exchanges(), 0);
}

/// Red without the parameter check: duplicate or extra parameters are refused.
#[tokio::test]
async fn duplicate_and_extra_parameters_are_rejected() {
    let mut options = options();
    options.max_attempts = 50;
    let env = Env::with(|_| {}, json!({}), options).await;
    let (pending, code, back) = env.begin().await;
    let dup_code = format!("{back}&code=other");
    let dup_state = format!("{back}&state=other");
    let extra = format!("{back}&extra=1");
    let fragment = format!("{back}#frag");
    let userinfo = back.replace("http://", "http://user:pw@");
    for (bad, kind) in [
        (dup_code, K::DuplicateParameter),
        (dup_state, K::DuplicateParameter),
        (extra, K::UnexpectedParameter),
        (fragment, K::UnexpectedParameter),
        (userinfo, K::RedirectMismatch),
        ("not a url".to_owned(), K::MalformedCallback),
        (
            back.replace("/callback", "/call back"),
            K::MalformedCallback,
        ),
    ] {
        let e = env
            .service
            .complete(&pending.id, paste(&bad))
            .await
            .unwrap_err();
        assert_eq!(kind_of(&e), kind, "{bad}");
        assert!(!format!("{e:?}").contains(&code));
    }
    assert_eq!(env.fake.exchanges(), 0);
}

/// Red without the issuer check: a callback naming another issuer must not be exchanged.
#[tokio::test]
async fn mismatched_or_missing_issuer_is_rejected_before_exchange() {
    let env = Env::new().await;
    let (pending, code, _) = env.begin().await;
    let url = pending.authorization_url.expose().to_owned();
    let wrong = redirect_back(&url, &code, Some("https://evil.example.com"));
    let e = env
        .service
        .complete(&pending.id, paste(&wrong))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::IssuerMismatch);
    let missing = redirect_back(&url, &code, None);
    let e = env
        .service
        .complete(&pending.id, paste(&missing))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::IssuerMismatch);
    assert_eq!(env.fake.exchanges(), 0);
}

#[tokio::test]
async fn a_completed_or_replayed_flow_cannot_be_used_again() {
    let env = Env::new().await;
    let (pending, _, back) = env.begin().await;
    env.service
        .complete(&pending.id, paste(&back))
        .await
        .unwrap();
    let e = env
        .service
        .complete(&pending.id, paste(&back))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::UnknownFlow);
    assert_eq!(env.fake.exchanges(), 1);
}

#[tokio::test]
async fn too_many_rejected_pastes_end_the_flow() {
    let env = Env::new().await;
    let (pending, _, back) = env.begin().await;
    let bad = back.replace("/callback", "/x");
    for _ in 0..5 {
        let _ = env.service.complete(&pending.id, paste(&bad)).await;
    }
    let e = env
        .service
        .complete(&pending.id, paste(&back))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::UnknownFlow);
}

#[tokio::test]
async fn an_expired_flow_is_refused() {
    let mut options = options();
    options.flow_ttl = std::time::Duration::ZERO;
    let env = Env::with(|_| {}, json!({}), options).await;
    let (pending, _, back) = env.begin().await;
    let e = env
        .service
        .complete(&pending.id, paste(&back))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::Expired);
    assert_eq!(env.fake.exchanges(), 0);
}

#[tokio::test]
async fn provider_denial_ends_the_flow() {
    let env = Env::new().await;
    let (pending, _, _) = env.begin().await;
    let state = param(pending.authorization_url.expose(), "state").unwrap();
    let denied = format!(
        "{}?error=access_denied&state={state}",
        turbo_rig_core::auth::DEFAULT_REDIRECT_URI
    );
    let e = env
        .service
        .complete(&pending.id, paste(&denied))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::Denied);
    let e = env
        .service
        .complete(&pending.id, paste(&denied))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::UnknownFlow);
}

/// Red without the S256 requirement: an issuer that does not advertise it is refused.
#[tokio::test]
async fn issuer_without_s256_is_refused() {
    let env = Env::with(|c| c.s256 = false, json!({}), options()).await;
    let e = env
        .service
        .begin(&id(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::Unsupported);
}

#[tokio::test]
async fn metadata_redirected_to_another_origin_is_not_followed() {
    let env = Env::with(
        |c| c.resource_redirect_to = Some("http://127.0.0.1:1/x".into()),
        json!({}),
        options(),
    )
    .await;
    let e = env
        .service
        .begin(&id(), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(kind_of(&e), K::Discovery | K::Insecure | K::Unsupported),
        "{e:?}"
    );
}

#[tokio::test]
async fn missing_metadata_does_not_fall_back_to_guessed_endpoints() {
    let env = Env::with(|c| c.no_metadata = true, json!({}), options()).await;
    let e = env
        .service
        .begin(&id(), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(kind_of(&e), K::Discovery | K::Insecure), "{e:?}");
}

#[tokio::test]
async fn http_issuer_on_a_remote_host_is_refused() {
    let env = Env::with(
        |c| c.issuer = "http://issuer.example.com".into(),
        json!({}),
        options(),
    )
    .await;
    let e = env
        .service
        .begin(&id(), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(kind_of(&e), K::Insecure | K::Discovery | K::IssuerMismatch),
        "{e:?}"
    );
}

#[tokio::test]
async fn configured_client_id_skips_registration() {
    let env = Env::with(
        |_| {},
        json!({"client_id": "preset-client", "scopes": ["read"]}),
        options(),
    )
    .await;
    let (pending, _, back) = env.begin().await;
    assert_eq!(
        param(pending.authorization_url.expose(), "client_id").as_deref(),
        Some("preset-client")
    );
    assert_eq!(
        param(pending.authorization_url.expose(), "scope").as_deref(),
        Some("read")
    );
    env.service
        .complete(&pending.id, paste(&back))
        .await
        .unwrap();
    assert_eq!(
        env.fake
            .state
            .registrations
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

/// Red if a value leaks: Debug and Display of every sign-in value omit URL, code and state.
#[tokio::test]
async fn diagnostics_never_contain_urls_codes_or_state() {
    let env = Env::new().await;
    let (pending, code, back) = env.begin().await;
    let state = param(pending.authorization_url.expose(), "state").unwrap();
    let challenge = param(pending.authorization_url.expose(), "code_challenge").unwrap();
    let bad = back.replace("/callback", "/x");
    let err = env
        .service
        .complete(&pending.id, paste(&bad))
        .await
        .unwrap_err();
    let shown = format!(
        "{pending:?} {:?} {} {err} {err:?} {:?}",
        pending.authorization_url,
        pending.authorization_url,
        paste(&back)
    );
    for secret in [
        code.as_str(),
        state.as_str(),
        challenge.as_str(),
        "authorize?",
    ] {
        assert!(!shown.contains(secret), "{secret} leaked in {shown}");
    }
}

#[tokio::test]
async fn issuer_without_registration_needs_a_configured_client() {
    let env = Env::with(|c| c.registration = false, json!({}), options()).await;
    let e = env
        .service
        .begin(&id(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::Registration);
    // With a configured public client the same issuer works.
    let env = Env::with(
        |c| c.registration = false,
        json!({"client_id": "preset"}),
        options(),
    )
    .await;
    env.begin().await;
}

#[tokio::test]
async fn an_authorization_server_at_a_private_address_is_refused() {
    let env = Env::with(
        |c| c.authorization_servers = vec!["http://169.254.169.254".into()],
        json!({}),
        options(),
    )
    .await;
    let e = env
        .service
        .begin(&id(), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(kind_of(&e), K::Discovery | K::Insecure), "{e:?}");
}

/// An https URL pointed at a plain-HTTP port is a TLS failure, reported without detail.
#[tokio::test]
async fn a_tls_failure_is_a_fixed_safe_error() {
    let env = Env::new().await;
    let https = env.fake.mcp_url.replacen("http://", "https://", 1);
    let rig = mcp_support::Rig::new(
        json!({SERVER: entry(&https, json!({}))}),
        mcp_support::fast(),
    );
    env.service.configure(&rig.snapshot);
    let e = env
        .service
        .begin(&id(), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(kind_of(&e), K::Discovery | K::Timeout), "{e:?}");
    assert!(!format!("{e}").contains("127.0.0.1"));
}

#[tokio::test]
async fn a_configured_https_redirect_is_accepted_and_matched_exactly() {
    let redirect = "https://app.example.com/oauth/callback";
    let env = Env::with(|_| {}, json!({"redirect_uri": redirect}), options()).await;
    let pending = env
        .service
        .begin(&id(), CancellationToken::new())
        .await
        .unwrap();
    let url = pending.authorization_url.expose().to_owned();
    assert_eq!(param(&url, "redirect_uri").as_deref(), Some(redirect));
    let code = env.fake.arm(&url);
    let wrong = redirect_back(&url, &code, Some(&env.fake.origin))
        .replace("app.example.com", "evil.example.com");
    let e = env
        .service
        .complete(&pending.id, paste(&wrong))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::RedirectMismatch);
    env.service
        .complete(
            &pending.id,
            paste(&redirect_back(&url, &code, Some(&env.fake.origin))),
        )
        .await
        .unwrap();
}

/// The same server name with one binding field changed (here, the scopes).
fn rescoped(env: &Env) -> mcp_support::Rig {
    mcp_support::Rig::new(
        json!({SERVER: entry(&env.fake.mcp_url, json!({"scopes": ["write"]}))}),
        mcp_support::fast(),
    )
}

/// Red without binding-checked flows: a reload that changes the binding under the same name
/// cancels the pending sign-in visibly, and its paste can no longer exchange or sign in.
#[tokio::test]
async fn a_settings_change_cancels_a_pending_sign_in() {
    let env = Env::new().await;
    let (pending, _, back) = env.begin().await;
    let changed = rescoped(&env);
    env.service.configure(&changed.snapshot);
    assert_eq!(env.service.take_cancelled_sign_ins(), vec![id()]);
    assert!(
        env.service.take_cancelled_sign_ins().is_empty(),
        "announced once"
    );

    let e = env
        .service
        .complete(&pending.id, paste(&back))
        .await
        .unwrap_err();
    assert_eq!(kind_of(&e), K::UnknownFlow, "{e:?}");
    assert_eq!(env.fake.exchanges(), 0, "the old flow must not exchange");
    assert!(credential_keys(&env.backend).is_empty());
    assert!(!env.service.is_signed_in(&id()).await.unwrap());
}

/// An unchanged reload keeps the pending sign-in.
#[tokio::test]
async fn an_unchanged_reload_keeps_a_pending_sign_in() {
    let env = Env::new().await;
    let (pending, _, back) = env.begin().await;
    env.service.configure(&env.rig.snapshot);
    assert!(env.service.take_cancelled_sign_ins().is_empty());
    env.service
        .complete(&pending.id, paste(&back))
        .await
        .unwrap();
    assert!(env.service.is_signed_in(&id()).await.unwrap());
}

/// Red without the recheck after the exchange: the binding changes while the code exchange is
/// held at the issuer. Completion fails closed and leaves no credential for either binding.
#[tokio::test]
async fn a_settings_change_during_the_exchange_fails_closed() {
    let env = Env::new().await;
    let (pending, _, back) = env.begin().await;
    env.fake.cfg().hold_exchange = true;
    let svc = env.service.clone();
    let flow = pending.id.clone();
    let complete = tokio::spawn(async move { svc.complete(&flow, paste(&back)).await });
    entered(&env.fake.state.exchange_entered, "the exchange").await;

    let changed = rescoped(&env);
    env.service.configure(&changed.snapshot);
    env.fake.state.exchange_release.notify_one();

    let e = complete.await.unwrap().unwrap_err();
    assert_eq!(kind_of(&e), K::Cancelled, "{e:?}");
    assert_eq!(env.fake.exchanges(), 1);
    assert!(
        credential_keys(&env.backend).is_empty(),
        "tokens for the old binding were left stored"
    );
    assert!(!env.service.is_signed_in(&id()).await.unwrap());
}
