# 2026-12-05 21:15 UTC: Reject expired persistent approvals (issue #6)

- Store each pending request's absolute deadline and reject expiry before event reservation or permission persistence, even if its waiter has not been polled.
- Recheck the pending proposal, cancellation, receiver and deadline at the synchronous ConfigStore save authorization boundary after input preparation and before writes/trust suspension. No async event reservation occurs there; existing global generation and project trust rules remain unchanged.
- Independent audit found that the final validation itself could block after the expiry check. The final liveness checks now follow validation; a forced-interleaving regression expires or cancels during validation in both scopes before allowing it to resume.
- A paused-clock integration matrix exercises three persistent actions, both scopes, existing/absent permissions and real trust records; it checks exact denial, unchanged bytes, no dispatch and a live just-before-deadline decision. The initial regression failed against the prior implementation as expected.
