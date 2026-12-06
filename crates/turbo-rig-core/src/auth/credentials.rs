//! Credential persistence: the OS credential store, a visible session-only fallback, and the
//! per-binding adapter the OAuth SDK reads and writes.
//!
//! There is deliberately no file backend: when the OS store is missing or locked, credentials
//! live in memory for this process only, and that is reported, never silent.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use rmcp::transport::auth::{AuthError, CredentialStore, StoredCredentials};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    error::{OAuthError, OAuthErrorKind},
    lock::{self, RefreshLock},
};

/// Any failure of the OS store: absent, locked, denied, or misbehaving. Detail is dropped on
/// purpose; it could carry account names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackendUnavailable;

/// A synchronous secret store keyed by an opaque string. Calls may block (the OS store can
/// prompt), so [`CredentialVault`] runs them off the runtime thread under a deadline.
pub trait SecretBackend: Send + Sync + 'static {
    /// The stored secret, or `None` when nothing is stored under `key`.
    ///
    /// # Errors
    /// The store cannot be reached.
    fn get(&self, key: &str) -> Result<Option<SecretString>, BackendUnavailable>;
    /// Store or replace the secret.
    ///
    /// # Errors
    /// The store cannot be reached.
    fn set(&self, key: &str, value: &SecretString) -> Result<(), BackendUnavailable>;
    /// Remove the secret; absent is success.
    ///
    /// # Errors
    /// The store cannot be reached.
    fn delete(&self, key: &str) -> Result<(), BackendUnavailable>;
}

/// The operating system's credential store, through the `keyring` crate.
pub struct KeyringBackend {
    service: String,
    builder: Option<Box<keyring::CredentialBuilder>>,
}

impl KeyringBackend {
    /// The platform's persistent store, or one that always reports itself unavailable when the
    /// platform has none (the crate's in-memory mock is never used as a store).
    #[must_use]
    pub fn new(service: &str) -> Self {
        let builder = keyring::default::default_credential_builder();
        let persistent = !matches!(
            builder.persistence(),
            keyring::credential::CredentialPersistence::EntryOnly
        );
        Self {
            service: service.to_owned(),
            builder: persistent.then_some(builder),
        }
    }

    /// Build entries with an explicit credential builder (tests supply their own).
    #[must_use]
    pub fn with_builder(service: &str, builder: Box<keyring::CredentialBuilder>) -> Self {
        Self {
            service: service.to_owned(),
            builder: Some(builder),
        }
    }

    fn entry(&self, key: &str) -> Result<keyring::Entry, BackendUnavailable> {
        let builder = self.builder.as_ref().ok_or(BackendUnavailable)?;
        builder
            .build(None, &self.service, key)
            .map(keyring::Entry::new_with_credential)
            .map_err(|_| BackendUnavailable)
    }
}

impl SecretBackend for KeyringBackend {
    fn get(&self, key: &str) -> Result<Option<SecretString>, BackendUnavailable> {
        match self.entry(key)?.get_password() {
            Ok(text) => Ok(Some(SecretString::from(text))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(BackendUnavailable),
        }
    }
    fn set(&self, key: &str, value: &SecretString) -> Result<(), BackendUnavailable> {
        self.entry(key)?
            .set_password(value.expose_secret())
            .map_err(|_| BackendUnavailable)
    }
    fn delete(&self, key: &str) -> Result<(), BackendUnavailable> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(BackendUnavailable),
        }
    }
}

/// A process-local store, shared between clones. Stands in for the OS store in tests; the
/// vault's own session map is what production falls back to.
#[derive(Clone, Default)]
pub struct MemoryBackend {
    entries: Arc<Mutex<BTreeMap<String, SecretString>>>,
}

impl MemoryBackend {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The keys currently stored (never the values).
    #[must_use]
    pub fn keys(&self) -> Vec<String> {
        self.entries
            .lock()
            .map(|e| e.keys().cloned().collect())
            .unwrap_or_default()
    }
}

