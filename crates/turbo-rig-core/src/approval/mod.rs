//! One approval gate for all registered built-in and MCP tools.
//!
//! Registration and resolution are trusted controller APIs, never model tools.
mod auto;
mod broker;
mod grants;
mod guarded;
mod policy;
mod prompt;

pub use crate::config::ApprovalMode;
pub use auto::{AutoConfig, AutoEvaluator, AutoVerdict, RiskEvaluator, proposal_digest};
pub use broker::ApprovalBroker;
pub use guarded::GuardedExecutor;
pub use policy::{
    ApprovalAction, AutoProvenance, Decision, DecisionRecord, SourceKind, ToolIdentity,
    ToolOutcome, ToolProposal,
};
pub use prompt::{AutoPrompt, PromptSource};
pub(crate) use prompt::{redact_arguments, redact_text};

use crate::{
    AppError, AppFuture, CallId,
    config::{ConfigPaths, ConfigSnapshot, ConfigStore},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

type Key = (SourceKind, String, String);
type Validator = dyn Fn(&ToolProposal) -> Result<(), AppError> + Send + Sync;
trait ToolBackend: Send + Sync {
    fn execute(
        &self,
        proposal: ToolProposal,
        cancel: CancellationToken,
    ) -> AppFuture<'static, ToolOutcome>;
}
impl<F> ToolBackend for F
where
    F: Fn(ToolProposal, CancellationToken) -> AppFuture<'static, ToolOutcome> + Send + Sync,
{
    fn execute(
        &self,
        proposal: ToolProposal,
        cancel: CancellationToken,
    ) -> AppFuture<'static, ToolOutcome> {
        self(proposal, cancel)
    }
}
struct Registration {
    identity: ToolIdentity,
    revision: u64,
    validate: Box<Validator>,
    backend: Box<dyn ToolBackend>,
    invalidated: CancellationToken,
}
#[derive(Clone)]
struct Permit {
    proposal: ToolProposal,
    revision: u64,
    snapshot: ConfigSnapshot,
    // Only this call's successful global persistence can advance its authorization generation.
    generation_transition: Option<(u64, u64)>,
    invalidated: CancellationToken,
}
struct Pending {
    deadline: tokio::time::Instant,
    permit: Permit,
    cancel: CancellationToken,
    reply: oneshot::Sender<Option<Permit>>,
}
struct State {
    snapshot: ConfigSnapshot,
    registry: BTreeMap<Key, Registration>,
    pending: BTreeMap<CallId, Pending>,
    // Never evict IDs: exceeding the session budget fails closed rather than enabling replay.
    used: BTreeSet<CallId>,
    revision: u64,
    evaluator: Option<Arc<dyn RiskEvaluator>>,
    // Latest user submission, a bounded excerpt of context for the Auto evaluator.
    task: String,
}
struct Inner {
    paths: ConfigPaths,
    store: ConfigStore,
    state: Mutex<State>,
    events: mpsc::Sender<crate::RuntimeEvent>,
    deadline: Duration,
    capacity: usize,
}
impl Inner {
    fn lock(&self) -> Result<MutexGuard<'_, State>, AppError> {
        self.state.lock().map_err(|_| AppError::ApprovalUnavailable)
    }
    fn validate(
        &self,
        state: &State,
        p: &ToolProposal,
        revision: Option<u64>,
        generation: u64,
    ) -> Result<(), AppError> {
        if p.config_generation != generation
            || state.snapshot.project_id != self.paths.project_id
            || !state.snapshot.revalidate(&self.paths)?
        {
            return Err(AppError::ConfigConflict);
        }
        if !p.cwd.is_absolute()
            || p.cwd
                .canonicalize()
                .map_err(|_| AppError::InvalidProposal)?
                != p.cwd
            || !p.cwd.is_dir()
        {
            return Err(AppError::InvalidProposal);
        }
        let registered = state
            .registry
            .get(&p.identity.key())
            .ok_or(AppError::InvalidProposal)?;
        if registered.identity != p.identity
            || revision.is_some_and(|r| r != registered.revision)
            || registered.invalidated.is_cancelled()
        {
            return Err(AppError::InvalidProposal);
        }
        (registered.validate)(p)
    }
    fn valid_permit(&self, state: &State, permit: &Permit) -> Result<(), AppError> {
        if state.snapshot.generation != permit.snapshot.generation
            || state.snapshot.digest != permit.snapshot.digest
            || permit.invalidated.is_cancelled()
        {
            return Err(AppError::ConfigConflict);
        }
        let expected = match permit.generation_transition {
            None => state.snapshot.generation,
            Some((from, to))
                if from == permit.proposal.config_generation
                    && from.checked_add(1) == Some(to)
                    && to == state.snapshot.generation =>
            {
                from
            }
            Some(_) => return Err(AppError::ConfigConflict),
        };
        self.validate(state, &permit.proposal, Some(permit.revision), expected)
    }
}

struct PendingGuard {
    inner: Arc<Inner>,
    id: CallId,
}
impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.inner.state.lock() {
            state.pending.remove(&self.id);
        }
    }
}
