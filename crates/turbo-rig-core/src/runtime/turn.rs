//! One streamed turn: drives the Rig agent, mirrors it into normalized records and events,
//! and settles every open tool call before returning so history never holds an unpaired
//! request. Retries are never attempted here: a dispatched call is never repeated.

use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::AtomicU64},
};

use futures::StreamExt;
use rig_agent::agent::MultiTurnStreamItem;
use rig_core::{driver::DynModel, message::Message, operation::Completion};

use super::{
    agent::{ToolCtx, build_agent},
    history::{Finished, Observed, Record, TurnRecorder},
};
use crate::{CallId, RuntimeEvent, ToolStatus, TurnOutcome};

/// Result of a finished turn; `records` start with the user record.
pub(super) struct TurnReport {
    pub records: Vec<Record>,
    pub outcome: TurnOutcome,
}

struct Settled {
    call: CallId,
    status: ToolStatus,
    content: String,
    already_emitted: bool,
    cleanup: bool,
}

/// Decide the fate of unanswered calls. Must run before the stream is dropped: dropping it
/// removes pending approvals, which would make an undispatched call look dispatched.
fn settle(ctx: &ToolCtx, rec: &TurnRecorder<'_>, cancelled: bool) -> Vec<Settled> {
    rec.open_calls()
        .into_iter()
        .map(|(call, started)| {
            let known = ctx
                .finished
                .lock()
                .ok()
                .and_then(|map| map.get(&call).cloned());
            let announced = ctx
                .slot
                .lock()
                .ok()
                .is_some_and(|slot| slot.as_ref() == Some(&call));
            // Its body stopped before the executor (e.g. waiting to announce the proposal).
            let undispatched = ctx
                .dispatched
                .lock()
                .is_ok_and(|set| !set.contains(&call));
            let not_run = |status: ToolStatus, why: &str| Settled {
                call: call.clone(),
                status,
                content: why.into(),
                already_emitted: false,
                cleanup: false,
            };
            if let Some(f) = known {
                Settled {
                    call,
                    status: f.status,
                    content: f.content,
                    already_emitted: f.emitted,
                    cleanup: false,
                }
            } else if !started || announced || undispatched {
                not_run(
                    if cancelled {
                        ToolStatus::Cancelled
                    } else {
                        ToolStatus::NotExecuted
                    },
                    "not run: the turn ended before this call started",
                )
            } else if ctx.host.broker.proposal(&call).ok().flatten().is_some() {
                not_run(
                    ToolStatus::Cancelled,
                    "cancelled while awaiting approval; it did not run",
                )
            } else {
                Settled {
                    call,
                    status: ToolStatus::Uncertain,
                    content: "outcome uncertain: it may have run; verify state and do not repeat it blindly"
                        .into(),
                    already_emitted: false,
                    cleanup: true,
                }
            }
        })
        .collect()
}

/// Best-effort text forwarding that merges updates the consumer has not accepted.
struct Coalescer {
    pending: String,
    cap: usize,
}
impl Coalescer {
    fn push(&mut self, ctx: &ToolCtx, delta: &str) {
        self.pending.push_str(delta);
        let text = std::mem::take(&mut self.pending);
        let event = RuntimeEvent::TextDelta {
            turn: ctx.turn,
            text,
        };
        if let Err(RuntimeEvent::TextDelta { text, .. }) = ctx.hub.try_lossy(event)
            && text.len() <= self.cap
        {
            // Keep merging until the consumer catches up; beyond the cap it is dropped.
            self.pending = text;
        }
    }
}

/// Send a lossless event unless cancellation interrupts the wait; then keep it, in order,
/// for emission after settlement. Returns true when cancellation won.
async fn send_or_defer(
    ctx: &ToolCtx,
    deferred: &mut Vec<RuntimeEvent>,
    event: RuntimeEvent,
) -> bool {
    if !deferred.is_empty() {
        deferred.push(event);
        return true;
    }
    tokio::select! { biased;
        () = ctx.cancel.cancelled() => { deferred.push(event); true }
        () = ctx.hub.control(event.clone()) => false,
    }
}

