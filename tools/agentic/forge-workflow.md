# Forge prerequisites and fallback

## Prepare: select the target

Resolve the intended Git remote, forge host, owner and repository before using a forge API. A checkout may have several remotes or use URL rewriting: confirm the intended target rather than taking the first remote or assuming the installed CLI identifies it. Treat credentials in remote URLs as secrets. GitHub helpers support ordinary HTTPS and `git@host:owner/repo.git` / `ssh://git@host/owner/repo.git` remotes; unsupported forms fail closed.

The scripts compare configured and effective fetch-remote identities and refuse rewrites that change host or owner/repository; equivalent transport rewrites are allowed. They autodetect only `github.com`. Other hosts need an explicit project declaration; a custom hostname alone does not prove Forgejo or GitHub Enterprise. GitHub helper refusal is not an invitation to set `AGENTIC_FORGE=github` on Forgejo.

## GitHub path

Verify authenticated, bounded read-only access to the target repository through `gh`, expected repository identity, required capabilities, and the configured reviewer. Do not print credentials. A repository read is not proof of write permission: inspect available permission metadata and establish gaps without creating probe issues or comments.

Use `watch-review.sh` and `merge-reviewed.sh` for the GitHub stages described in the README. If GitHub access fails, diagnose it; never silently switch forge or bypass review safeguards.

## Forgejo path

The agent performs this capability check through the harness's configured `forgejo-mcp` connection, not through a shell script pretending it can invoke MCP:

1. Confirm the configured MCP endpoint corresponds to the detected Forgejo instance. Tool names vary by harness; discover capabilities rather than hardcoding an MCP namespace.
2. Make a read-only `get_repository(owner, repo)` call against the actual target, under a harness-enforced deadline. Verify the returned repository identity and, where returned, canonical forge host. Merely listing tools is not a connectivity check.
3. Establish which operations the task needs and which are available: issues/comments, PR creation and retrieval, reviews, inline comments/replies, CI/check evidence, and integration. Inspect permission metadata where available. A successful read does not establish write authorization; never create throwaway remote objects to probe it.
4. Record the chosen path and known gaps in the task brief. Check capabilities before their stage, not after finishing implementation. Missing required read access is a blocker unless the user explicitly approves a documented alternative. A bounded MCP error establishes no review state.

`forgejo-mcp` can provide many GitHub-like operations. The tool set inspected for this extraction includes repository reads, issue/PR creation, review listing, inline comments and replies; it does not expose a PR merge operation. This is not a claim about all versions: inspect the active connection. The toolkit's self-tests stub GitHub and do not test a live Forgejo MCP server.

For Forgejo, use MCP for available forge operations and standard Git for local branches, worktrees, fetch, merging the base, verification, and authorized pushes. Do not invoke the GitHub helpers. No native Forgejo watcher or guarded merge adapter is bundled here.

## Coordinator-controlled integration outside GitHub

Standard Git cannot establish PR reviews, thread resolution or CI state. Before integration, the coordinator must record:

- Target forge, repository, PR, source branch, base branch, and inspected head SHA.
- Independent review identity and reviewed SHA, rounds used, every finding's disposition and inline reply, linked final-round follow-ups, and absence of correctness/security/data-loss blockers.
- Required local/CI checks and the exact head they cover. A missing capability is unknown evidence, not a pass.
- Current base synchronization, authorized integration method, and how a concurrent source/base update will be detected or rejected.

Prefer a forge-side operation that conditionally integrates the inspected head and enforces project protections. If unavailable, stop for an explicitly authorized integration procedure. A manual forge UI action may be appropriate. A Git-only procedure must verify exact source/base identities and use a normal, non-force push, with race protection appropriate to the repository; `git merge` alone neither closes a PR nor prevents an unreviewed concurrent update. Do not invent a generic push-to-base recipe and claim equivalence to a head-pinned PR merge.

After integration, verify the target branch commit and PR disposition through available forge evidence, then refresh dependents and clean up. If integration succeeded but evidence retrieval failed, report uncertainty and inspect before retrying a write.

## Other or unknown forges

Use the same explicit capability assessment and coordinator checklist. There is no automatic API-error fallback or review exemption. Preserve the workflow obligations even where automation is weaker; request a decision only when a missing capability changes how the task can safely proceed.
