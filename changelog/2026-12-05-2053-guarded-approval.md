# 2026-12-05 20:53 UTC: Guarded manual approval (issue #6)

## Changed

- Added immutable tool proposals, source-qualified identities, private backend dispatch, single-use call IDs, exact-call permits, manual decisions, and bounded safe policy events.
- Reused T02 approval modes and permission wire format; persisted scoped grants through ConfigStore without promoting project settings or approving project trust.
- Revalidated actual arguments/cwd, registry revisions, configuration generation, and disk/trust before policy and dispatch. Auto without an evaluator asks. Dangerous enable requires confirmation and visible state.
- Added cancellation/backpressure/registration/revocation race coverage with observable synchronization, plus grant identity property tests.
- Corrected T03/T04 plan integration details and documented scope breadth, separate project reapproval, controller/backend contracts, and uncertain outcomes. Real tools, model calls, Rig, TUI, and MCP connections remain later tasks.

## Verification

- Both initial named suites failed compilation for missing approval APIs; implemented suites then passed.
- Removing disk revalidation made `real_disk_edit_and_read_error_invalidate_pending` fail; restoring it passed.
- First full gate stopped at clippy's single-pattern match lint in the new test helper. Corrected to `if let`; second full gate passed all 75 tests, rustdoc, dependency policy, and release build. No flakes or test retries.
- Existing dependency-policy exception and 15 duplicate warnings unchanged; no workflow/CI executable changes.
- Independent audit identified ambiguous duplicate-attempt decision events and unauthenticated mutable constructor snapshots. Added failing regressions, separated attempt rejection from original-call decisions, and reload/compare authoritative store inputs at construction. Made the own-save one-generation permit transition explicit; a second intervening generation is rejected (that behavioral check already passed before the clarification).
- Audit regression development first failed compilation for an overlapping fixture borrow; using an independently cloned executor fixed the test harness. The next run reproduced both boundary defects. Final current-head gate evidence and PR identity belong to the PR handoff.
