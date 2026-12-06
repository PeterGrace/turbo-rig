//! A fake OAuth issuer and protected MCP resource on loopback. No real network, no real
//! credentials: every secret here is a fixture string.
#![allow(dead_code)]

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{Method, StatusCode},
    response::Response,
};
use oauth2::{PkceCodeChallenge, PkceCodeVerifier};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::mcp_support::{Fake, Handler};

/// Behaviour switches, changed by tests between steps.
pub struct Cfg {
    pub issuer: String,
    pub resource: String,
    pub authorization_servers: Vec<String>,
    pub iss_param_supported: bool,
    pub registration: bool,
    pub s256: bool,
    pub expires_in: u64,
    pub resource_redirect_to: Option<String>,
    pub no_metadata: bool,
    // Token state.
    pub counter: u64,
    pub access: String,
    pub refresh: String,
    pub code: Option<String>,
    pub challenge: Option<String>,
    pub verifiers: Vec<String>,
    pub token_resources: Vec<String>,
    pub hold_refresh: bool,
    /// Hold each code exchange until `exchange_release` is notified.
    pub hold_exchange: bool,
}

pub struct State_ {
    pub cfg: Mutex<Cfg>,
    pub origin: String,
    pub exchanges: AtomicUsize,
    pub refreshes: AtomicUsize,
    pub refresh_rejections: AtomicUsize,
    pub refresh_entered: AtomicUsize,
    pub registrations: AtomicUsize,
    pub callback_gets: AtomicUsize,
    pub authorized_mcp: AtomicUsize,
    pub rejected_mcp: AtomicUsize,
    pub refresh_release: Notify,
    pub exchange_entered: AtomicUsize,
    pub exchange_release: Notify,
}

