# Agentic development tools

Linux-native safeguards for the lifecycle in [AGENTS.md](../../AGENTS.md). Agents decide scope, test adequacy, and review dispositions; these tools enforce bounded execution and mechanical transition checks. A green script is evidence, not a correctness verdict.

## Setup

Requires Linux `/proc`, Bash 5+, Git, GNU coreutils (including `timeout`, `env`, and `date`), util-linux (`setsid`, `flock`), procps (`ps`), `jq`, and standard text utilities. GitHub helpers additionally require authenticated `gh`. No Rust runtime or build tool is required by the toolkit itself.

1. Copy `config.example.sh` to `config.sh` and configure the project's commands, budgets, locks, base reference, and reviewer. Commit nonsecret project configuration. For an alternate trusted file, set `AGENTIC_CONFIG`; an explicitly set empty/missing path or a present nonregular/broken configuration path is an error.
2. Run commands from the project root. Scripts source configuration as executable Bash: never load untrusted configuration or secrets from an issue. Commands are arrays; caller arguments append literally, without `eval`.
3. Configure the required gates and watchdog activity patterns for the stack. Only the `agentic` self-test gate works without project configuration. Missing project gates fail with exit 2 rather than pretending to pass.
4. Complete the [forge prerequisites](forge-workflow.md) against the actual target repository before forge-dependent work.

Example project configuration:

```bash
agentic_gate_command() {
    case "$1" in
        agentic) cmd=(env --default-signal=INT,QUIT bash "$here/tests/run.sh") ;;
        test) cmd=(python3 -m pytest) ;;
        lint) cmd=(ruff check .) ;;
        fmt) cmd=(ruff format --check .) ;;
        *) return 1 ;;
    esac
}
AGENTIC_TIMEOUT_TEST=${AGENTIC_TIMEOUT_TEST:-10m}
AGENTIC_LOCK_TEST=${AGENTIC_LOCK_TEST:-1}
AGENTIC_BASE_REF=${AGENTIC_BASE_REF:-origin/main}
AGENTIC_REMOTE=${AGENTIC_REMOTE:-origin}
# GitHub only: use the actual configured independent reviewer.
AGENTIC_REVIEWER=${AGENTIC_REVIEWER:-example-reviewer[bot]}
```

Replace these examples with installed project tools; they are not dependencies or universal verification requirements. Define a production-build gate where development checks do not exercise the shipping build. Add explicit project orchestration for change-specific suites; this extraction does not infer release paths or automatically run additional suites.

## Lifecycle and commands

| Stage | Agent responsibility | Support |
| --- | --- | --- |
| Prepare | Read issue, plan, instructions and lessons; isolate work; establish capabilities | [brief-common.md](brief-common.md), [forge-workflow.md](forge-workflow.md) |
| Implement | Meet acceptance criteria and collect current-head evidence | `tools/agentic/gate.sh <gate> [literal args...]` |
| Supervise | Track reports, investigate silence; active throughout delegated work | `expect.sh`, `watchdog.sh` |
| Review | Update branch, obtain independent review, reply in every thread | `watch-review.sh <pr>` on GitHub; MCP/coordinator on Forgejo |
| Integrate | Verify findings and checks, merge the inspected head | `merge-reviewed.sh <pr>` on GitHub; explicit forge procedure elsewhere |
| Finish | Confirm merge, refresh dependents, release resources | `remove-worktree.sh <path>` |

### Bounded gates

```sh
tools/agentic/gate.sh agentic
tools/agentic/gate.sh test
```

`agentic_gate_command <gate>` sets `cmd=(executable arguments...)`. Gate names start with a lowercase letter and contain lowercase letters, digits, or hyphens. `AGENTIC_TIMEOUT_<GATE>` accepts positive `N`, `Ns`, `Nm`, or `Nh`; the default is 300 seconds. Variable suffixes are uppercase with hyphens changed to underscores.

Gates lock by default except `fmt`, `narrow`, `agentic`, `worker`, and `release`; override with `AGENTIC_LOCK_<GATE>=0|1`. Choose lock policy by actual resource use, not by the gate name. The default lock is under Git's common directory, shared by linked worktrees; it does not serialize unrelated repositories. Use `AGENTIC_GATE_LOCK` for a wider shared resource (its parent directory must exist).

The deadline includes lock waiting. The runner supervises a separate process group and holds the lock through cleanup. Exit 124 means timeout, lock exhaustion, or killed gate: investigate a hang, never report a pass. Other ordinary statuses are preserved; INT/TERM propagation is tested. `AGENTIC_GATE_KILL_AFTER` defaults to 60 seconds before KILL; bounded reap time follows. Execution limits are not promises of instantaneous cleanup. Processes that survive KILL are reported rather than waited on forever. Deliberately detached sessions can escape process-group cleanup: commands must own those resources explicitly.

Internal captured Git/forge calls use temporary files, closed stdin, and `AGENTIC_CALL_TIMEOUT` (60 seconds by default). Their shutdown reserve is included when an outer deadline exists; otherwise cleanup time is additional. Use `agentic_run_captured` for captured output, not command substitution around the streaming runner.

### Supervision

```sh
tools/agentic/expect.sh start .worktrees/task-123 "issue 123"
# Start the watchdog through the harness's supervised background facility.
tools/agentic/watchdog.sh
# On receiving the report:
tools/agentic/expect.sh done .worktrees/task-123
# A bounded single inspection:
tools/agentic/watchdog.sh --once
```

