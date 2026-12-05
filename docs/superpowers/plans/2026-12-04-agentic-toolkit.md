# Agentic Toolkit Implementation Plan

> **For agentic workers:** Use executing-plans for inline execution or subagent-driven-development for independent extraction work.

**Goal:** Ship tested, language-neutral Linux agentic safeguards and forge-aware workflow guidance.
**Architecture:** Extract existing Bash supervisors and fixture tests; configure project commands and document explicit Forgejo MCP/coordinator boundaries.
**Tech Stack:** Bash 5+, Linux /proc, Git, GNU/util-linux utilities, jq; gh for GitHub.
**Spec:** ../specs/2026-12-04-agentic-toolkit-design.md

## Global Constraints

- Work locally on main as expressly requested; no push or real forge writes.
- Preserve source provenance and Linux safety mechanisms.
- Missing configuration/capabilities fail clearly; no API-error downgrade.

## Review Focus

- Literal command arguments must not become shell syntax: dispatcher fixture.
- Forge identity/reviewer/host must not select an unintended repository: remote refusal and Enterprise host fixtures.
- Dirty or busy worktrees must not reach cleanup: preflight refusal markers.
- Custom watchdog patterns must not hide gate.sh/flock activity: configured-pattern fixtures.
- Documentation must not equate MCP availability or Git operations with reviewed, head-pinned integration: coordinator checklist inspection.

## Tasks

### 1. Extract and configure mechanisms
- [x] Copy seven source helpers, shared library and fixture tests.
- [x] Generalize gate dispatch, cleanup and watchdog patterns; configure GitHub identity and reviewer.
- [x] Add focused failing fixtures for extraction-specific boundaries, implement fixes and rerun narrow tests.

### 2. Explain the workflow
- [x] Update AGENTS.md; add tooling README, forge workflow, shared brief, common and optional technical lessons.
- [x] Retain source revision; ignore worktree-local logs.

### 3. Verify and integrate
- [x] Run full bounded self-tests, syntax/static checks and inspect final diff.
- [x] Address correctness findings; report validation limits.
- [x] Stage only template deliverables and commit locally on main with a rationale-based message.
