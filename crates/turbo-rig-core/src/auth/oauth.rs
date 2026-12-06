//! The sign-in service: discovery, consent URL, pasted-callback completion, logout, and the
//! per-binding token providers the MCP manager reads.

use std::{
    collections::BTreeMap,
    hash::{BuildHasher, Hasher},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationMetadata, AuthorizationRequest,
    AuthorizationSession,
};
use secrecy::{ExposeSecret, SecretString};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{
    callback,
    credentials::{
        BoundStore, CredentialBinding, CredentialVault, KeyringBackend, SdkStore, StoreMode,
    },
    error::{OAuthError, OAuthErrorKind as K},
    sensitive::SensitiveUrl,
    state::ExpiringStateStore,
    tokens::TokenProvider,
};
use crate::{
    AppError, AppFuture, FlowId, ServerId,
    config::ConfigSnapshot,
    mcp::{
        AccessTokens, AuthMode, CredentialSource, Endpoint, EnvCredentials, OAuthSettings,
        ServerSpec,
    },
};

/// The redirect used when a server configures none. Nothing listens there: the browser shows a
/// connection error and the user pastes the address it was sent to.
pub const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1:47683/callback";

/// A pending sign-in's server settings changed under it.
const CONFIG_CHANGED: OAuthError = OAuthError::new(
    K::Cancelled,
    "the server's sign-in settings changed; start sign-in again",
);

/// Bounds and timings. Tests shorten them; the defaults suit interactive use.
#[derive(Clone, Debug)]
pub struct OAuthOptions {
    /// How long a consent URL stays usable.
    pub flow_ttl: Duration,
    /// Bound on each discovery, registration and token request.
    pub request_timeout: Duration,
    /// Bound on waiting for another process's refresh of the same credential.
    pub lock_bound: Duration,
    /// Bound on one OS credential-store call.
    pub store_deadline: Duration,
    /// Most sign-ins pending at once.
    pub max_flows: usize,
    /// Rejected pastes allowed per sign-in.
    pub max_attempts: u32,
}

impl Default for OAuthOptions {
    fn default() -> Self {
        Self {
            flow_ttl: Duration::from_secs(600),
            request_timeout: Duration::from_secs(30),
            lock_bound: Duration::from_secs(30),
            store_deadline: Duration::from_secs(10),
            max_flows: 8,
            max_attempts: 5,
        }
    }
}

/// What the sign-in dialog needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSignIn {
    /// Identifies this sign-in for [`OAuthService::complete`].
    pub id: FlowId,
    /// The consent URL to open or copy.
    pub authorization_url: SensitiveUrl,
    /// When the sign-in stops being accepted.
    pub expires_at: SystemTime,
    /// Where the browser will be sent, as scheme://host:port, so the user knows what to paste.
    pub redirect_origin_summary: String,
}

/// Auth-only notices. They travel on their own channel to the sign-in dialog and never enter
/// the general runtime event stream or any history.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuthEvent {
    /// A consent URL is ready for the dialog.
    SignInReady {
        /// Server being signed in.
        server: ServerId,
        /// The URL and its details.
        pending: PendingSignIn,
    },
    /// Credentials were stored; the server is reconnecting.
    SignedIn(ServerId),
    /// Credentials and the connection were cleared.
    SignedOut(ServerId),
    /// A step failed; the error is a fixed safe message.
    Failed {
        /// Server concerned.
        server: ServerId,
        /// What failed.
        error: OAuthError,
    },
    /// The OS credential store is unavailable: sign-ins last only until this program exits.
    SessionOnly,
    /// A server configured for OAuth and whether credentials are stored for it. Sent at start
    /// and after a configuration reload, so a UI need not wait for a failure to offer sign-in
    /// or sign-out.
    Capability {
        /// Server configured with `auth = "oauth"`.
        server: ServerId,
        /// Whether credentials are stored for it.
        signed_in: bool,
    },
}

struct OAuthServer {
    resource: Url,
    redirect: Url,
    settings: OAuthSettings,
    binding: CredentialBinding,
}

struct Flow {
    server: ServerId,
    /// The credentials the session saves into, for the binding the flow began under.
    store: Arc<BoundStore>,
    session: AuthorizationSession,
    redirect: Url,
    state: SecretString,
    expires: Instant,
    attempts: u32,
}

