# Runtime reference

`turbo_rig_core::runtime` is the headless coding loop. A frontend sends `RuntimeCommand`s through a `RuntimeHandle` and consumes `RuntimeEvent`s from the `Events` sender it passed to `Runtime::start`.

## Start and stop

`Runtime::start(RuntimeConfig, Events)` loads providers from the snapshot. `RuntimeConfig` carries the config paths and overrides because every config reload and new session rebuilds the approval gate from disk. `Runtime::start_with` takes a model factory and `RuntimeOptions` (approval deadline) so tests can use local fake providers.

`send` waits at most one shutdown grace for queue space, then fails with `RuntimeUnavailable` (see Backpressure for which commands can wait). `shutdown` cancels the running turn, drains owned processes, and is idempotent. If the event consumer has stopped reading, event delivery is abandoned after one grace so shutdown still completes.

## Commands

| Command | Behaviour |
| --- | --- |
| `Submit(text)` | Starts a turn, or queues it behind the running one (FIFO, bounded). |
| `Cancel` | Cancels the running turn and drops queued submissions (`QueueDropped(n)`), including a `Submit` sent earlier that backpressure still holds. |
| `SelectModel` | Validated at once; applied immediately when idle, otherwise at the next turn boundary (`ModelSelected`). |
| `ResolveApproval` | Resolves a pending approval through the broker. |
| `ReloadConfig` | Reloads settings and rebuilds the gate at a turn boundary (`ModelsChanged`, then `ConfigReloaded`). |
| `NewSession` | Clears history and rebuilds the gate (`ModelsChanged`, then `SessionReset`); refused while a turn runs. |
| `ResumeSession(id)` | Loads a saved session of this project, repairs it (unanswered calls become `Uncertain`) and replaces the current one. Refused while a turn runs. Emits `SessionResumed` or `SessionResumeFailed`; see [sessions](sessions.md). |
| `DeleteSession(id)` | Deletes a saved session other than the active one (`SessionDeleted`, then `SessionsListed`). |
| `ConnectMcp(server)` | Connects one enabled MCP server in the background (`McpStatus` events). Ordered lane; dropped with an `Error` when a later `DisconnectMcp` for the server overtook it. |
| `DisconnectMcp(server)` | Disconnects one server and unregisters its tools, after the server's earlier lifecycle work, whose pending connects it cancels. Urgent lane. |
| `ReloadMcp` | Disconnects every server and reconnects the enabled ones, at a turn boundary. Ordered lane. |
| `SaveSettings { scope, patch, expected_generation }` | Writes one settings file through `ConfigStore::save` (via the broker, which refuses while an approval is pending), reloads, then reports `SettingsResult`. Ordered lane. Refused with `Busy` while a turn runs, so the next turn sees the result. |
| `RevokeGrant { target, scope, expected_generation }` | Removes one grant (`RevokeTarget::Grant`) or the dangerous flag (`RevokeTarget::Dangerous`) from that scope's `permissions.toml`; `NotFound` when nothing matched. Same rules as `SaveSettings`. |
| `SetMode { mode, scope, expected_generation }` | Saves `approval_mode`. Does not touch `permissions.dangerous`; clear that with `RevokeGrant`. An environment override still wins, and the origin reported by `settings()` says so. |
| `ApproveProject { digest }` | Approves the project files whose digest the user previewed (`TrustStore::approve`); a stale digest is `Conflict`. Reloads. |
| `RefreshModels(provider)` | Lists one provider's models off the actor (urgent lane) and emits `ModelInventory` (live, cached or manual entries and a redacted status); a failure is `RequestFailed` with no invented entries. |
| `Shutdown` | Stops the runtime, including every MCP connection and child process. |

## Configuration changes

