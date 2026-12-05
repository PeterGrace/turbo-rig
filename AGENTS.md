# Introduction
- You are in a git repository for a professional software company. Work efficiently, safely, and with adequate documentation.
- Comments should be as terse as practical to communicate adequately and safely.
- Follow the lifecycle: **Prepare → Implement → Review → Integrate → Finish**, with **Supervise** active throughout delegated work.
- Agents exercise judgment within tasks; `tools/agentic/` enforces mechanical safeguards around execution, waiting, review, and merge. A successful script exit is evidence for a transition, not proof that the task is correct.
- These guidelines define the workflow, not permission to perform external or destructive actions. Obtain the authorization required by the user and execution environment.

# Project-Specific Guidance
- Keep repository-wide workflow and safety rules in this file. Put detailed language, framework, or subsystem guidance in `.agents/instructions/<topic>.md`, and add a routing entry below with a clear trigger and short synopsis.
- Before designing, reviewing, or changing an affected area, explicitly read its linked guidance. Load only relevant topics; re-evaluate the routing entries when the task's scope changes. Markdown links are not automatic imports in every harness.
- **Rust example:** when a task involves Rust design/review, `*.rs`, Cargo manifests/lockfiles, or Rust toolchain configuration, read [Rust guidance](.agents/instructions/rust.md). It demonstrates scoped error-handling, concurrency, and verification guidance; its illustrative rules must be replaced with the adopting repository's chosen policy, not treated as universal Rust requirements.
- For directory-specific rules, a nested `AGENTS.md` can keep guidance near the subsystem. Follow the harness's instruction precedence and explicitly inspect applicable nested files when they are not automatically loaded. Linked topic guidance supplements the root workflow; it does not authorize bypassing safety or review requirements.
- When adding a topic, give its file a one-line description, applicability, concrete rules, verification requirements, and links to further detail. If required guidance is missing, incomplete, or conflicts without a clear precedence rule, report the gap before affected work; do not invent policy or silently ignore it.

# Software Design
- Software changes begin with a specification. Use the `superpowers` family of skills to brainstorm and write plans when available; otherwise follow the same specification-first process explicitly.
- The unit of planning is an issue in the project's ticketing system or git forge. A task's input is an issue; its output is a Pull Request (PR).
- For large or complex changes, gather requirements and formulate a design and implementation plan. If the plan involves multiple tasks, create an epic with a sub-issue for each independently executable task.
- Each issue must state its scope, acceptance criteria, dependencies, relevant documentation, and verification requirements. Keep small changes proportionate: a concise specification in the issue may suffice.
- The approved specification and plan govern scope. Current code determines the available interfaces. If implementation reveals a mismatch, correct the plan in the same PR, including affected later tasks; escalate changes to intent or scope rather than deciding silently.

# Stage 1: Prepare
- Read the issue and all its comments, the relevant specification and plan sections, project instructions, `tools/agentic/brief-common.md`, and applicable rules in `tools/agentic/lessons.md` before starting.
- Start only dependency-ready tasks. Give each issue its own worktree and PR, created from a freshly fetched base branch.
- Separate responsibilities: the implementer writes, verifies, pushes, and reports; the coordinator assigns work, supervises agents, manages reviews, and merges. In a single-agent run, keep those stages explicit.
- An implementation brief must name the issue, worktree, branch, plan task, acceptance criteria, required checks, and any concurrent work or resource constraints.
- A coordinator may start the next task design-only while the current PR is in review. Reading, design, and drafted code are allowed; builds, tests, containers, pushes, and PR creation wait for the coordinator's go-ahead. Refresh from the base branch before proceeding.
- **Ready to implement:** scope and acceptance criteria are clear, dependencies are satisfied, the worktree is isolated, required tooling is configured, and the coordinator has authorized execution.

