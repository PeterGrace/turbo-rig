---
description: Example of task-triggered, repository-specific Rust guidance; customize before adoption.
---

# Rust guidance example

This file demonstrates the mechanics of progressive disclosure. It is not a complete Rust standard or a declaration that this template uses Rust. During repository setup, replace the illustrative rules and adoption checklist with the project's approved conventions. Agents implementing a task must not silently choose or rewrite that policy themselves.

## Applicability

Read this file before Rust design or review, or changes to Rust source, Cargo manifests/lockfiles, and toolchain configuration. It supplements the root [AGENTS.md](../../AGENTS.md); it does not replace the workflow, authorization, or review requirements. Unrelated documentation or non-Rust tasks do not need this topic unless they change Rust behavior or policy.

## Example rule synopsis

A repository could choose explicit recoverable errors, bounded concurrent tests, and verification against its pinned shipping toolchain. Keep this synopsis short enough for the root routing entry to describe when the details matter.

## Illustrative rules: replace with project policy

- **Errors:** return the project's established error type for recoverable failures. Reserve panics for documented invariants; explain non-obvious invariant assumptions rather than adding unexplained `unwrap()` calls.
- **Concurrency tests:** force relevant interleavings with observable synchronization, bound waits, and release held resources on failure. Do not use a fixed sleep as proof that another task reached a state.
- **Dependencies:** confirm available workspace crates and features before adding imports. A new dependency or feature must be justified by the task rather than assumed available.

These are examples of concrete, checkable wording, not active repository-wide Rust requirements. Keep unrelated database, frontend, or deployment policy in its own triggered topic instead of growing this file into another global instruction dump.

## Adopted test and OAuth policy

- Use native Rust `#[test]` and `#[tokio::test]` tests, with `proptest` for useful invariants. No Hegel or dylint requirement is implied.
- Never put credentials in source, project settings, logs, or session history. MCP OAuth tokens may be kept in the OS credential store; if unavailable, use a visibly session-only in-memory fallback, never plaintext project storage.
- The T01 workspace uses edition 2024, Rust minimum 1.97.1, and the pinned 1.100.0 toolchain. Run the configured `fmt`, `lint`, `test`, `doc`, `deny`, and `build-release` gates through `tools/agentic/gate.sh`; `narrow` runs `cargo test` with literal arguments.

## Adoption checklist

Before activating the routing entry as repository policy, the maintainer should specify:

- Supported edition, minimum Rust version, and pinned toolchain, where applicable.
- Workspace layout, shared types, error conventions, public API documentation, and any unsafe-code policy.
- Required formatting, lint, unit/integration/property tests, and production-build checks, including which changes trigger each.
- The actual `tools/agentic/config.sh` gate mapping, dependencies, budgets, and lock policy. Do not run nonexistent gates or assume Cargo commands are configured by this example.
- Relevant directory-specific instruction files and links to deeper architecture or subsystem guidance.

For an adopted Rust repository, verification still goes through the configured gate runner, not a second private set of timeout wrappers. Name exact gates and acceptance evidence here once configured; see the [tooling reference](../../tools/agentic/README.md). If required policy or commands remain unspecified when Rust work begins, report that setup gap rather than treating this example as authorization to invent them.
