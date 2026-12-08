//! Normalized history and the only conversion to and from Rig message types.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
};

use rig_agent::agent::MultiTurnStreamItem;
use rig_core::{
    message::{
        AssistantContent, AssistantMessage, CallId as RigCallId, Message, ToolCall, ToolFunction,
        ToolName, ToolResult, ToolResultContent, UserContent,
    },
    streaming::{Item, StreamEvent},
};
use serde_json::Value;

use crate::{CallId, ToolStatus};

/// One normalized, provider-independent history entry.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Record {
    /// User text.
    User(String),
    /// Assistant text, possibly partial when its turn was interrupted.
    Assistant(String),
    /// A model tool request. `call` is runtime-generated; `model_id` is the untrusted
    /// model-supplied identity, used only to pair the result when replaying to the model.
    ToolCall {
        /// Session-unique runtime identity.
        call: CallId,
        /// Model-supplied identity.
        model_id: String,
        /// Requested tool name.
        name: String,
        /// Arguments as sent by the model.
        arguments: Value,
    },
    /// The answer to a tool call.
    ToolResult {
        /// Session-unique runtime identity.
        call: CallId,
        /// Model-supplied identity of the answered call.
        model_id: String,
        /// Tool name.
        name: String,
        /// Terminal status.
        status: ToolStatus,
        /// Sanitized text shown to the model.
        content: String,
    },
}

impl Record {
    /// Approximate retained bytes, used for the session window bound.
    #[must_use]
    pub fn size(&self) -> usize {
        match self {
            Self::User(t) | Self::Assistant(t) => t.len(),
            Self::ToolCall {
                model_id,
                name,
                arguments,
                ..
            } => model_id.len() + name.len() + arguments.to_string().len(),
            Self::ToolResult {
                model_id,
                name,
                content,
                ..
            } => model_id.len() + name.len() + content.len(),
        }
    }
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::User(_) => "Record::User([redacted])",
            Self::Assistant(_) => "Record::Assistant([redacted])",
            Self::ToolCall { .. } => "Record::ToolCall([redacted])",
            Self::ToolResult { .. } => "Record::ToolResult([redacted])",
        })
    }
}

/// Ordered normalized conversation. Never truncated implicitly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    records: Vec<Record>,
    bytes: usize,
}

impl History {
    /// History holding exactly `records`, for a resumed session. The caller has validated them.
    #[must_use]
    pub fn from_records(records: Vec<Record>) -> Self {
        let mut history = Self::default();
        history.extend(records);
        history
    }
    /// Records in order.
    #[must_use]
    pub fn records(&self) -> &[Record] {
        &self.records
    }
    /// Retained size in bytes.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub(super) fn extend(&mut self, records: Vec<Record>) {
        self.bytes += records.iter().map(Record::size).sum::<usize>();
        self.records.extend(records);
    }
    pub(super) fn clear(&mut self) {
        self.records.clear();
        self.bytes = 0;
    }

    /// Convert to Rig messages: adjacent assistant records form one reply and adjacent
    /// results one user message, which providers require to pair calls with results.
    pub(super) fn to_messages(&self) -> Vec<Message> {
        let mut out = Vec::new();
        let mut reply: Vec<AssistantContent> = Vec::new();
        let mut results: Vec<UserContent> = Vec::new();
        for record in &self.records {
            if !matches!(record, Record::ToolResult { .. }) && !results.is_empty() {
                out.push(Message::User {
                    content: std::mem::take(&mut results),
                });
            }
            if !matches!(record, Record::Assistant(_) | Record::ToolCall { .. })
                && !reply.is_empty()
            {
                out.push(Message::Assistant(AssistantMessage::new(std::mem::take(
                    &mut reply,
                ))));
            }
            match record {
                Record::User(text) => out.push(Message::user(text.clone())),
                Record::Assistant(text) => reply.push(AssistantContent::text(text.clone())),
                Record::ToolCall {
                    model_id,
                    name,
                    arguments,
                    ..
                } => {
                    if let Ok(name) = ToolName::new(name.clone()) {
                        reply.push(AssistantContent::ToolCall(ToolCall::from_wire(
                            model_id.clone(),
                            ToolFunction::new(name, arguments.clone()),
                        )));
                    }
                }
                Record::ToolResult {
                    model_id,
                    name,
                    status,
                    content,
                    ..
                } => {
                    if let Ok(name) = ToolName::new(name.clone()) {
                        results.push(UserContent::ToolResult(ToolResult {
                            call: RigCallId::from_wire(model_id.clone()),
                            name,
                            content: vec![ToolResultContent::text(content.clone())],
                            is_error: *status != ToolStatus::Success,
                        }));
                    }
                }
            }
        }
        if !reply.is_empty() {
            out.push(Message::Assistant(AssistantMessage::new(reply)));
        }
        if !results.is_empty() {
            out.push(Message::User { content: results });
        }
        out
    }
}

