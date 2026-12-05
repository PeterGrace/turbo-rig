# Shared implementation brief

Read this alongside the issue-specific brief and root AGENTS.md. Project configuration and the approved plan supply exact commands and acceptance criteria; do not infer a language or forge from these examples.

## Coordinator supplies

- Issue and all relevant comments; approved specification and exact plan task.
- Scope, exclusions, acceptance criteria, dependencies, named risks and verification requirements.
- Worktree and branch, base remote/reference, relevant source paths and concurrent changes.
- Forge identity, verified integration/capabilities, reviewer and any coordinator-controlled gaps.
- Gate commands/budgets/locks, production-build requirements, log directory and expected handoff.
- Execution authorization, including whether the start is design-only and which external actions are permitted.

Before dispatch, register `tools/agentic/expect.sh start <worktree> [label]` and supervise with the watchdog. Clear the expectation when the report arrives, not merely when a process exits.

## Implementer obligations

1. Read issue comments, specification, relevant plan sections, project instructions and `lessons.md`. Work only on the assigned task in its isolated worktree.
2. Complete forge prerequisites before forge-dependent work. For Forgejo, verify the configured MCP responds read-only for the target repository and identify missing capabilities; see `forge-workflow.md`. Never call GitHub tools against Forgejo.
3. Follow the actual interfaces in current code. Correct implementation-relevant plan mismatches in the same change; escalate intent/scope changes.
4. Test meaningful behavior, including the named risks. For a regression, demonstrate failure without the fix where practical; force race interleavings with bounded synchronization, not timing guesses.
5. Use `gate.sh` for configured checks. Narrow runs aid iteration but do not replace required checks. Do not return with your own checks still running. Report timeouts, failures, flakes and skipped checks.
6. Keep logs under `.agentic/logs` (ignored by Git), or the configured worktree log directory. Respect shared resource locks; do not kill unrelated processes or purge global caches.
7. Before review, merge the current base, verify affected behavior, and push only if authorized. Do not rebase/force-push task history. Review content still requires judgment even when helpers report mechanical eligibility.
8. Reply in every inline review thread, keep PR text current, and follow the three-round policy in AGENTS.md. Add new reusable failure classes to lessons and regression tests; keep unrelated domain rules in project-specific guidance.

## Design-only start

Reading, design and drafted code may overlap the previous task's review. No builds, tests, containers, pushes or PR creation until the coordinator says go. Refresh from the integrated base before execution and recheck assumptions.

## Handoff

Provide the issue/PR URL, branch and head SHA, final diff scope, commands and actual results/test counts from your logs, every flake/retry, regression evidence, plan corrections, unresolved blockers and linked follow-ups. State which forge safeguards were automated and which the coordinator must verify. A confident summary is not evidence; an absent report is not progress. The coordinator owns integration and destructive cleanup unless explicitly assigned otherwise.
