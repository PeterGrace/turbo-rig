#!/usr/bin/env bash
# Copy to config.sh (beside lib.sh), or set AGENTIC_CONFIG to a trusted file.
# Only an absent default is optional: empty explicit paths and nonregular or
# dangling paths fail closed.
# Sourced by every helper: arbitrary shell code; never load untrusted config.
# Set defaults with ${NAME:-default} to retain environment overrides.

# The dispatcher returns cmd to gate.sh; here is supplied by the calling helper.
# shellcheck disable=SC2034,SC2154
agentic_gate_command() {
    # Set an indexed cmd array. Arguments from gate.sh are appended literally.
    # Use executable commands, not shell strings, aliases or shell functions.
    # To use shell syntax explicitly select bash -c with a trusted fixed script.
    case "$1" in
        agentic) cmd=(env '--default-signal=INT,QUIT' bash "$here/tests/run.sh") ;;
        # Rust examples (only enable if the project installs these tools):
        # fmt) cmd=(cargo fmt --all -- --check) ;;
        # lint) cmd=(cargo clippy --all-targets -- -D warnings) ;;
        # test) cmd=(cargo test) ;;
        # Python: fmt) cmd=(ruff format --check .) ;;
        # Python: lint) cmd=(ruff check .) ;;
        # Python: test) cmd=(python3 -m pytest) ;;
        # JavaScript: test) cmd=(npm test --) ;;
        # Go: test) cmd=(go test ./...) ;;
        *) return 1 ;;
    esac
}

# Gate names: lowercase letters/digits/hyphens, starting with a letter.
# Uppercase, replacing hyphens with underscores, forms the variable suffix.
# All gates default to 300 seconds; limits accept N, Ns, Nm or Nh.
# AGENTIC_TIMEOUT_TEST=${AGENTIC_TIMEOUT_TEST:-300}
# All gates lock except fmt/narrow/agentic/worker/release. Override with 0/1.
# AGENTIC_LOCK_TEST=${AGENTIC_LOCK_TEST:-1}
# AGENTIC_GATE_LOCK=/absolute/shared/gates.lock  # parent must already exist
# AGENTIC_GATE_KILL_AFTER=5  # TERM-to-KILL grace (default 60 seconds)
# AGENTIC_CALL_TIMEOUT=60   # per git/gh/process-table call, plus cleanup reserve

# Worktree cleanup: empty by default, no implicit build/cache deletion.
# Runs in the target worktree, before git worktree remove, on every invocation.
# Bounded preflight refuses tracked/untracked/submodule changes before hooks.
# Ignored files/directories also refuse by default, including logs and builds.
# Preserve logs first; --allow-ignored explicitly authorizes their deletion for
# that invocation only. Every successful removal deletes remaining ignored data.
# The flag never bypasses tracked/untracked/submodule dirty checks.
# Nonzero or timeout keeps the worktree; INT/TERM removes capture logs.
# Use an executable plus literal arguments; no implicit shell evaluation.
# AGENTIC_CLEAN_CMD=(cargo clean)
# AGENTIC_CLEAN_TIMEOUT=600
# AGENTIC_BASE_REF=origin/develop  # branch-deletion ancestry check
# AGENTIC_REMOTE=origin          # forge discovery and post-merge fetch

# GitHub helpers only: unset forge autodetects github.com, refusing other hosts.
# Explicit github allows a verified GitHub Enterprise host; sets GH_HOST from
# the effective remote. Rewrites changing host or repository identity refuse.
# Never use this override for Forgejo/GitLab.
# AGENTIC_FORGE=github
# AGENTIC_REPO=owner/repository  # optional assertion, must match git remote
# AGENTIC_REVIEWER=example-reviewer[bot]  # required; no default reviewer
# AGENTIC_RETRIGGER=/review
# AGENTIC_MAX_REVIEW_ROUNDS=3
# AGENTIC_WATCH_TIMEOUT=900
# AGENTIC_WATCH_POLL=30
# AGENTIC_STATE_WAIT=60

# Linux watchdog: process-name ERE for expected-agent activity; argument ERE
# selects overlong gates; test ERE chooses the shorter test deadline.
# Defaults recognize only gate.sh/flock, which remain recognized with overrides.
# No language-specific test pattern; logs default to .agentic/logs.
# Optional Rust/just configuration:
# AGENTIC_WATCHDOG_ACTIVITY_PATTERN="^(cargo(-[^ ]*)?|rustc|just)$"
# AGENTIC_WATCHDOG_GATE_PATTERN="/debug/deps/|/debug/build/[^/ ]+/[^/ ]+/out/|cargo (test|nextest|clippy|build)|just (test|lint|test-ui)"
# AGENTIC_WATCHDOG_TEST_PATTERN="/debug/deps/|/debug/build/[^/ ]+/[^/ ]+/out/"
# AGENTIC_WATCHDOG_LOG_GLOBS=(".agentic/logs" "target/i*-logs")
# Optional Node configuration:
# AGENTIC_WATCHDOG_ACTIVITY_PATTERN="^(node|npm)$"
# AGENTIC_WATCHDOG_GATE_PATTERN="npm (test|run)|node .*test"
# AGENTIC_WATCHDOG_TEST_PATTERN="npm test|node .*test"
# Optional Python configuration:
# AGENTIC_WATCHDOG_ACTIVITY_PATTERN="^(python[0-9.]*|pytest|ruff)$"
# AGENTIC_WATCHDOG_GATE_PATTERN="pytest|python[0-9.]* -m (pytest|unittest)|ruff check"
# AGENTIC_WATCHDOG_TEST_PATTERN="pytest|unittest"
# Optional Go configuration:
# AGENTIC_WATCHDOG_ACTIVITY_PATTERN="^(go|compile|link)$"
# AGENTIC_WATCHDOG_GATE_PATTERN="go (test|build|vet)|/[^ /]+[.]test"
# AGENTIC_WATCHDOG_TEST_PATTERN="go test|/[^ /]+[.]test"
# Globs relative to each worktree; no word splitting or evaluation.
# AGENTIC_WATCHDOG_LOG_GLOBS=(".agentic/logs" "build/task*-logs")
# AGENTIC_WATCHDOG_TEST=1200
# AGENTIC_WATCHDOG_GATE=4800
# AGENTIC_WATCHDOG_IDLE=600
# AGENTIC_WATCHDOG_INTERVAL=300
# AGENTIC_WATCHDOG_QUIET=1200
# AGENTIC_WATCHDOG_IDLE_CPU=100  # clock ticks; default getconf CLK_TCK