struct Inner {
    options: OAuthOptions,
    vault: Arc<CredentialVault>,
    lock_dir: PathBuf,
    servers: Mutex<BTreeMap<ServerId, Arc<OAuthServer>>>,
    flows: Mutex<BTreeMap<FlowId, Flow>>,
    providers: Mutex<BTreeMap<ServerId, (String, Arc<TokenProvider>)>>,
    /// Servers whose pending sign-in a configuration change dropped, not yet announced.
    cancelled: Mutex<Vec<ServerId>>,
    counter: std::sync::atomic::AtomicU64,
}

/// Generic MCP OAuth: sign in, stay signed in, sign out. Cloning shares state.
#[derive(Clone)]
pub struct OAuthService {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for OAuthService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OAuthService")
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn err(kind: K, message: &'static str) -> OAuthError {
    OAuthError::new(kind, message)
}

/// HTTPS, or HTTP to a loopback host (a local test or development server).
fn transport_ok(url: &Url) -> bool {
    match (url.scheme(), url.host()) {
        ("https", Some(_)) => true,
        ("http", Some(url::Host::Domain(d))) => d.eq_ignore_ascii_case("localhost"),
        ("http", Some(url::Host::Ipv4(ip))) => ip.is_loopback(),
        ("http", Some(url::Host::Ipv6(ip))) => ip.is_loopback(),
        _ => false,
    }
}

fn classify(error: &AuthError) -> OAuthError {
    match error {
        AuthError::AuthorizationServerMismatch { .. }
        | AuthError::AuthorizationServerMissingIssuer { .. } => err(
            K::IssuerMismatch,
            "the response came from a different issuer than this sign-in",
        ),
        AuthError::PkceUnsupported => err(
            K::Unsupported,
            "the authorization server does not support PKCE with S256",
        ),
        AuthError::RegistrationFailed(_) | AuthError::NoAuthorizationSupport => err(
            K::Registration,
            "the authorization server would not register this client; configure a client_id",
        ),
        AuthError::TokenExchangeFailed(_) | AuthError::InternalError(_) => {
            err(K::Exchange, "the authorization code could not be exchanged")
        }
        AuthError::CredentialStoreError(_) => {
            err(K::Store, "credentials could not be saved or read")
        }
        _ => err(K::Discovery, "OAuth discovery with the server failed"),
    }
}

fn check_metadata(metadata: &AuthorizationMetadata, resource: &Url) -> Result<(), OAuthError> {
    let loopback_resource = transport_ok(resource) && resource.scheme() == "http";
    let endpoint_ok = |raw: &str| {
        Url::parse(raw).is_ok_and(|u| {
            u.username().is_empty()
                && u.password().is_none()
                && (u.scheme() == "https" || (loopback_resource && transport_ok(&u)))
        })
    };
    let issuer_ok = metadata.issuer.as_deref().is_some_and(&endpoint_ok);
    let endpoints_ok = endpoint_ok(&metadata.authorization_endpoint)
        && endpoint_ok(&metadata.token_endpoint)
        && metadata
            .registration_endpoint
            .as_deref()
            .is_none_or(&endpoint_ok);
    if !issuer_ok || !endpoints_ok {
        return Err(err(
            K::Insecure,
            "the authorization server's addresses are not HTTPS or its issuer is missing",
        ));
    }
    // PKCE with S256 must be advertised; the SDK alone would tolerate its absence.
    if !metadata
        .code_challenge_methods_supported
        .as_ref()
        .is_some_and(|m| m.iter().any(|m| m == "S256"))
    {
        return Err(err(
            K::Unsupported,
            "the authorization server does not advertise PKCE with S256",
        ));
    }
    Ok(())
}

impl OAuthService {
    /// A service keeping credentials in `vault` and refresh locks under `lock_dir`.
    #[must_use]
    pub fn new(vault: Arc<CredentialVault>, lock_dir: PathBuf, options: OAuthOptions) -> Self {
        Self {
            inner: Arc::new(Inner {
                options,
                vault,
                lock_dir,
                servers: Mutex::new(BTreeMap::new()),
                flows: Mutex::new(BTreeMap::new()),
                providers: Mutex::new(BTreeMap::new()),
                cancelled: Mutex::new(Vec::new()),
                counter: std::sync::atomic::AtomicU64::new(1),
            }),
        }
    }

