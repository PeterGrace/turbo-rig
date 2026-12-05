# Reusable agentic toolkit design

## Intent and scope

Carry okf_mcp's hard-earned development safeguards into future projects through a tested `tools/agentic/` implementation, lifecycle guidance, shared brief and curated lessons. The user guarantees Linux, uses GitHub and Forgejo equally, and identifies `forgejo-mcp` as an available integration for Forgejo workflows. They requested implementation and a local commit on this repository's `main`; no push was requested.

## Approaches

- Copy examples only: easy to read but loses tested failure handling. Rejected in favor of working safeguards.
- Build a universal language/forge plugin framework: broad scope and premature abstraction. Rejected.
- Extract tested Linux mechanisms with small trusted project configuration: recommended in discussion and selected by the implementation request. Preserve Linux assumptions; separate build commands, budgets, reviewer, base, cleanup and activity patterns.

## Design

- AGENTS.md explains Prepare, Implement, Supervise, Review, Integrate and Finish, with evidence boundaries.
- Bash helpers retain bounded commands, signal-safe captured output, process-group cleanup, cross-worktree locks, expected-report tracking and Linux activity checks. Project configuration uses literal command arrays, not evaluated argument strings.
- GitHub helpers validate remote identity and require a configured reviewer; other hosts fail closed unless explicitly verified as GitHub Enterprise. API errors do not cause fallback.
- Forgejo prerequisites use a bounded, read-only repository probe through the active MCP, verify identity/permissions/capabilities without write probes, and disclose gaps. Use available MCP operations and Git; do not claim Git proves PR review or conditional integration. Missing merge capability requires an explicitly authorized coordinator procedure. No native Forgejo API adapter is in scope.
- Worktree removal validates identity, inactivity and cleanliness before optional bounded cleanup. No implicit Cargo clean or shared-cache deletion.
- Common lessons retain failure mechanisms and proof obligations; optional technical lessons remain separate.
- Fixture tests preserve timeout, signal, race, review, pagination and cleanup refusal coverage without contacting real forges.

## Constraints and non-goals

Linux/Bash 5+ is supported; no cross-platform portability work. No assumed Rust toolchain, particular reviewer or project gate. No live external mutations, CI setup or remote push. Retain source provenance. The source license holder authorized omitting the duplicated license; no new license is selected here.

## Validation

Run the bounded self-test gate, shell syntax and available static checks; inspect documentation links and final diff. Report actual failures and retries. Commit only after evidence is available.
