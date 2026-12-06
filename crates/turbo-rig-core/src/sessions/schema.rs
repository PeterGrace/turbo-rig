//! Schema v1: what a saved session holds, its encoding, and the checks applied on load.
//!
//! The file is a one-line JSON header (version, identity, summary, payload length and
//! SHA-256) followed by the JSON payload. The digest detects damage and partial writes; it
//! is not authentication, so a same-user attacker who can rewrite the file can also rewrite
//! the digest. What protects resume from such a file is structural validation plus the fact
//! that nothing in it can start work: see [`repair`] and `docs/reference/sessions.md`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::SessionError;
use crate::{
    CallId, ModelSelection, ProjectId, SessionId, ToolStatus, TurnId,
    approval::{redact_arguments, redact_text},
    runtime::Record,
};

/// The only format version this build reads or writes.
pub const SCHEMA_VERSION: u32 = 1;
const MAGIC: &str = "turbo-rig-session";
/// Header lines longer than this are not headers.
pub(super) const HEADER_MAX: usize = 16 * 1024;
const TITLE_CHARS: usize = 80;

/// Result of a turn, as recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnState {
    /// The turn finished normally.
    Completed,
    /// The turn was cancelled, failed, ran out of room, or was cut off before it finished.
    Interrupted,
    /// The model produced content history cannot represent. The session cannot continue;
    /// resume restores that, so only an explicit new session takes further submissions.
    UnsupportedContent,
}

/// One turn's marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnMarker {
    /// The turn.
    pub turn: TurnId,
    /// How it ended.
    pub state: TurnState,
}

/// A transcript item as the user saw it, without tool arguments or approval payloads.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum VisibleEvent {
    /// What the user sent.
    User {
        /// Message text.
        text: String,
    },
    /// A complete assistant reply.
    Assistant {
        /// Reply text.
        text: String,
    },
    /// A finished tool call.
    Tool {
        /// Runtime call identity.
        call: CallId,
        /// Tool name.
        name: String,
        /// Terminal status; `Uncertain` for a call that was interrupted.
        status: ToolStatus,
        /// Sanitized output that was given to the model.
        content: String,
    },
}

impl std::fmt::Debug for VisibleEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::User { .. } => "VisibleEvent::User([redacted])",
            Self::Assistant { .. } => "VisibleEvent::Assistant([redacted])",
            Self::Tool { .. } => "VisibleEvent::Tool([redacted])",
        })
    }
}

/// Everything saved for one session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSnapshot {
    /// Canonical project identity.
    pub project: ProjectId,
    /// Session identity.
    pub session: SessionId,
    /// Save counter, starting at 1. A save must exceed what is on disk.
    pub sequence: u64,
    /// Model in use when saved.
    pub model: Option<ModelSelection>,
    /// Normalized provider-independent history.
    pub history: Vec<Record>,
    /// The transcript.
    pub events: Vec<VisibleEvent>,
    /// One marker per turn.
    pub turns: Vec<TurnMarker>,
}

/// What listing shows, read from the header alone.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionSummary {
    /// Session identity.
    pub session: SessionId,
    /// Save counter of the stored copy.
    pub sequence: u64,
    /// Seconds since the Unix epoch when it was saved.
    pub updated: u64,
    /// First line of the first message, bounded; may be empty.
    pub title: String,
    /// Number of turns.
    pub turns: u32,
}

impl std::fmt::Debug for SessionSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionSummary")
            .field("session", &self.session)
            .field("sequence", &self.sequence)
            .field("updated", &self.updated)
            .field("turns", &self.turns)
            .finish_non_exhaustive()
    }
}

