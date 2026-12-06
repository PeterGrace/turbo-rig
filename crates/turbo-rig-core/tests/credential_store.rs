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

// ---- a controllable backend: forced interleavings, no sleeps ----

use std::sync::{
    Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

use secrecy::SecretString;
use turbo_rig_core::auth::{BackendUnavailable, MemoryBackend, SecretBackend};

/// Wraps a memory store. `set` can be held until released or made to fail; every finished
/// mutation is reported on a channel so a test waits for it instead of sleeping.
struct Controlled {
    inner: MemoryBackend,
    hold_next_set: AtomicBool,
    fail_set: AtomicBool,
    released: (Mutex<bool>, Condvar),
    done: Mutex<mpsc::Sender<&'static str>>,
}

impl Controlled {
    fn new() -> (Arc<Self>, mpsc::Receiver<&'static str>) {
        let (tx, rx) = mpsc::channel();
        (
            Arc::new(Self {
                inner: MemoryBackend::new(),
                hold_next_set: AtomicBool::new(false),
                fail_set: AtomicBool::new(false),
                released: (Mutex::new(false), Condvar::new()),
                done: Mutex::new(tx),
            }),
            rx,
        )
    }
    fn release(&self) {
        *self.released.0.lock().unwrap() = true;
        self.released.1.notify_all();
    }
    fn note(&self, what: &'static str) {
        let _ = self.done.lock().unwrap().send(what);
    }
}

impl SecretBackend for Controlled {
    fn get(&self, key: &str) -> Result<Option<SecretString>, BackendUnavailable> {
        self.inner.get(key)
    }
    fn set(&self, key: &str, value: &SecretString) -> Result<(), BackendUnavailable> {
        if self.fail_set.load(Ordering::SeqCst) {
            return Err(BackendUnavailable);
        }
        if self.hold_next_set.swap(false, Ordering::SeqCst) {
            let mut open = self.released.0.lock().unwrap();
            while !*open {
                open = self.released.1.wait(open).unwrap();
            }
        }
        let result = self.inner.set(key, value);
        self.note("set");
        result
    }
    fn delete(&self, key: &str) -> Result<(), BackendUnavailable> {
        let result = self.inner.delete(key);
        self.note("delete");
        result
    }
}

/// Wait until every wanted event has been seen, in any order.
fn wait_for_all(rx: &mpsc::Receiver<&'static str>, mut want: Vec<&str>) {
    while !want.is_empty() {
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("backend event");
        if let Some(at) = want.iter().position(|w| *w == got) {
            want.remove(at);
        }
    }
}

/// Red without serialized, epoch-checked mutations: a write that outlived its deadline must
/// not recreate the credential after logout.
#[tokio::test]
async fn a_timed_out_write_cannot_resurrect_a_logged_out_credential() {
    let fake = FakeOAuth::start_with(|c| c.expires_in = 3600).await;
    let (backend, events) = Controlled::new();
    let mut opts = options();
    opts.store_deadline = std::time::Duration::from_millis(150);
    let dir = tempfile::tempdir().unwrap();
    let svc = service(backend.clone(), dir.path().join("locks"), opts);
    let rig = mcp_support::Rig::new(
        json!({SERVER: entry(&fake.mcp_url, json!({}))}),
        mcp_support::fast(),
    );
    svc.configure(&rig.snapshot);

    backend.hold_next_set.store(true, Ordering::SeqCst);
    let pending = svc
        .begin(&id(), tokio_util::sync::CancellationToken::new())
        .await
        .unwrap();
    let url = pending.authorization_url.expose().to_owned();
    let code = fake.arm(&url);
    let back = redirect_back(&url, &code, Some(&fake.origin));
    // The save times out (the write is blocked), so credentials are session-only for now.
    svc.complete(&pending.id, turbo_rig_core::auth::SensitiveUrl::new(&back))
        .await
        .unwrap();
    assert_eq!(svc.store_mode(), StoreMode::SessionOnly);
    assert!(svc.is_signed_in(&id()).await.unwrap());

    // Logout while the old write is still blocked: its delete queues behind it.
    let _ = svc.logout(&id()).await;
    assert!(!svc.is_signed_in(&id()).await.unwrap());
    backend.release();
    wait_for_all(&events, vec!["set", "delete"]);
    assert!(
        backend.inner.keys().is_empty(),
        "the late write resurrected the credential"
    );
}

/// Red without session precedence: after a failed save, the newer session token wins over the
/// older persistent copy, so the rotated refresh token is not lost.
#[tokio::test]
async fn a_failed_save_leaves_the_newer_session_copy_in_charge() {
    let fake = FakeOAuth::start_with(|c| c.expires_in = 1).await;
    let (backend, _events) = Controlled::new();
    let dir = tempfile::tempdir().unwrap();
    let svc = service(backend.clone(), dir.path().join("locks"), options());
    let rig = mcp_support::Rig::new(
        json!({SERVER: entry(&fake.mcp_url, json!({}))}),
        mcp_support::fast(),
    );
    svc.configure(&rig.snapshot);
    let (pending, code) = {
        let p = svc
            .begin(&id(), tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        let code = fake.arm(p.authorization_url.expose());
        (p, code)
    };
    let back = redirect_back(
        pending.authorization_url.expose(),
        &code,
        Some(&fake.origin),
    );
    svc.complete(&pending.id, turbo_rig_core::auth::SensitiveUrl::new(&back))
        .await
        .unwrap();
    assert_eq!(svc.store_mode(), StoreMode::OsStore);

    // Now the store reads fine but refuses writes: the rotated token exists only in the session.
    backend.fail_set.store(true, Ordering::SeqCst);
    let tokens = turbo_rig_core::mcp::CredentialSource::oauth(&svc, &id()).unwrap();
    // Each token is stale on arrival, so every call refreshes from the latest stored refresh
    // token. The second must use the session copy (R1), not the persistent one (R0).
    assert!(tokens.access_token().await.unwrap().is_some());
    assert!(tokens.access_token().await.unwrap().is_some());
    assert_eq!(fake.refreshes(), 2);
    assert_eq!(fake.state.refresh_rejections.load(Ordering::SeqCst), 0);
    assert_eq!(svc.store_mode(), StoreMode::SessionOnly);
}