The expectation ledger is shared through Git's common directory. The watchdog checks this repository's worktrees, not unrelated processes, and reports PID, age, executable name and cwd, never full command lines. It detects overlong gates, idle stdin readers, and expected agents whose worktrees went quiet. It observes; it does not kill other agents' processes.

Defaults recognize `gate.sh` and `flock`, and look for activity in `.agentic/logs` plus Git reflogs and expectation start times. Configure additional process/test patterns and log globs for each stack; Rust, Node, Python and Go examples are in `config.example.sh`. Avoid patterns broad enough to count an unrelated idle interpreter as progress. Default limits: tests 1200s, gates 4800s, idle readers 600s, quiet agents 1200s, scan interval 300s. Exit 3 is an alert; exit 0 from `--once` means no detected alert, not proof an agent is healthy. Failed process scans can leave activity unknown. Inspect evidence, resolve the cause, then restart monitoring.

### GitHub review and merge

```sh
tools/agentic/watch-review.sh 123
# Only after the coordinator has inspected review dispositions and gate evidence:
tools/agentic/merge-reviewed.sh 123
```

The helpers compare configured and effective fetch-remote identities, refusing URL rewrites that change forge host or owner/repository; equivalent transport rewrites are allowed. `github.com` is autodetected; verified GitHub Enterprise needs `AGENTIC_FORGE=github`. An optional `AGENTIC_REPO=owner/name` must match the remote. Other forges are refused, never sent to GitHub by assumption. Remote-derived `GH_HOST` overrides an inherited host. `AGENTIC_REVIEWER` is mandatory.

The watcher waits for a review on the current head, default budget 900s. Exit 0 means a review exists, not approval. Exit 4 means the configured round cap (default three) is reached; apply final-round policy. Exit 5 means behind/conflicting or an out-of-date notice: merge the configured base, verify, push, and restart. Exit 2 is deadline exhaustion; other nonzero outcomes require diagnosis. Reads that fail establish nothing. The watcher can post `AGENTIC_RETRIGGER` (default `/review`); starting it requires authorization for that external write.

The merge helper requires an eligible review, replies to every top-level reviewer inline thread, and GitHub's CLEAN state, and uses a head-matching merge. It may resolve answered reviewer threads; it never resolves a person's threads. At the cap, an earlier-head review can qualify mechanically. Neither this nor an answered thread proves a finding was fixed: the coordinator must assess review content, blockers, and current-head gates. Branch protections remain project configuration. The helper fetches the selected remote and reports the merge result; read its warnings rather than assuming post-merge fetch succeeded.

### Worktree cleanup

```sh
tools/agentic/remove-worktree.sh .worktrees/task-123
# Also delete a branch verified as integrated into the configured base:
tools/agentic/remove-worktree.sh .worktrees/task-123 --branch --base origin/main
```

Cleanup is destructive and requires authorization. The helper refuses the main checkout, unregistered/busy/dirty worktrees, and failed cleanliness checks before running any cleanup hook. Its process check covers readable `/proc/<pid>/cwd` links only, not every open file or inaccessible process; the coordinator must establish resource ownership. It does not prove the PR merged: verify that first. `AGENTIC_CLEAN_CMD=(executable args...)` optionally cleans build output inside the worktree, with `AGENTIC_CLEAN_TIMEOUT` (default 600s); no hook means no separate build-cleanup command. Every successful worktree removal deletes remaining ignored files too. Ignored data (including `.agentic/logs` and build output) is refused by default before hooks; preserve needed evidence and obtain explicit authorization before using `--allow-ignored`. That flag does not bypass tracked/untracked/submodule dirty checks. Configure hooks only for resources owned by that worktree, never shared caches. Hook failure/timeout preserves the worktree. Removal is never forced. Branch deletion requires ancestry in `--base`, `AGENTIC_BASE_REF`, or `origin/main`; squash merges may not satisfy ancestry. `--force-branch` bypasses that check and requires separate explicit authorization, not an agent workaround.

## Tests and maintenance

```sh
tools/agentic/gate.sh agentic
# Narrow iteration by test-name substring:
tools/agentic/gate.sh agentic watchdog remove_
```

Tests use throwaway Git repositories, stub forge/build commands and fake clocks where appropriate. Rust-named commands in fixtures are stubs exercising legacy safety cases, not installed dependencies. Four test workers run by default (`AGENTIC_TEST_JOBS=1` for serial diagnosis); timing-sensitive cases run separately. They do not access a live forge or validate Forgejo MCP availability. The self-test gate has a hard timeout; do not replace it with an unbounded test loop.

When a review identifies a new reusable failure class, add a focused regression test and a concise rule to [lessons.md](lessons.md). Keep project domain invariants out of the common lessons; optional examples live in [lessons-technical.md](lessons-technical.md). Validate syntax and rerun affected checks after changes; report failures and retries.

## Provenance

Adapted from `hypotheosis/okf_mcp`, `tools/agentic/`, source revision `67714f421c7cefa00e5b7d4b13e74ab5c3a6cdd7` (https://github.com/hypotheosis/okf_mcp). The extraction replaces project-specific commands, seeding, cleanup and defaults with configuration and adds forge refusal/cleanup regression coverage. Source issue numbers retained in implementation comments explain the safeguards' history.