/// Terminal tool state reported by the guarded tool closure for one runtime call.
#[derive(Clone, Debug)]
pub(super) struct Finished {
    pub status: ToolStatus,
    pub content: String,
    /// True once the `ToolFinished` event was accepted by the event queue.
    pub emitted: bool,
}

struct Pending {
    call: CallId,
    model_id: String,
    name: String,
    started: bool,
    answered: bool,
    /// Bytes held back so this call can always be answered inside the window.
    reserve: usize,
}

/// Smallest result body a call must be able to retain; covers every runtime-written answer.
const MIN_RESULT_ROOM: usize = 256;
const TRUNCATED: &str = "[truncated: session window]";

/// What the driver must act on after one Rig stream item.
pub(super) enum Observed {
    Text(String),
    AssistantText(String),
    ToolStarting(CallId),
    ToolAnswered {
        call: CallId,
        status: ToolStatus,
        content: String,
        executed: bool,
        /// The retained copy was cut to fit the session window.
        truncated: bool,
    },
    /// A tool request that cannot be retained with room for its answer; it was not recorded.
    WindowFull,
    /// The stream named a call the recorder never saw committed.
    Unmatched,
    /// Content that normalized history cannot represent.
    Unsupported,
}

/// Builds the normalized records of one turn from Rig stream items.
pub(super) struct TurnRecorder<'a> {
    records: Vec<Record>,
    text: String,
    pending: Vec<Pending>,
    next_call: &'a AtomicU64,
    turn: u64,
    max_argument_bytes: usize,
    bytes: usize,
    /// Retained-byte budget for this turn's records (session window minus prior history).
    limit: usize,
    /// Sum of `reserve` over unanswered calls.
    reserved: usize,
}

impl<'a> TurnRecorder<'a> {
    pub(super) fn new(
        prompt: String,
        turn: u64,
        next_call: &'a AtomicU64,
        max_argument_bytes: usize,
        limit: usize,
    ) -> Self {
        let user = Record::User(prompt);
        Self {
            bytes: user.size(),
            records: vec![user],
            text: String::new(),
            pending: Vec::new(),
            next_call,
            turn,
            max_argument_bytes,
            limit,
            reserved: 0,
        }
    }

    /// Retained bytes, including assistant text not yet flushed to a record.
    pub(super) fn bytes(&self) -> usize {
        self.bytes + self.text.len()
    }

    /// Bytes this turn would retain once every open call is answered, plus unflushed text.
    pub(super) fn projected(&self) -> usize {
        self.bytes + self.text.len() + self.reserved
    }

    /// Drop buffered assistant text (it crossed the session window and is not retained).
    pub(super) fn discard_text(&mut self) {
        self.text.clear();
    }

    fn push(&mut self, record: Record) {
        self.bytes += record.size();
        self.records.push(record);
    }

    pub(super) fn flush_text(&mut self) -> Option<String> {
        if self.text.is_empty() {
            return None;
        }
        let text = std::mem::take(&mut self.text);
        self.push(Record::Assistant(text.clone()));
        Some(text)
    }

    /// Record that the runtime admitted and announced `call` for dispatch.
    pub(super) fn mark_started(&mut self, call: &CallId) {
        if let Some(p) = self.pending.iter_mut().find(|p| p.call == *call) {
            p.started = true;
        }
    }

    /// Calls the model requested that no result answers yet: (call, dispatched by the runtime).
    pub(super) fn open_calls(&self) -> Vec<(CallId, bool)> {
        self.pending
            .iter()
            .filter(|p| !p.answered)
            .map(|p| (p.call.clone(), p.started))
            .collect()
    }

    /// Answer every open call so history never holds an unpaired request.
    pub(super) fn close_open(&mut self, mut answer: impl FnMut(&CallId, bool) -> Finished) {
        for index in 0..self.pending.len() {
            if self.pending[index].answered {
                continue;
            }
            let (call, started) = (
                self.pending[index].call.clone(),
                self.pending[index].started,
            );
            let finished = answer(&call, started);
            self.answer(index, finished.status, finished.content);
        }
    }

    /// Record the answer, cut to the room the window leaves. Returns whether it was cut.
    fn answer(&mut self, index: usize, status: ToolStatus, mut content: String) -> bool {
        let p = &mut self.pending[index];
        p.answered = true;
        self.reserved -= p.reserve;
        let fixed = p.model_id.len() + p.name.len();
        let room = self
            .limit
            .saturating_sub(self.bytes + self.reserved + fixed);
        let truncated = content.len() > room;
        if truncated {
            let keep = room.saturating_sub(TRUNCATED.len());
            let mut end = keep.min(content.len());
            while !content.is_char_boundary(end) {
                end -= 1;
            }
            content.truncate(end);
            content.push_str(TRUNCATED);
        }
        let record = Record::ToolResult {
            call: p.call.clone(),
            model_id: p.model_id.clone(),
            name: p.name.clone(),
            status,
            content,
        };
        self.push(record);
        truncated
    }

    pub(super) fn into_records(mut self) -> (Vec<Record>, Option<String>) {
        let flushed = self.flush_text();
        (self.records, flushed)
    }

