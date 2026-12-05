#!/usr/bin/env bash
# Trusted project gate configuration; command arguments remain literal.
# shellcheck disable=SC2034,SC2154
agentic_gate_command() {
    case "$1" in
        agentic) cmd=(env '--default-signal=INT,QUIT' bash "$here/tests/run.sh") ;;
        narrow) cmd=(cargo test --locked --jobs 4) ;;
        fmt|lint|test|doc|deny|build-release|gate) cmd=(just "$1") ;;
        *) return 1 ;;
    esac
}
AGENTIC_LOCK_NARROW=${AGENTIC_LOCK_NARROW:-1}
AGENTIC_TIMEOUT_FMT=${AGENTIC_TIMEOUT_FMT:-5m}
AGENTIC_TIMEOUT_NARROW=${AGENTIC_TIMEOUT_NARROW:-30m}
AGENTIC_TIMEOUT_LINT=${AGENTIC_TIMEOUT_LINT:-30m}
AGENTIC_TIMEOUT_TEST=${AGENTIC_TIMEOUT_TEST:-30m}
AGENTIC_TIMEOUT_DOC=${AGENTIC_TIMEOUT_DOC:-30m}
AGENTIC_TIMEOUT_DENY=${AGENTIC_TIMEOUT_DENY:-15m}
AGENTIC_TIMEOUT_BUILD_RELEASE=${AGENTIC_TIMEOUT_BUILD_RELEASE:-45m}
AGENTIC_TIMEOUT_GATE=${AGENTIC_TIMEOUT_GATE:-90m}
AGENTIC_TIMEOUT_AGENTIC=${AGENTIC_TIMEOUT_AGENTIC:-20m}
AGENTIC_BASE_REF=${AGENTIC_BASE_REF:-origin/milestone/3-turbo-rig-first-release}
AGENTIC_REMOTE=${AGENTIC_REMOTE:-origin}
AGENTIC_REVIEWER=${AGENTIC_REVIEWER:-brooke-reviews[bot]}
AGENTIC_RETRIGGER=${AGENTIC_RETRIGGER:-/prrb}
AGENTIC_MAX_REVIEW_ROUNDS=${AGENTIC_MAX_REVIEW_ROUNDS:-3}
AGENTIC_WATCHDOG_ACTIVITY_PATTERN='^(cargo(-[^ ]*)?|rustc|just)$'
AGENTIC_WATCHDOG_GATE_PATTERN='cargo (test|clippy|build|doc)|just (test|lint|doc|build-release|gate)'
AGENTIC_WATCHDOG_TEST_PATTERN='/debug/deps/'
