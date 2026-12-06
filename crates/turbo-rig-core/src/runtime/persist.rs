//! The actor's view of session persistence: which session is active, its save counter, and
//! the blocking store calls, run off the actor task.

use super::history::Record;
use crate::{
    AppError, ModelSelection, ProjectId, SessionId, TurnId, TurnOutcome,
    sessions::{
        SessionClaim, SessionError, SessionSnapshot, SessionStore, SessionSummary, TurnMarker,
        TurnState, VisibleEvent, events_from_records, new_session_id,
    },
};

/// Outcome of a save, for the actor to report.
pub(super) enum Saved {
    Ok,
    /// Saved, but not confirmed durable.
    Uncertain,
    /// Another writer owns the session; no further saves are attempted for it.
    Conflict,
    Failed,
}

pub(super) struct Persist {
    store: SessionStore,
    project: ProjectId,
    pub id: SessionId,
    sequence: u64,
    claim: Option<SessionClaim>,
    events: Vec<VisibleEvent>,
    turns: Vec<TurnMarker>,
    /// Another writer took over this session; saving stopped.
    stopped: bool,
    /// A failure was already reported and nothing has saved since.
    pub warned: bool,
}

/// A session loaded for resume, with its claim.
pub(super) struct Loaded {
    pub snapshot: SessionSnapshot,
    pub claim: SessionClaim,
}

impl Persist {
    pub(super) fn new(store: SessionStore, project: ProjectId) -> Self {
        Self {
            store,
            project,
            id: new_session_id(),
            sequence: 0,
            claim: None,
            events: Vec::new(),
            turns: Vec::new(),
            stopped: false,
            warned: false,
        }
    }

    pub(super) fn store(&self) -> SessionStore {
        self.store.clone()
    }

    pub(super) fn project(&self) -> &ProjectId {
        &self.project
    }

    /// Begin a new, empty session. The old claim is released.
    pub(super) fn reset(&mut self) {
        self.id = new_session_id();
        self.sequence = 0;
        self.claim = None;
        self.events.clear();
        self.turns.clear();
        self.stopped = false;
        self.warned = false;
    }

    /// Adopt a loaded session as the active one.
    pub(super) fn adopt(&mut self, loaded: Loaded, history: &[Record]) {
        let SessionSnapshot {
            session,
            sequence,
            turns,
            ..
        } = loaded.snapshot;
        self.id = session;
        self.sequence = sequence;
        self.claim = Some(loaded.claim);
        self.events = events_from_records(history);
        self.turns = turns;
        self.stopped = false;
        self.warned = false;
    }

    pub(super) fn events(&self) -> &[VisibleEvent] {
        &self.events
    }

    /// Record a finished turn in the transcript and markers (saved by the next `save`).
    pub(super) fn commit(&mut self, records: &[Record], turn: TurnId, outcome: TurnOutcome) {
        self.events.extend(events_from_records(records));
        self.turns.push(TurnMarker {
            turn,
            state: match outcome {
                TurnOutcome::Completed => TurnState::Completed,
                TurnOutcome::UnsupportedContent => TurnState::UnsupportedContent,
                _ => TurnState::Interrupted,
            },
        });
    }