# Tooling Prerequisites
- This template includes Linux-native `tools/agentic/`. Configure it for the adopting project using `config.example.sh`: gate commands, timeouts, resource locks, base remote/reference, reviewer, cleanup hook, and stack-specific watchdog activity. Linux assumptions are intentional; language, build tools, and forge are not assumed. Only the toolkit self-test gate works without project gate configuration.
- Detect the intended repository's forge and verify bounded, read-only access to that exact repository before forge-dependent work. For Forgejo, prefer the configured `forgejo-mcp`: confirm repository identity and required issue, PR, review and reply capabilities. A listed server is not proof it responds, and a successful read is not proof of write permission. Never create remote objects as connectivity probes. Follow `tools/agentic/forge-workflow.md` for identity, capability, and integration checks.
- Use the shared tools instead of private scripts, polling loops, lock wrappers, or direct merge commands. Read `tools/agentic/README.md` for command syntax, configuration, exit codes, and recovery procedures. Keep operational details there rather than duplicating them here.
- GitHub review/merge automation is bundled; Forgejo uses available MCP operations and standard Git, with explicit coordinator verification where automation is missing. Unknown forges require a declared path. Missing capabilities are blockers or explicit user decisions, never silent exemptions. A GitHub API error must not trigger a fallback that bypasses safeguards.
- Configuration is trusted executable shell code; do not load untrusted task content as configuration.
- Bound every wait, including external commands and background jobs. Use the harness's completion notifications or bounded waits rather than unbounded polling.

# Stage 2: Implement
- Make only the scoped change. Keep logs inside the task's worktree. Do not start competing heavy builds, kill processes you did not start, or prune machine-wide containers or caches.
- Use `tools/agentic/gate.sh` to run checks. It applies hard deadlines, serializes resource-heavy gates across worktrees, and manages child-process cleanup. Exit 124 means a timeout: diagnose the stalled operation before proceeding.

## Validation and Testing
- Implement the minimum meaningful tests that prove the issue's acceptance criteria. Do not create tautological or superfluous tests.
- Prefer property tests where they express useful invariants. Use an established tool supported by the project, such as hegel.dev where applicable.
- For bug fixes, demonstrate that the regression test fails without the fix and passes with it where practical. Force relevant interleavings in concurrency tests rather than relying on sleeps; bound waits and release resources on failure.
- If tests require a database, share a database server rather than starting one server per test. Isolate each test's data with transactions, schemas, or equivalent mechanisms, with deterministic cleanup and no ordering dependencies.
- Run the project's required gates and applicable specialized checks through its gate runner. Narrow checks support iteration; they do not replace required full verification or production-build checks.
- One green full test run on the head being pushed is enough unless the project requires otherwise. After code changes or merges, rerun affected checks; do not present results from an older head as current evidence.
- Report every flaky test and retry. An eventual pass does not erase a failure: investigate whether it is introduced by the change, and link an existing issue or identify a candidate follow-up.
- Do not hand back while your own checks are still running. Report actual outcomes, including failures, skipped checks, and blockers; never infer a pass from missing output.

- **Ready for review:** acceptance criteria are met, applicable gates passed on the pushed head, background checks have finished, and evidence and any explicit scope exclusions are included in the handoff.

# Stage 3: Supervise (Throughout Delegated Work)
- The coordinator uses `tools/agentic/expect.sh start <worktree> [label]` when starting or reassigning an agent and `tools/agentic/expect.sh done <worktree>` when its report arrives. This records which reports are still expected.
- Run `tools/agentic/watchdog.sh` while coordinating. It detects overlong processes and quiet worktrees with expected reports; it does not decide whether the implementation is correct. Investigate alerts before restarting monitoring.
- If an agent goes quiet, inspect its logs, commits, processes, and PR directly. Silence is not evidence of progress; do not wait indefinitely for a report that may never arrive.
- The implementer's handoff includes the PR URL and head SHA, gate results and test counts from its own logs, flakes, plan corrections, regression-test evidence, and any blockers.
- Resolve named risks before review or explicitly explain why they are out of scope and identify a follow-up. Keep claims no stronger than the evidence.

