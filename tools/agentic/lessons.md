# Reusable agentic development lessons

Distilled from okf_mcp's workflow incidents and reviews; implementation-specific prescriptions were removed. These supplement AGENTS.md, not expand a task's scope. Each new entry should identify the failure, preventive rule and evidence that demonstrates it. Put domain-specific rules in the adopting project's guidance.

## Execution and supervision

- **A serial fixture can hide missing synchronization.** Exercise concurrent requests with an independently accepting fixture and prove the regression fails when the target lock is removed; a timeout against a serial fake is not evidence of serialization.

- **A timeout must bound shutdown too.** A command that ignores TERM can consume its whole shutdown grace after its run budget. Reserve cleanup time inside outer deadlines; test a stubborn child and assert actual elapsed time, not just tick counts.
- **Closing a descriptor is not always releasing a lock.** Forked children can retain an advisory lock through inherited descriptors until exec. Release the owned lock explicitly when its guard ends; regress a retained duplicate and a delayed child exec before attributing parallel failures to flakes.
- **Captured output can defeat a timeout.** A detached descendant holding a command-substitution pipe open prevents EOF after its parent exits. Capture bounded calls to registered temporary files with closed stdin; test a detached output holder and preserve partial output. Use `agentic_run_captured`, not `$(agentic_run_bounded ...)`.
- **A successful parent can leave work behind.** Stop owned process-group descendants on success and failure as well as timeout; keep the resource lock until cleanup ends. Test descendants that ignore TERM and children that would inherit the lock. Deliberately detached processes require explicit ownership outside this guarantee.
- **A signal is not termination evidence.** KILL delivery and reparenting are asynchronous; retain owned group identity while signalling, use kernel evidence to confirm termination, distinguish zombies and reused PIDs, and treat unconfirmed cleanup as uncertain. Regress TERM-resistant descendants after both success and timeout.
- **Signal handling has acquisition gaps.** A signal between temp-file creation and registration leaks resources; cleanup inside a returning trap can resume into torn-down state. Use the library's atomic registration and deferred-signal protocol; test signals at acquisition and output boundaries.
- **Background stdin may never close.** A leftover `cat`, `read` or `tee` can consume no CPU forever and prevent the next command from starting. Give background commands explicit input or closed stdin; inspect silent jobs rather than waiting indefinitely.
- **An agent can stop without a hung process.** Record expected reports and inspect worktree activity with the watchdog. On an alert, inspect logs, commits and forge state yourself; do not just message the agent again. A completed process or quiet watchdog is not a completed handoff.
- **Activity evidence must be plausible and private.** Process ages can wrap or become stale during exit. Compare against uptime and reread before alarming. Report PID/name/cwd, not command lines that may contain credentials. Failed scans establish unknown activity, not health.

## Verification

- **An attempt is not the operation it references.** Rejecting a duplicate correlation ID must not emit a terminal decision for the original pending operation. Test event ordering as well as side-effect counts.
- **A matching digest does not authenticate a mutable snapshot.** At authorization construction boundaries, reload authoritative inputs with their original overrides and compare effective state, not only the stored digest. Regress tampered snapshots even when both collaborating objects receive the same altered data.

- **Untrusted files can be unbounded or block before validation.** Open without following symlinks or blocking on special files, validate the opened descriptor, and cap actual bytes read; regress device symlinks, FIFOs and growing inputs safely.
- **Repository metadata has multiple layouts and precedence levels.** Exercise linked worktrees and applicable local configuration, not only `.git` directories and global settings; unsupported configuration must fail before producing potentially sensitive results. Compare environment booleans and anchored excludes against Git, including registration below the repository root.
- **A derived deserializer is not a schema.** Serde's derived structs also accept a JSON array of the fields in order, and derived enums accept a one-key map form, so a "strict object" parser of untrusted output can accept `["allow","ok"]`. Read untrusted structured replies through a map-only visitor (or validate the `Value` shape) with exact keys and types; property-test that no non-object or mistyped value yields the privileged result, with a generator biased to reach the near-miss shapes.
- **Redaction is a denylist with structural gaps.** Matching a secret's marker is not removing the secret: PEM headers precede bodies on other lines, values can be quoted, JSON-escaped, split across array items or sit in keys. When material cannot be bounded reliably, withhold the whole input; table-test every variant against the outbound request, and say in docs that unrecognised secrets can still be sent.
- **Secret-shaped fixtures trip forge push protection.** A fake token with a real provider prefix (`sk_live_`, `ghp_`, `AKIA` and the like) in a committed test blocks the push, and removing it then means rewriting unpushed history. Split such fixtures in source (`concat!("sk_live_", "...")`, string joins) when writing them, and do not bypass the forge's scanner.
- **Unique replacements must include overlapping starts.** Non-overlapping match iterators do not prove uniqueness. Search again after the first start's next UTF-8 character boundary; regress overlapping ASCII and multibyte text without mutation.

