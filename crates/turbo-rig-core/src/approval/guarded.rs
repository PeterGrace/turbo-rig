use super::*;
use std::task::Poll;

/// Sole dispatch owner. There is no backend lookup or unguarded execution API.
/// Clones share one broker and registry, so a clone can register but never bypass it.
#[derive(Clone)]
pub struct GuardedExecutor {
    broker: ApprovalBroker,
}
impl GuardedExecutor {
    /// Use the same broker for registration, policy, and final dispatch.
    pub fn new(broker: ApprovalBroker) -> Self {
        Self { broker }
    }
    /// Register trusted metadata, an argument validator, and an owned backend closure.
    /// Replacing metadata/backend invalidates existing pending calls, even if names match.
    /// Source fingerprints must include endpoint/command/credential binding; schema fingerprints
    /// must include description. Backend code must honor cancellation and bound owned cleanup.
    /// # Errors
    /// Rejects malformed identities, registry exhaustion, and unavailable state.
    pub fn register<V, F>(
        &self,
        identity: ToolIdentity,
        validate: V,
        backend: F,
    ) -> Result<(), AppError>
    where
        V: Fn(&ToolProposal) -> Result<(), AppError> + Send + Sync + 'static,
        F: Fn(ToolProposal, CancellationToken) -> AppFuture<'static, ToolOutcome>
            + Send
            + Sync
            + 'static,
    {
        if !identity.valid() {
            return Err(AppError::InvalidProposal);
        }
        let mut state = self.broker.inner.lock()?;
        if state.registry.len() >= self.broker.inner.capacity
            && !state.registry.contains_key(&identity.key())
        {
            return Err(AppError::ApprovalUnavailable);
        }
        state.revision = state
            .revision
            .checked_add(1)
            .ok_or(AppError::ApprovalUnavailable)?;
        let revision = state.revision;
        // One stable source cannot simultaneously refer to two endpoints/connections.
        state.registry.retain(|key, old| {
            let changed_source = key.0 == identity.source_kind
                && key.1 == identity.source_id
                && old.identity.source_fingerprint != identity.source_fingerprint;
            if changed_source {
                old.invalidated.cancel();
            }
            !changed_source
        });
        if let Some(old) = state.registry.insert(
            identity.key(),
            Registration {
                identity,
                revision,
                validate: Box::new(validate),
                backend: Box::new(backend),
                invalidated: CancellationToken::new(),
            },
        ) {
            old.invalidated.cancel();
        }
        Ok(())
    }
    /// Remove a registered tool and wake pending approvals.
    /// # Errors
    /// Returns an error if policy state is unavailable.
    pub fn unregister(&self, identity: &ToolIdentity) -> Result<(), AppError> {
        let mut state = self.broker.inner.lock()?;
        if let Some(old) = state.registry.remove(&identity.key()) {
            old.invalidated.cancel();
        }
        Ok(())
    }
    /// Validate, approve, revalidate disk/trust and registration, then dispatch exactly once.
    /// Cancellation/timeout after dispatch is uncertain unless the backend confirms an outcome.
    pub fn execute(
        &self,
        proposal: ToolProposal,
        cancel: CancellationToken,
    ) -> AppFuture<'_, ToolOutcome> {
        Box::pin(async move {
            let permit = match self.broker.request_permit(proposal, cancel.clone()).await? {
                Some(p) => p,
                None => {
                    return Ok(if cancel.is_cancelled() {
                        ToolOutcome::Cancelled
                    } else {
                        ToolOutcome::Denied
                    });
                }
            };
            let backend_cancel = cancel.child_token();
            let mut future = None;
            let mut dispatched = false;
            let deadline = tokio::time::Instant::now()
                + match permit.proposal.identity.source_kind {
                    SourceKind::Builtin => permit.snapshot.settings.limits.shell,
                    SourceKind::Mcp => permit.snapshot.settings.limits.mcp_request,
                };
            let run = futures::future::poll_fn(|cx| {
                if !dispatched {
                    let state = match self.broker.inner.lock() {
                        Ok(s) => s,
                        Err(e) => return Poll::Ready(Err(e)),
                    };
                    if cancel.is_cancelled() {
                        return Poll::Ready(Ok(ToolOutcome::Cancelled));
                    }
                    if self.broker.inner.valid_permit(&state, &permit).is_err() {
                        return Poll::Ready(Ok(ToolOutcome::Denied));
                    }
                    if cancel.is_cancelled() {
                        return Poll::Ready(Ok(ToolOutcome::Cancelled));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return Poll::Ready(Ok(ToolOutcome::TimedOut));
                    }
                    // The last liveness check is the dispatch linearization point.
                    // No lock is held across subsequent backend waits or any human wait.
                    let registration = &state.registry[&permit.proposal.identity.key()];
                    let mut started = registration
                        .backend
                        .execute(permit.proposal.clone(), backend_cancel.clone());
                    dispatched = true;
                    let result = started.as_mut().poll(cx);
                    future = Some(started);
                    return result;
                }
                future
                    .as_mut()
                    .expect("backend future installed at dispatch")
                    .as_mut()
                    .poll(cx)
            });
            let result = tokio::select! { biased;
                _ = cancel.cancelled() => ToolOutcome::Uncertain,
                _ = permit.invalidated.cancelled() => ToolOutcome::Uncertain,
                _ = tokio::time::sleep_until(deadline) => ToolOutcome::Uncertain,
                result = run => result.unwrap_or(ToolOutcome::Error),
            };
            backend_cancel.cancel();
            // Tool outcomes stay in this return value; later runtime orchestration owns
            // sanitized result/control events. Raw backend errors never enter diagnostics.
            Ok(if result == ToolOutcome::Uncertain && !dispatched {
                if cancel.is_cancelled() {
                    ToolOutcome::Cancelled
                } else {
                    ToolOutcome::Denied
                }
            } else {
                result
            })
        })
    }
}