impl SecretBackend for MemoryBackend {
    fn get(&self, key: &str) -> Result<Option<SecretString>, BackendUnavailable> {
        Ok(self
            .entries
            .lock()
            .map_err(|_| BackendUnavailable)?
            .get(key)
            .cloned())
    }
    fn set(&self, key: &str, value: &SecretString) -> Result<(), BackendUnavailable> {
        self.entries
            .lock()
            .map_err(|_| BackendUnavailable)?
            .insert(key.to_owned(), value.clone());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<(), BackendUnavailable> {
        self.entries
            .lock()
            .map_err(|_| BackendUnavailable)?
            .remove(key);
        Ok(())
    }
}

/// Where credentials currently live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreMode {
    /// The OS credential store answered.
    OsStore,
    /// The OS store was unavailable; credentials are kept in this process only and are lost on
    /// exit. Shown to the user, never silent.
    SessionOnly,
}

/// Credentials in the OS store when it works, in memory for this process when it does not.
pub struct CredentialVault {
    backend: Arc<dyn SecretBackend>,
    session: Mutex<BTreeMap<String, SecretString>>,
    fell_back: AtomicBool,
    announced: AtomicBool,
    /// Woken the first time the vault falls back, wherever that happens.
    fallback: tokio::sync::Notify,
    deadline: Duration,
    /// Serializes backend mutations, so a timed-out write that is still running finishes before
    /// a later delete runs, and a delete can never be overtaken by an earlier write.
    ops: Arc<Mutex<()>>,
    /// Per-key mutation epoch. A queued mutation whose epoch was superseded does nothing.
    epochs: Arc<Mutex<BTreeMap<String, u64>>>,
}