`SaveSettings`, `RevokeGrant`, `SetMode` and `ApproveProject` each end in one `SettingsResult { action, outcome }` after any `ModelsChanged`, `ApprovalMode` and `ConfigReloaded`. `outcome` is `Ok(generation)` (the generation to name in the next change) or a fixed `SettingsError`: `Busy` (a turn runs or an approval is pending), `Conflict` (stale generation or the files changed on disk), `ProjectUntrusted`, `Invalid`, `NotFound`, `Uncertain` (the write may have happened; the runtime reloaded), `NotApplied` (written but the reload failed), `Failed`. The generation only increases while the runtime lives: every reload (after a save, an approval, `ReloadConfig` or `NewSession`) installs the previous generation plus one, so a command prepared before any of them is `Conflict`. `NotDelivered` is raised by a frontend whose command never reached the runtime. Messages never include file contents, paths or credentials. A refused write leaves the files as they were and does not reload. `RuntimeHandle::settings()` returns the current `ConfigSnapshot` (effective settings, origins, project trust and the unapplied project preview); it is transient and never put in an event. `SettingsPatch::removed_servers` deletes entries from `mcp.json` and is not read from files.

## Sessions

With `RuntimeOptions::sessions` set the runtime announces `SessionActive(id)` at start and after `NewSession`, and `SessionsListed(summaries)` (most recent first) whenever the saved set changes. `SessionResumed { session, model, events, total_events, uncertain_calls, interrupted_turn }` carries at most the last 500 transcript items, rebuilt from validated history. `SessionResumeFailed { session, reason }` leaves the current session untouched. Without a store, resume and delete answer with an `Error`. Files, redaction and safety rules are in [sessions](sessions.md).

## MCP

Enabled servers connect in the background when the runtime starts and after each `ReloadConfig` or `NewSession` (`RuntimeOptions::auto_connect_mcp`). A connected server's tools are offered to the model for the next turn under their `mcp__<server>__<tool>` names and run through the same guarded executor as the built-in tools; see [MCP](mcp.md). `McpStatus { server, status }` reports each state change (`status()` stays authoritative if the queue was full).

## Turn events

Per turn the order is `TurnStarted(n)`, then that turn's events, then `TurnFinished(n)`, then anything of the next turn: a turn does not run until its `TurnStarted` is accepted, and its `TurnFinished` is emitted after every event it sent. No `ToolOutput` follows its call's `ToolFinished`. Actor events that are not part of a turn (`Error`, `QueueDropped`, approval mode changes) may appear between them.

For a call that reaches the gate the order is `ToolProposed`, `ApprovalRequested`, `ApprovalDecision`, `ToolStarted`, `ToolFinished`. `ToolStarted` follows a final allow decision and is never emitted for a denied or cancelled call. A call stopped before it reached the gate (tool budget, invalid arguments, or a cancel while its proposal waited for queue space) gets only its `ToolFinished` (`NotExecuted`, `Error` or `Cancelled`). `TextDelta` and `ToolOutput` are best-effort and coalesced; `AssistantMessage`, `ToolFinished` and `TurnFinished` are lossless and authoritative until shutdown begins (a send cancelled by `Cancel` is re-emitted during settlement), after which undelivered events are abandoned.

`TurnOutcome` is `Completed`, `Cancelled`, `Failed`, `ToolBudgetExceeded`, `ContextExhausted` or `UnsupportedContent`. After `UnsupportedContent` the runtime emits `NewSessionRequired` and refuses submissions until `NewSession`. `ContextExhausted` is recoverable. When the prompt itself does not fit (preflight), history is unchanged and no model call is made. When the window fills during a turn, accepted history (the user record and any answered calls) is kept and the unretained remainder is not; see Session window during a turn.

## Tool statuses and cancellation

`ToolStatus`: `Success`, `Error`, `Denied`, `Cancelled`, `TimedOut`, `Uncertain`, `NotExecuted`. Cancelling during a pending approval gives `Cancelled` and never dispatches. Cancelling after dispatch gives the executor's outcome (`Cancelled`, or `Uncertain` when completion cannot be confirmed). An uncertain call is recorded in history as such and is not replayed, including after a later provider failure.