    /// The production service: the OS credential store (session-only in memory when it is
    /// unavailable, never a file), refresh locks under the global settings directory.
    #[must_use]
    pub fn with_os_store(global_dir: &Path) -> Self {
        let options = OAuthOptions::default();
        let vault = Arc::new(CredentialVault::new(
            Arc::new(KeyringBackend::new("turbo-rig")),
            options.store_deadline,
        ));
        Self::new(vault, global_dir.join("locks"), options)
    }

    /// Replace the known servers from a configuration snapshot: those with `auth = "oauth"`.
    /// Pending sign-ins whose binding (resource, client, redirect, scopes) changed or whose
    /// server went away are dropped; [`Self::take_cancelled_sign_ins`] names them.
    pub fn configure(&self, snapshot: &ConfigSnapshot) {
        let mut table = BTreeMap::new();
        for (id, entry) in &snapshot.settings.servers {
            let Ok(spec) = ServerSpec::parse(id, entry) else {
                continue;
            };
            let (AuthMode::OAuth, Endpoint::Http { url }) = (spec.auth, &spec.endpoint) else {
                continue;
            };
            let Ok(resource) = Url::parse(url) else {
                continue;
            };
            let redirect_text = spec
                .oauth
                .redirect_uri
                .clone()
                .unwrap_or_else(|| DEFAULT_REDIRECT_URI.to_owned());
            let Ok(redirect) = Url::parse(&redirect_text) else {
                continue;
            };
            let binding = CredentialBinding {
                server: id.0.clone(),
                resource: resource.as_str().to_owned(),
                client_id: spec.oauth.client_id.clone(),
                redirect_uri: redirect.as_str().to_owned(),
                scopes: spec.oauth.scopes.clone(),
            };
            table.insert(
                id.clone(),
                Arc::new(OAuthServer {
                    resource,
                    redirect,
                    settings: spec.oauth,
                    binding,
                }),
            );
        }
        let keys: BTreeMap<_, _> = table
            .iter()
            .map(|(id, s)| (id.clone(), s.binding.key()))
            .collect();
        let mut servers = lock(&self.inner.servers);
        *servers = table;
        lock(&self.inner.providers).retain(|id, (key, _)| keys.get(id) == Some(key));
        let mut dropped = Vec::new();
        lock(&self.inner.flows).retain(|_, flow| {
            let keep = keys.get(&flow.server).map(String::as_str) == Some(flow.store.key());
            if !keep {
                dropped.push(flow.server.clone());
            }
            keep
        });
        drop(servers);
        let mut cancelled = lock(&self.inner.cancelled);
        for server in dropped {
            if !cancelled.contains(&server) {
                cancelled.push(server);
            }
        }
    }

    /// Servers whose pending sign-in a configuration change cancelled since the last call, so
    /// the user can be told to start again.
    #[must_use]
    pub fn take_cancelled_sign_ins(&self) -> Vec<ServerId> {
        std::mem::take(&mut *lock(&self.inner.cancelled))
    }

    /// Whether `store` is still the credential binding configured for `server`.
    fn binding_current(&self, server: &ServerId, store: &BoundStore) -> bool {
        lock(&self.inner.servers)
            .get(server)
            .is_some_and(|s| s.binding.key() == store.key())
    }

    fn server(&self, id: &ServerId) -> Result<Arc<OAuthServer>, OAuthError> {
        lock(&self.inner.servers).get(id).cloned().ok_or(err(
            K::InvalidConfig,
            "that server is not configured for OAuth sign-in",
        ))
    }

    fn store_for(&self, server: &OAuthServer) -> Arc<BoundStore> {
        BoundStore::new(
            self.inner.vault.clone(),
            &server.binding,
            self.inner.lock_dir.clone(),
            self.inner.options.lock_bound,
        )
    }

    fn new_flow_id(&self) -> FlowId {
        let seed = self
            .inner
            .counter
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let random = std::hash::RandomState::new();
        let mut parts = [0u64; 2];
        for (i, part) in parts.iter_mut().enumerate() {
            let mut hasher = random.build_hasher();
            hasher.write_u64(seed.wrapping_add(i as u64));
            *part = hasher.finish();
        }
        FlowId(format!("{:016x}{:016x}", parts[0], parts[1]))
    }