pub(super) async fn run_turn(
    ctx: ToolCtx,
    model: DynModel<Completion>,
    history: Vec<Message>,
    history_bytes: usize,
    text: String,
    next_call: Arc<AtomicU64>,
    released: tokio::sync::oneshot::Receiver<()>,
) -> TurnReport {
    // Nothing of this turn may reach the pipeline before its `TurnStarted`.
    let released = tokio::select! { biased;
        () = ctx.cancel.cancelled() => false,
        result = released => result.is_ok(),
    };
    if !released {
        return TurnReport {
            records: vec![Record::User(text)],
            outcome: TurnOutcome::Cancelled,
        };
    }
    let limits = ctx.host.limits.clone();
    let mut rec = TurnRecorder::new(
        text.clone(),
        ctx.turn.0,
        &next_call,
        limits.evaluator_input_bytes,
        limits.session_window_bytes.saturating_sub(history_bytes),
    );
    let agent = build_agent(model, &ctx);
    let mut stream = agent
        .prompt(Message::user(text))
        .history(history)
        // Each model call that continues the loop carries at least one tool call.
        .max_turns(limits.tool_calls_per_turn.saturating_add(1))
        .stream();
    let mut coalescer = Coalescer {
        pending: String::new(),
        cap: limits.tool_output_bytes,
    };
    // Lossless events whose send was interrupted by cancellation, emitted after settlement.
    let mut deferred: Vec<RuntimeEvent> = Vec::new();
    let (mut outcome, mut finished_seen, mut started) = (TurnOutcome::Completed, false, 0usize);
    'turn: loop {
        let item = tokio::select! { biased;
            () = ctx.cancel.cancelled() => { outcome = TurnOutcome::Cancelled; break; }
            item = stream.next() => item,
        };
        let item = match item {
            Some(Ok(item)) => item,
            Some(Err(_)) | None => {
                // Provider errors may echo request detail; report only the class.
                if !finished_seen {
                    outcome = TurnOutcome::Failed;
                }
                break;
            }
        };
        finished_seen |= matches!(item, MultiTurnStreamItem::FinalResponse(_));
        let observed = rec.observe(&item, &mut |call| {
            ctx.finished
                .lock()
                .ok()
                .and_then(|map| map.get(call).cloned())
        });
        for event in observed {
            match event {
                Observed::Text(delta) => {
                    if history_bytes + rec.projected() > limits.session_window_bytes {
                        // Stop before the oversized reply is retained; accepted history stays.
                        rec.discard_text();
                        coalescer.pending.clear();
                        outcome = TurnOutcome::ContextExhausted;
                        break 'turn;
                    }
                    coalescer.push(&ctx, &delta);
                }
                Observed::AssistantText(text) => {
                    coalescer.pending.clear();
                    let event = RuntimeEvent::AssistantMessage {
                        turn: ctx.turn,
                        text,
                    };
                    if send_or_defer(&ctx, &mut deferred, event).await {
                        outcome = TurnOutcome::Cancelled;
                        break 'turn;
                    }
                }
                Observed::ToolStarting(call) => {
                    // Marked started only once admitted and announced: a call refused here
                    // never runs and settles as `NotExecuted`, never `Uncertain`.
                    if started >= limits.tool_calls_per_turn {
                        outcome = TurnOutcome::ToolBudgetExceeded;
                        break 'turn;
                    }
                    if let Ok(mut slot) = ctx.slot.lock() {
                        *slot = Some(call.clone());
                        started += 1;
                        rec.mark_started(&call);
                    }
                }
                Observed::ToolAnswered {
                    call,
                    status,
                    content,
                    executed,
                    truncated,
                } => {
                    if !executed {
                        let event = RuntimeEvent::ToolFinished {
                            turn: ctx.turn,
                            call,
                            status,
                            content,
                        };
                        if send_or_defer(&ctx, &mut deferred, event).await {
                            outcome = TurnOutcome::Cancelled;
                            break 'turn;
                        }
                    }
                    if truncated || history_bytes + rec.bytes() > limits.session_window_bytes {
                        outcome = TurnOutcome::ContextExhausted;
                        break 'turn;
                    }
                }
                Observed::WindowFull => {
                    // Nothing was recorded or dispatched for this request.
                    outcome = TurnOutcome::ContextExhausted;
                    break 'turn;
                }
                Observed::Unmatched => {
                    outcome = TurnOutcome::Failed;
                    break 'turn;
                }
                Observed::Unsupported => {
                    outcome = TurnOutcome::UnsupportedContent;
                    break 'turn;
                }
            }
        }
    }
    let settled = settle(&ctx, &rec, outcome == TurnOutcome::Cancelled);
    drop(stream);
    drop(agent);
    if settled.iter().any(|s| s.cleanup) {
        ctx.host.builtin.drain(limits.shutdown_grace).await;
    }
    for event in deferred {
        ctx.hub.control(event).await;
    }
    let mut answers: BTreeMap<CallId, Finished> = BTreeMap::new();
    for s in settled {
        ctx.host.builtin.release_proposal(&s.call);
        ctx.host.close_output(&s.call);
        let mut content = s.content;
        if s.cleanup
            && let Some(detail) = ctx.host.builtin.take_result(&s.call)
        {
            content = format!("{content} detail: {detail}");
        }
        if !s.already_emitted {
            ctx.hub
                .control(RuntimeEvent::ToolFinished {
                    turn: ctx.turn,
                    call: s.call.clone(),
                    status: s.status,
                    content: content.clone(),
                })
                .await;
        }
        answers.insert(
            s.call,
            Finished {
                status: s.status,
                content,
                emitted: true,
            },
        );
    }
    rec.close_open(|call, _| {
        answers.remove(call).unwrap_or(Finished {
            status: ToolStatus::NotExecuted,
            content: "not run".into(),
            emitted: true,
        })
    });
    let (records, flushed) = rec.into_records();
    if let Some(text) = flushed {
        ctx.hub
            .control(RuntimeEvent::AssistantMessage {
                turn: ctx.turn,
                text,
            })
            .await;
    }
    TurnReport { records, outcome }
}
