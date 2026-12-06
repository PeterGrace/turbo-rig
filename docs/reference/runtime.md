# Runtime reference

`turbo_rig_core::runtime` is the headless coding loop. A frontend sends `RuntimeCommand`s through a `RuntimeHandle` and consumes `RuntimeEvent`s from the `Events` sender it passed to `Runtime::start`.

## Start and stop

`Runtime::start(RuntimeConfig, Events)` loads providers from the snapshot. `RuntimeConfig` carries the config paths and overrides because every config reload and new session rebuilds the approval gate from disk. `Runtime::start_with` takes a model factory and `RuntimeOptions` (approval deadline) so tests can use local fake providers.

`send` waits at most one shutdown grace for queue space, then fails with `RuntimeUnavailable`. `shutdown` cancels the running turn, drains owned processes, and is idempotent. If the event consumer has stopped reading, event delivery is abandoned after one grace so shutdown still completes.

## Commands

| Command | Behaviour |
| --- | --- |
| `Submit(text)` | Starts a turn, or queues it behind the running one (FIFO, bounded). |
| `Cancel` | Cancels the running turn and drops queued submissions (`QueueDropped(n)`). |
| `SelectModel` | Validated at once; applied at the next turn boundary (`ModelSelected`). |
| `ResolveApproval` | Resolves a pending approval through the broker. |
| `ReloadConfig` | Reloads settings and rebuilds the gate at a turn boundary (`ConfigReloaded`). |
| `NewSession` | Clears history and rebuilds the gate (`SessionReset`); refused while a turn runs. |
| `Shutdown` | Stops the runtime. |

## Turn events

Per call the order is `ToolProposed`, `ApprovalRequested`, `ApprovalDecision`, `ToolStarted`, `ToolFinished`. `ToolStarted` follows a final allow decision and is never emitted for a denied or cancelled call. `TextDelta` and `ToolOutput` are best-effort and coalesced; `AssistantMessage`, `ToolFinished` and `TurnFinished` are lossless and authoritative until shutdown begins (a send cancelled by `Cancel` is re-emitted during settlement), after which undelivered events are abandoned.

`TurnOutcome` is `Completed`, `Cancelled`, `Failed`, `ToolBudgetExceeded`, `ContextExhausted` or `UnsupportedContent`. After `UnsupportedContent` the runtime emits `NewSessionRequired` and refuses submissions until `NewSession`. `ContextExhausted` discards nothing: history is unchanged and no model call is made.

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

Buffered assistant text counts against the session window as it streams. Crossing the window ends the turn as `ContextExhausted`, discards the unretained partial text, and keeps already accepted history.
