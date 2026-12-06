//! Ephemeral, expiring, bounded storage of in-flight authorization state (PKCE verifier,
//! expected issuer). It lives in memory only and is never written anywhere.

use std::{collections::BTreeMap, time::Duration};

use rmcp::transport::auth::{AuthError, StateStore, StoredAuthorizationState};
use tokio::{sync::Mutex, time::Instant};

/// Most states kept at once; the oldest is dropped first.
const MAX_STATES: usize = 16;

pub(crate) struct ExpiringStateStore {
    ttl: Duration,
    states: Mutex<BTreeMap<String, (Instant, StoredAuthorizationState)>>,
}

impl ExpiringStateStore {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            states: Mutex::new(BTreeMap::new()),
        }
    }
}

#[async_trait::async_trait]
impl StateStore for ExpiringStateStore {
    async fn save(
        &self,
        csrf_token: &str,
        state: StoredAuthorizationState,
    ) -> Result<(), AuthError> {
        let mut states = self.states.lock().await;
        let now = Instant::now();
        states.retain(|_, (deadline, _)| *deadline > now);
        while states.len() >= MAX_STATES {
            let Some(oldest) = states
                .iter()
                .min_by_key(|(_, (deadline, _))| *deadline)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            states.remove(&oldest);
        }
        states.insert(csrf_token.to_owned(), (now + self.ttl, state));
        Ok(())
    }

    async fn load(&self, csrf_token: &str) -> Result<Option<StoredAuthorizationState>, AuthError> {
        let states = self.states.lock().await;
        Ok(states
            .get(csrf_token)
            .filter(|(deadline, _)| *deadline > Instant::now())
            .map(|(_, state)| state.clone()))
    }

    async fn delete(&self, csrf_token: &str) -> Result<(), AuthError> {
        self.states.lock().await.remove(csrf_token);
        Ok(())
    }
}
