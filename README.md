# agentic-template

A reusable starting point for agent-driven software development: explicit design and implementation guidance, tested Linux workflow tools, and lessons distilled from developing [okf_mcp](https://github.com/hypotheosis/okf_mcp).

The goal is not to make an LLM's reasoning deterministic. It is to make the surrounding process explicit, bounded, and inspectable: what work is authorized, what evidence is required, who is responsible, and when the next stage may begin. Agents retain judgment over design and implementation; scripts enforce mechanical safeguards around execution, supervision, review, integration, and cleanup.

**A successful script is evidence for a transition—not proof that the software is correct.**

## Design before execution

Agentic development needs more than a prompt and permission to edit files. Without an agreed specification, an agent can implement the wrong behavior convincingly. Without isolated tasks, several agents can overwrite assumptions or compete for resources. Without bounded checks and supervision, a stalled command or silent agent can stop progress indefinitely.

This template separates three concerns:

- **Intent:** specifications, issues, acceptance criteria, and approved plans define what should be built.
- **Judgment:** implementers and coordinators interpret requirements, assess tests, investigate failures, and resolve review findings.
- **Enforcement:** shared tools apply deadlines, coordinate resources, track expected reports, and check mechanical prerequisites.

An issue is the unit of planning; a pull request is the unit of implementation. Large changes become an epic with dependency-aware, independently executable sub-issues. Small changes still need clear acceptance criteria, but their specification can be concise. Each task has its own worktree and PR so its changes, verification, and review remain attributable.

## The development lifecycle

```text
Prepare → Implement → Review → Integrate → Finish
          Supervise throughout delegated work
```

These are evidence boundaries, not a one-way assembly line. A failed check, changed base branch, or valid review finding sends work back to the stage that owns the problem.

### Prepare

Preparation establishes that the task is understood and executable. The agent reads the issue and its comments, relevant specification and plan sections, project instructions, and applicable lessons. The coordinator confirms dependencies, supplies a focused brief, and provides an isolated worktree based on the current base branch. Required gates, resource constraints, and forge capabilities must be known before execution. For Forgejo, that includes a bounded, read-only probe through the configured MCP against the actual target repository—not merely checking that tools are listed.

**Advance when:** scope and acceptance criteria are clear, dependencies are satisfied, tooling is configured, and execution is authorized.

### Implement

Implementation turns the agreed scope into code and meaningful tests. The agent works against real interfaces, corrects implementation-relevant plan mismatches, and escalates changes to intent rather than silently expanding the task. Checks run through the gate runner so expensive work respects shared locks and hung work has a deadline. Regression tests should detect the original failure; concurrency tests should force relevant interleavings rather than guess at sleeps. Results must describe the actual revision being handed off, including failures, flakes, retries, and skipped coverage.

**Advance when:** acceptance criteria are met, applicable checks passed on the handed-off head, and the evidence is available for review.

### Supervise

Supervision runs alongside delegated work, not only after implementation. The coordinator records which reports are expected and monitors for overlong processes or quiet worktrees. A silent agent may have stopped even when no process is hung, so waiting for a message is not sufficient supervision. Alerts trigger inspection of logs, commits, processes, and forge state; they do not automatically justify killing processes or restarting work. In a single-agent session, the same obligations remain even though one agent fills both roles.

**Advance when:** the expected report has arrived and its evidence has been inspected—not merely because monitoring found no alert.

### Review

Review supplies an independent assessment of the implementation and its claims. Before review or re-review, refresh from the base branch, verify affected behavior, and push the updated task branch when authorized. Distinguish a review of the current head from a stale review or ordinary comment. Assess each finding against the code and specification, reply in its inline thread, and keep the PR description accurate. Review is bounded by default to three rounds: the final round prioritizes correctness, security, and data loss, while noncritical findings become linked follow-up issues.

**Advance when:** every finding has a disposition and reply, required fixes are verified, follow-ups are linked, and no critical blockers remain. A review's existence alone is not approval.

### Integrate

Integration joins reviewed work to the target branch without losing the connection between the inspected head and the merged result. On GitHub, the guarded helper checks mechanical eligibility and pins the merge to that head. The coordinator still verifies the content of review dispositions and required gate evidence. On Forgejo or another forge, available MCP operations and an explicitly authorized integration procedure must preserve those obligations; standard Git cannot establish PR review closure. An API failure or helper refusal is a reason to investigate, not permission to bypass checks.

**Advance when:** the forge confirms the merge and the resulting target branch and commit are known. An attempted merge is not a completed merge.

### Finish

Finishing accounts for the resources and knowledge left behind. Refresh dependent branches, preserve needed evidence, clear expected-report entries, and remove completed worktrees only with authorization. Cleanup must respect dirty files, ignored logs, active resources, and branch ancestry rather than treating them as disposable obstacles. The final report identifies what merged, what was verified, and what remains as follow-up work. Newly discovered failure classes become concise lessons and regression tests so the next project benefits from them.

**Done when:** the result is integrated, resources are accounted for, and the issue and handoff describe what was actually delivered.

## Key rules from AGENTS.md

[AGENTS.md](AGENTS.md) is the operational instruction set. Its central expectations are:

- **Keep scope explicit.** Start from a specification and issue; keep plans aligned with current code without silently changing intent.
- **Separate responsibilities.** Implementers write, verify, and report; coordinators assign, supervise, review the evidence, and integrate.
- **Isolate tasks and coordinate resources.** Use one worktree and PR per issue. The next task may start design-only while the current PR is reviewed, but heavy execution waits for the coordinator's go-ahead.
- **Use shared safeguards.** Do not replace the provided tools with private polling loops, timeout wrappers, or direct merge shortcuts.
- **Bound work and waits.** Treat timeouts as diagnostic events, not passes. Do not return with your own checks still running.
- **Test behavior, not appearances.** Prefer the minimum meaningful tests, useful property tests, and deterministic regression coverage. Share a database server where appropriate while isolating test data and cleanup.
- **Report evidence honestly.** Tie results to the relevant head; disclose failures, flakes, retries, and missing coverage. Do not borrow another agent's test counts.
- **Close review explicitly.** Reply in every inline thread, bound review rounds, and never let the round cap excuse unresolved critical findings.
- **Respect authorization.** A workflow instruction is not blanket permission to push, post comments, merge, delete worktrees, or disturb shared resources.

## The agentic tools

### [`gate.sh`](tools/agentic/gate.sh): bounded verification

Runs a project-configured check under a hard execution deadline and, when configured, a shared resource lock. It supervises the command's process group, cleans up owned descendants, and holds the lock through cleanup so another worktree does not begin heavy work while the previous gate is still stopping. It preserves ordinary command outcomes and reports timeout or killed-gate conditions as exit 124. The project chooses the commands and lock policy; the runner does not assume Rust or decide which tests are sufficient.

### [`expect.sh`](tools/agentic/expect.sh): explicit report tracking

Records that a coordinator expects an agent's report from a particular worktree, with an optional label. Its shared ledger gives supervision something concrete to check even if the agent has no running process. Starting an expectation establishes the wait; clearing it records that the report arrived. It is not a task scheduler or a verdict on whether the reported work is complete.

### [`watchdog.sh`](tools/agentic/watchdog.sh): stalled-work detection

Inspects the repository's worktrees for overlong gates, idle stdin readers, and quiet agents with reports pending. It uses Linux process information and configurable activity patterns, log paths, and time budgets. Alerts identify processes and worktrees without printing potentially secret command lines. The watchdog observes and reports; it does not kill other agents' work, prove correctness, or guarantee that every resource is visible through `/proc`.

### [`watch-review.sh`](tools/agentic/watch-review.sh): bounded GitHub review waiting

Waits for the configured reviewer to review a PR's current head, with a fixed overall budget rather than indefinite polling. It recognizes behind/conflicting branches and the review-round cap so the coordinator can take the appropriate next action. It can post the configured review-retrigger comment, which requires authorization. A successful wait means a qualifying review exists, not that its findings are resolved or that the PR is approved to merge.

### [`merge-reviewed.sh`](tools/agentic/merge-reviewed.sh): guarded GitHub integration

Checks review eligibility, replies to the reviewer's top-level inline comments, and GitHub mergeability before attempting a merge pinned to the inspected head. It can resolve answered reviewer threads but does not resolve human-started threads. The round-cap exception permits an earlier-head review to qualify mechanically; it never replaces current verification or excuses critical findings. The coordinator remains responsible for deciding whether review content and checks justify integration.

### [`remove-worktree.sh`](tools/agentic/remove-worktree.sh): conservative cleanup

Removes a registered, completed worktree only after safety checks, with an optional bounded project cleanup hook and optional branch deletion. It refuses the main checkout, ordinary dirtiness, detected processes working inside the tree, and ignored data by default. Deleting ignored files requires explicit authorization through `--allow-ignored`; needed logs must be preserved first. Its process visibility is limited, and it does not prove the PR merged, so merge confirmation and resource ownership remain coordinator responsibilities.

### [`lib.sh`](tools/agentic/lib.sh): shared safety mechanisms

Provides the helpers' common implementation for bounded streaming and captured commands, process-group shutdown, signal-safe temporary-file handling, repository state, and GitHub identity/review queries. Centralizing these mechanisms avoids each script implementing a subtly weaker timeout or cleanup loop. It is sourced by the scripts rather than run directly; changes to it need regression coverage because its guarantees support the whole toolkit.

## Configuration, briefs, and lessons

[`config.example.sh`](tools/agentic/config.example.sh) describes the project-specific contract: literal command arrays, timeouts, locks, reviewer and remote identity, cleanup actions, and stack-specific watchdog patterns. Linux is the supported platform, but language and build tools are configurable. Only the toolkit's self-test gate works without project gate configuration. Configuration is trusted executable Bash, not a place to evaluate untrusted task content.

[`brief-common.md`](tools/agentic/brief-common.md) makes handoffs consistent by separating the issue-specific brief from shared execution obligations. [`lessons.md`](tools/agentic/lessons.md) records reusable failure mechanisms and preventive rules; [`lessons-technical.md`](tools/agentic/lessons-technical.md) keeps optional database, web, build, and observability examples out of every task's default context.

[`tests/run.sh`](tools/agentic/tests/run.sh), supported by signal-sweep fixtures and stub commands, exercises failure paths without contacting a live forge. The suite covers deadlines, signals, process cleanup, locks, review state, configuration, and cleanup refusals. It validates mechanical safeguards, not the quality of an LLM's reasoning or the availability of a project's live Forgejo MCP connection.

## Adopting the template

Use [AGENTS.md](AGENTS.md) for agent decisions and the [tooling README](tools/agentic/README.md) for dependencies, configuration, command syntax, and recovery behavior. Configure the project before assigning implementation work; missing required gates or forge capabilities must be visible blockers, not silently skipped steps.

GitHub review and integration helpers are bundled. For Forgejo, use the configured `forgejo-mcp` where it provides the required operations and follow the [forge prerequisite and integration guidance](tools/agentic/forge-workflow.md) for capability gaps. Weaker automation must not mean weaker review obligations, and a GitHub API failure must never trigger a silent downgrade.

The process is deliberately configurable rather than universally automatic: keep the safeguards, adapt the project commands, and preserve the distinction between what a script checked and what still requires judgment.
