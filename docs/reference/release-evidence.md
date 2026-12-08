# Release evidence

What was run for the first-release acceptance task (issue 16), what it showed, and what was **not**
run. Numbers come from the logs of the runs named here; nothing is inferred from a narrower or
older run.

## Verdict

- All default (offline) checks passed on the measured head.
- **Live compatibility is verified only for one hand-run smoke test** (see
  [Live smoke test](#live-smoke-test-user-assisted)): Telekin sign-in and a tool call, through one
  self-hosted OpenAI-compatible gateway, on Linux. The automated suites use fakes on loopback, with
  an in-memory credential store. Nothing else is claimed: no other hosted MCP service or model
  provider, no operating-system credential store, no non-Linux platform.
- Two product bugs were found by the new suites and fixed (below). Eight follow-up issues remain
  open and are listed honestly at the end.

## Measured head and commands

Measured head: `186a682ce8530211109798595a746b45cf802ea6` (branch `feat-issue-16-release-acceptance`,
based on the first-release milestone branch at `b9381b2`). The commit that adds this file changes
documentation only; the full gate was run again on it and its result is in the pull request.
The head, counts and timings in this section predate issue 39, which changed the PTY test and its
harness; the gate result for that change is in its pull request.

Command, run from the worktree on 2026-12-06 with the project's gate runner (exclusive gate lock,
`--locked --jobs 4`):

```sh
tools/agentic/gate.sh gate     # just gate = fmt, lint, test, doc, deny, build-release
```

| Step (`just` recipe) | Command it runs | Result |
| --- | --- | --- |
| fmt | `cargo fmt --all -- --check` | pass |
| lint | `cargo clippy --locked --workspace --all-targets --jobs 4 -- -D warnings` | pass, no warnings |
| test | `cargo test --locked --workspace --all-targets --jobs 4` and `cargo test --locked --workspace --doc --jobs 4` | pass |
| doc | `RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps --jobs 4` | pass |
| deny | `cargo deny --locked check` | `advisories ok, bans ok, licenses ok, sources ok` (17 duplicate-crate warnings) |
| build-release | `cargo build --locked --workspace --release --jobs 4` | pass |

Test counts (from the gate log): 70 test binaries and doc-test runs, **559 passed, 0 failed, 0
ignored**: 542 in a narrow run on the unchanged base plus the 17 this task added (table below). Wall time for the whole gate: 152 s on a warm build
cache (about 33 s of test execution; the rest is compilation, rustdoc, deny and the release build).
The gate was run on this head (about 35 s, exit 0, 559 passed). That run itself had no retry and no
failure. It was not the only run, though, and the runs around it were not all clean; every failure
seen during issue 16 and on the merged milestone head is listed under
[Flakes and failures](#flakes-and-failures). An earlier gate run on the tree before this head failed
the lint step (duplicate `dead_code` allows on shared test-support modules), and a later `fmt`
check failed once on unformatted new test code; both were real errors, fixed, and not flakes.

| New test file | Tests | Time |
| --- | --- | --- |
| `crates/turbo-rig/tests/end_to_end.rs` | 1 | 2.6 s |
| `crates/turbo-rig/tests/pty_recovery.rs` | 9 (10 since issue 39) | 1.7 s |
| `crates/turbo-rig-tui/tests/complete_workflows.rs` | 3 | 0.02 s |
| `crates/turbo-rig-tui/tests/runner.rs` | 9 (1 new) | 0.02 s |
| `crates/turbo-rig-core/tests/approval_boundaries.rs` | 4 (1 new) | under 0.01 s |

The known flaky shell tests (issue 31) both passed in that gate run; they failed in two other local
gate runs of this pull request (below).

## Flakes and failures

A pass on a rerun does not erase a failure. Every occurrence seen while issue 16 was built and
reviewed (PR 37), on the milestone head it merged into, and while issue 39 was fixed (PR 40):

| Where | Head | Test | What happened |
| --- | --- | --- | --- |
| CI run 47681415989 (PR 37) | `85c6515` | `a_hang_up_after_a_remote_write_never_repeats_it_on_resume` | `timed out waiting for "onnected"` in the drawn text |
| CI run 47682254780 (PR 37) | `64fa007` | same | `timed out waiting for "onnected"` in the drawn text |
| CI run 47683021347 (PR 37) | `fe1dc30` | same | "the MCP manager never showed the server connected" |
| Local gate (PR 37) | `e259a80` | `successful_shell_cleans_owned_descendant` (#31) | "owned pid ... status unknown"; the rerun of the same head passed |
| Local gate (PR 37) | `0d2c57d` | `successful_shell_cleans_owned_descendant` (#31) | Same; documentation-only head; the rerun passed |
| CI run 47688560678 (milestone push) | `c076e5b` | `a_hang_up_after_a_remote_write_never_repeats_it_on_resume` | "the MCP manager never showed the server connected" after the full 20 s bound |
| CI run 47692083972 attempt 1 (PR 40) | `eaa0ba0` | `complete_coding_mcp_oauth_resume_workflow` (#41) | `timed out waiting for model selected`; attempt 2 of the same run, on the same head, passed |
| CI run 47836237473 (`pull_request` run, PR 51) | `29dad8a` | `complete_coding_mcp_oauth_resume_workflow` (#56) | `timed out waiting for screen text "Models"`; the `push` run on the same head (47836220442) passed |
| CI runs 48179070438, 48181707668, 48182927227 (PR 61) | `881f7c2`, `64d6b76`, `615c781` | `the_loop_ticks_the_status_while_a_turn_runs` (#62) | status read `Waiting for model… 2s`, expected `3s`; also 6/40 local runs of `main` (`05198f9`), 9/40 pinned to one CPU. Cause in the run loop, not the test: see issue 62 |

The PTY test failed four times in CI in all, with three different matchers on the drawn text:
`onnected` at `85c6515` and `64fa007`, `connected` outside `disconnected` at `fe1dc30`, and the
fake MCP server's `tools/list` count followed by the `nnected]` tail in the version PR 37 merged.
PR 37 reported 8 passing runs of that version in a row under local load (that log was not kept),
and CI passed on its head `6e92663`. That version did not remove the race: the merged head `c076e5b`, whose tree is identical to `6e92663`, failed in CI.

Cause (issue 39): the test searched the drawn byte stream. If F3 opened the MCP manager while the
server was still connecting (the fake server counts `tools/list` before answering, and the
interface updates after the answer arrives), the row was drawn whole as `[connecting]`, and the
change to connected redrew only the cells that differ, `ed] (global)`, which none of the three
matchers finds. The CI logs of all four failures show both fragments. The interface redrew correctly; the test was
wrong. Red: with a 1.5 s pause added to the fake server's `tools/list` (a local change, not
committed), the old test failed 5 of 5 runs with the same message; the fixed test passed 5 of 5,
and then 20 of 20 runs of the whole PTY suite on two CPUs shared with four busy loops. Without the
pause it also passed 20 of 20 under that load, but so did the old test, so CPU load alone did not
reproduce the race locally; the pause is what forces it.
Fix: the PTY harness replays the output onto a screen grid (`Pty::screen`), and the test waits for
the screen to show the row reading `[connected]`, and for the dialog to close after Esc instead of a
150 ms pause. Bounds and the assertions about the write are unchanged. Evidence for the fix is in
the pull request for issue 39.

Issue 56 is the same class of bug as 39 and 41. After `ModelSelected` the test called
`close_dialog("Models")`, which first waits for the title `Models` to be on screen and then presses
Esc. Enter in the model picker closes it (`models.rs`: the Enter arm returns `close: true` with
`SelectModel`), so if the redraw that removes the picker came before the test sampled the screen,
the wait was for a title that never came back. The CI screen shows no dialog, `Model: local/coder-1`
in the conversation and `local/coder-1` in the status bar: the selection had been applied. The
product is right; the picker is meant to close on a selection. Red: with a 1.5 s pause added at the
start of `close_dialog` (a local change, not committed), the old test failed 3 of 3 runs with
`timed out waiting for screen text "Models"`. Fix: after `ModelSelected` the test calls the new
`Harness::dialog_closed("Models")`, which waits for the title to be absent and presses nothing;
`close_dialog` (title, Esc, absent) remains for the dialogs that stay open until Esc (Permissions,
MCP servers), which have no such race. With the pause still in `close_dialog`, the fixed test
passed 3 of 3. No bound was lengthened and no assertion was removed. The 20-run result is in the
pull request for issue 56.

Issue 31 (shell cleanup tests) remains open; both occurrences above are recorded there.

The end-to-end failure (issue 41) is the same class of bug. The test opened the model picker, waited
only for the provider heading `local`, typed a filter and pressed Enter. The heading is drawn before
the live listing arrives, and Enter with no listed model does nothing, so if the keypress came first
it was lost and no model was ever selected. The CI screen shows the picker open, the listing
arrived (`live, 2 models`) and `Current model: none`. Red: with a 1.5 s pause added to the fake
Ollama `/api/tags` reply (a local change, not committed), the old test failed 5 of 5 runs with
`timed out waiting for model selected`; the fixed test passed 5 of 5. Fix: every
keypress in `end_to_end.rs` now waits for the state it acts on: the `coder-1  [live]` row before
Enter, `[needs sign-in` before `i` (sign-in is refused until the interface knows the server needs
it), the saved grant (`Saved grants (1)`) before `m` (the save carries the interface's settings
generation), `Press l to leave it.` before `l`, and the save's result (`Mode saved to`,
`Revoked in`) before Esc (the dialog ignores keys while a save is in flight, and the new mode can be
drawn before the result). Only the model-picker race was reproduced; the other four are the same
pattern found by reading the key handlers.

Running the test 20 times on two CPUs shared with four busy loops then exposed two more races in
the same test, neither seen in CI:
- Without the pause, 10 of 20 runs failed in `Harness::quit`; with it, 8 of 20 did. After
  `shutdown_runtime` the interface loop can end on its own, so sending Ctrl+Q panicked on the
  closed input. `quit` now ignores a refused key and still waits, bounded, for the loop to end.
- With the pause, 1 of 20 runs failed with `timed out waiting for approval request`; a run that
  dumped the events caught it again (run 26). The events showed turn 5
  starting while `docs` was reconnecting after the reload caused by leaving dangerous mode; the
  model's call to a `docs` tool then failed the turn. The test now waits for `docs` to be
  connected again before that turn.

After those fixes the test passed 20 of 20 runs under the same load without the pause, and 20 of 20
with it. No bound was lengthened and no assertion was removed.

## Live smoke test (user-assisted)

Run by hand by the repository owner on 2026-12-07 and reported to this task; the agent that wrote
this section did not observe it. It was run once at each of two heads, so it is not a repeatable
suite. No secret is recorded here: the key was passed only through an environment variable named by
`credential`.

Setup:

- Binary: a release build of the milestone branch, first at `059de69` (run 1), then at `9d07f19`
  (run 2, after issue 45).
- Model provider: a self-hosted OpenAI-compatible gateway, backend `openrouter/openai`, `endpoint`
  ending in `/v1`, model `glm-5.3`, `credential` naming an environment variable.
- MCP: Telekin, `{"transport":"http","url":"https://app.telekin.ai/mcp","auth":"oauth"}`, with no
  `client_id` (dynamic client registration) and the default redirect.
- A fresh, never-approved git project (an untrusted project), `approval_mode = "ask"`, and
  throwaway XDG config and state directories.

Observed:

| Run | Head | Result |
| --- | --- | --- |
| 1 | `059de69` | OAuth sign-in to Telekin through the Alt-C MCP menu, using the `c` copy key and the pasted redirect: connected |
| 1 | `059de69` | The model issued a Telekin tool call; Allow once ran it |
| 1 | `059de69` | **Failed:** Allow everything gave "approval could not be applied; it may be stale or resolved". Filed as issue 44, fixed by PR 45 |
| 2 | `9d07f19` | A persistent grant from the approval dialog worked; the owner confirmed that the fix worked |

**Not observed, not reported, and therefore unverified:**

- The exact clipboard status text after `c` (system clipboard or OSC 52 only).
- Whether the OAuth credential was persisted in the operating-system credential store and reused
  on a later launch.
- The content of the tool's results.
- Live model-list pagination.
- Any non-Linux platform.
- Any other hosted MCP service or model provider.

Not separately verified in the live run: terminal-emulator behaviour (the owner used a real
terminal, but nothing about it was checked or reported) and the Secret Service, Keychain and
Credential Manager stores (a store may have been used, but persistence and reuse were not
checked; see the list above). The automated acceptance task for issue 16 ran none of these: it
used only a pseudo-terminal and an in-memory credential store.

## How the new suites run the real system

- **End to end** (`crates/turbo-rig/tests/end_to_end.rs`,
  `complete_coding_mcp_oauth_resume_workflow`): the shipped runtime, approval gate, guarded tools,
  session store, OAuth service and interface loop, on a `TestBackend`, wired as `main` wires them.
  The model is reached through the real `ollama/native` provider against a fake HTTP daemon; MCP is
  an OAuth-protected Streamable HTTP fixture with a fake issuer. All input is keystrokes. It
  asserts the fixture's bytes and the command's exit status, which model received which request,
  MCP read and write counts, the number of OAuth code exchanges, and process liveness, not screenshots alone:
  `fixture_test_exit_code == 0`, `mcp_calls_while_denied == 0`, `callback_exchange_count == 1`,
  `replayed_interrupted_writes == 0`, `owned_processes_after_shutdown == 0`.
- **PTY** (`crates/turbo-rig/tests/pty_recovery.rs`): the real binary on a pseudo-terminal, every
  wait bounded to 20 s, child standard error kept off the terminal, the terminal answering the
  cursor-position query.
- **Workflows** (`crates/turbo-rig-tui/tests/complete_workflows.rs`): whole keyboard sequences
  against rendered buffers.

### Faults and how they were injected

| Plan item | How it is covered |
| --- | --- |
| Resize | PTY: window resize, then a redraw is required |
| Paste and control sanitization | PTY: a bracketed paste with a bell and a colour escape reaches the model without them; workflow test: pasted and streamed control characters |
| Restoration after failed init | PTY: an invalid configuration exits non-zero without ever entering the alternate screen. A failure inside terminal entry itself cannot be forced in the real binary; it is covered by `terminal_lifecycle.rs` with a fake driver |
| Restoration after model error, command timeout, cancel, normal exit | PTY: each ends with the alternate screen, mouse and paste modes left, cursor shown and the line discipline cooked |
| Full event queue | Not injectable in the binary. `turbo-rig-tui/tests/runner.rs` (`keeps_draining_events_and_cancel_stays_urgent_while_the_ordered_lane_is_stalled`) overflows a two-slot queue with 2000 events |
| Disk-full save | Not injectable in the binary. The core session fault hook covers a failing save (`session_store.rs`, `session_resume.rs`); the PTY test uses a state path that cannot be written and checks the work continues. It is not literally a full disk |
| Closed terminal | PTY: the pty is closed while a command runs; the process exits and the command's background child is gone (this found a bug, below) |
| Disconnect after a remote write | PTY: hang-up after an MCP write is accepted by the server; resume then makes no model call and no second write |
| Bounded shutdown, no owned processes | PTY (quit and hang-up while a command runs) and end-to-end |
| Resume or reconnect never repeats uncertain work | End-to-end (a cancelled in-flight write is `Uncertain`; resume leaves the server's write count unchanged and the next model request carries the warning) and PTY |

## Product bugs found and fixed

1. **Stale Permissions snapshot.** After an always-allow decision, the runtime saved the grant but
   the interface kept the old settings, so the Permissions dialog listed no grants and refused every
   mode change or revocation as "settings changed on disk". Red: the end-to-end run failed at the
   switch to Auto with that message; the new runner test failed without the fix, and the broker
   accessor test cannot compile without it. Fix: the interface loop refreshes settings when the
   runtime announces the mode (which follows every persistent decision), and
   `RuntimeHandle::settings` returns the gate's snapshot when it is ahead of the last reload.
   Green: all of those pass.
   Review round 2 found a regression in that fix: persistent approvals advanced the gate's
   generation but `Actor::host_for` numbered the next reload from the installed snapshot, so two
   saved grants and a reload gave generations 0, 2, 1. Red:
   `generations_stay_strictly_increasing_across_saved_grants_and_a_reload` failed with
   `[0, 2, 1, 1]` (log `.agentic/logs/gen-red.log`, local). Fix: one source, `Actor::generation()`
   (the larger of the installed and gate generations); every producer (reload, new session,
   resume, project approval) goes through `host_for`, and a settings save that advanced the gate
   installs exactly the gate's generation. Green: that test passes (strictly increasing, then
   settled), plus a TUI test that a delayed older settings reply after the reload is ignored.
2. **No runtime shutdown on a closed terminal.** SIGHUP killed the process with no cleanup, so a
   running command's background children survived. Red: `a_closed_terminal_ends_the_process_and_its_owned_children`
   failed ("process ... is still running"). Fix: the executable shuts the runtime down on SIGHUP and
   SIGTERM while the interface still drains events. Green: that test passes.

Observed and **not** changed (tracked in #38): a shell call without a `timeout_ms` reaches the same deadline as the
outer `shell_seconds` limit and is reported as an uncertain cancelled outcome rather than
`timed_out`; cleanup still runs. Setting `timeout_ms` below the limit gives `timed_out`.

## The nine acceptance items

Evidence for items 1 to 9 other than the new suites is the earlier tasks' own tests, run again in
the gate above (all passing); this task did not re-audit them line by line.

| # | Acceptance item | Where it is shown |
| --- | --- | --- |
| 1 | Configured launch streams a response; read, edit and test a fixture repository through the guarded executor with real diff and output | New end-to-end test (read, failing test, edit, passing test, byte comparison); `coding_turn.rs`, `guarded_executor.rs`, `files.rs`, `shell.rs` (PRs 23, 26) |
| 2 | Precedence, origin, trust, invalidation, scope writes, config errors; projects cannot self-authorize | `configuration.rs`, `project_trust.rs`, `settings_save.rs`, `config_commands.rs` (PRs 19, 36); end-to-end project trust step |
| 3 | Provider listings paginated and cancellable, failures isolated, unsupported discovery explicit, selection reaches the chosen provider | `model_discovery.rs`, `provider_registry.rs`, `stream_transport.rs` (PR 24); end-to-end picker and routing assertions. Native Anthropic and Gemini streaming fixtures are an open follow-up (25) |
| 4 | stdio and HTTP MCP fixtures, paginated tools, approvals, change and loss, cleanup without replaying writes | `mcp_stdio.rs`, `mcp_http.rs`, `mcp_lifecycle.rs`, `mcp_runtime.rs` (PR 29); end-to-end and PTY. A test of the disconnect floor on reload paths is open (32) |
| 5 | OAuth: pasted URL, mismatches, replay, expiry, denial, refresh rotation, secret-safe | `oauth_callback.rs`, `oauth_refresh.rs`, `oauth_runtime.rs`, `credential_store.rs` (PR 34); end-to-end sign-in with exactly one code exchange. The Telekin smoke test was run once by hand (see [Live smoke test](#live-smoke-test-user-assisted)); its limits are listed there |
| 6 | Approval matrix, exact-call binding, revocation, dangerous confirmation and banner, precedence | `approval_matrix.rs`, `approval_races.rs`, `approval_boundaries.rs`, `tool_gate_contract.rs` (PRs 21, 36); end-to-end grants, dangerous mode and revocation |
| 7 | Auto allow, ask, deny, malformed, timeout, oversized, adversarial; no recursion or credential exposure | `auto_approval.rs` (PR 33); end-to-end Auto run with allow, deny and ask |
| 8 | Terminal buffers and input: menus, dialogs, scrollback, narrow layouts, Unicode, paste, resize, sanitization, cancellation, restoration | `turbo-rig-tui/tests/*` (PRs 30, 36), `terminal_lifecycle.rs`; new PTY and workflow tests |
| 9 | Resume restores context, never executes, rejects unsupported or corrupt versions; cancel, timeout and error assert real outcomes | `session_store.rs`, `session_resume.rs`, `runtime_cancel.rs` (PR 35); end-to-end resume and PTY resume |

## Pull requests

Merged into the milestone branch: 17 (workspace), 19 (settings and trust), 21 (guarded approval),
23 (coding tools), 24 (providers), 26 (coding loop), 29 (MCP), 30 (terminal shell), 33 (Auto),
34 (OAuth), 35 (sessions), 36 (management dialogs). This task is the pull request for issue 16.

## Open follow-ups

- 18: give watchdog test fixtures test-owned lifetimes (tooling).
- 20: count substantive review rounds, not empty review events (tooling).
- 22: force receiver closure during final approval persistence validation (test gap).
- 25: native Anthropic and Gemini streaming and in-band error fixtures (test gap).
- 27: the broker's mode announcement can fail a reload or new session under event backpressure.
  The fix for the stale Permissions snapshot relies on that same announcement, so the interface can
  still show stale settings if it is dropped; a manual reload recovers.
- 28: test the runtime outbox error cap and queue-dropped merging (test gap).
- 31: flaky shell cleanup tests (failed twice in local gate runs of PR 37; see above).
- 32: test the MCP disconnect floor on reload and auto-connect paths (test gap).
