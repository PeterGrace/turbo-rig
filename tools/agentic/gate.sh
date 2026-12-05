#!/usr/bin/env bash
# Run a configured command with a hard deadline and optional shared lock.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
source "$here/lib.sh"

gate=${1:?usage: gate.sh <gate> [args...]}
shift
[[ "$gate" =~ ^[a-z][a-z0-9-]*$ ]] || { echo "gate.sh: invalid gate name" >&2; exit 2; }
cmd=()
if declare -F agentic_gate_command >/dev/null; then
    agentic_gate_command "$gate" || { echo "gate.sh: gate '$gate' is not configured" >&2; exit 2; }
elif [ "$gate" = agentic ]; then
    cmd=(env '--default-signal=INT,QUIT' bash "$here/tests/run.sh")
fi
[ "${#cmd[@]}" -gt 0 ] || { echo "gate.sh: gate '$gate' is not configured; define agentic_gate_command in config.sh" >&2; exit 2; }
cmd+=("$@")
key=${gate^^}; key=${key//-/_}
timeout_key=AGENTIC_TIMEOUT_$key
lock_key=AGENTIC_LOCK_$key
limit=${!timeout_key:-300}
case "$gate" in fmt|narrow|agentic|worker|release) locked=0 ;; *) locked=1 ;; esac
locked=${!lock_key:-$locked}
case "$locked" in 0|1) ;; *) echo "gate.sh: $lock_key must be 0 or 1" >&2; exit 2 ;; esac
lock=${AGENTIC_GATE_LOCK:-}
if [ "$locked" = 1 ] && [ -z "$lock" ]; then lock="$(agentic_state_dir)/gates.lock"; fi
kill_after=${AGENTIC_GATE_KILL_AFTER:-60}

# limit_seconds <limit>: a limit such as 90, 90s, 30m or 2h, in seconds.
limit_seconds() {
    local unit number
    case "$1" in
        *[0-9]s | *[0-9]) unit=1 ;;
        *[0-9]m) unit=60 ;;
        *[0-9]h) unit=3600 ;;
        *) echo "gate.sh: bad limit '$1' (use N, Ns, Nm or Nh)" >&2; exit 2 ;;
    esac
    number=${1%[smh]}
    [[ "$number" =~ ^[0-9]+$ ]] || { echo "gate.sh: bad limit '$1'" >&2; exit 2; }
    number=$((10#$number))
    [ "$number" -gt 0 ] && [ "$number" -le 2147483647 ] || { echo "gate.sh: limit must be positive and at most 2147483647 units" >&2; exit 2; }
    echo $((number * unit))
}
limit_s=$(limit_seconds "$limit")

# lib.sh's agentic_run_bounded runs the gate in its own process group and
# empties that group on every exit; the grace period here is the gate's.
agentic_kill_after=$kill_after
status=0
agentic_timed_out=0
lock_timed_out=0
waited_s=""
ran_s=""

# print_timing <exit code>: the one summary line (see "Timing" above).
print_timing() {
    local parts=()
    [ -z "$waited_s" ] || parts+=("waited $waited_s s for the lock")
    [ -z "$ran_s" ] || parts+=("ran $ran_s s")
    local line="gate.sh: $gate" part sep=" "
    for part in "${parts[@]}"; do
        line+="$sep$part"
        sep=", "
    done
    echo "$line (exit $1)" >&2
}
if [ "$locked" = 1 ]; then
    # gate.sh holds the lock itself, on fd 9, from before the gate starts until
    # its process group is empty, cleanup included. The gate never inherits
    # it: `9>&-` below closes fd 9 for everything agentic_run_bounded starts
    # (bash keeps its own copy close-on-exec), so a daemon the gate starts,
    # which leaves the group with setsid and escapes the cleanup (sccache's
    # server), cannot keep the lock after gate.sh returns.
    exec 9>>"$lock"
    waited_from=$SECONDS
    # A lock wait that runs out is a hang too: the holder is stuck.
    if flock -w "$limit_s" 9; then
        waited_s=$((SECONDS - waited_from))
        # The limit counts the wait.
        limit_s=$((limit_s - waited_s))
        [ "$limit_s" -ge 1 ] || limit_s=1
        ran_from=$SECONDS
        agentic_run_bounded "$limit_s" "${cmd[@]}" 9>&- || status=$?
        ran_s=$((SECONDS - ran_from))
    else
        waited_s=$((SECONDS - waited_from))
        lock_timed_out=1
        status=124
    fi
else
    ran_from=$SECONDS
    agentic_run_bounded "$limit_s" "${cmd[@]}" || status=$?
    ran_s=$((SECONDS - ran_from))
fi
if [ "$status" = 124 ] || [ "$status" = 137 ]; then
    if [ "$lock_timed_out" = 1 ]; then
        reason="waited its ${limit} limit for the gate lock (another gate is stuck holding it)"
    elif [ "$agentic_timed_out" = 1 ]; then
        reason="hit its ${limit} limit"
    else
        reason="was killed or timed out (exit $status)"
    fi
    echo "gate.sh: '$gate' $reason. Treat this as a HANG, not a failure; inspect the blocked command and bound its internal waits." >&2
    print_timing 124
    exit 124
fi
print_timing "$status"
exit "$status"
