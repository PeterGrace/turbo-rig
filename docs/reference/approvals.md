# Approval gate

T03 supplies the headless manual gate, not real coding tools, Rig orchestration, MCP
connections, or a terminal dialog. Model-based Auto evaluation is described in
[auto-approval.md](auto-approval.md).

## Policy and breadth

Every registered tool enters the same gate, including reads. Policy checks cancellation,
registered identity, actual arguments, canonical cwd, project identity, configuration generation,
and disk/trust freshness before considering dangerous bypass, a matching tool/source grant,
or Ask/Auto. In Auto mode the installed evaluator is consulted only after dangerous bypass and
grants; without one Auto asks.

A tool grant binds source kind, stable source ID, tool name, source fingerprint, and the reviewed
schema/description fingerprint. A source grant intentionally includes future tools and changed
schemas at that same source fingerprint. Changing an endpoint, launch command, credential
binding, or connection identity requires re-registration with a changed source fingerprint.
Model provider identities are never tool sources. A shell-tool grant will cover arbitrary shell
commands when T04 registers shell; it is not a read-only permission or sandbox.

`AllowEverything(scope)` requires `confirmation = true`; false confirmation changes neither
settings nor pending approval. Dangerous mode state is emitted at broker construction, before
policy events, and after persistent saves. A configured `Dangerous` mode or effective
`permissions.dangerous` enables bypass. Bypass never skips correctness or cancellation checks.
The interface retains that mode state as a banner and exposes revocation in Permissions (F4): `RevokeGrant` removes one grant or the dangerous flag from one scope's file, and leaving dangerous mode is `SetMode` (to Ask) then `RevokeGrant { Dangerous }`, each reported by `SettingsResult`. The dialog lists grants with breadth warnings and previews waiting project settings before `ApproveProject`; neither path calls `TrustStore::approve` implicitly (an always-allow in Project scope still suspends trust and denies the current call).

## Scope and project trust

Persistent actions select `Scope::Global` or `Scope::Project` explicitly and use
`ConfigStore::save` with the current generation. Each save reads only the selected scope's
permission file, avoiding promotion of project grants into global settings. Layering remains
T02's whole permission-file replacement, not a union of global/project grants.

A Project grant requires the original project digest to have been explicitly trusted first.
Saving the new project permission file suspends trust, **denies the current call**, and leaves
the new grant unapplied. A separate full project-digest review and `TrustStore::approve`, then
controller reload and a new call ID, are required. The broker never calls `TrustStore::approve`.
Thus always-allow-tool cannot approve unrelated project MCP launch commands, prompts, or dangerous
settings. Global grants do not establish project trust either. Out-of-band changes or unreadable
settings/trust fail closed; reload only at a safe controller boundary.

## Controller and registration contract

Construct `ApprovalBroker::new(paths, store, snapshot, events, approval_deadline)` with the
original store/overrides, matching project snapshot, and a bounded Tokio control sender.
Construction reloads the store's files with its original overrides and rejects mismatched paths, stale state, or tampered effective snapshots. It emits initial mode state and fails if it cannot be queued. The deadline bounds
both the human wait and control-channel backpressure. `generation()` supplies the generation
for a new proposal. `request` waits for a final decision; it emits intermediate Ask separately.
An Allow return is not an executable token and cannot be passed to the executor for reuse.

`GuardedExecutor::new(broker.clone())` shares the broker's registry. Register trusted metadata
with `register(identity, validator, backend_closure)`. The private `ToolBackend` trait is an
implementation detail; callers use a closure returning `AppFuture<'static, ToolOutcome>` and
receive no raw backend handle. Validators must be bounded, deterministic, side-effect-free,
and validate real tool-specific arguments/cwd. Built-in/MCP adapters own construction of source
and schema/description fingerprints. Registration/resolution APIs belong to the controller,
not the model's tools.

`ApprovalRequested(CallId)` is a bounded control notification. The approval inspector retrieves
the immutable exact proposal via `broker.proposal(id)` on a transient, non-history path. It must
show actual arguments, cwd (including outside-project access), preview, source/name, scope, and
grant breadth, with display sanitization/redaction as needed. Events carry no proposal arguments,
preview, endpoint, credential, or backend error text. `ApprovalAttemptRejected` is not a terminal
decision for an existing call with that ID; the controller must not dismiss the original prompt
on duplicate-attempt rejection. Decision reasons are bounded to 160 characters with control
characters removed; they are fixed strings except an Auto verdict's reason, which is untrusted
model text and must be displayed as data. Proposal/outcome Debug omits sensitive content. Arbitrary user tool input
can still contain sensitive data; do not persist raw proposals or raw backend output.

`resolve` binds an action to the stored proposal, not a replacement payload. A private permit
binds the owned input, registry revision, project, and reviewed configuration snapshot. Only its
own successful Global save can authorize a one-generation transition while preserving the
original proposal delivered to the backend; any intervening generation invalidates that permit. The
executor rechecks disk/trust immediately before dispatch and delivers that exact proposal.
Replacement/removal invalidates pending calls even when fingerprints are unchanged; a source
fingerprint change also removes other old tools at that source. A persistent save invalidates
other already-queued calls; it never approves the queue implicitly.

Call IDs are single-use within a broker, including concurrent duplicates. IDs are retained,
not evicted: the session-window byte limit divided by 256 bounds retained IDs and registry
entries (minimum one). Exhaustion denies further requests until a new session/broker. IDs are
at most 128 ASCII alphanumeric/`-_:`, identity fields at most 256 bytes, proposal JSON and preview
at most `evaluator_input_bytes` each. The controller must generate unique session call IDs and
apply the separate per-turn budget. Do not reconstruct a broker during an active turn to reset IDs.

No policy lock spans a human wait. The final validation, subsequent cancellation/deadline check,
and first backend poll share the registry lock. The last liveness check is the dispatch
linearization point; later cancellation or expiry cannot roll back dispatch. Later backend polls
run without the lock. Backend closures
must not synchronously re-enter the broker/registry during that first poll.

## Cancellation and outcomes

Cancellation wakes pending approval and event sends. Dropping a request removes its pending
entry; late/replayed resolution cannot execute it. After dispatch, cancellation, registration
invalidation, or the configured built-in shell/MCP request deadline reports `Uncertain` unless
a completed backend result was already observed. This is not rollback, and no automatic replay
occurs. Backend errors become `Error` without emitting arbitrary error strings. A backend can
explicitly return `Cancelled` or `TimedOut` when its owned cleanup is confirmed.

Backend futures must be cancellation/drop-safe and own bounded cleanup of their resources.
The gate does not itself create processes or connections. T04/T08 must implement actual owned
process/transport lifetimes; T06 owns sanitized tool-start/output/terminal-result events and
lossless terminal outcome handling. The outcome is returned directly even if the UI is unavailable.

Disk validation uses T02's digest checks, not an operating-system filesystem transaction with
arbitrary external editors. A non-cooperating editor can race the final check and actual side
effect. Neither approvals nor unrestricted shell access provide OS confinement.
