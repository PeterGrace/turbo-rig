use super::*;
use crate::{
    RuntimeEvent, Scope,
    config::{ApprovalMode, ConfigPaths, ConfigSnapshot, ConfigStore},
};
use tokio::time::Instant;

/// Shared controller-facing policy and pending decision service.
#[derive(Clone)]
pub struct ApprovalBroker {
    pub(super) inner: Arc<Inner>,
}
impl ApprovalBroker {
    /// Bind approval state to a project, original config store, and bounded control channel.
    /// The deadline bounds human waits and event backpressure. Call IDs are retained up to
    /// the configured session-window byte budget divided by 256; exhaustion fails closed.
    ///
    /// # Errors
    /// Rejects zero deadlines, mismatched projects, stale configuration, or invalid limits.
    pub fn new(
        paths: ConfigPaths,
        store: ConfigStore,
        snapshot: ConfigSnapshot,
        events: mpsc::Sender<RuntimeEvent>,
        deadline: Duration,
    ) -> Result<Self, AppError> {
        if store.approval_snapshot(&paths)? != snapshot {
            return Err(AppError::ConfigConflict);
        }
        snapshot.settings.limits.clone().validated()?;
        if deadline.is_zero()
            || snapshot.project_id != paths.project_id
            || !snapshot.revalidate(&paths)?
        {
            return Err(AppError::ConfigConflict);
        }
        events
            .try_send(RuntimeEvent::ApprovalMode {
                mode: snapshot.settings.approval_mode,
                dangerous: snapshot.settings.permissions.dangerous
                    || snapshot.settings.approval_mode == ApprovalMode::Dangerous,
            })
            .map_err(|_| AppError::ApprovalUnavailable)?;
        let capacity = (snapshot.settings.limits.session_window_bytes / 256).max(1);
        Ok(Self {
            inner: Arc::new(Inner {
                paths,
                store,
                state: Mutex::new(State {
                    snapshot,
                    registry: BTreeMap::new(),
                    pending: BTreeMap::new(),
                    used: BTreeSet::new(),
                    revision: 0,
                    evaluator: None,
                    task: String::new(),
                }),
                events,
                deadline,
                capacity,
            }),
        })
    }
    /// Current generation for proposals created by the controller.
    /// # Errors
    /// Returns an error if policy state is unavailable.
    pub fn generation(&self) -> Result<u64, AppError> {
        Ok(self.inner.lock()?.snapshot.generation)
    }
    /// The gate's current settings, which include any grant an approval saved since the
    /// runtime last reloaded.
    /// # Errors
    /// Returns an error if policy state is unavailable.
    pub fn snapshot(&self) -> Result<ConfigSnapshot, AppError> {
        Ok(self.inner.lock()?.snapshot.clone())
    }
    /// Install the Auto evaluator. Trusted controller API, never a model tool. Consulted
    /// only in Auto mode, after dangerous bypass and explicit grants.
    /// # Errors
    /// Returns an error if policy state is unavailable.
    pub fn install_evaluator(&self, evaluator: Arc<dyn RiskEvaluator>) -> Result<(), AppError> {
        self.inner.lock()?.evaluator = Some(evaluator);
        Ok(())
    }
    /// Record the current user task for the evaluator, bounded to a short excerpt.
    /// # Errors
    /// Returns an error if policy state is unavailable.
    pub fn set_task(&self, task: &str) -> Result<(), AppError> {
        let mut end = task.len().min(prompt::MAX_TASK_BYTES);
        while !task.is_char_boundary(end) {
            end -= 1;
        }
        self.inner.lock()?.task = task[..end].to_owned();
        Ok(())
    }
    /// Retrieve exact pending input for a transient approval inspector, not event history.
    /// # Errors
    /// Returns an error if policy state is unavailable.
    pub fn proposal(&self, id: &CallId) -> Result<Option<ToolProposal>, AppError> {
        Ok(self
            .inner
            .lock()?
            .pending
            .get(id)
            .map(|p| p.permit.proposal.clone()))
    }
    async fn emit(
        &self,
        event: RuntimeEvent,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> bool {
        tokio::select! { biased;
            _ = cancel.cancelled() => false,
            _ = tokio::time::sleep_until(deadline) => false,
            result = self.inner.events.send(event) => result.is_ok(),
        }
    }
    /// Request one current decision; a returned Allow is not an executable bearer token.
    /// Only GuardedExecutor can consume the private exact-proposal permit.
    pub fn request(
        &self,
        proposal: ToolProposal,
        cancel: CancellationToken,
    ) -> AppFuture<'_, Decision> {
        Box::pin(async move {
            Ok(if self.request_permit(proposal, cancel).await?.is_some() {
                Decision::Allow
            } else {
                Decision::Deny
            })
        })
    }
    pub(super) async fn request_permit(
        &self,
        proposal: ToolProposal,
        cancel: CancellationToken,
    ) -> Result<Option<Permit>, AppError> {
        let mut deadline = Instant::now() + self.inner.deadline;
        let safe_id = !proposal.id.0.is_empty()
            && proposal.id.0.len() <= 128
            && proposal
                .id
                .0
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b));
        let prepared = (|| {
            let mut state = self.inner.lock()?;
            let limits = &state.snapshot.settings.limits;
            let bounded = !proposal.id.0.is_empty()
                && proposal.id.0.len() <= 128
                && proposal
                    .id
                    .0
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
                && proposal.identity.valid()
                && serde_json::to_vec(&proposal.arguments)
                    .map(|s| s.len() <= limits.evaluator_input_bytes)
                    .unwrap_or(false)
                && proposal
                    .preview
                    .as_ref()
                    .is_none_or(|s| s.len() <= limits.evaluator_input_bytes);
            if cancel.is_cancelled()
                || !bounded
                || state.used.len() >= self.inner.capacity
                || state.pending.len() >= limits.control_events
                || state.used.contains(&proposal.id)
            {
                return Ok(None);
            }
            state.used.insert(proposal.id.clone());
            if self
                .inner
                .validate(&state, &proposal, None, state.snapshot.generation)
                .is_err()
            {
                return Ok(None);
            }
            let registration = &state.registry[&proposal.identity.key()];
            let permit = Permit {
                proposal: proposal.clone(),
                revision: registration.revision,
                snapshot: state.snapshot.clone(),
                generation_transition: None,
                invalidated: registration.invalidated.clone(),
            };
            let settings = &state.snapshot.settings;
            let dangerous =
                settings.permissions.dangerous || settings.approval_mode == ApprovalMode::Dangerous;
            let decision = if dangerous
                || settings
                    .permissions
                    .grants
                    .iter()
                    .any(|g| grants::matches(g, &proposal.identity))
            {
                Decision::Allow
            } else {
                Decision::Ask
            };
            let mode = settings.approval_mode;
            let auto = (decision == Decision::Ask && mode == ApprovalMode::Auto)
                .then(|| state.evaluator.clone())
                .flatten()
                .map(|e| (e, state.task.clone()));
            let receiver = if decision == Decision::Ask && auto.is_none() {
                let (tx, rx) = oneshot::channel();
                state.pending.insert(
                    proposal.id.clone(),
                    Pending {
                        deadline,
                        permit: permit.clone(),
                        cancel: cancel.clone(),
                        reply: tx,
                    },
                );
                Some(rx)
            } else {
                None
            };
            Ok(Some((permit, decision, mode, dangerous, receiver, auto)))
        })()?;
        let Some((permit, mut decision, mode, dangerous, mut receiver, auto)) = prepared else {
            if safe_id {
                self.emit(
                    RuntimeEvent::ApprovalAttemptRejected {
                        id: proposal.id,
                        record: DecisionRecord::new(
                            Decision::Deny,
                            "cancelled, invalid, stale, replayed, or capacity exhausted",
                        ),
                    },
                    &cancel,
                    deadline,
                )
                .await;
            }
            return Ok(None);
        };
        let _cleanup = PendingGuard {
            inner: self.inner.clone(),
            id: proposal.id.clone(),
        };
        if !self
            .emit(
                RuntimeEvent::ApprovalMode { mode, dangerous },
                &cancel,
                deadline,
            )
            .await
        {
            return Ok(None);
        }
        let mut record = DecisionRecord::new(
            decision,
            if decision == Decision::Allow {
                "current explicit permission"
            } else {
                "human approval required; no Auto evaluator configured"
            },
        );
        if let Some((evaluator, task)) = auto {
            let digest = auto::proposal_digest(&proposal);
            let verdict = tokio::select! { biased;
                _ = cancel.cancelled() => None,
                _ = permit.invalidated.cancelled() => None,
                v = evaluator.evaluate(&proposal, &task, cancel.clone()) => v.ok(),
            };
            // The evaluation had its own bound; the human wait and event sends start now.
            deadline = Instant::now() + self.inner.deadline;
            let current = !cancel.is_cancelled()
                && self
                    .inner
                    .lock()
                    .is_ok_and(|s| self.inner.valid_permit(&s, &permit).is_ok());
            let Some(verdict) = verdict.filter(|_| current) else {
                self.emit(
                    RuntimeEvent::ApprovalDecision {
                        id: proposal.id,
                        record: DecisionRecord::new(
                            Decision::Deny,
                            "cancelled or stale during Auto evaluation",
                        ),
                    },
                    &cancel,
                    deadline,
                )
                .await;
                return Ok(None);
            };
            // A verdict binds only to the exact proposal it judged.
            record = if verdict.proposal_digest == digest {
                verdict.record
            } else {
                DecisionRecord::new(Decision::Ask, "Auto verdict did not match the proposal")
            };
            decision = record.decision;
            if decision == Decision::Ask {
                let (tx, rx) = oneshot::channel();
                let queued = self.inner.lock().is_ok_and(|mut s| {
                    let room = s.pending.len() < s.snapshot.settings.limits.control_events;
                    if room {
                        s.pending.insert(
                            proposal.id.clone(),
                            Pending {
                                deadline,
                                permit: permit.clone(),
                                cancel: cancel.clone(),
                                reply: tx,
                            },
                        );
                    }
                    room
                });
                if queued {
                    receiver = Some(rx);
                } else {
                    decision = Decision::Deny;
                    record = DecisionRecord::new(Decision::Deny, "approval queue full");
                }
            }
        }
        if !self
            .emit(
                RuntimeEvent::ApprovalDecision {
                    id: proposal.id.clone(),
                    record,
                },
                &cancel,
                deadline,
            )
            .await
        {
            return Ok(None);
        }
        if decision == Decision::Deny {
            return Ok(None);
        }
        let result = if let Some(receiver) = receiver {
            if !self
                .emit(
                    RuntimeEvent::ApprovalRequested(proposal.id.clone()),
                    &cancel,
                    deadline,
                )
                .await
            {
                return Ok(None);
            }
            tokio::select! { biased;
                _ = cancel.cancelled() => None,
                _ = permit.invalidated.cancelled() => None,
                _ = tokio::time::sleep_until(deadline) => None,
                result = receiver => result.ok().flatten(),
            }
        } else {
            Some(permit)
        };
        // Event backpressure can outlive a resolution; never turn a stale result into an allow.
        let result = result.filter(|p| {
            !cancel.is_cancelled()
                && self
                    .inner
                    .lock()
                    .is_ok_and(|s| self.inner.valid_permit(&s, p).is_ok())
        });
        if decision == Decision::Ask {
            let d = if result.is_some() {
                Decision::Allow
            } else {
                Decision::Deny
            };
            if !self
                .emit(
                    RuntimeEvent::ApprovalDecision {
                        id: proposal.id,
                        record: DecisionRecord::new(d, "human decision or invalidated request"),
                    },
                    &cancel,
                    deadline,
                )
                .await
            {
                return Ok(None);
            }
        }
        Ok(result)
    }
    /// Save one settings file through this gate's own store, so the gate's generation stays
    /// the store's. The caller reloads afterwards: a project save suspends trust and every
    /// save changes the files this gate was built from. Refused while a call awaits approval.
    ///
    /// # Errors
    /// Stale generation, untrusted project, invalid patch or a failed write.
    pub fn save_settings(
        &self,
        scope: Scope,
        patch: crate::config::SettingsPatch,
        expected_generation: u64,
    ) -> Result<ConfigSnapshot, AppError> {
        let mut state = self.inner.lock()?;
        if !state.pending.is_empty() {
            return Err(AppError::ApprovalUnavailable);
        }
        let next = self.inner.store.save(scope, patch, expected_generation)?;
        state.snapshot = next.clone();
        Ok(next)
    }

    /// Remove one persistent grant, or the dangerous flag, from `scope`'s permission file.
    ///
    /// # Errors
    /// `NotFound` when nothing matched; otherwise as [`ApprovalBroker::save_settings`].
    pub fn revoke(
        &self,
        scope: Scope,
        target: &crate::RevokeTarget,
        expected_generation: u64,
    ) -> Result<ConfigSnapshot, AppError> {
        let mut state = self.inner.lock()?;
        if !state.pending.is_empty() {
            return Err(AppError::ApprovalUnavailable);
        }
        let mut permissions = self.inner.store.permissions(scope, expected_generation)?;
        match target {
            crate::RevokeTarget::Grant(grant) => {
                let before = permissions.grants.len();
                permissions.grants.retain(|g| g != grant);
                if permissions.grants.len() == before {
                    return Err(AppError::NotFound);
                }
            }
            crate::RevokeTarget::Dangerous => {
                if !permissions.dangerous {
                    return Err(AppError::NotFound);
                }
                permissions.dangerous = false;
            }
        }
        let next = self.inner.store.save(
            scope,
            crate::config::SettingsPatch {
                permissions: Some(permissions),
                ..Default::default()
            },
            expected_generation,
        )?;
        state.snapshot = next.clone();
        Ok(next)
    }

    /// Resolve only the immutable pending proposal. False dangerous confirmation does not
    /// mutate state. Project saves suspend trust and deny this call pending separate review.
    /// # Errors
    /// Rejects unknown, cancelled, stale, already-resolved calls, full control queues, and failed saves.
    pub fn resolve(
        &self,
        id: &CallId,
        action: ApprovalAction,
        confirmation: bool,
    ) -> Result<(), AppError> {
        let mut state = self.inner.lock()?;
        let pending = state.pending.get(id).ok_or(AppError::InvalidProposal)?;
        if Instant::now() >= pending.deadline
            || pending.cancel.is_cancelled()
            || pending.reply.is_closed()
            || self.inner.valid_permit(&state, &pending.permit).is_err()
        {
            state.pending.remove(id);
            return Err(AppError::InvalidProposal);
        }
        if matches!(action, ApprovalAction::AllowEverything(_)) && !confirmation {
            return Err(AppError::ConfirmationRequired);
        }
        let mut permit = pending.permit.clone();
        let persistent = matches!(
            action,
            ApprovalAction::AllowTool(_)
                | ApprovalAction::AllowSource(_)
                | ApprovalAction::AllowEverything(_)
        );
        let event_slot = if persistent {
            Some(
                self.inner
                    .events
                    .try_reserve()
                    .map_err(|_| AppError::ApprovalUnavailable)?,
            )
        } else {
            None
        };
        let scope = if persistent {
            Some(self.inner.persist(&mut state, id, &permit, action)?)
        } else {
            None
        };
        if scope == Some(Scope::Global) {
            permit.generation_transition =
                Some((permit.proposal.config_generation, state.snapshot.generation));
        }
        permit.snapshot = state.snapshot.clone();
        if let Some(slot) = event_slot {
            slot.send(RuntimeEvent::ApprovalMode {
                mode: state.snapshot.settings.approval_mode,
                dangerous: state.snapshot.settings.permissions.dangerous
                    || state.snapshot.settings.approval_mode == ApprovalMode::Dangerous,
            });
        }
        let allow = action != ApprovalAction::Deny && scope != Some(Scope::Project);
        let pending = state.pending.remove(id).ok_or(AppError::InvalidProposal)?;
        pending
            .reply
            .send(allow.then_some(permit))
            .map_err(|_| AppError::InvalidProposal)
    }
}