Call IDs are `t{turn}-c{n}`. The model's identity is kept only to pair results when replaying history to the model. A tool name Rig does not know fails the run (`Failed`) before anything is proposed.

## Evidence: fake fixture turn

`tests/coding_turn.rs::approved_coding_turn_edits_and_tests_fixture` records this ordered trace (abridged) for read, edit and shell calls, each approved once:

```
TurnStarted(1)
ToolProposed t1-c1 read_file -> ApprovalRequested -> ApprovalDecision(Allow) -> ToolStarted -> ToolFinished Success
ToolProposed t1-c2 edit_file -> ApprovalRequested -> ApprovalDecision(Allow) -> ToolStarted -> ToolFinished Success
ToolProposed t1-c3 shell     -> ApprovalRequested -> ApprovalDecision(Allow) -> ToolStarted -> ToolFinished Success (exit 0)
TextDelta "All " / "done." -> AssistantMessage "All done." -> TurnFinished Completed
```

Set `TURBO_RIG_TRACE_OUT=<file>` when running that test to capture the full trace.

## Inspecting a pending approval

`ApprovalRequested` carries only a call ID. `RuntimeHandle::proposal(&CallId)` returns the exact pending `ToolProposal` (arguments, cwd, preview) from the current gate, or `None` once the call is resolved, cancelled or unknown. It is transient and never part of event history.

## Session window during a turn

Retained history never exceeds the session window; records already retained are never removed. While a turn runs:

- Buffered assistant text counts as it streams. Crossing the window ends the turn as `ContextExhausted`, drops the unretained partial text, and keeps accepted history.
- A tool request is recorded and dispatched only if the call, the room for its answer (at least 256 bytes) and the room reserved for earlier open calls all fit. Otherwise the request is not recorded or run and the turn ends `ContextExhausted`.
- A tool result is cut to the remaining room, ending in `[truncated: session window]`, and the turn then ends `ContextExhausted`. Call and result stay paired. The `ToolFinished` event still carries the tool's own (separately bounded) output.

## Backpressure

While running, the command actor never waits for event queue space (at shutdown it gives queued events one grace). Its own events go through a small outbox flushed from its main loop, and commands travel two lanes:

- `Cancel`, `ResolveApproval`, `Shutdown`, `history()` and `proposal()` use the urgent lane, which the actor always reads, so they stay responsive behind a stalled consumer.
- `Submit`, `SelectModel`, `ReloadConfig` and `NewSession` emit lossless events and use the ordered lane, which the actor reads only when every earlier actor event was accepted by the event queue. Turn-boundary work (a deferred model selection or reload, the next queued submission) runs one step at a time under the same rule. If the consumer stops reading, these commands wait in a bounded queue and `send` then fails with `RuntimeUnavailable` after one grace; nothing already accepted is lost.

So the outbox is bounded: ordered work adds at most a few lifecycle events, `Error` diagnostics are dropped once 16 actor events are waiting, and consecutive `QueueDropped` counts merge. A `Submit` sent before a `Cancel` that overtook it on the urgent lane is dropped with `QueueDropped(1)`.

Turn tasks may wait for space, but cancellation interrupts the wait and the interrupted lossless event is re-sent after settlement. `RuntimeOptions::on_backpressure` is a test seam called once when a lossless event has to wait: a turn's send after it is queued for space, or the actor's oldest unsent event.

Approval gates built by `ReloadConfig` and `NewSession` announce their mode with a non-blocking send; if the event queue is full at that moment the reload or new session fails with an `Error` and the current settings are kept.

## Queued submissions

When the running turn ends, queued submissions are tried in order until one starts; a submission that no longer fits ends `ContextExhausted` and the next is tried. If no model is available the rest are dropped with `QueueDropped`.

`ModelsChanged { models, selected }` is emitted whenever a reload or new session installs new settings, so a frontend refreshes its model list and the selected model (the runtime may change the selection when the old one is no longer available).
