# 2026-12-05 13:36 EST: Establish executable contracts and gates (issue #4)

## Summary

Create the initial native Rust workspace and verifiable shared boundaries without implementing later runtime or TUI features. Add the separately authorized CI coverage for main and milestone branches.

## Changed

- Added the three crate manifests, shared identifiers, limits, extensible events and commands, and startup CLI.
- Added real Rig/rmcp and frontend dependency contract tests, zero-limit property tests, and offline startup syscall checks.
- Added pinned toolchain, lockfile, dependency policy, just recipes, bounded agentic gate mapping, and CI.
- Documented dependency resolution and narrowly resolved the approved test and OAuth storage policies in Rust guidance.
- Corrected the implementation plan to record CI authorization and the unavoidable chrono advisory exception.

## Tests

- Initial dependency-contract and startup gates failed as expected because no Cargo workspace existed; after implementation both passed.
- `tools/agentic/gate.sh agentic`: 201 passed, 0 failed.
- `tools/agentic/gate.sh gate`: formatting, Clippy, 13 tests, documentation, dependency policy, and release build passed. Dependency policy reports duplicate-version warnings.
- `target/release/turbo-rig --help` and `--version` passed; `act -n -W .github/workflows/ci.yml pull_request` validated the workflow graph only.

## Decisions

- rmcp 3.9 and oauth2 5 require chrono, which has the unmaintained advisory RUSTSEC-2026-0543 and no fixed release. A narrow cargo-deny exception keeps all other advisory checks active; reassess on upstream upgrades.
- The T01 scaffold temporarily permits Cargo's unused manifest-dependency lint so the declared later-task dependencies remain included in dependency-policy checks; Rust/Clippy warnings remain denied.
- Hosted CI run 47555290862 exposed watchdog fixtures that renamed a multicall `sleep` and assumed a pipe held less than 1 MiB. Named Bash fixtures and input larger than the host pipe limit preserve the assertions across those environments; both failures were reproduced before the fix.
- `--check-config` explicitly fails until T02 implements configuration validation; no network credentials or live service were used.