pub struct FakeOAuth {
    pub state: Arc<State_>,
    pub origin: String,
    pub mcp_url: String,
    pub mcp: Arc<Fake>,
    stop: CancellationToken,
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn text(status: StatusCode) -> Response {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .unwrap()
}

async fn handle(State(st): State<Arc<State_>>, request: Request) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    let form: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let origin = st.origin.clone();
    match (method, path.as_str()) {
        (Method::GET, "/.well-known/oauth-protected-resource/mcp") => {
            let (redirect, resource, servers) = {
                let c = st.cfg.lock().unwrap();
                (
                    c.resource_redirect_to.clone(),
                    c.resource.clone(),
                    c.authorization_servers.clone(),
                )
            };
            if let Some(target) = redirect {
                return Response::builder()
                    .status(StatusCode::FOUND)
                    .header("location", target)
                    .body(Body::empty())
                    .unwrap();
            }
            if st.cfg.lock().unwrap().no_metadata {
                return text(StatusCode::NOT_FOUND);
            }
            json_response(
                StatusCode::OK,
                &json!({"resource": resource, "authorization_servers": servers}),
            )
        }
        (Method::GET, "/.well-known/oauth-authorization-server") => {
            let c = st.cfg.lock().unwrap();
            if c.no_metadata {
                return text(StatusCode::NOT_FOUND);
            }
            let mut meta = json!({
                "issuer": c.issuer,
                "authorization_endpoint": format!("{origin}/authorize"),
                "token_endpoint": format!("{origin}/token"),
                "response_types_supported": ["code"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "token_endpoint_auth_methods_supported": ["none"],
                "authorization_response_iss_parameter_supported": c.iss_param_supported,
            });
            if c.registration {
                meta["registration_endpoint"] = json!(format!("{origin}/register"));
            }
            if c.s256 {
                meta["code_challenge_methods_supported"] = json!(["S256"]);
            }
            json_response(StatusCode::OK, &meta)
        }
        (Method::POST, "/register") => {
            let n = st.registrations.fetch_add(1, Ordering::SeqCst) + 1;
            let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            json_response(
                StatusCode::CREATED,
                &json!({
                    "client_id": format!("fake-client-{n}"),
                    "redirect_uris": parsed["redirect_uris"],
                    "token_endpoint_auth_method": "none",
                    "grant_types": ["authorization_code", "refresh_token"],
                    "response_types": ["code"],
                }),
            )
        }
        (Method::POST, "/token") => token(&st, &form).await,
        (Method::GET, p) if p.starts_with("/callback") => {
            st.callback_gets.fetch_add(1, Ordering::SeqCst);
            text(StatusCode::OK)
        }
        _ => text(StatusCode::NOT_FOUND),
    }
}

async fn token(st: &Arc<State_>, form: &HashMap<String, String>) -> Response {
    let invalid = |error: &str| json_response(StatusCode::BAD_REQUEST, &json!({"error": error}));
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            st.exchange_entered.fetch_add(1, Ordering::SeqCst);
            let hold = st.cfg.lock().unwrap().hold_exchange;
            if hold {
                let _ =
                    tokio::time::timeout(Duration::from_secs(10), st.exchange_release.notified())
                        .await;
            }
            let mut c = st.cfg.lock().unwrap();
            // The code works once; the PKCE verifier must match the consent URL's challenge.
            let code_ok = c.code.as_deref() == form.get("code").map(String::as_str);
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            let pkce_ok = c.challenge.as_deref()
                == Some(
                    PkceCodeChallenge::from_code_verifier_sha256(&PkceCodeVerifier::new(
                        verifier.clone(),
                    ))
                    .as_str(),
                );
            if !code_ok || !pkce_ok {
                return invalid("invalid_grant");
            }
            c.code = None;
            c.verifiers.push(verifier);
            c.token_resources
                .push(form.get("resource").cloned().unwrap_or_default());
            st.exchanges.fetch_add(1, Ordering::SeqCst);
            mint(&mut c)
        }
        Some("refresh_token") => {
            st.refresh_entered.fetch_add(1, Ordering::SeqCst);
            let hold = st.cfg.lock().unwrap().hold_refresh;
            if hold {
                let _ =
                    tokio::time::timeout(Duration::from_secs(10), st.refresh_release.notified())
                        .await;
            }
            let mut c = st.cfg.lock().unwrap();
            // Rotation: only the latest refresh token works, so a lost update shows as a
            // rejection and a duplicate refresh shows in the count.
            if form.get("refresh_token") != Some(&c.refresh) {
                st.refresh_rejections.fetch_add(1, Ordering::SeqCst);
                return invalid("invalid_grant");
            }
            c.token_resources
                .push(form.get("resource").cloned().unwrap_or_default());
            st.refreshes.fetch_add(1, Ordering::SeqCst);
            mint(&mut c)
        }
        _ => invalid("unsupported_grant_type"),
    }
}

fn mint(c: &mut Cfg) -> Response {
    c.counter += 1;
    c.access = format!("fixture-access-{}", c.counter);
    c.refresh = format!("fixture-refresh-{}", c.counter);
    json_response(
        StatusCode::OK,
        &json!({
            "access_token": c.access,
            "token_type": "Bearer",
            "expires_in": c.expires_in,
            "refresh_token": c.refresh,
        }),
    )
}

