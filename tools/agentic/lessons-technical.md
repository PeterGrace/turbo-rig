# Optional technical lessons

Apply only when the project uses the relevant mechanism. These examples generalize okf_mcp review findings; they do not prescribe its schema, framework, language or helper names.

## Databases and concurrent state

- Define one lock order for every writer of shared rows, including audit/provenance writes and no-op paths. Force opposing operations in tests to prove the order does not deadlock.
- Recheck security-sensitive proofs under the lock or transaction that protects the write. An authorization check before a concurrent reset/deletion must not permit a stale credential to create durable access.
- Keep credential updates, dependent revocations and success records atomic. Compute expensive hashes before opening the transaction where safe.
- Retryable compare-and-set callbacks may run more than once: keep them free of external side effects and destructive consumption of captured state. Test a forced lost update.
- Exclusive queue fetching does not imply exactly-once external delivery. A timeout after remote acceptance is ambiguous; document at-least-once behavior and use receiver-side idempotency keys.
- A concurrency test must not assume a database wakes lock waiters FIFO. Assert all valid serial outcomes unless the fixture explicitly orders them.
- A local buffer in front of a bounded channel escapes both its bound and its order: work keeps being admitted and other producers that send directly overtake it. Admit new work only after the buffer drains, keep cancellation on a separate always-read path, and release dependent producers only once their preceding marker is accepted. Regress repeated commands against a stalled consumer and force the overtaking interleaving (a paused clock makes "every task ran until blocked" deterministic).
- Record that an operation started only after it is admitted. State set before a rejecting check makes settlement treat a call that never ran as possibly run. Assert the terminal status of the rejected call, not only that the excess work did not happen.
- A status event built from a snapshot and sent after an await can follow a newer one and contradict the authoritative state. Send state events one at a time per subject, reading the state only when the send may proceed. Regress with a full queue and a state change during the blocked send, asserting the last delivered event.
- Spawning side-effecting work from an ordered actor drops the order: a task accepted earlier can run after a later one. Queue per-subject work behind its predecessor, let a later cancel-type command cancel queued work, and drop work from commands a later cancel overtook on another lane (sequence floor). Force the overtaking interleaving in the regression.

## Network and web behavior

- Do not reserve a port by binding and dropping it before use. Let a test server bind an ephemeral port itself; use an owned refusing socket for negative-connect fixtures. Bound every connect.
- Explicit null and missing JSON keys are different contracts. Assert key existence as well as value.
- Treat committed writes and refresh reads as independent outcomes. A failed side read must not erase a successful write or another successful read.
- Older reads must not overwrite newer views. Scope request tickets to the affected object/view, and test controlled out-of-order responses, close/reopen and redraw races.
- Prevent duplicate writes with stable operation identity, not only a disabled DOM element that redraw can replace. Test redraw while the first write remains in flight.
- Test a visible message's visibility, not merely hidden text content. Wait for stable page state before layout-sensitive clicks. Browser fixtures own profile directories and child processes through shutdown.
- Keep secrets out of URLs and logs. Authentication failures should not disclose account existence; genuine internal errors must not be disguised as user errors.

## Terminal and screen layout

- Navigation and drawing must use one geometry. Derive wrap widths, row counts and visible windows from a single function that both the key handler and the renderer call; separately computed offsets drift by a border or cursor cell. Regress at the exact boundary (a line one cell wider than the drawn row, and double-width text) and assert the drawn cursor.
- Clipping a list is not scrolling it. Any selectable list that can be cut short by the screen keeps an offset that holds the selection in view, and maps hits back to original indices. Test with more items than the smallest supported screen and assert the selected item is drawn and is the one activated.

## Build and observability

- Test the shipping profile, pinned compiler/runtime and embedded language assets; development compilation is not equivalent.
- Destruction callbacks can emit telemetry or reacquire global locks. Avoid giving observers sole ownership of resources whose teardown reenters the observer; test shutdown, not only steady state.
- Categorize exported telemetry separately from local diagnostics. Audit every producer of potentially sensitive fields, including non-test code after test modules and newly merged code.

Prefer a specific project rule with a reproducible failure over importing this entire list into every task brief. See [README.md](README.md) for source provenance.