    /// Save the session. `in_flight` adds a turn that has started but not finished: its user
    /// message and an `Interrupted` marker, which a restart then finds.
    pub(super) async fn save(
        &mut self,
        history: &[Record],
        model: Option<&ModelSelection>,
        in_flight: Option<(TurnId, &str)>,
    ) -> Saved {
        if self.stopped {
            return Saved::Failed;
        }
        let mut history = history.to_vec();
        let mut events = self.events.clone();
        let mut turns = self.turns.clone();
        if let Some((turn, text)) = in_flight {
            history.push(Record::User(text.to_owned()));
            events.push(VisibleEvent::User {
                text: text.to_owned(),
            });
            turns.push(TurnMarker {
                turn,
                state: TurnState::Interrupted,
            });
        }
        let snapshot = SessionSnapshot {
            project: self.project.clone(),
            session: self.id.clone(),
            sequence: self.sequence + 1,
            model: model.cloned(),
            history,
            events,
            turns,
        };
        let store = self.store.clone();
        let claim = self.claim.take();
        let done = tokio::task::spawn_blocking(move || {
            let claim = match claim {
                Some(claim) => Ok(claim),
                None => store.claim(&snapshot.project, &snapshot.session),
            };
            match claim {
                Ok(claim) => (store.save(&snapshot), Some(claim)),
                Err(e) => (Err(e), None),
            }
        })
        .await;
        let Ok((result, claim)) = done else {
            return Saved::Failed;
        };
        self.claim = claim;
        match result {
            Ok(()) => {
                self.sequence += 1;
                self.warned = false;
                Saved::Ok
            }
            Err(AppError::Session(SessionError::SaveUncertain)) => {
                self.sequence += 1;
                Saved::Uncertain
            }
            Err(AppError::Session(SessionError::Conflict | SessionError::Locked)) => {
                self.stopped = true;
                Saved::Conflict
            }
            Err(_) => Saved::Failed,
        }
    }

    pub(super) async fn list(&self) -> Vec<SessionSummary> {
        let (store, project) = (self.store.clone(), self.project.clone());
        tokio::task::spawn_blocking(move || store.list(&project).unwrap_or_default())
            .await
            .unwrap_or_default()
    }
}

/// Claim and load a session off the actor task.
pub(super) async fn load(
    store: SessionStore,
    project: ProjectId,
    session: SessionId,
) -> Result<Loaded, SessionError> {
    load_with(store, project, session, || {}).await
}

/// `between` runs after the existence check and before the claim; tests use it to force the
/// interleaving where another process saves in that gap.
async fn load_with(
    store: SessionStore,
    project: ProjectId,
    session: SessionId,
    between: impl FnOnce() + Send + 'static,
) -> Result<Loaded, SessionError> {
    let done = tokio::task::spawn_blocking(move || {
        // The first read only keeps a mistyped id from leaving a lock file behind. The
        // authoritative read is the one under the claim, so a save that landed in the gap is
        // never resumed over.
        store.load(&project, &session)?;
        between();
        let claim = store.claim(&project, &session)?;
        let snapshot = store.load(&project, &session)?;
        Ok(Loaded { snapshot, claim })
    })
    .await;
    match done {
        Ok(Ok(loaded)) => Ok(loaded),
        Ok(Err(AppError::Session(e))) => Err(e),
        _ => Err(SessionError::Io("load session")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::SessionSnapshot;

    fn snap(
        project: &ProjectId,
        session: &SessionId,
        sequence: u64,
        text: &str,
    ) -> SessionSnapshot {
        SessionSnapshot {
            project: project.clone(),
            session: session.clone(),
            sequence,
            model: None,
            history: vec![Record::User(text.into())],
            events: Vec::new(),
            turns: Vec::new(),
        }
    }

    /// Another process saves (and releases) between the existence check and the claim:
    /// resume must restore that newer snapshot, not the one it first saw.
    #[tokio::test]
    async fn a_save_between_the_check_and_the_claim_is_not_resumed_over() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("state"));
        let (project, session) = (ProjectId("p1".into()), SessionId("s1".into()));
        store.save(&snap(&project, &session, 1, "old")).unwrap();
        let writer = store.clone();
        let (p, s) = (project.clone(), session.clone());
        let loaded = load_with(store, project.clone(), session.clone(), move || {
            writer.save(&snap(&p, &s, 2, "newer")).unwrap();
        })
        .await
        .unwrap();
        assert_eq!(loaded.snapshot.sequence, 2);
        assert!(matches!(&loaded.snapshot.history[0], Record::User(t) if t == "newer"));
    }
}