    /// Where credentials live now: the OS store, or this process only.
    #[must_use]
    pub fn store_mode(&self) -> StoreMode {
        self.inner.vault.mode()
    }

    /// True once after the credential store first proved unavailable, for a visible notice.
    #[must_use]
    pub fn take_store_notice(&self) -> bool {
        self.inner.vault.take_fallback_notice()
    }

    /// Completes when the credential store first falls back to session-only, however that
    /// happens (sign-in, a background refresh). Pair with [`Self::take_store_notice`].
    pub async fn store_fallback(&self) {
        self.inner.vault.fallback_signal().await;
    }

    /// Every server currently configured for OAuth.
    #[must_use]
    pub fn oauth_servers(&self) -> Vec<ServerId> {
        lock(&self.inner.servers).keys().cloned().collect()
    }

    /// Whether credentials are stored for `server` (not whether they are still accepted).
    pub fn is_signed_in(&self, server: &ServerId) -> AppFuture<'_, bool> {
        let server = server.clone();
        Box::pin(async move {
            let config = self.server(&server).map_err(AppError::OAuth)?;
            Ok(self.store_for(&config).read().await.is_some())
        })
    }

    /// The server a pending sign-in belongs to.
    #[must_use]
    pub fn flow_server(&self, flow: &FlowId) -> Option<ServerId> {
        lock(&self.inner.flows).get(flow).map(|f| f.server.clone())
    }

    /// Drop a pending sign-in (the user closed the dialog).
    pub fn cancel_flow(&self, flow: &FlowId) {
        lock(&self.inner.flows).remove(flow);
    }

