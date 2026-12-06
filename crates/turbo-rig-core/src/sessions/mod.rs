//! Private, versioned session persistence and safe resume.
//!
//! A session is saved after every turn as one owner-only file in the global state
//! directory, keyed by the canonical project identity. Resume restores conversation context
//! and the visible transcript only: never approvals, in-flight tool calls, credentials or
//! pending sign-ins. See `docs/reference/sessions.md`.

mod schema;
mod store;

pub use schema::{
    SCHEMA_VERSION, SessionSnapshot, SessionSummary, TurnMarker, TurnState, VisibleEvent,
    events_from_records,
};
pub(crate) use schema::{max_call_number, repair};
pub use store::{FaultHook, SaveStage, SessionClaim, SessionStore, resolve_path};

use crate::SessionId;

/// Why a session operation failed. Every message is fixed text: no path, content or OS detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SessionError {
    /// No such saved session.
    #[error("no such saved session")]
    NotFound,
    /// The file is damaged, incomplete, edited, or structurally invalid.
    #[error("saved session is corrupt or incomplete")]
    Corrupt,
    /// The file uses a format version this build cannot read.
    #[error("saved session uses an unsupported format version")]
    UnsupportedVersion,
    /// The file belongs to another project.
    #[error("saved session belongs to a different project")]
    ProjectMismatch,
    /// Session storage is not private to this user.
    #[error("session storage is not private to this user; fix its permissions or ownership")]
    Insecure,
    /// Another process has the session open.
    #[error("session is open in another process")]
    Locked,
    /// Another writer saved a newer version of the session.
    #[error("session was changed by another writer")]
    Conflict,
    /// The session exceeds the storage size limit.
    #[error("session exceeds the size limit")]
    TooLarge,
    /// A session or project identifier is not acceptable.
    #[error("invalid session or project identifier")]
    InvalidId,
    /// A storage operation failed.
    #[error("session storage operation failed: {0}")]
    Io(&'static str),
    /// The new copy replaced the old one but its durability could not be confirmed.
    #[error("session was saved but its durability could not be confirmed")]
    SaveUncertain,
}

/// Why a resume was refused; the current session is left as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResumeFailure {
    /// No such saved session.
    NotFound,
    /// Another process has it open.
    Locked,
    /// The saved file is damaged or fails validation.
    Corrupt,
    /// The format version is not supported.
    UnsupportedVersion,
    /// The session belongs to another project.
    ProjectMismatch,
    /// Storage permissions are not private.
    Insecure,
    /// The file exceeds the size limit.
    TooLarge,
    /// The history no longer fits the session window; it is never truncated silently.
    ExceedsWindow,
    /// Settings could not be reloaded or storage failed.
    Unavailable,
}

impl ResumeFailure {
    /// Fixed explanation for the user.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            Self::NotFound => "no such saved session",
            Self::Locked => "that session is open in another process",
            Self::Corrupt => "the saved session is damaged and was not trusted",
            Self::UnsupportedVersion => "the saved session was written by an incompatible version",
            Self::ProjectMismatch => "the saved session belongs to a different project",
            Self::Insecure => "session storage is not private to this user",
            Self::TooLarge => "the saved session is too large to load",
            Self::ExceedsWindow => "the saved history no longer fits the session window",
            Self::Unavailable => "settings or storage were unavailable",
        }
    }
}

impl From<SessionError> for ResumeFailure {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::NotFound | SessionError::InvalidId => Self::NotFound,
            SessionError::Corrupt => Self::Corrupt,
            SessionError::UnsupportedVersion => Self::UnsupportedVersion,
            SessionError::ProjectMismatch => Self::ProjectMismatch,
            SessionError::Insecure => Self::Insecure,
            SessionError::Locked | SessionError::Conflict => Self::Locked,
            SessionError::TooLarge => Self::TooLarge,
            SessionError::Io(_) | SessionError::SaveUncertain => Self::Unavailable,
        }
    }
}

/// A fresh, unpredictable-enough session identity (uniqueness, not secrecy, is the goal).
#[must_use]
pub fn new_session_id() -> SessionId {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let random = std::hash::RandomState::new();
    let mut parts = [0u64; 2];
    for (i, part) in parts.iter_mut().enumerate() {
        let mut hasher = random.build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u32(std::process::id());
        hasher.write_u64(n);
        hasher.write_usize(i);
        *part = hasher.finish();
    }
    SessionId(format!("{:016x}{:016x}", parts[0], parts[1]))
}
