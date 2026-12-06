//! The access token for one binding: cached, refreshed under a cross-process lock.

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures::future::BoxFuture;
use oauth2::TokenResponse;
use rmcp::transport::auth::{AuthError, AuthorizationManager, StoredCredentials};
use secrecy::{ExposeSecret, SecretString};
use tokio::{sync::Mutex, time::Instant};
use url::Url;

use super::credentials::{BoundStore, SdkStore};
use crate::mcp::{AccessTokens, McpError, McpErrorKind};

/// Refresh this long before expiry, as the SDK does, so a token does not lapse in flight.
const REFRESH_MARGIN: Duration = Duration::from_secs(30);

/// Why no token could be produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenFailure {
    /// Nothing usable is stored or the refresh token was rejected: sign in again.
    SignInRequired,
    /// A refresh was needed but could not be completed now (network, store, lock).
    Unavailable,
}

impl From<TokenFailure> for McpError {
    fn from(failure: TokenFailure) -> Self {
        match failure {
            TokenFailure::SignInRequired => {
                McpError::new(McpErrorKind::Authentication, "sign-in is required")
            }
            TokenFailure::Unavailable => McpError::new(
                McpErrorKind::Transport,
                "the saved sign-in could not be refreshed; try again",
            ),
        }
    }
}

enum Freshness {
    /// Usable for at least this long.
    Fresh(Duration),
    Stale,
    /// No access token at all.
    Absent,
}