    /// Start a sign-in: discover the issuer, register or use the configured client, and build
    /// an S256 consent URL. Nothing is fetched from the redirect URI, ever.
    ///
    /// # Errors
    /// A fixed [`OAuthError`] when discovery, registration or the URL fails, or on cancel.
    pub fn begin(
        &self,
        server: &ServerId,
        cancel: CancellationToken,
    ) -> AppFuture<'_, PendingSignIn> {
        let server = server.clone();
        Box::pin(async move {
            let started = Instant::now();
            let result = tokio::select! { biased;
                () = cancel.cancelled() => Err(err(K::Cancelled, "sign-in was cancelled")),
                r = tokio::time::timeout(
                    self.inner.options.request_timeout.saturating_mul(3),
                    self.begin_inner(&server, started),
                ) => r.unwrap_or(Err(err(K::Timeout, "the authorization server did not answer in time"))),
            };
            result.map_err(AppError::OAuth)
        })
    }

    async fn begin_inner(
        &self,
        id: &ServerId,
        started: Instant,
    ) -> Result<PendingSignIn, OAuthError> {
        let server = self.server(id)?;
        if !transport_ok(&server.resource) || !transport_ok(&server.redirect) {
            return Err(err(
                K::Insecure,
                "the server or redirect address is not HTTPS",
            ));
        }
        let store = self.store_for(&server);
        let request_bound = self.inner.options.request_timeout;
        let mut manager = AuthorizationManager::new(server.resource.clone())
            .await
            .map_err(|e| classify(&e))?;
        manager.set_credential_store(SdkStore::new(store.clone()));
        manager.set_state_store(ExpiringStateStore::new(self.inner.options.flow_ttl));
        // `set_allow_missing_issuer` stays off: a missing issuer is refused, not tolerated.
        let resolution = tokio::time::timeout(request_bound, manager.resolve_metadata())
            .await
            .map_err(|_| {
                err(
                    K::Timeout,
                    "the authorization server did not answer in time",
                )
            })?
            .map_err(|e| classify(&e))?;
        if !resolution.source.is_discovered() {
            return Err(err(
                K::Discovery,
                "the server publishes no OAuth metadata; it cannot sign in",
            ));
        }
        check_metadata(&resolution.metadata, &server.resource)?;
        manager.set_metadata(resolution.metadata);

        let mut request =
            AuthorizationRequest::new(server.redirect.as_str()).with_client_name("turbo-rig");
        if let Some(client_id) = &server.settings.client_id {
            request = request.with_preregistered_client(client_id);
        }
        if !server.settings.scopes.is_empty() {
            request = request.with_scopes(server.settings.scopes.clone());
        }
        if server.redirect.scheme() == "https" {
            request = request.with_application_type("web");
        }
        let session =
            tokio::time::timeout(request_bound, AuthorizationSession::new(manager, request))
                .await
                .map_err(|_| {
                    err(
                        K::Timeout,
                        "the authorization server did not answer in time",
                    )
                })?
                .map_err(|(_, e)| classify(&e))?;

        let consent = Url::parse(session.get_authorization_url())
            .map_err(|_| err(K::Registration, "the consent URL could not be built"))?;
        let param = |name: &str| {
            let mut found = consent.query_pairs().filter(|(k, _)| k == name);
            match (found.next(), found.next()) {
                (Some((_, v)), None) => Some(v.into_owned()),
                _ => None,
            }
        };
        let state = param("state").filter(|s| !s.is_empty());
        let pkce_ok = param("code_challenge_method").as_deref() == Some("S256")
            && param("code_challenge").is_some()
            && param("response_type").as_deref() == Some("code")
            && param("redirect_uri").as_deref() == Some(server.redirect.as_str());
        let (Some(state), true) = (state, pkce_ok) else {
            return Err(err(
                K::Registration,
                "the consent URL is not a PKCE S256 request",
            ));
        };
        if consent.scheme() != "https" && !transport_ok(&consent) {
            return Err(err(K::Insecure, "the consent address is not HTTPS"));
        }

        let options = &self.inner.options;
        let flow_id = self.new_flow_id();
        // Same order as `configure`: servers, then flows. A reload during discovery wins.
        let servers = lock(&self.inner.servers);
        if servers
            .get(id)
            .is_none_or(|s| s.binding.key() != store.key())
        {
            return Err(CONFIG_CHANGED);
        }
        let mut flows = lock(&self.inner.flows);
        let now = Instant::now();
        flows.retain(|_, f| f.expires > now && &f.server != id);
        if flows.len() >= options.max_flows {
            return Err(err(K::TooManyFlows, "too many sign-ins are pending"));
        }
        let expires = started + options.flow_ttl;
        flows.insert(
            flow_id.clone(),
            Flow {
                server: id.clone(),
                store,
                session,
                redirect: server.redirect.clone(),
                state: SecretString::from(state),
                expires,
                attempts: 0,
            },
        );
        let origin = server.redirect.origin().ascii_serialization();
        Ok(PendingSignIn {
            id: flow_id,
            authorization_url: SensitiveUrl::new(consent.as_str()),
            expires_at: SystemTime::now() + options.flow_ttl,
            redirect_origin_summary: origin,
        })
    }

    /// Finish a sign-in with the redirect URL the user pasted. The URL is validated strictly
    /// first; only then is the code exchanged, once. It is never fetched.
    ///
    /// # Errors
    /// A fixed [`OAuthError`]; a rejected paste leaves the sign-in open for another try, a
    /// failed exchange or a denial ends it.
    pub fn complete(&self, flow: &FlowId, pasted_url: SensitiveUrl) -> AppFuture<'_, ()> {
        let flow_id = flow.clone();
        Box::pin(async move {
            self.complete_inner(&flow_id, pasted_url)
                .await
                .map_err(AppError::OAuth)
        })
    }

    async fn complete_inner(&self, id: &FlowId, pasted: SensitiveUrl) -> Result<(), OAuthError> {
        // Taken out of the table, so a replay or a second paste finds nothing.
        let mut flow = lock(&self.inner.flows).remove(id).ok_or(err(
            K::UnknownFlow,
            "that sign-in is not pending; start it again",
        ))?;
        if flow.expires <= Instant::now() {
            return Err(err(K::Expired, "that sign-in expired; start it again"));
        }
        // Fail closed: never exchange for a binding that is no longer configured.
        if !self.binding_current(&flow.server, &flow.store) {
            return Err(CONFIG_CHANGED);
        }
        let callback =
            match callback::validate(pasted.expose(), &flow.redirect, flow.state.expose_secret()) {
                Ok(callback) => callback,
                Err(error) => {
                    flow.attempts += 1;
                    // A denial ends the sign-in; so do too many bad pastes.
                    if error.kind() == K::Denied {
                        return Err(error);
                    }
                    if flow.attempts >= self.inner.options.max_attempts {
                        return Err(err(
                            K::TooManyAttempts,
                            "too many rejected pastes; start again",
                        ));
                    }
                    lock(&self.inner.flows).insert(id.clone(), flow);
                    return Err(error);
                }
            };
        let exchange = flow.session.handle_callback_with_issuer(
            callback.code.expose_secret(),
            flow.state.expose_secret(),
            callback.issuer.as_deref(),
        );
        let outcome = tokio::time::timeout(self.inner.options.request_timeout, exchange)
            .await
            .map_err(|_| err(K::Timeout, "the token request did not finish in time"))?;
        match outcome {
            Ok(_) if !self.binding_current(&flow.server, &flow.store) => {
                // Reconfigured during the exchange: the tokens went to the old binding, which
                // nothing will read; remove them rather than leave them stored.
                let _ = flow.store.erase().await;
                Err(CONFIG_CHANGED)
            }
            Ok(_) => {
                let server = flow.server.clone();
                if let Some(provider) = self.provider(&server) {
                    provider.forget().await;
                }
                Ok(())
            }
            Err(error) => {
                let mapped = classify(&error);
                // The SDK keeps the verifier when only the issuer was wrong, so the user can
                // paste the right URL; every other failure used the one-time code.
                if mapped.kind() == K::IssuerMismatch {
                    flow.attempts += 1;
                    if flow.attempts < self.inner.options.max_attempts {
                        lock(&self.inner.flows).insert(id.clone(), flow);
                    }
                }
                Err(mapped)
            }
        }
    }

    /// Sign out: start a new sign-out generation for the binding, clear the stored credentials
    /// and any pending sign-in. The caller disconnects the server (the runtime does both in the
    /// server's lane).
    ///
    /// A refresh pins the generation it began under and never saves once it has moved, and a
    /// copy saved under an older generation is never read. So no refresh that started before
    /// the sign-out can make the credential usable again, whether or not the refresh lock was
    /// free.
    ///
    /// # Errors
    /// The OS credential store could not be reached, so a persistent copy may remain (the
    /// in-memory copy is cleared regardless). Or another process held the refresh lock past
    /// `lock_bound`: the sign-out took effect, but that refresh may still leave an unusable
    /// copy in the store, which a second sign-out removes.
    pub fn logout(&self, server: &ServerId) -> AppFuture<'_, ()> {
        let id = server.clone();
        Box::pin(async move {
            let config = self.server(&id).map_err(AppError::OAuth)?;
            lock(&self.inner.flows).retain(|_, f| f.server != id);
            let store = self.store_for(&config);
            // Held until the end when it can be had: no refresh is then in flight anywhere.
            // Bounded: sign-out still runs without it, and says so.
            let held = store.lock().await;
            if let Some(provider) = self.provider(&id) {
                provider.forget().await;
            }
            store.sign_out().await.map_err(AppError::OAuth)?;
            match held {
                Ok(_guard) => Ok(()),
                Err(error) => Err(AppError::OAuth(err(
                    error.kind(),
                    "signed out, but another turbo-rig process was refreshing this sign-in; \
                     its leftover copy cannot be used: sign out again to remove it",
                ))),
            }
        })
    }

    fn provider(&self, server: &ServerId) -> Option<Arc<TokenProvider>> {
        let config = self.server(server).ok()?;
        let key = config.binding.key();
        let mut providers = lock(&self.inner.providers);
        if let Some((existing, provider)) = providers.get(server)
            && *existing == key
        {
            return Some(provider.clone());
        }
        let provider = TokenProvider::new(self.store_for(&config), config.resource.clone());
        providers.insert(server.clone(), (key, provider.clone()));
        Some(provider)
    }
}

impl CredentialSource for OAuthService {
    fn oauth(&self, server: &ServerId) -> Option<Arc<dyn AccessTokens>> {
        Some(self.provider(server)? as Arc<dyn AccessTokens>)
    }

    fn bearer(&self, server: &ServerId, reference: Option<&str>) -> Option<SecretString> {
        EnvCredentials.bearer(server, reference)
    }
}