- **A regression test must detect the regression.** Run it without the fix where practical, then restore the fix and rerun. Ensure build caches see the restored content; a stale binary is not verification.
- **A precheck before blocking validation is not a side-effect guard.** Recheck cancellation and deadlines after synchronous validation at every irreversible boundary; force that exact interleaving, not just an earlier approval step.
- **A timer cannot enforce itself while its waiter is unpolled.** Store the absolute deadline with pending authority and recheck it at the side-effect commit boundary, including after blocking preparation; use a paused clock and an unpolled waiter to regress expiry.
- **Synchronize races; do not guess delays.** Force the interleaving with barriers, held resources or observable conditions; bound every wait and release on assertion failure. Start a deadline when the operation it bounds begins. Assert only ordering the system guarantees.
- **Test-owned fake processes need test-owned lifetimes.** Release them with a fixture signal or file, not a short sleep that expires before a loaded test reaches its assertion.
- **Process fixtures must survive utility variations.** Multicall executables may not work when copied under another name, and a writer may enlarge its pipe enough to finish. Exercise actual process names and size blocked input beyond the host pipe limit; regress both behaviors.
- **Green development checks can miss a broken shipping build.** Run the real production build with its pinned toolchain/configuration when affected. Include embedded scripts, templates and user-visible strings in syntax checks; a wording-only change can break executable content.
- **Every check result has a revision.** Reverify affected behavior after merges and fixes; report one full green run on the final head, every flake and retry, and any skipped coverage. Do not borrow another agent's test counts.
- **The test harness can become the bottleneck.** Make poll intervals configurable, measure real elapsed bounds, and parallelize independent fixtures in separate process groups. Keep timing-sensitive cases isolated; never discard timeout coverage merely to make the suite fast.

## Review and integration

- **A review of an earlier head is not a review of this head.** Track reviewed SHA, reviewer identity and rounds. At the explicit cap, earlier review can satisfy only the mechanical exception; final fixes still need verification and unresolved critical blockers still forbid integration.
- **An answered thread is not a resolved finding.** Every inline comment gets a reply, but the coordinator must assess whether its content is fixed, disputed with evidence, or tracked. Scripts cannot judge correctness from the presence of a reply.
- **API failure is not permission to downgrade.** Validate forge/repository identity before work. A failed lookup establishes nothing; do not treat it as no findings, no checks, or permission to use another integration path.
- **Pin the state you inspected.** Merge the inspected head conditionally where supported; reject or reverify concurrent updates. A normal Git push alone does not establish review closure or head-pinned PR integration.
- **Claims must match the final diff.** Recompute scope/file inventories after every final artifact or review fix, not before adding the last file. Update PR descriptions and handoffs from the actual final state.
- **Cleanup must refuse before destroying.** Verify registered worktree identity, clean status, inactive resources and appropriate branch ancestry before cleanup actions. A cleanup hook must never delete shared caches or conceal dirty work. Test refusals with hooks that would leave a marker if invoked.

- **Record ownership before the task that can end it starts.** A spawned task that finishes or cleans up shared state can run before its spawner stores the handles it will find; record state with no await between spawn and publication (or hold the task on a start barrier), and regress it by forcing the end event while a bounded send blocks. A leader being reaped is not evidence its process group is gone; keep the leader unreaped until the group is signalled.

## Applying lessons

Inspect sibling paths when fixing a pattern, but keep changes within authorized scope; report adjacent findings rather than silently broadening the task. Preserve the underlying failure mechanism when generalizing a rule. Optional technical examples are in [lessons-technical.md](lessons-technical.md); they are not mandatory dependencies. See [README.md](README.md) for provenance.