- **Ready to advance:** the expected report has arrived and its evidence has been inspected. A watchdog's silence alone does not establish completion.

# Stage 4: Review
- Before requesting review or re-review, fetch and merge the current base branch, resolve conflicts while preserving intended behavior, rerun applicable gates, and push. Do not rebase or force-push shared task branches.
- Require the configured independent reviewer. On GitHub, use `tools/agentic/watch-review.sh <pr>` to wait for a review of the current head within a bounded budget; it may post the configured retrigger comment, so obtain authorization for that external write. On Forgejo, inspect review evidence through the verified MCP integration and use harness-bounded waits. Distinguish a current-head review from a stale review or ordinary comment; a review's existence is not an approval.
- Follow the helper's reported state: update a behind or conflicting branch before trying again; investigate a timeout; at the review cap, apply the final-round policy instead of requesting another review.
- Assess review findings against the code and specification. Address valid findings, explain disagreements, and reply in every inline thread; a top-level summary is not a substitute. Keep the PR description and claims current.
- Default to at most three review rounds. In rounds one and two, resolve every comment through a fix or reasoned reply. In the final round, fix correctness, security, and data-loss findings; file other findings as linked follow-up issues labelled `review-followup` and reply with their links. Do not request another round by default.
- When a review exposes a new class of bug, add a concise, reusable rule to `tools/agentic/lessons.md` and a regression test where applicable. Test workflow-tool changes with the tooling's own suite.
- **Ready to integrate:** every review finding has a disposition and thread reply, required fixes are verified, noncritical final-round follow-ups are linked, and no correctness, security, or data-loss blockers remain.

# Stage 5: Integrate
- On GitHub, the coordinator merges through `tools/agentic/merge-reviewed.sh <pr>`, not a direct forge command. The helper checks review eligibility, replies to reviewer threads, and mergeability, and pins the merge to the inspected head. The coordinator must also confirm required gate evidence applies to that head and review findings are actually resolved.
- Outside GitHub, preserve the same review and verification obligations using `tools/agentic/forge-workflow.md`. Record repository/PR/base/head identity, review dispositions, current-head gates and an authorized integration procedure with concurrent-update protection. Standard Git cannot prove review closure. If Forgejo MCP lacks a required integration operation, stop for an explicit alternative; do not invoke the GitHub helper or invent a safety-equivalent fallback.
- At the review cap, the tooling may accept the last review of an earlier head; all final-round fixes still require verification. The cap never excuses unresolved correctness, security, or data-loss blockers.
- If a helper refuses or forge evidence is unavailable, inspect the reason and return to the affected stage. Do not bypass the refusal or treat the review-round cap as permission to ignore a failing required check.
- **Ready to finish:** the forge confirms the PR merged and the merge commit and target branch are known. An attempted merge is not evidence of a completed merge.

# Stage 6: Finish
- Refresh dependent branches after the merge so later tasks build on the integrated result.
- After authorization for destructive cleanup, use `tools/agentic/remove-worktree.sh <worktree>` to remove the completed worktree safely. Build cleanup runs only through a configured, bounded hook for worktree-owned resources; no hook means no build cleanup. Do not force removal of dirty worktrees, the main checkout, or worktrees with active processes; investigate a cleanup refusal. Ignored files are refused by default: preserve needed logs and obtain explicit authorization before `--allow-ignored`, which permits their deletion. The process check sees readable working-directory links, not every open resource. Branch deletion also requires verified ancestry or separate explicit authorization.
- Confirm expected-report entries are cleared and report the merge result, verification evidence, and linked follow-ups. Do not claim cleanup succeeded if resources remain.
- **Done:** the change is merged, task resources are accounted for, and the issue and handoff accurately describe the delivered result.

