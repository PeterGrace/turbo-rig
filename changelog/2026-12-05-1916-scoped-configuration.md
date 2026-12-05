# 2026-12-05 19:16 UTC: Scoped configuration and project trust (issue #5)

## Changed

- Added typed configuration loading, whole-entry precedence and provenance, canonical project paths, and digest-bound external trust.
- Added generation-checked scoped persistence, revalidation, offline configuration diagnostics, and configuration reference documentation.
- Scoped each atomic save to one file, serialized harness writers, and retained a private recoverable previous version; project saves require explicit reapproval. Uncoordinated filesystem writers can still race the final comparison and atomic replacement, per the user-approved boundary.
- Hardened trust-record reads against symlinks and non-private files; added default-value provenance and trust/recovery/offline regression coverage.

## Verification

- Both initial targeted suites failed at compilation because the T02 config module did not exist.
- The targeted save test exposed loss of an unrelated scoped limit; the fix merges individual limit fields and the test passes.
- Final gate evidence and any failures are recorded in the PR handoff.
