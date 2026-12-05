# 2026-12-05 21:31 UTC: Recheck liveness before dispatch (issue #6)

- Check cancellation and execution deadline after final synchronous permit validation and before invoking the registered backend. Validation failure remains a denial; post-dispatch cancellation remains uncertain.
- A bounded barrier pauses the actual final validator after approval and request-result validation. From an independent controller, cancellation and virtual-clock expiry each previously produced immediate backend success; both now prevent backend invocation. A live decision still dispatches once.
- Early test-harness iterations failed from paused-clock scheduling and missing runtime context before the deterministic barriers were established; the behavioral red runs and final checks are recorded in the PR handoff.