impl CredentialVault {
    /// A vault over `backend`. Each backend call is abandoned after `deadline`.
    #[must_use]
    pub fn new(backend: Arc<dyn SecretBackend>, deadline: Duration) -> Self {
        Self {
            backend,
            session: Mutex::new(BTreeMap::new()),
            fell_back: AtomicBool::new(false),
            announced: AtomicBool::new(false),
            fallback: tokio::sync::Notify::new(),
            deadline,
            ops: Arc::new(Mutex::new(())),
            epochs: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Where credentials live now.
    #[must_use]
    pub fn mode(&self) -> StoreMode {
        if self.fell_back.load(Ordering::SeqCst) {
            StoreMode::SessionOnly
        } else {
            StoreMode::OsStore
        }
    }

    fn flag_fallback(&self) {
        if !self.fell_back.swap(true, Ordering::SeqCst) {
            self.fallback.notify_one();
        }
    }

    /// Completes once the vault has fallen back to session-only (immediately if it already
    /// has and the notice was not yet taken).
    pub(crate) async fn fallback_signal(&self) {
        self.fallback.notified().await;
    }

    /// True once, the first time the vault is read after it fell back, so the notice is shown
    /// exactly when it first matters.
    pub(crate) fn take_fallback_notice(&self) -> bool {
        self.fell_back.load(Ordering::SeqCst) && !self.announced.swap(true, Ordering::SeqCst)
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn SecretBackend) -> Result<T, BackendUnavailable> + Send + 'static,
    ) -> Result<T, BackendUnavailable> {
        let backend = self.backend.clone();
        let job = tokio::task::spawn_blocking(move || work(backend.as_ref()));
        match tokio::time::timeout(self.deadline, job).await {
            Ok(Ok(result)) => result,
            _ => Err(BackendUnavailable),
        }
    }

    fn session(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, SecretString>> {
        self.session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn bump(&self, key: &str) -> u64 {
        let mut epochs = self
            .epochs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let epoch = epochs.entry(key.to_owned()).or_insert(0);
        *epoch += 1;
        *epoch
    }

    /// Run a backend mutation for `key` at `epoch`: serialized with other mutations, and skipped
    /// when a later mutation of the key was started meanwhile (so a late, timed-out operation
    /// cannot commit over a newer one).
    async fn mutate(
        &self,
        key: &str,
        epoch: u64,
        work: impl FnOnce(&dyn SecretBackend) -> Result<(), BackendUnavailable> + Send + 'static,
    ) -> Result<(), BackendUnavailable> {
        let (ops, epochs, owned) = (self.ops.clone(), self.epochs.clone(), key.to_owned());
        self.run(move |b| {
            let _turn = ops
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = epochs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&owned)
                .copied();
            if current == Some(epoch) {
                work(b)
            } else {
                Ok(())
            }
        })
        .await
    }

    pub(crate) async fn load(&self, key: &str) -> Option<SecretString> {
        // A session entry exists only because a newer save could not reach the OS store, so it
        // is newer than whatever the store still holds and wins.
        if let Some(newer) = self.session().get(key).cloned() {
            return Some(newer);
        }
        let owned = key.to_owned();
        match self.run(move |b| b.get(&owned)).await {
            Ok(found) => found,
            Err(BackendUnavailable) => {
                self.flag_fallback();
                None
            }
        }
    }

    /// Store `value`. `Err` means only this process's session copy holds it.
    pub(crate) async fn save(
        &self,
        key: &str,
        value: SecretString,
    ) -> Result<(), BackendUnavailable> {
        let epoch = self.bump(key);
        let (owned, stored) = (key.to_owned(), value.clone());
        match self
            .mutate(key, epoch, move |b| b.set(&owned, &stored))
            .await
        {
            Ok(()) => {
                self.session().remove(key);
                Ok(())
            }
            Err(BackendUnavailable) => {
                self.flag_fallback();
                // The write may still land late if it already started; the session copy
                // outranks it on load, and a queued write that has not started is cancelled.
                self.bump(key);
                self.session().insert(key.to_owned(), value);
                Err(BackendUnavailable)
            }
        }
    }

    /// Remove the credential everywhere. Fails when the OS store could not be reached in time,
    /// so the caller can say the persistent copy may remain. The delete stays queued behind any
    /// write still in flight, and no write started later is undone by it.
    pub(crate) async fn clear(&self, key: &str) -> Result<(), BackendUnavailable> {
        self.session().remove(key);
        let epoch = self.bump(key);
        let owned = key.to_owned();
        let result = self.mutate(key, epoch, move |b| b.delete(&owned)).await;
        if result.is_err() {
            self.flag_fallback();
        }
        result
    }
}

/// Everything that decides which credential a connection may use. Two bindings that differ in
/// any field never share tokens.
///
/// The issuer is not part of the key (it is only known after discovery); it is stored with the
/// tokens and checked against the discovered issuer before they are used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialBinding {
    /// Configured server name.
    pub server: String,
    /// The MCP resource URL the tokens are for.
    pub resource: String,
    /// Configured OAuth client ID, if any (otherwise registered dynamically).
    pub client_id: Option<String>,
    /// Redirect URI used to obtain the tokens.
    pub redirect_uri: String,
    /// Requested scopes, order-insensitive.
    pub scopes: Vec<String>,
}

impl CredentialBinding {
    /// An opaque, fixed-length key for this binding.
    #[must_use]
    pub fn key(&self) -> String {
        let mut scopes = self.scopes.clone();
        scopes.sort();
        scopes.dedup();
        let mut hash = Sha256::new();
        hash.update(b"turbo-rig oauth binding v1");
        let mut field = |part: &str| {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        };
        field(&self.server);
        field(&self.resource);
        field(self.client_id.as_deref().unwrap_or(""));
        field(if self.client_id.is_some() {
            "client"
        } else {
            "dynamic"
        });
        field(&self.redirect_uri);
        for scope in &scopes {
            field(scope);
        }
        format!("oauth-v1-{:x}", hash.finalize())
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u8,
    /// The binding key the tokens belong to; a blob found under another key is not used.
    binding: String,
    /// The binding's sign-out generation when the tokens were saved. A blob from an earlier
    /// generation was saved by a refresh that a sign-out overtook, and is not used.
    #[serde(default)]
    generation: String,
    credentials: StoredCredentials,
}

/// A fresh sign-out generation: only has to differ from every earlier one.
fn new_generation() -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let random = std::hash::RandomState::new();
    let mut parts = [0u64; 2];
    for (i, part) in parts.iter_mut().enumerate() {
        let mut hasher = random.build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u32(std::process::id());
        hasher.write_usize(i);
        *part = hasher.finish();
    }
    format!("{:016x}{:016x}", parts[0], parts[1])
}

/// The credentials of one binding, as the SDK and the token provider use them.
pub(crate) struct BoundStore {
    vault: Arc<CredentialVault>,
    key: String,
    lock_dir: PathBuf,
    lock_bound: Duration,
}

impl BoundStore {
    pub(crate) fn new(
        vault: Arc<CredentialVault>,
        binding: &CredentialBinding,
        lock_dir: PathBuf,
        lock_bound: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            vault,
            key: binding.key(),
            lock_dir,
            lock_bound,
        })
    }

    /// The binding key this store reads and writes.
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    fn generation_key(&self) -> String {
        format!("{}-signed-out", self.key)
    }

    /// The binding's current sign-out generation; empty when it was never signed out.
    pub(crate) async fn generation(&self) -> String {
        self.vault
            .load(&self.generation_key())
            .await
            .map(|g| g.expose_secret().to_owned())
            .unwrap_or_default()
    }

    /// The latest stored credentials. A blob that is unreadable, labelled for another binding,
    /// or saved before the latest sign-out counts as absent.
    pub(crate) async fn read(&self) -> Option<StoredCredentials> {
        let raw = self.vault.load(&self.key).await?;
        let envelope: Envelope = serde_json::from_str(raw.expose_secret()).ok()?;
        if envelope.version != 1 || envelope.binding != self.key {
            return None;
        }
        (envelope.generation == self.generation().await).then_some(envelope.credentials)
    }

    /// Save `credentials` at the current generation. With `pinned` (a refresh), refuse when a
    /// sign-out has moved the generation since the refresh began.
    pub(crate) async fn write(
        &self,
        credentials: StoredCredentials,
        pinned: Option<&str>,
    ) -> Result<(), OAuthError> {
        let generation = self.generation().await;
        if pinned.is_some_and(|p| p != generation) {
            return Err(OAuthError::new(
                OAuthErrorKind::Store,
                "the sign-in was removed while it was being refreshed",
            ));
        }
        let text = serde_json::to_string(&Envelope {
            version: 1,
            binding: self.key.clone(),
            generation,
            credentials,
        })
        .map_err(|_| OAuthError::new(OAuthErrorKind::Store, "credentials could not be encoded"))?;
        // A failed OS write is kept in the session and announced; the save itself stands.
        let _ = self.vault.save(&self.key, SecretString::from(text)).await;
        Ok(())
    }

    /// Sign out: start a new generation durably, so any copy a refresh saves later is never
    /// used, then remove the credentials.
    ///
    /// # Errors
    /// The OS store could not record the new generation or remove the credentials.
    pub(crate) async fn sign_out(&self) -> Result<(), OAuthError> {
        let recorded = self
            .vault
            .save(&self.generation_key(), SecretString::from(new_generation()))
            .await;
        let erased = self.erase().await;
        recorded.map_err(|_| {
            OAuthError::new(
                OAuthErrorKind::Store,
                "the OS credential store could not be reached; stored sign-in may remain",
            )
        })?;
        erased
    }

    pub(crate) async fn erase(&self) -> Result<(), OAuthError> {
        self.vault.clear(&self.key).await.map_err(|_| {
            OAuthError::new(
                OAuthErrorKind::Store,
                "the OS credential store could not be reached; stored sign-in may remain",
            )
        })
    }

    /// The cross-process refresh lock for this credential identity.
    pub(crate) async fn lock(&self) -> Result<RefreshLock, OAuthError> {
        lock::acquire(&self.lock_dir, &self.key, self.lock_bound).await
    }
}