fn freshness(stored: &StoredCredentials) -> Freshness {
    let Some(response) = stored.token_response.as_ref() else {
        return Freshness::Absent;
    };
    // Like the SDK, a token without expiry information is used as it is.
    let (Some(lifetime), Some(received)) = (response.expires_in(), stored.token_received_at) else {
        return Freshness::Fresh(Duration::from_secs(60));
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let remaining = lifetime
        .as_secs()
        .saturating_sub(now.saturating_sub(received));
    match Duration::from_secs(remaining).checked_sub(REFRESH_MARGIN) {
        Some(left) if !left.is_zero() => Freshness::Fresh(left),
        _ => Freshness::Stale,
    }
}

fn access(stored: &StoredCredentials) -> Option<SecretString> {
    stored
        .token_response
        .as_ref()
        .map(|r| SecretString::from(r.access_token().secret().clone()))
}

struct Cached {
    token: SecretString,
    until: Instant,
}

#[derive(Default)]
struct State {
    cache: Option<Cached>,
    manager: Option<AuthorizationManager>,
}

/// Produces access tokens for one credential binding.
pub(crate) struct TokenProvider {
    store: Arc<BoundStore>,
    resource: Url,
    state: Mutex<State>,
}

impl TokenProvider {
    pub(crate) fn new(store: Arc<BoundStore>, resource: Url) -> Arc<Self> {
        Arc::new(Self {
            store,
            resource,
            state: Mutex::default(),
        })
    }

    /// Drop the cached token (after a sign-out or a new sign-in).
    pub(crate) async fn forget(&self) {
        let mut state = self.state.lock().await;
        state.cache = None;
        state.manager = None;
    }

    /// The current access token, or `None` when the user has to sign in.
    pub(crate) async fn token(
        &self,
        rejected: Option<&SecretString>,
    ) -> Result<Option<SecretString>, TokenFailure> {
        let mut state = self.state.lock().await;
        if rejected.is_none()
            && let Some(cached) = &state.cache
            && cached.until > Instant::now()
        {
            return Ok(Some(cached.token.clone()));
        }
        state.cache = None;
        match self.read_usable(&mut state, rejected).await {
            Ok(Some(found)) => return Ok(Some(found)),
            Ok(None) => {}
            Err(failure) => return Err(failure),
        }
        let stored = self.store.read().await;
        if stored.as_ref().is_none_or(|s| s.token_response.is_none()) {
            return Ok(None);
        }
        // Stale: serialise with every other process using this credential, then look again.
        // Another process may already have refreshed (and rotated the refresh token).
        let _lock = self
            .store
            .lock()
            .await
            .map_err(|_| TokenFailure::Unavailable)?;
        if let Some(found) = self.read_usable(&mut state, rejected).await? {
            return Ok(Some(found));
        }
        self.refresh(&mut state).await
    }

    /// The stored token if it is fresh (and not the one just rejected), caching it.
    async fn read_usable(
        &self,
        state: &mut State,
        rejected: Option<&SecretString>,
    ) -> Result<Option<SecretString>, TokenFailure> {
        let Some(stored) = self.store.read().await else {
            return Ok(None);
        };
        let Freshness::Fresh(left) = freshness(&stored) else {
            return Ok(None);
        };
        let Some(token) = access(&stored) else {
            return Ok(None);
        };
        if rejected.is_some_and(|r| r.expose_secret() == token.expose_secret()) {
            return Ok(None);
        }
        state.cache = Some(Cached {
            token: token.clone(),
            until: Instant::now() + left,
        });
        Ok(Some(token))
    }

    async fn refresh(&self, state: &mut State) -> Result<Option<SecretString>, TokenFailure> {
        // Rebuilt from the store on every refresh, inside the cross-process lock: another process
        // may have rotated the refresh token since this one last looked.
        state.manager = None;
        // Pinned before the stored tokens are read: a sign-out from here on moves it, and the
        // refreshed tokens are then never saved.
        let generation = self.store.generation().await;
        {
            let mut manager = AuthorizationManager::new(self.resource.clone())
                .await
                .map_err(|_| TokenFailure::Unavailable)?;
            manager.set_credential_store(SdkStore::pinned(self.store.clone(), generation.clone()));
            match manager.initialize_from_store().await {
                Ok(true) => state.manager = Some(manager),
                // The stored tokens were for another issuer (the SDK cleared them) or are gone.
                Ok(false) => return Err(TokenFailure::SignInRequired),
                Err(_) => return Err(TokenFailure::Unavailable),
            }
        }
        let Some(manager) = state.manager.as_ref() else {
            return Err(TokenFailure::Unavailable);
        };
        match manager.refresh_token().await {
            Ok(_) if self.store.generation().await != generation => {
                // A sign-out overtook the refresh after its save: its copy is never read.
                state.manager = None;
                Err(TokenFailure::SignInRequired)
            }
            Ok(response) => {
                let token = SecretString::from(response.access_token().secret().clone());
                if let Some(stored) = self.store.read().await
                    && let Freshness::Fresh(left) = freshness(&stored)
                {
                    state.cache = Some(Cached {
                        token: token.clone(),
                        until: Instant::now() + left,
                    });
                }
                Ok(Some(token))
            }
            Err(AuthError::AuthorizationRequired | AuthError::TokenRefreshRejected(_)) => {
                // The refresh token is dead; keeping it would only repeat the failure.
                let _ = self.store.erase().await;
                state.manager = None;
                Err(TokenFailure::SignInRequired)
            }
            Err(_) if self.store.generation().await != generation => {
                // Signed out while refreshing: the new tokens were not saved and are not used.
                state.manager = None;
                Err(TokenFailure::SignInRequired)
            }
            Err(_) => Err(TokenFailure::Unavailable),
        }
    }
}

impl AccessTokens for TokenProvider {
    fn access_token(&self) -> BoxFuture<'_, Result<Option<SecretString>, McpError>> {
        Box::pin(async move {
            match self.token(None).await {
                Ok(token) => Ok(token),
                Err(TokenFailure::SignInRequired) => Ok(None),
                Err(failure) => Err(failure.into()),
            }
        })
    }

    fn refresh_rejected<'a>(
        &'a self,
        rejected: &'a SecretString,
    ) -> BoxFuture<'a, Result<Option<SecretString>, McpError>> {
        Box::pin(async move {
            match self.token(Some(rejected)).await {
                Ok(token) => Ok(token),
                Err(TokenFailure::SignInRequired) => Ok(None),
                Err(failure) => Err(failure.into()),
            }
        })
    }
}