impl FakeOAuth {
    pub async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    /// `tweak` may change the configuration before the first request (the origin is known).
    pub async fn start_with(tweak: impl FnOnce(&mut Cfg)) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mut cfg = Cfg {
            issuer: origin.clone(),
            resource: format!("{origin}/mcp"),
            authorization_servers: vec![origin.clone()],
            iss_param_supported: true,
            registration: true,
            s256: true,
            expires_in: 3600,
            resource_redirect_to: None,
            no_metadata: false,
            counter: 0,
            access: "fixture-access-0".into(),
            refresh: "fixture-refresh-0".into(),
            code: None,
            challenge: None,
            verifiers: Vec::new(),
            token_resources: Vec::new(),
            hold_refresh: false,
            hold_exchange: false,
        };
        tweak(&mut cfg);
        let state = Arc::new(State_ {
            cfg: Mutex::new(cfg),
            origin: origin.clone(),
            exchanges: AtomicUsize::new(0),
            refreshes: AtomicUsize::new(0),
            refresh_rejections: AtomicUsize::new(0),
            refresh_entered: AtomicUsize::new(0),
            registrations: AtomicUsize::new(0),
            callback_gets: AtomicUsize::new(0),
            authorized_mcp: AtomicUsize::new(0),
            rejected_mcp: AtomicUsize::new(0),
            refresh_release: Notify::new(),
            exchange_entered: AtomicUsize::new(0),
            exchange_release: Notify::new(),
        });
        let stop = CancellationToken::new();
        let mcp = Fake::new(&[&["read", "write"]]);
        let handler = mcp.clone();
        let service = StreamableHttpService::new(
            move || Ok(Handler(handler.clone())),
            Arc::new(LocalSessionManager::default()),
            StreamableHttpServerConfig::default().with_cancellation_token(stop.child_token()),
        );
        let gate = state.clone();
        let router = axum::Router::new()
            .nest_service("/mcp", service)
            .fallback(handle)
            .with_state(state.clone())
            .layer(axum::middleware::from_fn(
                move |request: Request, next: axum::middleware::Next| {
                    let gate = gate.clone();
                    async move {
                        if request.uri().path().starts_with("/mcp") {
                            let expected = format!("Bearer {}", gate.cfg.lock().unwrap().access);
                            let ok = request
                                .headers()
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                == Some(expected.as_str());
                            if !ok {
                                gate.rejected_mcp.fetch_add(1, Ordering::SeqCst);
                                return Response::builder()
                                    .status(StatusCode::UNAUTHORIZED)
                                    .header(
                                        "www-authenticate",
                                        format!(
                                            "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
                                            gate.origin
                                        ),
                                    )
                                    .body(Body::empty())
                                    .unwrap();
                            }
                            gate.authorized_mcp.fetch_add(1, Ordering::SeqCst);
                        }
                        next.run(request).await
                    }
                },
            ));
        let token = stop.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { token.cancelled().await })
                .await;
        });
        Self {
            mcp_url: format!("{origin}/mcp"),
            origin,
            state,
            mcp,
            stop,
        }
    }

    pub fn cfg(&self) -> std::sync::MutexGuard<'_, Cfg> {
        self.state.cfg.lock().unwrap()
    }

    /// Record the consent URL's challenge and hand out the one valid code.
    pub fn arm(&self, consent_url: &str) -> String {
        let url = url::Url::parse(consent_url).unwrap();
        let challenge = url
            .query_pairs()
            .find(|(k, _)| k == "code_challenge")
            .map(|(_, v)| v.into_owned())
            .expect("consent URL has a code_challenge");
        let mut c = self.cfg();
        let code = format!("fixture-code-{}", c.counter + 1000);
        c.code = Some(code.clone());
        c.challenge = Some(challenge);
        code
    }

    pub fn exchanges(&self) -> usize {
        self.state.exchanges.load(Ordering::SeqCst)
    }
    pub fn refreshes(&self) -> usize {
        self.state.refreshes.load(Ordering::SeqCst)
    }
    pub fn callback_gets(&self) -> usize {
        self.state.callback_gets.load(Ordering::SeqCst)
    }
}