/// The SDK's view of a [`BoundStore`].
///
/// The SDK's own refresh guard is not used: [`super::tokens::TokenProvider`] holds the
/// cross-process lock itself, rereads under it and only then lets the SDK refresh, so a second
/// process finds the first one's rotated tokens instead of refreshing again.
///
/// A refresh pins the sign-out generation it started under; its save is refused once a
/// sign-out has moved it.
pub(crate) struct SdkStore {
    store: Arc<BoundStore>,
    pinned: Option<String>,
}

impl SdkStore {
    /// For a sign-in: saves at the current generation.
    pub(crate) fn new(store: Arc<BoundStore>) -> Self {
        Self {
            store,
            pinned: None,
        }
    }

    /// For a refresh that began at `generation`.
    pub(crate) fn pinned(store: Arc<BoundStore>, generation: String) -> Self {
        Self {
            store,
            pinned: Some(generation),
        }
    }
}

fn store_error() -> AuthError {
    AuthError::CredentialStoreError("credential store unavailable".into())
}

#[async_trait::async_trait]
impl CredentialStore for SdkStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        Ok(self.store.read().await)
    }
    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        self.store
            .write(credentials, self.pinned.as_deref())
            .await
            .map_err(|_| store_error())
    }
    async fn clear(&self) -> Result<(), AuthError> {
        self.store.erase().await.map_err(|_| store_error())
    }
}