/// Transcript items for records: what a frontend replays after a resume.
#[must_use]
pub fn events_from_records(records: &[Record]) -> Vec<VisibleEvent> {
    records
        .iter()
        .filter_map(|record| match record {
            Record::User(text) => Some(VisibleEvent::User { text: text.clone() }),
            Record::Assistant(text) => Some(VisibleEvent::Assistant { text: text.clone() }),
            Record::ToolResult {
                call,
                name,
                status,
                content,
                ..
            } => Some(VisibleEvent::Tool {
                call: call.clone(),
                name: name.clone(),
                status: *status,
                content: content.clone(),
            }),
            Record::ToolCall { .. } => None,
        })
        .collect()
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum StoredRecord {
    User {
        text: String,
    },
    Assistant {
        text: String,
    },
    ToolCall {
        call: CallId,
        model_id: String,
        name: String,
        arguments: serde_json::Value,
    },
    ToolResult {
        call: CallId,
        model_id: String,
        name: String,
        status: ToolStatus,
        content: String,
    },
}

impl From<&Record> for StoredRecord {
    fn from(record: &Record) -> Self {
        match record {
            Record::User(text) => Self::User {
                text: redact_text(text),
            },
            Record::Assistant(text) => Self::Assistant {
                text: redact_text(text),
            },
            Record::ToolCall {
                call,
                model_id,
                name,
                arguments,
            } => Self::ToolCall {
                call: call.clone(),
                model_id: model_id.clone(),
                name: name.clone(),
                arguments: redact_arguments(arguments),
            },
            Record::ToolResult {
                call,
                model_id,
                name,
                status,
                content,
            } => Self::ToolResult {
                call: call.clone(),
                model_id: model_id.clone(),
                name: name.clone(),
                status: *status,
                content: redact_text(content),
            },
        }
    }
}

impl From<StoredRecord> for Record {
    fn from(stored: StoredRecord) -> Self {
        match stored {
            StoredRecord::User { text } => Self::User(text),
            StoredRecord::Assistant { text } => Self::Assistant(text),
            StoredRecord::ToolCall {
                call,
                model_id,
                name,
                arguments,
            } => Self::ToolCall {
                call,
                model_id,
                name,
                arguments,
            },
            StoredRecord::ToolResult {
                call,
                model_id,
                name,
                status,
                content,
            } => Self::ToolResult {
                call,
                model_id,
                name,
                status,
                content,
            },
        }
    }
}

/// Redact a visible event the same way records are redacted.
fn redact_event(event: &VisibleEvent) -> VisibleEvent {
    match event {
        VisibleEvent::User { text } => VisibleEvent::User {
            text: redact_text(text),
        },
        VisibleEvent::Assistant { text } => VisibleEvent::Assistant {
            text: redact_text(text),
        },
        VisibleEvent::Tool {
            call,
            name,
            status,
            content,
        } => VisibleEvent::Tool {
            call: call.clone(),
            name: name.clone(),
            status: *status,
            content: redact_text(content),
        },
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    project: ProjectId,
    session: SessionId,
    sequence: u64,
    model: Option<ModelSelection>,
    history: Vec<StoredRecord>,
    events: Vec<VisibleEvent>,
    turns: Vec<TurnMarker>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Header {
    magic: String,
    pub version: u32,
    pub project: ProjectId,
    pub session: SessionId,
    pub sequence: u64,
    pub updated: u64,
    title: String,
    turns: u32,
    pub payload_len: u64,
    payload_sha256: String,
}

impl Header {
    pub(super) fn summary(&self) -> SessionSummary {
        SessionSummary {
            session: self.session.clone(),
            sequence: self.sequence,
            updated: self.updated,
            title: self.title.clone(),
            turns: self.turns,
        }
    }
}

/// A session or project identifier safe to use as a file name or header field.
pub(super) fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(super) fn valid_project_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 4096 && !id.contains('\0')
}

fn title_of(events: &[VisibleEvent]) -> String {
    let first = events.iter().find_map(|e| match e {
        VisibleEvent::User { text } => Some(text.as_str()),
        _ => None,
    });
    first
        .and_then(|t| t.lines().find(|l| !l.trim().is_empty()))
        .unwrap_or("")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(TITLE_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Encode a snapshot, redacting secret-shaped text first. Returns the header line (with its
/// newline) and the payload.
pub(super) fn encode(snapshot: &SessionSnapshot) -> Result<(Vec<u8>, Vec<u8>), SessionError> {
    let events: Vec<VisibleEvent> = snapshot.events.iter().map(redact_event).collect();
    let payload = Payload {
        project: snapshot.project.clone(),
        session: snapshot.session.clone(),
        sequence: snapshot.sequence,
        model: snapshot.model.clone(),
        history: snapshot.history.iter().map(StoredRecord::from).collect(),
        events,
        turns: snapshot.turns.clone(),
    };
    let body = serde_json::to_vec(&payload).map_err(|_| SessionError::Io("encode session"))?;
    let header = Header {
        magic: MAGIC.to_owned(),
        version: SCHEMA_VERSION,
        project: snapshot.project.clone(),
        session: snapshot.session.clone(),
        sequence: snapshot.sequence,
        updated: now(),
        title: title_of(&payload.events),
        turns: u32::try_from(snapshot.turns.len()).unwrap_or(u32::MAX),
        payload_len: body.len() as u64,
        payload_sha256: hex(&Sha256::digest(&body)),
    };
    let mut line = serde_json::to_vec(&header).map_err(|_| SessionError::Io("encode session"))?;
    line.push(b'\n');
    if line.len() > HEADER_MAX {
        return Err(SessionError::InvalidId);
    }
    Ok((line, body))
}

/// Parse a header line. An unknown version is reported before anything else is judged, so a
/// newer format is never mistaken for damage.
pub(super) fn parse_header(line: &[u8]) -> Result<Header, SessionError> {
    let value: serde_json::Value =
        serde_json::from_slice(line).map_err(|_| SessionError::Corrupt)?;
    let object = value.as_object().ok_or(SessionError::Corrupt)?;
    if object.get("magic").and_then(|m| m.as_str()) != Some(MAGIC) {
        return Err(SessionError::Corrupt);
    }
    match object.get("version").and_then(serde_json::Value::as_u64) {
        Some(v) if v == u64::from(SCHEMA_VERSION) => {}
        Some(_) => return Err(SessionError::UnsupportedVersion),
        None => return Err(SessionError::Corrupt),
    }
    let header: Header = serde_json::from_value(value).map_err(|_| SessionError::Corrupt)?;
    if !valid_session_id(&header.session.0)
        || !valid_project_id(&header.project.0)
        || header.sequence == 0
    {
        return Err(SessionError::Corrupt);
    }
    Ok(header)
}

/// Verify and decode a payload against its header.
pub(super) fn decode(header: &Header, body: &[u8]) -> Result<SessionSnapshot, SessionError> {
    if body.len() as u64 != header.payload_len
        || hex(&Sha256::digest(body)) != header.payload_sha256
    {
        return Err(SessionError::Corrupt);
    }
    let payload: Payload = serde_json::from_slice(body).map_err(|_| SessionError::Corrupt)?;
    if payload.project != header.project
        || payload.session != header.session
        || payload.sequence != header.sequence
    {
        return Err(SessionError::Corrupt);
    }
    let history: Vec<Record> = payload.history.into_iter().map(Record::from).collect();
    validate_history(&history)?;
    Ok(SessionSnapshot {
        project: payload.project,
        session: payload.session,
        sequence: payload.sequence,
        model: payload.model,
        history,
        events: payload.events,
        turns: payload.turns,
    })
}

/// Every result must answer an earlier call of the same identity, once; call identities are
/// unique. Unanswered calls are allowed (a crash leaves them) and are settled by [`repair`].
fn validate_history(history: &[Record]) -> Result<(), SessionError> {
    let mut open: Vec<(&CallId, &str, &str)> = Vec::new();
    let mut seen: BTreeSet<&CallId> = BTreeSet::new();
    for record in history {
        match record {
            Record::ToolCall {
                call,
                model_id,
                name,
                ..
            } => {
                if !seen.insert(call) {
                    return Err(SessionError::Corrupt);
                }
                open.push((call, model_id, name));
            }
            Record::ToolResult {
                call,
                model_id,
                name,
                ..
            } => {
                let at = open
                    .iter()
                    .position(|(c, m, n)| *c == call && *m == model_id && *n == name)
                    .ok_or(SessionError::Corrupt)?;
                open.remove(at);
            }
            _ => {}
        }
    }
    Ok(())
}

const UNCERTAIN_NOTE: &str = "[uncertain: this call was interrupted before its result was \
recorded. It may or may not have run and was not run again. Check the current state before \
repeating it.]";
const INTERRUPTED_NOTE: &str = "[The previous turn was interrupted before it finished. Any tool \
it was running may or may not have completed; nothing was run again on resume. Check the \
current state before repeating an action.]";

/// What [`repair`] changed.
#[derive(Debug)]
pub(crate) struct Repaired {
    pub history: Vec<Record>,
    /// Calls that had no result and were recorded as `Uncertain`.
    pub uncertain: usize,
    /// The history ended with an unanswered user message and an interruption note was added.
    pub interrupted: bool,
}

impl Repaired {
    pub(crate) fn changed(&self) -> bool {
        self.uncertain > 0 || self.interrupted
    }
}

/// Make loaded history safe to continue: a call with no result becomes an `Uncertain`
/// result (never re-dispatched), and a turn cut off before any reply is followed by a note,
/// so the model is told rather than left to guess.
pub(crate) fn repair(history: Vec<Record>) -> Repaired {
    let answered: BTreeSet<CallId> = history
        .iter()
        .filter_map(|r| match r {
            Record::ToolResult { call, .. } => Some(call.clone()),
            _ => None,
        })
        .collect();
    let mut out = Vec::with_capacity(history.len());
    let mut uncertain = 0;
    for record in history {
        let open = match &record {
            Record::ToolCall {
                call,
                model_id,
                name,
                ..
            } if !answered.contains(call) => Some((call.clone(), model_id.clone(), name.clone())),
            _ => None,
        };
        out.push(record);
        if let Some((call, model_id, name)) = open {
            uncertain += 1;
            out.push(Record::ToolResult {
                call,
                model_id,
                name,
                status: ToolStatus::Uncertain,
                content: UNCERTAIN_NOTE.to_owned(),
            });
        }
    }
    let interrupted = matches!(out.last(), Some(Record::User(_)));
    if interrupted {
        out.push(Record::Assistant(INTERRUPTED_NOTE.to_owned()));
    }
    Repaired {
        history: out,
        uncertain,
        interrupted,
    }
}

/// The highest runtime call number in `history` (`t{turn}-c{n}`), so new calls never reuse one.
pub(crate) fn max_call_number(history: &[Record]) -> u64 {
    history
        .iter()
        .filter_map(|r| match r {
            Record::ToolCall { call, .. } | Record::ToolResult { call, .. } => call
                .0
                .rsplit_once("-c")
                .and_then(|(_, n)| n.parse::<u64>().ok()),
            _ => None,
        })
        .max()
        .unwrap_or(0)
}
