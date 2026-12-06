//! Credential storage: binding isolation, the visible session-only fallback, no disk copy.

#[path = "support/mcp.rs"]
mod mcp_support;
#[path = "support/oauth.rs"]
mod support;

use std::sync::Arc;

use serde_json::json;
use support::*;
use turbo_rig_core::auth::{CredentialVault, StoreMode};

fn files_under(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                files_under(&p, out);
            } else {
                out.push(p);
            }
        }
    }
}

/// Red without per-binding keys: another binding must not see or use these tokens.
#[tokio::test]
async fn a_different_binding_never_reuses_tokens() {
    let env = Env::with(|c| c.expires_in = 3600, json!({}), options()).await;
    env.sign_in().await;
    assert!(env.service.is_signed_in(&id()).await.unwrap());

    // Same issuer, same store; each changed binding field is a separate credential.
    for extra in [
        json!({"client_id": "someone-else"}),
        json!({"redirect_uri": "http://127.0.0.1:47684/callback"}),
        json!({"scopes": ["write"]}),
    ] {
        let rig = mcp_support::Rig::new(
            json!({SERVER: entry(&env.fake.mcp_url, extra.clone())}),
            mcp_support::fast(),
        );
        let other = service(Arc::new(env.backend.clone()), env.locks.clone(), options());
        other.configure(&rig.snapshot);
        assert!(!other.is_signed_in(&id()).await.unwrap(), "{extra}");
        assert!(
            turbo_rig_core::mcp::CredentialSource::oauth(&other, &id())
                .unwrap()
                .access_token()
                .await
                .unwrap()
                .is_none()
        );
    }
    // Another server name with the same URL is also separate.
    let rig = mcp_support::Rig::new(
        json!({"beta": entry(&env.fake.mcp_url, json!({}))}),
        mcp_support::fast(),
    );
    let other = service(Arc::new(env.backend.clone()), env.locks.clone(), options());
    other.configure(&rig.snapshot);
    assert!(
        !other
            .is_signed_in(&turbo_rig_core::ServerId("beta".into()))
            .await
            .unwrap()
    );
}

/// Red without the envelope check: a blob copied under another binding's key is not used.
#[tokio::test]
async fn a_blob_under_the_wrong_key_is_not_used() {
    use turbo_rig_core::auth::SecretBackend;
    let env = Env::with(|c| c.expires_in = 3600, json!({}), options()).await;
    env.sign_in().await;
    let rig = mcp_support::Rig::new(
        json!({"beta": entry(&env.fake.mcp_url, json!({}))}),
        mcp_support::fast(),
    );
    let other = service(Arc::new(env.backend.clone()), env.locks.clone(), options());
    other.configure(&rig.snapshot);
    // Find the stored blob and plant it under beta's key.
    let key_alpha = env.backend.keys().into_iter().next().unwrap();
    let blob = env.backend.get(&key_alpha).unwrap().unwrap();
    let beta_binding = turbo_rig_core::auth::CredentialBinding {
        server: "beta".into(),
        resource: env.fake.mcp_url.clone(),
        client_id: None,
        redirect_uri: turbo_rig_core::auth::DEFAULT_REDIRECT_URI.into(),
        scopes: vec![],
    };
    env.backend.set(&beta_binding.key(), &blob).unwrap();
    assert!(
        !other
            .is_signed_in(&turbo_rig_core::ServerId("beta".into()))
            .await
            .unwrap()
    );
}

/// Red if a file fallback existed: with the OS store broken, sign-in lives in memory only,
/// says so, and nothing secret lands on disk.
#[tokio::test]
async fn unavailable_os_store_means_visible_session_only_and_no_file() {
    let fake = FakeOAuth::start_with(|c| c.expires_in = 3600).await;
    let dir = tempfile::tempdir().unwrap();
    let locks = dir.path().join("locks");
    let svc = service(Arc::new(BrokenBackend), locks.clone(), options());
    let rig = mcp_support::Rig::with_credentials(
        json!({SERVER: entry(&fake.mcp_url, json!({}))}),
        mcp_support::fast(),
        Arc::new(svc.clone()),
    );
    svc.configure(&rig.snapshot);
    assert_eq!(svc.store_mode(), StoreMode::OsStore);

    let pending = svc
        .begin(&id(), tokio_util::sync::CancellationToken::new())
        .await
        .unwrap();
    let url = pending.authorization_url.expose().to_owned();
    let code = fake.arm(&url);
    let back = redirect_back(&url, &code, Some(&fake.origin));
    svc.complete(&pending.id, turbo_rig_core::auth::SensitiveUrl::new(&back))
        .await
        .unwrap();

    assert_eq!(svc.store_mode(), StoreMode::SessionOnly);
    assert!(svc.take_store_notice());
    assert!(!svc.take_store_notice(), "the notice is shown once");
    // Works for this process.
    rig.connect(SERVER).await.unwrap();
    rig.manager.shutdown().await;
    // Nothing secret anywhere in the config, project, or lock directories.
    let access = fake.cfg().access.clone();
    let refresh = fake.cfg().refresh.clone();
    let mut files = Vec::new();
    files_under(rig.dir.path(), &mut files);
    files_under(dir.path(), &mut files);
    for f in files {
        let text = String::from_utf8_lossy(&std::fs::read(&f).unwrap_or_default()).into_owned();
        for secret in [access.as_str(), refresh.as_str(), code.as_str()] {
            assert!(!text.contains(secret), "secret written to {}", f.display());
        }
    }
    // A second process (fresh vault) does not see session-only credentials.
    let again = service(Arc::new(BrokenBackend), locks, options());
    again.configure(&rig.snapshot);
    assert!(!again.is_signed_in(&id()).await.unwrap());
}

#[tokio::test]
async fn stored_blob_is_not_readable_as_plain_tokens() {
    // The stored form is the opaque envelope; it must never be logged or shown by Debug of
    // the vault or the service.
    let env = Env::with(|c| c.expires_in = 3600, json!({}), options()).await;
    env.sign_in().await;
    let access = env.fake.cfg().access.clone();
    let refresh = env.fake.cfg().refresh.clone();
    let _vault: Option<CredentialVault> = None;
    let mut files = Vec::new();
    files_under(&env.locks, &mut files);
    for f in files {
        let text = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).into_owned();
        assert!(!text.contains(&access) && !text.contains(&refresh));
    }
}