impl Drop for FakeOAuth {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// The query parameter of a consent URL.
pub fn param(url: &str, name: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()?
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

/// The redirect a browser would be sent to after consent: the flow's redirect URI with the
/// code, its state, and (when given) the issuer.
pub fn redirect_back(consent_url: &str, code: &str, issuer: Option<&str>) -> String {
    let redirect = param(consent_url, "redirect_uri").unwrap();
    let state = param(consent_url, "state").unwrap();
    let mut out = url::Url::parse(&redirect).unwrap();
    {
        let mut q = out.query_pairs_mut();
        q.append_pair("code", code).append_pair("state", &state);
        if let Some(issuer) = issuer {
            q.append_pair("iss", issuer);
        }
    }
    out.to_string()
}

// ---- a wired-up environment shared by the OAuth suites ----

use std::path::PathBuf;

use turbo_rig_core::{
    ServerId,
    auth::{
        BackendUnavailable, CredentialVault, MemoryBackend, OAuthOptions, OAuthService,
        SecretBackend, SensitiveUrl,
    },
    mcp::CredentialSource,
};

use crate::mcp_support::{Rig, fast};

pub const SERVER: &str = "alpha";

pub fn entry(url: &str, extra: Value) -> Value {
    let mut v = json!({"transport": "http", "url": url, "auth": "oauth"});
    if let (Some(base), Some(more)) = (v.as_object_mut(), extra.as_object()) {
        base.extend(more.clone());
    }
    v
}

pub fn options() -> OAuthOptions {
    OAuthOptions {
        request_timeout: Duration::from_secs(5),
        lock_bound: Duration::from_secs(5),
        store_deadline: Duration::from_secs(5),
        ..OAuthOptions::default()
    }
}

pub fn id() -> ServerId {
    ServerId(SERVER.into())
}

/// A "process": its own service over a shared credential store and lock directory.
pub fn service(
    backend: Arc<dyn SecretBackend>,
    locks: PathBuf,
    options: OAuthOptions,
) -> OAuthService {
    let vault = Arc::new(CredentialVault::new(backend, options.store_deadline));
    OAuthService::new(vault, locks, options)
}

pub struct Env {
    pub fake: FakeOAuth,
    pub backend: MemoryBackend,
    pub locks: PathBuf,
    pub service: OAuthService,
    pub rig: Rig,
}

impl Env {
    pub async fn new() -> Self {
        Self::with(|_| {}, json!({}), options()).await
    }

    pub async fn with(tweak: impl FnOnce(&mut Cfg), extra: Value, options: OAuthOptions) -> Self {
        let fake = FakeOAuth::start_with(tweak).await;
        let backend = MemoryBackend::new();
        let tmp =
            std::env::temp_dir().join(format!("tr-oauth-{}", fake.origin.replace([':', '/'], "_")));
        let locks = tmp.join("locks");
        let service = service(Arc::new(backend.clone()), locks.clone(), options);
        let credentials: Arc<dyn CredentialSource> = Arc::new(service.clone());
        let rig = Rig::with_credentials(
            json!({SERVER: entry(&fake.mcp_url, extra)}),
            fast(),
            credentials,
        );
        service.configure(&rig.snapshot);
        Self {
            fake,
            backend,
            locks,
            service,
            rig,
        }
    }

    /// Begin, "approve" in the browser, and return the consent URL and the redirect to paste.
    pub async fn begin(&self) -> (turbo_rig_core::auth::PendingSignIn, String, String) {
        let pending = self
            .service
            .begin(&id(), CancellationToken::new())
            .await
            .expect("begin");
        let url = pending.authorization_url.expose().to_owned();
        let code = self.fake.arm(&url);
        let back = redirect_back(&url, &code, Some(&self.fake.origin));
        (pending, code, back)
    }

    pub async fn sign_in(&self) -> String {
        let (pending, code, back) = self.begin().await;
        self.service
            .complete(&pending.id, SensitiveUrl::new(&back))
            .await
            .expect("complete");
        code
    }
}

pub fn kind_of(error: &turbo_rig_core::AppError) -> turbo_rig_core::auth::OAuthErrorKind {
    match error {
        turbo_rig_core::AppError::OAuth(e) => e.kind(),
        other => panic!("not an OAuth error: {other:?}"),
    }
}

/// A credential store that always fails, like a locked-out or missing keyring.
pub struct BrokenBackend;
impl SecretBackend for BrokenBackend {
    fn get(&self, _: &str) -> Result<Option<secrecy::SecretString>, BackendUnavailable> {
        Err(BackendUnavailable)
    }
    fn set(&self, _: &str, _: &secrecy::SecretString) -> Result<(), BackendUnavailable> {
        Err(BackendUnavailable)
    }
    fn delete(&self, _: &str) -> Result<(), BackendUnavailable> {
        Err(BackendUnavailable)
    }
}

/// Wait, bounded, until `counter` is non-zero (a gated request has reached the fake).
pub async fn entered(counter: &AtomicUsize, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while counter.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{what} never started"
        );
        tokio::task::yield_now().await;
    }
}

/// The credential entries in `backend`, excluding sign-out generation markers.
pub fn credential_keys(backend: &MemoryBackend) -> Vec<String> {
    backend
        .keys()
        .into_iter()
        .filter(|k| !k.ends_with("-signed-out"))
        .collect()
}