    /// Interpret one Rig item. `finished` supplies results the guarded closure produced.
    pub(super) fn observe(
        &mut self,
        item: &MultiTurnStreamItem,
        finished: &mut dyn FnMut(&CallId) -> Option<Finished>,
    ) -> Vec<Observed> {
        match item {
            MultiTurnStreamItem::StreamAssistantItem(Item::Event(event)) => match event {
                StreamEvent::Text { text, .. } => {
                    self.text.push_str(text);
                    vec![Observed::Text(text.clone())]
                }
                StreamEvent::End {
                    content: AssistantContent::Image(_),
                    ..
                } => vec![Observed::Unsupported],
                _ => Vec::new(),
            },
            MultiTurnStreamItem::ToolCall { tool_call } => {
                let mut out = Vec::new();
                if let Some(text) = self.flush_text() {
                    out.push(Observed::AssistantText(text));
                }
                let seq = self.next_call.fetch_add(1, Ordering::SeqCst);
                let call = CallId(format!("t{}-c{seq}", self.turn));
                let model_id = tool_call.id.wire().into_owned();
                let name = tool_call.function.name.to_string();
                let mut arguments = Value::Object(tool_call.function.arguments.clone());
                if arguments.to_string().len() > self.max_argument_bytes {
                    // Oversized arguments cannot pass the gate; keep a bounded marker.
                    arguments = Value::Object(serde_json::Map::new());
                }
                let record = Record::ToolCall {
                    call: call.clone(),
                    model_id: model_id.clone(),
                    name: name.clone(),
                    arguments,
                };
                // The call, the room for its answer, and every earlier open call must fit.
                let reserve = model_id.len() + name.len() + MIN_RESULT_ROOM;
                if self.projected() + record.size() + reserve > self.limit {
                    out.push(Observed::WindowFull);
                    return out;
                }
                self.push(record);
                self.reserved += reserve;
                self.pending.push(Pending {
                    call,
                    model_id,
                    name,
                    started: false,
                    answered: false,
                    reserve,
                });
                out
            }
            MultiTurnStreamItem::ToolExecutionStarted { tool_call } => {
                let id = tool_call.id.wire();
                // The driver marks it started only once it admits the call.
                match self
                    .pending
                    .iter()
                    .find(|p| p.model_id == id.as_ref() && !p.started && !p.answered)
                {
                    Some(p) => vec![Observed::ToolStarting(p.call.clone())],
                    None => vec![Observed::Unmatched],
                }
            }
            MultiTurnStreamItem::ToolResult { tool_result } => {
                let id = tool_result.call.wire();
                let Some(index) = self
                    .pending
                    .iter()
                    .position(|p| p.model_id == id.as_ref() && !p.answered)
                else {
                    return vec![Observed::Unmatched];
                };
                let call = self.pending[index].call.clone();
                let (executed, status, content) = match finished(&call) {
                    Some(f) => (true, f.status, f.content),
                    None => (
                        false,
                        ToolStatus::NotExecuted,
                        tool_result
                            .content
                            .iter()
                            .map(|c| c.to_text("[image omitted]"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                };
                let truncated = self.answer(index, status, content.clone());
                vec![Observed::ToolAnswered {
                    call,
                    status,
                    content,
                    executed,
                    truncated,
                }]
            }
            MultiTurnStreamItem::FinalResponse(_) => self
                .flush_text()
                .map(Observed::AssistantText)
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Map of runtime call to its terminal tool state, filled by the guarded closures.
pub(super) type FinishedMap = std::sync::Mutex<BTreeMap<CallId, Finished>>;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pair(n: u8) -> Vec<Record> {
        vec![
            Record::ToolCall {
                call: CallId(format!("t1-c{n}")),
                model_id: "m".into(),
                name: "read_file".into(),
                arguments: json!({"path":"a"}),
            },
            Record::ToolResult {
                call: CallId(format!("t1-c{n}")),
                model_id: "m".into(),
                name: "read_file".into(),
                status: ToolStatus::Success,
                content: "ok".into(),
            },
        ]
    }

    #[test]
    fn parallel_calls_merge_into_one_assistant_and_one_result_message() {
        let mut h = History::default();
        let mut records = vec![Record::User("hi".into())];
        records.push(pair(1)[0].clone());
        records.push(pair(2)[0].clone());
        records.push(pair(1)[1].clone());
        records.push(pair(2)[1].clone());
        records.push(Record::Assistant("done".into()));
        h.extend(records);
        let messages = h.to_messages();
        assert_eq!(messages.len(), 4, "{messages:?}");
    }

    #[test]
    fn bytes_track_extend_and_clear() {
        let mut h = History::default();
        h.extend(vec![Record::User("abcd".into())]);
        assert_eq!(h.bytes(), 4);
        h.clear();
        assert_eq!(h.bytes(), 0);
        assert!(h.records().is_empty());
    }

    #[test]
    fn debug_never_prints_content() {
        let r = Record::User("secret-token-value".into());
        assert!(!format!("{r:?}").contains("secret-token-value"));
    }
}
